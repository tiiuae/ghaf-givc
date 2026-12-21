// SPDX-FileCopyrightText: 2025-2026 TII (SSRC) and the Ghaf contributors
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::LazyLock;

use super::x509::SecurityInfo;
use tonic::transport::server::{Connected, TlsConnectInfo};
use tonic::{Request, Status};
use tracing::debug;

/// Type alias for `tokio_listener`'s connection info.
type ListenerConnectInfo = <tokio_listener::Connection as Connected>::ConnectInfo;

use http::Request as HttpRequest;
use tonic::body::Body;
use tonic_middleware::RequestInterceptor;

/// The runtime slots configured for this process. An unset pool disables pinning.
#[must_use]
pub(crate) fn pinned_peers() -> Option<&'static HashSet<String>> {
    static PEERS: LazyLock<Option<HashSet<String>>> = LazyLock::new(|| {
        std::env::var("GIVC_PINNED_PEERS")
            .ok()
            .map(|peers| peers.split_whitespace().map(str::to_owned).collect())
    });
    PEERS.as_ref()
}

/// Returns the trust directory for a configured runtime peer.
///
/// # Errors
/// Rejects a runtime slot name that has been removed from the configured pool.
pub(crate) fn pinned_peer_dir(name: Option<&str>) -> anyhow::Result<Option<PathBuf>> {
    runtime_peer_dir(name, pinned_peers())
}

fn runtime_peer_dir(
    name: Option<&str>,
    peers: Option<&HashSet<String>>,
) -> anyhow::Result<Option<PathBuf>> {
    let (Some(name), Some(peers)) = (name, peers) else {
        return Ok(None);
    };
    let slot = name
        .strip_prefix("rtapp-")
        .and_then(|v| v.strip_suffix("-vm"));
    if !slot.is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())) {
        return Ok(None);
    }
    anyhow::ensure!(peers.contains(name), "Runtime slot {name} has been retired");
    Ok(Some(PathBuf::from("/run/ghaf-runtime-trust").join(name)))
}

/// Extract `SecurityInfo` from the peer certificate in the request.
fn security_info_from_request<T>(req: &HttpRequest<T>) -> Result<SecurityInfo, Status> {
    let chain = req
        .extensions()
        .get::<TlsConnectInfo<ListenerConnectInfo>>()
        .and_then(TlsConnectInfo::peer_certs)
        .ok_or_else(|| Status::unauthenticated("No peer certificate"))?;
    let leaf = chain
        .first()
        .ok_or_else(|| Status::unauthenticated("Empty peer chain"))?;
    let info = SecurityInfo::try_from(leaf.as_ref())
        .map_err(|_| Status::unauthenticated("Can't parse peer certificate"))?;
    if let Some(dir) = pinned_peer_dir(info.hostname())
        .map_err(|_| Status::unauthenticated("Runtime slot is no longer configured"))?
    {
        verify_active_leaf(&dir, leaf.as_ref())?;
    }
    Ok(info)
}

fn verify_active_leaf(dir: &std::path::Path, leaf: &[u8]) -> Result<(), Status> {
    let active = std::fs::read(dir.join("leaf.der"))
        .map_err(|_| Status::unauthenticated("Peer has no active credential"))?;
    if active != leaf {
        return Err(Status::unauthenticated("Peer credential has been retired"));
    }
    Ok(())
}

/// Extract transport info from the request extensions.
fn transport_info_from_request<T>(req: &HttpRequest<T>) -> Option<&ListenerConnectInfo> {
    req.extensions()
        .get::<TlsConnectInfo<ListenerConnectInfo>>()
        .map(TlsConnectInfo::get_ref)
}

#[derive(Clone)]
pub struct Authenticator {
    pub use_tls: bool,
}

/// Authentication interceptor that verifies the peer's identity.
///
/// **TCP**: Verifies peer IP matches an IP in their certificate's SAN.
/// **Vsock/Unix/Other**: Certificate validity only (TLS handshake). No IP check -
/// security relies on hypervisor isolation (vsock) or filesystem permissions (unix).
#[tonic::async_trait]
impl RequestInterceptor for Authenticator {
    async fn intercept(&self, mut req: HttpRequest<Body>) -> Result<HttpRequest<Body>, Status> {
        if self.use_tls {
            let security_info = security_info_from_request(&req)?;

            match transport_info_from_request(&req) {
                Some(ListenerConnectInfo::Tcp(tcp_info)) => {
                    let addr = tcp_info
                        .remote_addr()
                        .ok_or_else(|| Status::unauthenticated("Can't determine peer IP"))?;
                    let ip = addr.ip();
                    if security_info.check_address(&ip) {
                        debug!("TCP: IP {ip} verified against certificate");
                        req.extensions_mut().insert(security_info);
                        Ok(req)
                    } else {
                        Err(Status::permission_denied(format!(
                            "IP {ip} not in certificate SAN"
                        )))
                    }
                }
                Some(_) => {
                    debug!("Non-TCP transport: certificate valid, skipping IP check");
                    req.extensions_mut().insert(security_info);
                    Ok(req)
                }
                None => Err(Status::unauthenticated("No transport info")),
            }
        } else {
            req.extensions_mut().insert(SecurityInfo::disabled());
            Ok(req)
        }
    }
}

/// Verify the request is authorized for at least one of the given hostnames.
/// Used for host authorization based on certificate DNS SANs.
///
/// # Errors
/// Returns `Err(tonic::Status)` if no hostname matches
#[allow(dead_code)] // TODO: potentially use this for gRPC call credentials
pub fn ensure_host<R>(req: &Request<R>, hostnames: &[&str]) -> Result<(), Status> {
    req.extensions()
        .get::<SecurityInfo>()
        .is_some_and(|si| hostnames.iter().any(|hostname| si.check_hostname(hostname)))
        .then_some(())
        .ok_or_else(|| {
            Status::permission_denied(format!(
                "Permissions for {} not confirmed by certificate",
                hostnames.join(", ")
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_rotation_invalidates_the_old_leaf_on_the_next_request() {
        let dir = tempfile::tempdir().unwrap();
        let pin = dir.path().join("leaf.der");
        std::fs::write(&pin, b"old leaf").unwrap();
        verify_active_leaf(dir.path(), b"old leaf").unwrap();
        std::fs::write(&pin, b"new leaf").unwrap();
        assert_eq!(
            verify_active_leaf(dir.path(), b"old leaf")
                .unwrap_err()
                .code(),
            tonic::Code::Unauthenticated
        );
        verify_active_leaf(dir.path(), b"new leaf").unwrap();
        std::fs::remove_file(pin).unwrap();
        assert_eq!(
            verify_active_leaf(dir.path(), b"new leaf")
                .unwrap_err()
                .code(),
            tonic::Code::Unauthenticated
        );
    }
}

#[cfg(test)]
mod runtime_peer_tests {
    use super::*;
    #[test]
    fn retired_slots_never_fall_back_to_the_static_ca() {
        let configured = HashSet::from(["rtapp-1-vm".to_owned()]);
        let peers = Some(&configured);
        assert!(runtime_peer_dir(Some("rtapp-2-vm"), peers).is_err());
        assert!(
            runtime_peer_dir(Some("rtapp-1-vm"), peers)
                .unwrap()
                .is_some()
        );
        assert!(runtime_peer_dir(Some("admin-vm"), peers).unwrap().is_none());
    }

    #[test]
    fn an_empty_pool_retires_slots_while_an_unset_pool_disables_pinning() {
        let name = Some("rtapp-1-vm");
        assert!(runtime_peer_dir(name, Some(&HashSet::new())).is_err());
        assert!(runtime_peer_dir(name, None).unwrap().is_none());
    }
}
