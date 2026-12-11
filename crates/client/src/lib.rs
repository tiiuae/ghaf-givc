// SPDX-FileCopyrightText: 2025-2026 TII (SSRC) and the Ghaf contributors
// SPDX-License-Identifier: Apache-2.0

pub mod client;
pub mod endpoint;
pub mod error;
pub mod exec;
mod registration;
pub mod stream;
pub mod update;
pub use crate::client::{AdminClient, QueryResult, RegistryAuth};

mod local_update;
