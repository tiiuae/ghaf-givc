// SPDX-FileCopyrightText: 2025-2026 TII (SSRC) and the Ghaf contributors
// SPDX-License-Identifier: Apache-2.0

use anyhow::bail;
use async_channel::Receiver;
use gethostname::gethostname;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tonic::transport::Channel;
use tracing::{debug, info, warn};

use givc_common::address::EndpointAddress;
use givc_common::pb;
pub use givc_common::pb::stats::StatsResponse;
pub use givc_common::pb::stats::SysinfoResponse as Sysinfo;
use givc_common::pb::update::Generation;
pub use givc_common::query::{Event, QueryResult};
use givc_common::types::{EndpointEntry, TransportConfig, UnitStatus, UnitType};

use crate::endpoint::{EndpointConfig, TlsConfig};
use crate::error::StatusWrapExt;
use crate::stream::{check_trailers, drain_stream_with_callback};

#[derive(Clone, Debug)]
pub enum RegistryAuth {
    Basic { username: String, password: String },
    Bearer { token: String },
}

type Client = pb::admin_service_client::AdminServiceClient<Channel>;

pub struct WatchResult {
    pub initial: Vec<QueryResult>,
    // Design defence: we use `async-channel` here, as it could be used with both
    // tokio's and glib's eventloop, and recommended by gtk4-rs developers:
    pub channel: Receiver<Event>,

    _quit: mpsc::Sender<()>,
}

#[derive(Debug)]
pub struct AdminClient {
    endpoint: EndpointConfig,
}

impl AdminClient {
    /// Connect to admin's client
    /// # Errors
    /// fails if unable to connect
    async fn connect_to(&self) -> anyhow::Result<Client> {
        let channel = self.endpoint.connect().await?;
        Ok(Client::new(channel))
    }

    // New style api, not yet implemented, stub atm to make current code happy
    // FIXME: Still doubt if constructor should be sync or async
    #[must_use]
    pub fn new(addr: String, port: u16, tls_info: Option<(String, TlsConfig)>) -> Self {
        Self::from_endpoint_address(EndpointAddress::Tcp { addr, port }, tls_info)
    }

    #[must_use]
    pub fn from_endpoint_address(
        address: EndpointAddress,
        tls_info: Option<(String, TlsConfig)>,
    ) -> Self {
        let (tls_name, tls) = match tls_info {
            Some((name, tls)) => (name, Some(tls)),
            _ => (String::from("bogus(no tls)"), None),
        };
        Self {
            endpoint: EndpointConfig {
                transport: TransportConfig { address, tls_name },
                tls,
            },
        }
    }

    /// Register service in admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn register_service(
        &self,
        name: String,
        ty: UnitType,
        endpoint: EndpointEntry,
        status: UnitStatus,
    ) -> anyhow::Result<()> {
        // Convert everything into wire format
        let request = pb::admin::RegistryRequest {
            name,
            parent: String::new(),
            r#type: ty.into(),
            transport: Some(endpoint.into()),
            state: Some(status.into()),
        };
        let response = self
            .connect_to()
            .await?
            .register_service(request)
            .await?
            .into_inner();
        response
            .error
            .map_or(Ok(()), |e| Err(anyhow::Error::msg(e)))
    }

    /// Start application via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn start_app(
        &self,
        app_name: String,
        vm_name: String,
        args: Vec<String>,
    ) -> anyhow::Result<pb::admin::StartResponse> {
        let request = pb::admin::ApplicationRequest {
            app_name,
            vm_name: Some(vm_name),
            args,
        };
        let response = self
            .connect_to()
            .await?
            .start_application(request)
            .await
            .rewrap_err()?;
        Ok(response.into_inner())
    }

    /// Start application and request window activation via admin server.
    ///
    /// # Errors
    /// Fails if error happens during RPC.
    pub async fn start_app_with_activation(
        &self,
        app_name: String,
        vm_name: String,
        args: Vec<String>,
    ) -> anyhow::Result<pb::admin::StartResponse> {
        let request = pb::admin::ApplicationRequest {
            app_name,
            vm_name: Some(vm_name),
            args,
        };

        let response = self
            .connect_to()
            .await?
            .start_application_with_activation(request)
            .await
            .rewrap_err()?;

        Ok(response.into_inner())
    }

    /// Start VM via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn start_vm(&self, vm_name: String) -> anyhow::Result<pb::admin::StartResponse> {
        let request = pb::admin::StartVmRequest { vm_name };
        let response = self
            .connect_to()
            .await?
            .start_vm(request)
            .await
            .rewrap_err()?;
        Ok(response.into_inner())
    }

    /// Start service via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn start_service(
        &self,
        service_name: String,
        vm_name: String,
    ) -> anyhow::Result<pb::admin::StartResponse> {
        let request = pb::admin::ServiceRequest {
            service_name,
            vm_name,
        };
        let response = self
            .connect_to()
            .await?
            .start_service(request)
            .await
            .rewrap_err()?;
        Ok(response.into_inner())
    }

    /// Stop service (unit) on a target VM via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn stop_service(&self, service_name: String, vm_name: String) -> anyhow::Result<()> {
        let request = pb::admin::ServiceRequest {
            service_name,
            vm_name,
        };
        let _response = self
            .connect_to()
            .await?
            .stop_service(request)
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Stop app via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn stop(&self, app_name: String) -> anyhow::Result<()> {
        let request = pb::admin::ApplicationRequest {
            app_name,
            vm_name: None,
            args: Vec::new(),
        };
        let _response = self
            .connect_to()
            .await?
            .stop_application(request)
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Pause app via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn pause(&self, app_name: String) -> anyhow::Result<()> {
        let request = pb::admin::ApplicationRequest {
            app_name,
            vm_name: None,
            args: Vec::new(),
        };
        let _response = self
            .connect_to()
            .await?
            .pause_application(request)
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Resume app via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn resume(&self, app_name: String) -> anyhow::Result<()> {
        let request = pb::admin::ApplicationRequest {
            app_name,
            vm_name: None,
            args: Vec::new(),
        };
        let _response = self
            .connect_to()
            .await?
            .resume_application(request)
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Get unit status via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn get_status(
        &self,
        vm_name: String,
        unit_name: String,
    ) -> anyhow::Result<pb::systemd::UnitStatus> {
        let request = pb::admin::UnitStatusRequest { vm_name, unit_name };
        let response = self
            .connect_to()
            .await?
            .get_unit_status(request)
            .await
            .rewrap_err()?;
        Ok(response.into_inner())
    }

    /// Issue reboot command via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn reboot(&self) -> anyhow::Result<()> {
        let request = pb::admin::Empty {};
        let _response = self
            .connect_to()
            .await?
            .reboot(request)
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Issue poweroff command via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn poweroff(&self) -> anyhow::Result<()> {
        let request = pb::admin::Empty {};
        let _response = self
            .connect_to()
            .await?
            .poweroff(request)
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Issue suspend command via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn suspend(&self) -> anyhow::Result<()> {
        let request = pb::admin::Empty {};
        let _response = self
            .connect_to()
            .await?
            .suspend(request)
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Get host system info via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn sysinfo(&self) -> anyhow::Result<Sysinfo> {
        Ok(self
            .connect_to()
            .await?
            .sysinfo(pb::admin::Empty {})
            .await
            .rewrap_err()?
            .into_inner())
    }

    /// Issue wakeup command via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn wakeup(&self) -> anyhow::Result<()> {
        let request = pb::admin::Empty {};
        let _response = self
            .connect_to()
            .await?
            .wakeup(request)
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Query state of registry via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn query(
        &self,
        _by_type: Option<UnitType>,
        _by_name: Vec<String>,
    ) -> anyhow::Result<Vec<QueryResult>> {
        self.query_list().await
    }

    /// Query state of registry via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn query_list(&self) -> anyhow::Result<Vec<QueryResult>> {
        self.connect_to()
            .await?
            .query_list(pb::admin::Empty {})
            .await
            .rewrap_err()?
            .into_inner()
            .list
            .into_iter()
            .map(QueryResult::try_from)
            .collect()
    }

    /// Set locale via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn set_locale(&self, locale: String) -> anyhow::Result<()> {
        self.set_locales(vec![pb::locale::LocaleAssignment {
            key: pb::locale::LocaleMacroKey::Lang as i32,
            value: locale,
        }])
        .await
    }

    /// Set locales via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn set_locales(
        &self,
        locales: impl IntoIterator<Item = pb::locale::LocaleAssignment>,
    ) -> anyhow::Result<()> {
        let request = pb::admin::LocaleRequest {
            assignments: locales.into_iter().collect(),
        };

        self.connect_to()
            .await?
            .set_locale(request)
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Set timezone via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn set_timezone(&self, timezone: String) -> anyhow::Result<()> {
        self.connect_to()
            .await?
            .set_timezone(pb::admin::TimezoneRequest { timezone })
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Get statistics via admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn get_stats(&self, vm_name: String) -> anyhow::Result<StatsResponse> {
        self.connect_to()
            .await?
            .get_stats(pb::admin::StatsRequest { vm_name })
            .await
            .map(tonic::Response::into_inner)
            .rewrap_err()
    }

    /// Watch event stream from admin server
    /// # Errors
    /// Fails if error happens during RPC
    pub async fn watch(&self) -> anyhow::Result<WatchResult> {
        use pb::admin::WatchItem;
        use pb::admin::watch_item::Status;
        let (tx, rx) = async_channel::bounded(10);
        let (quittx, mut quitrx) = mpsc::channel(1);

        let mut watch = self
            .connect_to()
            .await?
            .watch(pb::admin::Empty {})
            .await
            .rewrap_err()?
            .into_inner();

        let list = match watch.try_next().await? {
            Some(WatchItem {
                status: Some(Status::Initial(init)),
            }) => QueryResult::parse_list(init.list)?,
            Some(WatchItem { status: Some(item) }) => bail!(
                "Protocol error, first item in stream not pb::admin::watch_item::Status::Initial, {item:?}",
            ),
            Some(_) => bail!("Protocol error, initial item missing"),
            _ => bail!("Protocol error, status field missing"),
        };

        tokio::spawn(async move {
            tokio::select! {
                () = async move {
                    loop {
                        if let Ok(Some(event)) = watch.try_next().await {
                            let event = match Event::try_from(event) {
                                Ok(event) => event,
                                Err(e) => {
                                    debug!("Fail to decode: {e}");
                                    break;
                                }
                            };
                            if let Err(e) = tx.send(event).await {
                                debug!("Fail to send event: {e}");
                                break;
                            }
                        } else {
                            debug!("Stream closed by server");
                            break;
                        }
                    }
                } => {}
                _ = quitrx.recv() => {}
            }
        });

        let result = WatchResult {
            initial: list,
            channel: rx,
            _quit: quittx,
        };
        Ok(result)
    }

    /// Send user notification to VM
    /// # Errors
    /// Fails if remote execution of `notify-user` tool failed, or on network IO
    pub async fn notify_user(
        &self,
        vm_name: String,
        event: String,
        title: String,
        urgency: String,
        icon: String,
        message: String,
    ) -> anyhow::Result<pb::notify::Status> {
        let origin_and_event = format!("[{}] {}", gethostname().to_string_lossy(), event);

        // Convert string urgency to UrgencyLevel enum
        let urgency_level = match urgency.to_lowercase().as_str() {
            "low" => pb::notify::UrgencyLevel::Low,
            "critical" => pb::notify::UrgencyLevel::Critical,
            _ => pb::notify::UrgencyLevel::Normal,
        };

        let request = pb::admin::UserNotificationRequest {
            vm_name,
            notification: Some(pb::notify::UserNotification {
                event: origin_and_event,
                title,
                urgency: urgency_level.into(),
                icon,
                message,
            }),
        };

        let response = self
            .connect_to()
            .await?
            .notify_user(request)
            .await
            .rewrap_err()?;

        Ok(response.into_inner())
    }

    /// List installed generations (updates)
    /// # Errors
    /// Fails if remote execution of `ota-update` tool failed, or on network IO errors
    pub async fn list_generations(&self) -> anyhow::Result<Vec<Generation>> {
        Ok(self
            .connect_to()
            .await?
            .list_generations(pb::update::Empty {})
            .await
            .rewrap_err()?
            .into_inner()
            .list)
    }

    /// Install choosed pinned release from cachix.
    /// # Errors
    /// Fails if remote execution of `ota-update` tool failed, or on network IO errors
    pub async fn set_generation_cachix(
        &self,
        pin: String,
        server: Option<String>,
        cache: String,
        token: Option<String>,
    ) -> anyhow::Result<()> {
        let cachix = pb::update::Cachix {
            pin,
            cachix_host: server,
            cache,
            token,
        };
        let request = pb::update::SetGenerationRequest {
            update: Some(pb::update::set_generation_request::Update::Cachix(cachix)),
        };
        let mut stream = self
            .connect_to()
            .await?
            .set_generation(request)
            .await
            .rewrap_err()?
            .into_inner();
        drain_stream_with_callback(stream, async move |next| {
            if let Some(out) = next.output {
                info!("set_generation: {out}");
            }
            Ok(())
        })
        .await?;
        Ok(())
    }

    /// Discover OTA updates in a registry repository.
    /// # Errors
    /// Fails if remote execution of `ota-update` tool failed, or on network IO errors
    pub async fn discover_updates(
        &self,
        reference: String,
        auth: Option<RegistryAuth>,
        insecure: bool,
    ) -> anyhow::Result<Vec<pb::update::AvailableUpdate>> {
        let request = pb::update::RegistryDiscoverRequest {
            reference,
            insecure,
            credentials: registry_credentials(auth),
        };
        Ok(self
            .connect_to()
            .await?
            .discover(request)
            .await
            .rewrap_err()?
            .into_inner()
            .list)
    }

    /// Fetch changelog text for a specific registry tag.
    /// # Errors
    /// Fails if remote execution of `ota-update` tool failed, or on network IO errors
    pub async fn fetch_changelog(
        &self,
        reference: String,
        auth: Option<RegistryAuth>,
        insecure: bool,
    ) -> anyhow::Result<String> {
        let request = pb::update::RegistryChangelogRequest {
            reference,
            insecure,
            credentials: registry_credentials(auth),
        };
        Ok(self
            .connect_to()
            .await?
            .changelog(request)
            .await
            .rewrap_err()?
            .into_inner()
            .changelog)
    }

    /// Pull OTA update artifacts from a registry repository.
    /// # Errors
    /// Fails if remote execution of `ota-update` tool failed, or on network IO errors
    pub async fn pull_update<F>(
        &self,
        reference: String,
        destination: String,
        auth: Option<RegistryAuth>,
        insecure: bool,
        mut on_progress: F,
    ) -> anyhow::Result<pb::update::RegistryPullResult>
    where
        F: AsyncFnMut(pb::update::RegistryPullProgress),
    {
        let request = pb::update::RegistryPullRequest {
            reference,
            destination,
            insecure,
            credentials: registry_credentials(auth),
        };
        let mut stream = self
            .connect_to()
            .await?
            .pull(request)
            .await
            .rewrap_err()?
            .into_inner();

        let mut result = None;
        while let Some(message) = stream.message().await.rewrap_err()? {
            match message.update {
                Some(pb::update::registry_pull_response::Update::Progress(progress)) => {
                    on_progress(progress).await;
                }
                Some(pb::update::registry_pull_response::Update::Result(done)) => {
                    result = Some(done);
                }
                None => {}
            }
        }

        check_trailers(stream).await?;
        result.ok_or_else(|| anyhow::anyhow!("pull stream completed without a result"))
    }

    /// Import an SSD bundle through admin/net-vm and return a host-verified candidate.
    /// # Errors
    /// Fails on bundle I/O, transport errors, or rejection by the update service.
    pub async fn import_local_update<F>(
        &self,
        manifest: &std::path::Path,
        on_progress: F,
    ) -> anyhow::Result<pb::update::LocalCandidate>
    where
        F: AsyncFnMut(pb::update::LocalImportResponse),
    {
        crate::local_update::import(self.connect_to().await?, manifest, on_progress).await
    }

    /// Discard an unused local candidate without touching installed slots.
    /// # Errors
    /// Fails on bundle I/O, transport errors, or rejection by the update service.
    pub async fn discard_local_candidate(&self, id: String) -> anyhow::Result<()> {
        self.connect_to()
            .await?
            .discard_candidate(pb::update::LocalCandidateRequest { id })
            .await
            .rewrap_err()?;
        Ok(())
    }

    /// Read persistent host state after reconnecting to an installation.
    /// # Errors
    /// Fails on bundle I/O, transport errors, or rejection by the update service.
    pub async fn local_candidate_status(
        &self,
        id: String,
    ) -> anyhow::Result<pb::update::LocalUpdatePhase> {
        Ok(pb::update::LocalUpdatePhase::try_from(
            self.local_candidate_state(id).await?.phase,
        )?)
    }

    /// Read verified candidate metadata and installation state from the host.
    /// # Errors
    /// Fails on bundle I/O, transport errors, or rejection by the update service.
    pub async fn local_candidate_state(
        &self,
        id: String,
    ) -> anyhow::Result<pb::update::LocalImportResponse> {
        Ok(self
            .connect_to()
            .await?
            .candidate_status(pb::update::LocalCandidateRequest { id })
            .await
            .rewrap_err()?
            .into_inner())
    }

    /// Install a previously verified local candidate.
    /// # Errors
    /// Fails on bundle I/O, transport errors, or rejection by the update service.
    pub async fn install_local_candidate(&self, id: String) -> anyhow::Result<()> {
        let mut stream = self
            .connect_to()
            .await?
            .install_candidate(pb::update::LocalCandidateRequest { id })
            .await
            .rewrap_err()?
            .into_inner();
        while let Some(event) = stream.message().await.rewrap_err()? {
            if let Some(output) = event.output {
                info!("{output}");
            }
            if let Some(error) = event.error {
                warn!("{error}");
            }
        }
        check_trailers(stream).await?;
        Ok(())
    }

    /// Install image on ghaf-host from a manifest path.
    /// # Errors
    /// Fails if remote execution of `ota-update` tool failed, or on network IO errors
    pub async fn image_install(&self, manifest: String) -> anyhow::Result<()> {
        let stream = self
            .connect_to()
            .await?
            .image_install(pb::update::ImageInstallRequest { manifest })
            .await
            .rewrap_err()?
            .into_inner();
        drain_stream_with_callback(stream, async move |next| {
            if let Some(out) = next.output {
                info!("image_install: {out}");
            }
            if let Some(err) = next.error {
                info!("image_install err: {err}");
            }
            Ok(())
        })
        .await?;
        Ok(())
    }

    /// Run a CTAP authentication request
    /// # Errors
    /// Fails if there was an error while accessing the authentication token
    pub async fn ctap(
        &self,
        req: String,
        args: Vec<String>,
        payload: Vec<u8>,
    ) -> anyhow::Result<Vec<u8>> {
        let req = pb::ctap::CtapRequest { req, args, payload };
        let response = self.connect_to().await?.ctap(req).await?.into_inner();

        Ok(response.output)
    }
}

fn registry_credentials(auth: Option<RegistryAuth>) -> Option<pb::update::RegistryCredentials> {
    let auth = auth?;
    let auth = match auth {
        RegistryAuth::Basic { username, password } => {
            pb::update::registry_credentials::Auth::Basic(pb::update::RegistryBasicAuth {
                username,
                password,
            })
        }
        RegistryAuth::Bearer { token } => {
            pb::update::registry_credentials::Auth::Bearer(pb::update::RegistryBearerAuth { token })
        }
    };
    Some(pb::update::RegistryCredentials { auth: Some(auth) })
}
