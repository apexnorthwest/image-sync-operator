// Copyright 2026 Apex Northwest
// SPDX-License-Identifier: Apache-2.0
//! image-sync-operator is a Kubernetes operator that synchronizes container images between registries based on the ImageSync custom resource definition (CRD).
//!
//! Installing the operator is typically done via helm by pulling the chart from the public oci repository.
//! You can also find the charts in the legacy helm registry format [here](https://apexnorthwest.github.io/image-sync-operator/charts/).
//!
//! To install the operator in single-namespace mode with the default settings you would do the following:
//! ```sh
//! helm repo add apexnw oci://ghcr.io/apexnorthwest/charts
//! helm install image-sync-operator apexnw/image-sync-operator -n image-sync-operator --create-namespace
//! ```
//!
//! To fully customize the configuration you would pass a values.yaml files like so:
//! ```yaml
//! ---
//! # Settings for the operator itself. This is the container that runs the operator code and watches for ImageSync CRs.
//! operator:
//!   # Image url to pull from
//!   image:
//!     repository: "ghcr.io/apexnorthwest/image-sync-operator"
//!     tag: "0.1.0"
//!     pullPolicy: "IfNotPresent"
//!   # Enable for debug logging. This is not recommended for production use but if you even need to open an issue
//!   # on the project then we will expect you to provide logs with this enabled.
//!   debug: false
//! service_account:
//!   # Should this chart create a service account?
//!   # If false, the service account named below must already exist
//!   create: true
//!   # Name of the service account to use/create
//!   # Defaults to release name if not set
//!   name: ""
//! # Settings related to the skopeo image used by the operator
//! # Technically, any image that contains skopeo can be used, but we prefer the official one
//! # Notably, the ca trust must be in /etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem, so
//! # if you use an image based on a different OS, it's likely it will have tls problems.
//! skopeo:
//!   # Image url to pull from
//!   image:
//!     repository: "quay.io/skopeo/stable"
//!     tag: "latest"
//!     pullPolicy: "IfNotPresent"
//!   # Optional CA trust bundle to use when verifying TLS connections to registries
//!   # This should be a PEM encoded bundle of CA certificates, and will be appended
//!   # to the system CA trust bundle in the skopeo container. This is generally mandatory when
//!   # working with private, authenticated registries.
//!   ca_trust_bundle: |-
//!     -----BEGIN CERTIFICATE-----
//!     ***********omitted***********
//!     -----END CERTIFICATE-----
//! # Settings related to the operator's access
//! rbac:
//!   # Should this chart create the cluster role `image-sync-operator`?
//!   # This must be set to true if cluster_scoped is true, otherwise it is optional.
//!   create_cluster_role: false
//!   # Will this operator need to be cluster scoped?
//!   # If true, the operator will watch all namespaces and require cluster role permissions.
//!   cluster_scoped: false
//!   # When not in cluster scoped mode, which namespaces should the operator watch?
//!   # If empty, the operator will watch the namespace it is deployed in only.
//!   # This will be ignored if cluster_scoped is true.
//!   # The operator service account will need to have a rolebinding in these namespaces to be able to watch for ImageSync CRs.
//!   # The Role can be copied from the install namespace, or if create_cluster_role is true then you can bind that cluster role into the namespace.
//!   watched_namespaces:
//!     - "image-sync-operator"
//!     - "default"
//!     - "some-other-application"
//! ```
//!
//! You would then create ImageSync CRs in that same namespace (as in this example we've installed the operator in restricted mode, as is the default)
//!
//! The following is an example of an ImageSync:
//! ```yaml
//! ---
//! apiVersion: imagesyncop.dev/v1beta1
//! kind: ImageSync
//! metadata:
//!   name: alpine-latest
//!   namespace: image-sync-operator
//! spec:
//!   source:
//!     # Full URI of the source image as would be passed to skopeo (minus the docker:// prefix, which is presumed)
//!     # Note: You cannot use docker short names for images. You must use full docker.io paths, as skopeo cannot know what registry to use for short names. This applies to both source and dest.
//!     # This can also be an @ hash reference. Destination however, cannot be as you must tag the pushed image to something.
//!     image: "docker.io/library/alpine:latest"
//!     # Optional: The name of a Secret in the same namespace of type kubernetes.io/dockerconfigjson used to authenticate to the source registry.
//!     registryLoginSecret: "dockerhub"
//!   destination:
//!     # Full URI of the destination image as would be passed to skopeo (minus the docker:// prefix, which is presumed)
//!     image: "my-private-registry.example.com/library/alpine:latest"
//!     # Optional: The name of a Secret in the same namespace of type kubernetes.io/dockerconfigjson used to authenticate to the destination registry.
//!     registryLoginSecret: "private-registry"
//!   # Optional: If you want to rerun the sync on a schedule after the initial sync. Uses CronJob format. If unset, the sync only runs once.
//!   cronSchedule: "*/15 * * * *"
//!   # Optional: If true, all architectures will be copied. If false, only the architecture of the operator pod will be copied. Defaults to false. This is the same as passing --all to skopeo.
//!   allArchitectures: true
//!   # Optional: If true, the destination image will be tagged with the digest of the source image. If false, the destination image will be tagged with the tag of the source image. Defaults to false. This is the same as passing --preserve-digests to skopeo
//!   # Notably, if this is set to true, and allArchitectures is set to false, multi-arch images will fail to copy and the sync will fail.
//!   preserveDigests: true
//!   # Optional: Extra Skopeo options, separated by whitespace. Use --flag=value for options
//!   # with values and --flag for boolean options. Shell quoting and expansions are not supported.
//!   extraSkopeoArguments: ""
//! ```
//!
//! This project is not meant to be used as a library or installed via cargo. As a result, all contained functions and modules documented within this site are
//! written for the use of contributors and not users of the operator.

/*
This is the entrypoint for the operator.
The code in this file ensures we have a leader lock, sets up the listener for the ImageSync CRD, and calls the reconciler when a change is detected.
The reconciler is the primary logic for the operator and leverages functions in other modules to perform the actual work of the operator.
*/

mod config;
mod cronjobs;
mod error;
mod imagesync;
mod jobs;
mod reconciler;
mod skopeo;

use crate::config::Config;
use crate::config::read_config_file;
use crate::error::OpError;
use crate::error::Result;
use crate::imagesync::ImageSync;

use futures::StreamExt;
use k8s_openapi::api::coordination::v1::Lease;
// import jiff via openapi since that's why we use it at all
use k8s_openapi::jiff::Timestamp;
use kube::{
    Api, Client,
    runtime::controller::{Action, Controller},
};
use kube_lease_manager::LeaseManagerBuilder;
use once_cell::sync::Lazy;
use rustls::crypto::aws_lc_rs;
use std::{sync::Arc, time::Duration};

/// Global config object. This is ready lazily from /config/config.yaml and is used to set global config options in the operator.
pub static CONFIG: Lazy<Config> =
    Lazy::new(|| read_config_file().expect("Failed to read config file"));

/// Entrypoint for the operator. This main function sets up the leader election, watches for ImageSync CRD changes,
/// and calls the reconciler when a change is detected. It uses tokio as the async runtime and is not meant to be called directly.
#[tokio::main]
async fn main() -> Result<()> {
    // Use unwrap during initialization of the operator because all of these errors are fatal anyways.
    // At some point we should handle them if for no other reason than to print better error messages.
    let provider = aws_lc_rs::default_provider();
    let mut identity_bytes = [0u8; 16];
    provider
        .secure_random
        .fill(&mut identity_bytes)
        .map_err(|err| OpError::from(format!("Failed to generate lease identity: {err:?}")))?;
    let identity: String = identity_bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    provider.install_default().unwrap();

    let client = Client::try_default().await?;
    let namespace = client.default_namespace();

    let mut manager_config = kube::Config::infer()
        .await
        .map_err(|err| OpError::from(format!("Failed to configure leader election: {err}")))?;
    manager_config.connect_timeout = Some(Duration::from_secs(5));
    manager_config.read_timeout = Some(Duration::from_secs(5));
    manager_config.write_timeout = Some(Duration::from_secs(5));
    manager_config.default_retry = false;
    let manager_client = Client::try_from(manager_config)?;
    let leases: Api<Lease> = Api::namespaced(manager_client.clone(), namespace);
    let manager = LeaseManagerBuilder::new(manager_client, "image-sync-operator")
        .with_namespace(namespace)
        .with_identity(&identity)
        .with_duration(30)
        // Renew early enough to stop before the 30-second lease expires if a request times out.
        .with_grace(20)
        .build()
        .await
        .unwrap();

    let controller_client = Client::try_default().await?;
    let mut imagesyncs: Vec<Api<ImageSync>>;
    if CONFIG.cluster_scope {
        println!("Operator is running in cluster-scoped mode");
        imagesyncs = vec![Api::<ImageSync>::all(controller_client)];
    } else {
        println!("Operator is running in namespace-scoped mode");
        imagesyncs = Vec::<Api<ImageSync>>::new();
        let namespaces = if !CONFIG.watched_namespaces.contains(&namespace.to_string()) {
            {
                let mut v = vec![namespace.to_string()];
                v.append(&mut CONFIG.watched_namespaces.clone());
                v
            }
        } else {
            CONFIG.watched_namespaces.clone()
        };
        for ns in namespaces.iter() {
            let api = Api::<ImageSync>::namespaced(controller_client.clone(), ns);
            imagesyncs.push(api);
        }
    }
    println!("Operator has {} watchers", imagesyncs.len());
    println!(
        "Operator is starting with the following configuration: {:?}",
        *CONFIG
    );

    let acquire_leadership = async {
        loop {
            match manager.changed().await {
                Ok(true) => return,
                Ok(false) => {}
                Err(err) => {
                    eprintln!("Failed to acquire leadership: {err}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    };
    tokio::select! {
        _ = acquire_leadership => {}
        _ = tokio::time::sleep(Duration::from_secs(60)) => {
            println!("Unable to get lock during 60s");
            println!("Operator is shutting down");
            if let Err(err) = manager.release().await {
                eprintln!("Failed to release lease during shutdown: {err}");
            }
            return Ok(());
        }
    }
    println!("Operator has become the leader");

    tokio::select! {
        biased;
        result = manager.changed() => {
            let message = match result {
                Ok(false) => "Operator lost leadership".to_string(),
                Ok(true) => "Unexpected leadership state change".to_string(),
                Err(err) => format!("Unable to maintain leadership: {err}"),
            };
            eprintln!("{message}; shutting down");
            Err(OpError::from(message))
        }
        result = monitor_lease(&leases, &identity) => {
            let err = result.expect_err("lease monitor unexpectedly terminated");
            eprintln!("Unable to maintain leadership: {err}; shutting down");
            Err(err)
        }
        _ = async {
            if CONFIG.cluster_scope {
                println!("Starting controller for cluster-scoped ImageSyncs");
                Controller::new(imagesyncs[0].clone(), Default::default())
                    .run(reconcile, error_policy, Arc::new(()))
                    .for_each(|item| async {
                        match item {
                            Ok(_) => {}
                            Err(kube::runtime::controller::Error::ObjectNotFound(_)) => {}
                            Err(kube::runtime::controller::Error::ReconcilerFailed(..)) => {}
                            Err(err) => panic!("ImageSync controller infrastructure failed: {err:?}"),
                        }
                    })
                    .await;
                panic!("cluster-scoped ImageSync controller stream terminated");
            } else {
                let controllers = imagesyncs.iter().map(|ns| {
                    let ns_name = ns.namespace().unwrap().to_string();
                    println!("Starting controller for namespace: {ns_name}");
                    let stream = Controller::new(ns.clone(), Default::default())
                        .run(reconcile, error_policy, Arc::new(()));
                    async move {
                        let controller_ns_name = ns_name.clone();
                        stream
                            .for_each(move |item| {
                                let ns_name = controller_ns_name.clone();
                                async move {
                                    match item {
                                        Ok(_) => {}
                                        Err(kube::runtime::controller::Error::ObjectNotFound(_)) => {}
                                        Err(kube::runtime::controller::Error::ReconcilerFailed(..)) => {}
                                        Err(err) => panic!("ImageSync controller in {ns_name} failed: {err:?}"),
                                    }
                                }
                            })
                            .await;
                        panic!("ImageSync controller watching {ns_name} terminated");
                    }
                });
                futures::future::join_all(controllers).await;
            }
        } => unreachable!("ImageSync controllers unexpectedly terminated"),
    }
}

async fn monitor_lease(leases: &Api<Lease>, identity: &str) -> Result<()> {
    let mut interval = tokio::time::interval(Duration::from_secs(3));
    loop {
        interval.tick().await;
        let lease = tokio::time::timeout(Duration::from_secs(5), leases.get("image-sync-operator"))
            .await
            .map_err(|err| OpError::from(format!("Lease check timed out: {err}")))??;
        let spec = lease
            .spec
            .ok_or_else(|| OpError::from("Lease has no spec".to_string()))?;
        if spec.holder_identity.as_deref() != Some(identity) {
            return Err(OpError::from("Operator lost leadership".to_string()));
        }
        let renewed = spec
            .renew_time
            .ok_or_else(|| OpError::from("Lease has no renewal time".to_string()))?;
        let duration = spec
            .lease_duration_seconds
            .ok_or_else(|| OpError::from("Lease has no duration".to_string()))?;
        let age = renewed.0.duration_until(Timestamp::now()).as_secs();
        // The manager can retry conflicts indefinitely, so enforce a renewal deadline separately.
        if duration <= 0 || age >= i64::from(duration) || age >= 15 {
            return Err(OpError::from("Lease renewal is overdue".to_string()));
        }
    }
}

/// This reconcile funtion is the main logical driver of the operator. It is called whenever an event is generated related to an ImageSync CRD.
/// This runs as a single listener in global or single-namespace mode. In multi-namespace mode it will run as a listener on each namespace it monitors.
/// Notably, this function usually only performs a single action when called, even if multiple actions are called for. This is because we want the function
/// to be as idempotent as possible. It also ensures that no matter what state the ImageSync is in, it will always progress towards the correct state.
///
/// This function is not meant to be called from anywhere other than the controller thread.
async fn reconcile(obj: Arc<ImageSync>, _ctx: Arc<()>) -> Result<Action> {
    // Init local variables to reduce the number of times we have to access the Arc
    let namespace = obj
        .metadata
        .namespace
        .as_ref()
        .ok_or_else(|| OpError::from("ImageSync is missing its namespace".to_string()))?
        .clone();
    let name = obj
        .metadata
        .name
        .as_ref()
        .ok_or_else(|| OpError::from("ImageSync is missing its name".to_string()))?
        .clone();

    // Configure K8s api connection
    let client = Client::try_default().await?;

    let imagesyncs: Api<ImageSync> = Api::namespaced(client.clone(), &namespace);

    // Check if the imagesync still exists
    match imagesyncs.get(&name).await {
        Ok(_) => {
            // ImageSync still exists, continue processing
        }
        Err(kube::Error::Api(e)) if e.code == 404 => {
            println!(
                "ImageSync {} in namespace {} has been deleted. Cleaning up.",
                name, namespace
            );
            // Delete any jobs or cronjobs that might exist for this ImageSync
            let job = jobs::get_job_for_imagesync(&obj, &client).await?;
            if let Some(job) = job {
                jobs::delete_job(&job, &client).await?;
            }
            let cronjob = cronjobs::get_cronjob_for_imagesync(&obj, &client).await?;
            if let Some(cronjob) = cronjob {
                cronjobs::delete_cronjob(&cronjob, &client).await?;
            }
            return Ok(Action::await_change());
        }
        Err(e) => {
            eprintln!(
                "Error getting ImageSync {} in namespace {}: {}",
                name, namespace, e
            );
            return Err(e.into());
        }
    }

    // Check if the config has changed or is new
    if reconciler::has_config_changed(&obj).await? {
        println!(
            "Spec of ImageSync {} in namespace {} has changed. Resetting status and deleting any jobs or cronjobs.",
            name, namespace
        );
        // Spec has changed, reset status and delete any job or cronjob that might exist
        reconciler::reset_to_not_accepted(&obj, &client, !skopeo::valid_command_inputs(&obj.spec)).await?;
        // Run acceptance checks on the new spec and update status accordingly
        if reconciler::acceptance_checks(&obj, &client).await? {
            // Immediate requeue to process the new spec
            return Ok(Action::requeue(Duration::ZERO));
        } else {
            // Longer requeue due to acceptance failure
            return Ok(Action::requeue(Duration::from_secs(30)));
        }
    }

    // Check if we are Accepted or not
    let status = obj.status.as_ref().ok_or_else(|| {
        OpError::from(format!(
            "ImageSync {name} has no status after configuration validation"
        ))
    })?;
    if status.accepted && !skopeo::valid_command_inputs(&obj.spec) {
        reconciler::reset_to_not_accepted(&obj, &client, true).await?;
        reconciler::acceptance_checks(&obj, &client).await?;
        return Ok(Action::requeue(Duration::from_secs(30)));
    }
    if !status.accepted {
        // Run acceptance checks
        if reconciler::acceptance_checks(&obj, &client).await? {
            // Immediate requeue to process the new spec
            return Ok(Action::requeue(Duration::ZERO));
        } else {
            // Longer requeue due to acceptance failure
            return Ok(Action::requeue(Duration::from_secs(30)));
        }
    }

    // Process the CR when it's both accepted and ready
    if status.ready {
        if obj.spec.cron_schedule.is_some() {
            let cronjob = cronjobs::get_cronjob_for_imagesync(&obj, &client).await?;
            if let Some(existing_cronjob) = cronjob {
                // CronJob exists, assert that the spec is correct with what's in the CR.
                if !cronjobs::is_cronjob_spec_correct(&obj, &existing_cronjob, &CONFIG.skopeo).await
                {
                    // CronJob spec is incorrect, delete it and recreate it.
                    cronjobs::delete_cronjob(&existing_cronjob, &client).await?;
                    cronjobs::create_cronjob(&obj, &CONFIG.skopeo, &client).await?;
                    // Normal requeue
                    return Ok(Action::requeue(Duration::from_secs(30)));
                } else {
                    // CronJob spec is correct, update the status with the last successful run time.
                    let last_success = existing_cronjob
                        .status
                        .as_ref()
                        .and_then(|status| status.last_successful_time.clone());
                    reconciler::update_status(
                        obj.as_ref().clone(),
                        true,
                        true,
                        String::from("ImageSync CronJob is running"),
                        last_success,
                        &client,
                    )
                    .await?;
                    return Ok(Action::requeue(Duration::from_secs(30)));
                }
            } else {
                cronjobs::create_cronjob(&obj, &CONFIG.skopeo, &client).await?;
                // Standard requeue
                return Ok(Action::requeue(Duration::from_secs(30)));
            }
        } else {
            // If the CR is ready and does not have a cron schedule, there's nothing to do. Do a very long requeue.
            return Ok(Action::requeue(Duration::from_secs(3600)));
        }
    }

    // If the CR is accepted but not ready, we need to create a one-shot job to process it. We always fire a one-shot, even when the job is scheduled.
    let job = jobs::get_job_for_imagesync(&obj, &client).await?;
    // Create job when absent
    let Some(job) = job else {
        jobs::create_job(&obj, &CONFIG.skopeo, &client).await?;
        return Ok(Action::requeue(Duration::from_secs(5)));
    };

    // If we get here, the job exists. Check its status.
    if jobs::is_job_complete(&job).await {
        // Job is not running, check if it succeeded or failed
        if jobs::is_job_failed(&job).await {
            // Job failed. Check how long ago the job failed. If it was more than 10 minutes ago we will delete it to retry.
            let failure_time = job
                .status
                .as_ref()
                .and_then(|status| status.conditions.as_ref())
                .and_then(|conditions| {
                    conditions
                        .iter()
                        .find(|c| c.type_ == "Failed" && c.status == "True")
                })
                .and_then(|condition| condition.last_transition_time.as_ref())
                .ok_or_else(|| {
                    OpError::from(format!(
                        "Failed Job for ImageSync {name} has no failure transition time"
                    ))
                })?;
            if failure_time.0.duration_until(Timestamp::now()).as_mins() > 10 {
                // Delete the job to retry
                jobs::delete_job(&job, &client).await?;
                // Fast requeue to watch the job status
                reconciler::update_status(
                    obj.as_ref().clone(),
                    true,
                    false,
                    String::from("ImageSync job failed, retrying"),
                    None,
                    &client,
                )
                .await?;
                Ok(Action::requeue(Duration::from_secs(5)))
            } else {
                reconciler::update_status(
                    obj.as_ref().clone(),
                    true,
                    false,
                    String::from("ImageSync job failed"),
                    None,
                    &client,
                )
                .await?;
                // Normal requeue to check the job status again
                Ok(Action::requeue(Duration::from_secs(30)))
            }
        } else {
            // Job succeeded. Update the status to ready.
            reconciler::update_status(
                obj.as_ref().clone(),
                true,
                true,
                String::from("ImageSync job completed successfully"),
                Some(
                    job.status
                        .as_ref()
                        .and_then(|status| status.completion_time.clone())
                        .ok_or_else(|| {
                            OpError::from(format!(
                                "Completed Job for ImageSync {name} has no completion time"
                            ))
                        })?,
                ),
                &client,
            )
            .await?;
            // Fast requeue since we don't know if we need to create a CronJob or not.
            Ok(Action::requeue(Duration::from_secs(5)))
        }
    } else {
        // Job is still running, update the status to not ready.
        reconciler::update_status(
            obj.as_ref().clone(),
            true,
            false,
            String::from("ImageSync job is running"),
            None,
            &client,
        )
        .await?;
        // Fast requeue to watch the job status
        Ok(Action::requeue(Duration::from_secs(5)))
    }
}

/// This function is called when the reconciler encounters an error. In this case, we simply retry the reconcile after 30 seconds.
/// Because the reconciler is idempotent, this is safe to do. The error is logged by the controller runtime.
fn error_policy(_object: Arc<ImageSync>, _err: &OpError, _ctx: Arc<()>) -> Action {
    eprintln!("Reconcile error: {:?} on {:?}", _err, _object.metadata.name);
    Action::requeue(Duration::from_secs(30))
}
