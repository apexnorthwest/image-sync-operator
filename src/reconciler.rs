// Copyright 2026 Apex Northwest
// SPDX-License-Identifier: Apache-2.0
/*
Utility functions for the reconciler loop.
*/

use crate::error::OpError;
use crate::imagesync::{ImageSync, ImageSyncSpec, ImageSyncStatus};
use crate::skopeo;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
use kube::api::PostParams;
use kube::{Api, Client};
use regex::Regex;

/// Checks if the spec of the ImageSync CR has changed since the last time it was applied. Returns true if it has changed, false otherwise.
///
/// All this function does is convert the spec and status.last_applied_config to JSON and compare them. If they are equal, then the spec has not changed. If they are not equal, then the spec has changed.
pub async fn has_config_changed(obj: &ImageSync) -> Result<bool, OpError> {
    let spec_json = serde_json::to_value(obj.spec.clone())?;
    if let Some(status) = &obj.status
        && let Some(last_applied_config) = Some(status.clone().last_applied_config)
    {
        let last_applied_config_json =
            serde_json::to_value(serde_json::from_str::<ImageSyncSpec>(&last_applied_config)?)?;
        if last_applied_config_json.eq(&spec_json) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Take a list of new status values and update the CR. This is a common task in the reconciler loop so we abstract it out.
pub async fn update_status(
    obj: ImageSync,
    accepted: bool,
    ready: bool,
    accepted_message: String,
    last_completion_time: Option<Time>,
    client: &Client,
) -> Result<(), OpError> {
    let imagesyncs: Api<ImageSync> = Api::namespaced(
        client.clone(),
        obj.metadata.namespace.as_ref().unwrap().as_str(),
    );
    println!(
        "Updating status for ImageSync {} in namespace {}: accepted={}, ready={}, message={}",
        obj.metadata.name.as_ref().unwrap(),
        obj.metadata.namespace.as_ref().unwrap(),
        accepted,
        ready,
        accepted_message
    );
    let mut patched_obj = imagesyncs
        .get(obj.metadata.name.as_ref().unwrap().as_str())
        .await?;
    patched_obj.status = Some(ImageSyncStatus {
        accepted,
        message: accepted_message,
        ready,
        last_applied_config: serde_json::to_string(&obj.spec)?,
        last_completion_time,
    });
    let post_params = PostParams::default();
    match imagesyncs
        .replace_status(
            patched_obj.metadata.name.as_ref().unwrap().as_str(),
            &post_params,
            &patched_obj,
        )
        .await
    {
        Ok(_) => {
            println!(
                "Successfully updated status for ImageSync {}",
                obj.metadata.name.as_ref().unwrap()
            );
            Ok(())
        }
        Err(e) => {
            println!(
                "Failed to update status for ImageSync {}: {}",
                obj.metadata.name.as_ref().unwrap(),
                e
            );
            Err(OpError::from(e))
        }
    }
}

/// When the ImageSync spec has changed, we need to reset the status to not accepted.
///
/// This function simply calls the update_status function with the appropriate values to reset the status to not accepted.
pub async fn reset_to_not_accepted(
    obj: &ImageSync,
    client: &Client,
    only_owned: bool,
) -> Result<(), OpError> {
    let is_name = obj.metadata.name.as_ref().unwrap();
    println!("Resetting ImageSync {} to not accepted", is_name);
    let basename = if is_name.len() > 50 {
        is_name[0..50].to_string()
    } else {
        is_name.to_string()
    };
    let jobs = Api::<Job>::namespaced(client.clone(), obj.metadata.namespace.as_ref().unwrap());
    let cronjobs = Api::<k8s_openapi::api::batch::v1::CronJob>::namespaced(
        client.clone(),
        obj.metadata.namespace.as_ref().unwrap(),
    );
    let resource_name = format!("imagesync-{}", basename);
    let job_exists = match jobs.get(&resource_name).await {
        Ok(job) if !only_owned || owned_by_imagesync(&job.metadata, obj) => true,
        Ok(_) => {
            eprintln!("Not deleting job {resource_name}: its owner does not match the ImageSync");
            false
        }
        Err(kube::Error::Api(error)) if error.code == 404 => false,
        Err(error) => return Err(error.into()),
    };
    if job_exists {
        println!(
            "Deleting job imagesync-{} because the spec has changed",
            basename
        );
        jobs.delete(&resource_name, &Default::default()).await?;
    }
    let cronjob_exists = match cronjobs.get(&resource_name).await {
        Ok(cronjob) if !only_owned || owned_by_imagesync(&cronjob.metadata, obj) => true,
        Ok(_) => {
            eprintln!(
                "Not deleting cronjob {resource_name}: its owner does not match the ImageSync"
            );
            false
        }
        Err(kube::Error::Api(error)) if error.code == 404 => false,
        Err(error) => return Err(error.into()),
    };
    if cronjob_exists {
        println!(
            "Deleting cronjob imagesync-{} because the spec has changed",
            basename
        );
        cronjobs.delete(&resource_name, &Default::default()).await?;
    }
    update_status(
        obj.clone(),
        false,
        false,
        String::from("ImageSync configuration has changed"),
        None,
        client,
    )
    .await?;
    Ok(())
}

fn owned_by_imagesync(metadata: &ObjectMeta, obj: &ImageSync) -> bool {
    obj.metadata.uid.as_ref().is_some_and(|uid| {
        metadata
            .owner_references
            .as_ref()
            .is_some_and(|references| {
                references
                    .iter()
                    .any(|reference| reference.uid == *uid && reference.controller == Some(true))
            })
    })
}

/// Run acceptance checks on the ImageSync spec.
///
/// Whenever the spec changes, we need to verify that it's valid and that the secrets exist.
/// This function returns true if the spec is valid and false otherwise.
/// It also calls the update_status function to update the status of the ImageSync CR with the results of the acceptance checks.
pub async fn acceptance_checks(obj: &ImageSync, client: &Client) -> Result<bool, OpError> {
    let mut source_secret_okay = true;
    let mut source_secret_message = String::new();
    let mut dest_secret_okay = true;
    let mut dest_secret_message = String::new();
    let mut cron_schedule_okay = true;
    let mut source_image_okay = true;
    let mut dest_image_okay = true;

    let secrets = Api::<k8s_openapi::api::core::v1::Secret>::namespaced(
        client.clone(),
        obj.metadata.namespace.as_ref().unwrap().as_str(),
    );

    // Acceptance check for the source secret
    if let Some(secret_name) = &obj.spec.source.registry_login_secret {
        match secrets.get(secret_name).await {
            Ok(secret) => {
                println!("Source secret {} exists", secret_name);
                if secret.type_ != Some(String::from("kubernetes.io/dockerconfigjson")) {
                    println!(
                        "Source secret {} is not of type kubernetes.io/dockerconfigjson",
                        secret_name
                    );
                    source_secret_okay = false;
                    source_secret_message = format!(
                        "Source secret {} is not of type kubernetes.io/dockerconfigjson",
                        secret_name
                    );
                }
            }
            Err(e) => {
                println!("Source secret {} does not exist: {}", secret_name, e);
                source_secret_okay = false;
                source_secret_message = format!("Source secret {} does not exist", secret_name);
            }
        }
    }

    // Acceptance check for the destination secret
    if let Some(secret_name) = &obj.spec.destination.registry_login_secret {
        match secrets.get(secret_name).await {
            Ok(secret) => {
                println!("Destination secret {} exists", secret_name);
                if secret.type_ != Some(String::from("kubernetes.io/dockerconfigjson")) {
                    println!(
                        "Destination secret {} is not of type kubernetes.io/dockerconfigjson",
                        secret_name
                    );
                    dest_secret_okay = false;
                    dest_secret_message = format!(
                        "Destination secret {} is not of type kubernetes.io/dockerconfigjson",
                        secret_name
                    );
                }
            }
            Err(e) => {
                println!("Destination secret {} does not exist: {}", secret_name, e);
                dest_secret_okay = false;
                dest_secret_message = format!("Destination secret {} does not exist", secret_name);
            }
        }
    }

    // Acceptance check for the cron schedule
    if let Some(schedule) = &obj.spec.cron_schedule {
        // This regex is a bit of a guess since the official k8s api spec doesn't define the exact format. We presume it's the same as most other cron implementions.
        if Regex::new(r"^((((\d+,)+\d+|(\d+(/|-|#)\d+)|\d+L?|\*(/\d+)?|L(-\d+)?|\?|[A-Z]{3}(-[A-Z]{3})?) ?){5,7})$|(@(annually|yearly|monthly|weekly|daily|hourly|reboot))|(@every (\d+(ns|us|µs|ms|s|m|h))+)$").unwrap().is_match(schedule) {
            println!("Cron schedule {} is valid", schedule);
        } else {
            println!("Cron schedule {} is invalid", schedule);
            cron_schedule_okay = false;
        }
    }

    // Acceptance check for the source image URL
    if !skopeo::valid_source(&obj.spec.source.image) {
        println!("Source image URL {} is invalid", obj.spec.source.image);
        source_image_okay = false;
    }

    // Acceptance check for the destination image URL
    if !skopeo::valid_destination(&obj.spec.destination.image) {
        println!(
            "Destination image URL {} is invalid",
            obj.spec.destination.image
        );
        dest_image_okay = false;
    }

    // Determine if the ImageSync configuration is accepted and render the message accordingly
    let extra_arguments_okay =
        skopeo::valid_extra_arguments(obj.spec.extra_skopeo_arguments.as_deref());
    let mut accepted = true;
    let mut accepted_message = String::from("ImageSync configuration is valid");
    if !source_secret_okay
        || !dest_secret_okay
        || !cron_schedule_okay
        || !source_image_okay
        || !dest_image_okay
        || !extra_arguments_okay
    {
        accepted = false;
        accepted_message = String::from("ImageSync configuration is invalid: ");
        if !source_secret_okay {
            accepted_message.push_str(&format!("Source secret error: {}. ", source_secret_message));
        }
        if !dest_secret_okay {
            accepted_message.push_str(&format!(
                "Destination secret error: {}. ",
                dest_secret_message
            ));
        }
        if !cron_schedule_okay {
            accepted_message.push_str("Cron schedule is invalid. ");
        }
        if !source_image_okay {
            accepted_message.push_str("Source image URL is invalid. ");
        }
        if !dest_image_okay {
            accepted_message.push_str("Destination image URL is invalid. ");
        }
        if !extra_arguments_okay {
            accepted_message.push_str("Extra Skopeo arguments are invalid; use --flag or --flag=value without shell special characters. ");
        }
    }

    update_status(obj.clone(), accepted, false, accepted_message, None, client).await?;
    Ok(accepted)
}
