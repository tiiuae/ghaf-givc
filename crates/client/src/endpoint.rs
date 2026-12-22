// SPDX-FileCopyrightText: 2025-2026 TII (SSRC) and the Ghaf contributors
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;
use tokio_vsock::{VsockAddr, VsockStream};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Identity, ServerTlsConfig};
use tonic::transport::{Endpoint, Uri};
use tower::service_fn;
use tracing::debug;

use givc_common::address::EndpointAddress;
use givc_common::types::TransportConfig;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const RPC_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct TlsConfig {
    pub ca_cert_file_path: PathBuf,
    pub cert_file_path: PathBuf,
    pub key_file_path: PathBuf,

    // For servers is None, and we read dnsName from cert. For client -- it must supplied.
    // TlsConfig need major refactoring
    pub tls_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EndpointConfig {
    pub transport: TransportConfig,
    pub tls: Option<TlsConfig>,
}

impl TlsConfig {
    /// # Errors
    /// Fails if unable to read TLS certs/keys
    pub fn client_config(&self) -> anyhow::Result<ClientTlsConfig> {
        let pem = std::fs::read(&self.ca_cert_file_path)?;
        let ca = Certificate::from_pem(pem);

        let client_cert = std::fs::read(&self.cert_file_path)?;
        let client_key = std::fs::read(&self.key_file_path)?;
        let client_identity = Identity::from_pem(client_cert, client_key);
        let tls_name = self.tls_name.as_deref().context("Missing TLS name")?;
        debug!("Using TLS name: {tls_name}");
        Ok(ClientTlsConfig::new()
            .ca_certificate(ca)
            .domain_name(tls_name)
            .identity(client_identity))
    }

    /// # Errors
    /// Fails if unable to read TLS certs/keys
    pub fn server_config(&self) -> anyhow::Result<ServerTlsConfig> {
        let ca_pem = std::fs::read(&self.ca_cert_file_path)?;
        let cert = std::fs::read(&self.cert_file_path)?;
        let key = std::fs::read(&self.key_file_path)?;
        let identity = Identity::from_pem(cert, key);
        let ca = Certificate::from_pem(ca_pem);
        let config = ServerTlsConfig::new().identity(identity).client_ca_root(ca);
        Ok(config)
    }
}

fn transport_config_to_url(ea: &EndpointAddress, with_tls: bool) -> String {
    let scheme = if with_tls { "https" } else { "http" };
    match ea {
        EndpointAddress::Tcp { addr, port } => format!("{scheme}://{addr}:{port}"),
        _ => format!("{scheme}://[::]:443"), // Bogus url, to make tonic connector happy
    }
}

async fn connect_unix_socket(endpoint: Endpoint, path: &String) -> anyhow::Result<Channel> {
    let path = Arc::new(path.to_owned());
    let ch = endpoint
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { UnixStream::connect(path.as_ref()).await.map(TokioIo::new) }
        }))
        .await?;
    Ok(ch)
}

async fn connect_vsock_socket(endpoint: Endpoint, vs: VsockAddr) -> anyhow::Result<Channel> {
    let ch = endpoint
        .connect_with_connector(service_fn(move |_: Uri| async move {
            VsockStream::connect(vs).await.map(TokioIo::new)
        }))
        .await?;
    Ok(ch)
}

impl EndpointConfig {
    /// Connect to configured endpoint
    /// # Errors
    /// Fails if connection failed
    pub async fn connect(&self) -> anyhow::Result<Channel> {
        self.connect_with_options(Some(RPC_TIMEOUT)).await
    }

    /// Connect to configured endpoint without timeout for streaming
    /// # Errors
    /// Fails if connection failed
    pub async fn connect_stream(&self) -> anyhow::Result<Channel> {
        self.connect_with_options(None).await
    }

    async fn connect_with_options(&self, timeout: Option<Duration>) -> anyhow::Result<Channel> {
        let url = transport_config_to_url(&self.transport.address, self.tls.is_some());
        debug!("Connecting to {url}, TLS name {:?}", &self.tls);
        let mut endpoint = Endpoint::try_from(url.clone())?
            .connect_timeout(CONNECT_TIMEOUT)
            .concurrency_limit(30);
        if let Some(timeout) = timeout {
            endpoint = endpoint.timeout(timeout);
        }
        if let Some(tls) = &self.tls {
            endpoint = endpoint.tls_config(tls.client_config()?)?;
        }
        let channel = match &self.transport.address {
            EndpointAddress::Tcp { .. } => endpoint
                .connect()
                .await
                .with_context(|| format!("Connecting TCP {url} with {:?}", self.tls))?,
            EndpointAddress::Unix(unix) => connect_unix_socket(endpoint, unix)
                .await
                .with_context(|| format!("Connecting unix socket {unix} with {:?}", self.tls))?,
            EndpointAddress::Abstract(abs) => connect_unix_socket(endpoint, abs)
                .await
                .with_context(|| format!("Connecting abstract socket {abs} with {:?}", self.tls))?,
            EndpointAddress::Vsock(vs) => {
                connect_vsock_socket(endpoint, *vs).await.with_context(|| {
                    format!(
                        "Connecting vsock {}:{} with {:?}",
                        vs.cid(),
                        vs.port(),
                        self.tls
                    )
                })?
            }
        };
        Ok(channel)
    }
}
