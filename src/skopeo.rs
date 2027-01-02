// Copyright 2026 Apex Northwest
// SPDX-License-Identifier: Apache-2.0
//! Validation and command construction for Skopeo workloads.

use crate::config::SkopeoConfig;
use crate::imagesync::ImageSyncSpec;
use once_cell::sync::Lazy;
use regex::Regex;

static SOURCE_IMAGE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\A(([a-zA-Z0-9]|[a-zA-Z0-9][a-zA-Z0-9\-]*[a-zA-Z0-9])\.)*([A-Za-z0-9]|[A-Za-z0-9][A-Za-z0-9\-]*[A-Za-z0-9])(:[0-9]+)?/[a-zA-Z0-9_\-\.]+/[a-zA-Z0-9_\-\.]+(:[a-zA-Z0-9_\-\.]{1,128}|@sha256:[a-f0-9]+)\z").unwrap()
});
static DESTINATION_IMAGE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\A(([a-zA-Z0-9]|[a-zA-Z0-9][a-zA-Z0-9\-]*[a-zA-Z0-9])\.)*([A-Za-z0-9]|[A-Za-z0-9][A-Za-z0-9\-]*[A-Za-z0-9])(:[0-9]+)?/[a-zA-Z0-9_\-\.]+/[a-zA-Z0-9_\-\.]+(:[a-zA-Z0-9_\-\.]{1,128})\z").unwrap()
});
static EXTRA_ARGUMENT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\A--[a-zA-Z][a-zA-Z0-9-]*(=[a-zA-Z0-9._:/@+%,=-]*)?\z").unwrap());

pub fn valid_source(image: &str) -> bool {
    SOURCE_IMAGE.is_match(image)
}

pub fn valid_destination(image: &str) -> bool {
    DESTINATION_IMAGE.is_match(image)
}

pub fn valid_extra_arguments(arguments: Option<&str>) -> bool {
    arguments.is_none_or(|arguments| {
        !arguments.chars().any(|c| c.is_control() && c != '\t')
            && arguments
                .split_whitespace()
                .all(|arg| EXTRA_ARGUMENT.is_match(arg))
    })
}

pub fn valid_command_inputs(spec: &ImageSyncSpec) -> bool {
    valid_source(&spec.source.image)
        && valid_destination(&spec.destination.image)
        && valid_extra_arguments(spec.extra_skopeo_arguments.as_deref())
}

pub fn command(spec: &ImageSyncSpec, config: &SkopeoConfig, debug: bool) -> Vec<String> {
    let mut command = vec![
        "/bin/bash".to_string(),
        "-c".to_string(),
        r#"(test -z "$1" || printf '%s\n' "$1" >> /etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem) && shift && exec skopeo copy "$@""#.to_string(),
        "image-sync-operator".to_string(),
        config.ca_trust_bundle.clone().unwrap_or_default(),
        "--src-cert-dir".to_string(),
        "/etc/pki/ca-trust/extracted/pem".to_string(),
        "--dest-cert-dir".to_string(),
        "/etc/pki/ca-trust/extracted/pem".to_string(),
    ];
    if debug {
        command.push("--debug".to_string());
    }
    if spec.preserve_digests.unwrap_or(false) {
        command.push("--preserve-digests".to_string());
    }
    if spec.all_architectures.unwrap_or(false) {
        command.push("--all".to_string());
    }
    if spec.source.registry_login_secret.is_some() {
        command.extend([
            "--src-authfile".to_string(),
            "/creds/src/.dockerconfigjson".to_string(),
        ]);
    }
    if spec.destination.registry_login_secret.is_some() {
        command.extend([
            "--dest-authfile".to_string(),
            "/creds/dest/.dockerconfigjson".to_string(),
        ]);
    }
    if let Some(arguments) = &spec.extra_skopeo_arguments {
        command.extend(arguments.split_whitespace().map(str::to_string));
    }
    command.push(format!("docker://{}", spec.source.image));
    command.push(format!("docker://{}", spec.destination.image));
    command
}
