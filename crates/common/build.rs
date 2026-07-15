// SPDX-FileCopyrightText: 2025-2026 TII (SSRC) and the Ghaf contributors
// SPDX-License-Identifier: Apache-2.0

use std::env;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    for pkg in [
        "update",
        "admin",
        "exec",
        "locale",
        "systemd",
        "stats",
        "notify",
        "ctap",
        "hwid",
        "policyadmin",
        "socket",
        "event",
        "wifi",
    ] {
        tonic_prost_build::configure()
            .file_descriptor_set_path(out_dir.join(format!("{pkg}_descriptor.bin")))
            .type_attribute(
                ".update.Generation",
                "#[derive(Deserialize, Serialize)] #[serde(rename_all = \"camelCase\")]",
            )
            .type_attribute(".update.LocalMetadata", "#[derive(Deserialize, Serialize)]")
            .type_attribute(".update.LocalArtifact", "#[derive(Deserialize, Serialize)]")
            .type_attribute(
                ".update.LocalCandidate",
                "#[derive(Deserialize, Serialize)]",
            )
            .type_attribute(
                ".update.LocalUpdatePhase",
                // Match persisted ota-update status and the Go receiver's CLI parser.
                "#[derive(strum::Display, strum::EnumString)] #[strum(serialize_all = \"kebab-case\")]",
            )
            .compile_protos(&[format!("api/{pkg}/{pkg}.proto").as_str()], &["api"])?;
    }

    Ok(())
}
