use std::path::Path;
use std::process::Stdio;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use givc_common::pb::update::{
    ImageInstallResponse, LocalCandidate, LocalCandidateRequest, LocalImportResponse,
    LocalMetadata, LocalReceiveRequest, LocalUpdatePhase,
    local_receive_request::Payload as ReceivePayload,
};
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::{timeout, timeout_at};
use tonic::{Status, Streaming};

const LOCAL_CHUNK_SIZE: usize = 256 * 1024;
const LOCAL_RECEIVE_IDLE: Duration = Duration::from_secs(30);
const LOCAL_DIAGNOSTIC_LIMIT: usize = 16 * 1024;
pub(super) const RESPONSE_BUFFER_CAPACITY: usize = 16;

pub(super) fn validate_role(role: Option<&str>, expected: &str) -> Result<(), Status> {
    if role == Some(expected) {
        Ok(())
    } else {
        Err(Status::permission_denied(
            "local update operation is unavailable on this agent",
        ))
    }
}

pub(super) fn require_role(expected: &str) -> Result<(), Status> {
    validate_role(
        std::env::var("GHAF_LOCAL_UPDATE_ROLE").ok().as_deref(),
        expected,
    )
}

pub(super) fn validate_id(id: &str) -> Result<(), Status> {
    if id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(())
    } else {
        Err(Status::invalid_argument("invalid local update ID"))
    }
}

pub(super) fn validate_metadata(metadata: Option<&LocalMetadata>) -> Result<(), Status> {
    if let Some(metadata) = metadata
        && metadata.manifest.len() <= LOCAL_CHUNK_SIZE
        && metadata.signature.len() == 128
    {
        Ok(())
    } else {
        Err(Status::invalid_argument("invalid local update metadata"))
    }
}

#[derive(Debug)]
struct ValidatedChunk {
    data: Option<Vec<u8>>,
    finished: bool,
}

fn validate_receive_first(request: LocalReceiveRequest) -> Result<(String, LocalMetadata), Status> {
    validate_id(&request.id)?;
    let Some(ReceivePayload::Metadata(metadata)) = request.payload else {
        return Err(Status::invalid_argument("expected metadata first"));
    };
    validate_metadata(Some(&metadata))?;
    Ok((request.id, metadata))
}

fn validate_receive_chunk(
    request: LocalReceiveRequest,
    finished: bool,
) -> Result<ValidatedChunk, Status> {
    if finished || !request.id.is_empty() {
        return Err(Status::invalid_argument("invalid local update chunk"));
    }
    match request.payload {
        Some(ReceivePayload::Data(data)) if !data.is_empty() && data.len() <= LOCAL_CHUNK_SIZE => {
            Ok(ValidatedChunk {
                data: Some(data),
                finished: false,
            })
        }
        Some(ReceivePayload::Finish(true)) => Ok(ValidatedChunk {
            data: None,
            finished: true,
        }),
        _ => Err(Status::invalid_argument("invalid local update chunk")),
    }
}

pub(super) async fn prepare(metadata: LocalMetadata) -> Result<LocalCandidate, Status> {
    require_role("host")?;
    validate_metadata(Some(&metadata))?;
    let mut input = serde_json::to_vec(&metadata)
        .map_err(|error| Status::internal(format!("encoding local metadata: {error}")))?;
    input.push(b'\n');
    let output = run_local(&["prepare"], Some(&input)).await?;
    serde_json::from_slice(&output)
        .map_err(|error| Status::internal(format!("parsing local candidate: {error}")))
}

pub(super) async fn accept(request: LocalCandidateRequest) -> Result<LocalCandidate, Status> {
    require_role("host")?;
    validate_id(&request.id)?;
    let output = run_local(&["accept", "--id", &request.id], None).await?;
    serde_json::from_slice(&output)
        .map_err(|error| Status::internal(format!("parsing local candidate: {error}")))
}

pub(super) async fn discard(request: LocalCandidateRequest) -> Result<(), Status> {
    validate_id(&request.id)?;
    let role = std::env::var("GHAF_LOCAL_UPDATE_ROLE").ok();
    let action = match role.as_deref() {
        Some("host") => "discard-admission",
        Some("receiver") => "discard-received",
        _ => {
            return Err(Status::permission_denied(
                "local update cleanup is unavailable",
            ));
        }
    };
    run_local(&[action, "--id", &request.id], None).await?;
    Ok(())
}

#[derive(Deserialize)]
struct LocalStatusJson {
    phase: String,
    candidate: LocalCandidate,
}

pub(super) async fn candidate_status(
    request: LocalCandidateRequest,
) -> Result<LocalImportResponse, Status> {
    require_role("host")?;
    validate_id(&request.id)?;
    let output = run_local(&["status", "--id", &request.id], None).await?;
    let state: LocalStatusJson = serde_json::from_slice(&output)
        .map_err(|error| Status::internal(format!("parsing local candidate status: {error}")))?;
    let phase = LocalUpdatePhase::from_str(&state.phase).map_err(|error| {
        Status::internal(format!(
            "parsing local candidate phase {:?}: {error}",
            state.phase
        ))
    })?;
    Ok(LocalImportResponse {
        phase: phase as i32,
        completed: 0,
        total: 0,
        candidate: Some(state.candidate),
    })
}

async fn run_local(args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, Status> {
    run_local_with_program(Path::new("ota-update"), args, input).await
}

async fn run_local_with_program(
    program: &Path,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<Vec<u8>, Status> {
    let mut command = Command::new(program);
    command
        .args(["image", "local"])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command
        .spawn()
        .map_err(|error| Status::internal(format!("starting local update command: {error}")))?;
    if let Some(input) = input {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| Status::internal("local update stdin was not piped"))?;
        stdin
            .write_all(input)
            .await
            .map_err(|error| Status::internal(format!("writing local update input: {error}")))?;
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|error| Status::internal(format!("waiting for local update command: {error}")))?;
    if !output.status.success() {
        return Err(Status::unknown(format!(
            "local update failed: {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

pub(super) async fn receive(
    mut stream: Streaming<LocalReceiveRequest>,
    tx: mpsc::Sender<Result<LocalImportResponse, Status>>,
) -> Result<(), Status> {
    let first = next_receive_message(&mut stream).await?;
    let (id, metadata) = validate_receive_first(first)?;

    let mut command = Command::new("ota-update");
    command
        .args(["image", "local", "receive", "--id", &id])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|error| Status::internal(format!("starting local receive: {error}")))?;
    let stderr = child.stderr.take();
    let diagnostic = Arc::new(Mutex::new(Vec::new()));
    let stderr_task = stderr.map(|stderr| {
        let diagnostic = Arc::clone(&diagnostic);
        tokio::spawn(async move { drain_diagnostic(stderr, diagnostic).await })
    });

    let transfer: Result<u64, Status> = async {
        let mut idle_deadline = tokio::time::Instant::now() + LOCAL_RECEIVE_IDLE;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| Status::internal("local receive stdin was not piped"))?;
        let mut metadata_json = serde_json::to_vec(&metadata)
            .map_err(|error| Status::internal(format!("encoding local metadata: {error}")))?;
        metadata_json.push(b'\n');
        stdin
            .write_all(&metadata_json)
            .await
            .map_err(|error| Status::internal(format!("writing local metadata: {error}")))?;
        timeout_at(idle_deadline, send_receive_progress(&tx, 0))
            .await
            .map_err(|_| Status::deadline_exceeded("local upload idle timeout"))??;

        let mut received = 0_u64;
        let mut finished = false;
        loop {
            let message = timeout_at(idle_deadline, stream.message())
                .await
                .map_err(|_| Status::deadline_exceeded("local upload idle timeout"))??;
            let Some(message) = message else {
                if finished {
                    break;
                }
                return Err(Status::invalid_argument("upload ended without completion"));
            };
            if finished {
                return Err(Status::invalid_argument(
                    "local update chunk received after finish",
                ));
            }
            if !message.id.is_empty() {
                return Err(Status::invalid_argument("invalid local update chunk"));
            }
            let chunk = validate_receive_chunk(message, finished)?;
            if let Some(data) = chunk.data {
                timeout_at(idle_deadline, stdin.write_all(&data))
                    .await
                    .map_err(|_| Status::deadline_exceeded("local upload idle timeout"))?
                    .map_err(|error| Status::internal(format!("receiving bundle: {error}")))?;
                received += data.len() as u64;
                idle_deadline = tokio::time::Instant::now() + LOCAL_RECEIVE_IDLE;
                timeout_at(idle_deadline, send_receive_progress(&tx, received))
                    .await
                    .map_err(|_| Status::deadline_exceeded("local upload idle timeout"))??;
            } else {
                finished = chunk.finished;
            }
        }
        Ok(received)
    }
    .await;

    let received = match transfer {
        Ok(received) => received,
        Err(error) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(stderr_task) = stderr_task {
                let _ = stderr_task.await;
            }
            let _ = run_local(&["discard-received", "--id", &id], None).await;
            return Err(error);
        }
    };
    let status = child
        .wait()
        .await
        .map_err(|error| Status::internal(format!("waiting for local receive: {error}")))?;
    if let Some(stderr_task) = stderr_task {
        let _ = stderr_task.await;
    }
    if !status.success() {
        let diagnostic = diagnostic_tail(&diagnostic);
        let _ = run_local(&["discard-received", "--id", &id], None).await;
        return Err(Status::unknown(format!(
            "receiving bundle: {status}: {diagnostic}"
        )));
    }
    tx.send(Ok(LocalImportResponse {
        phase: LocalUpdatePhase::Received as i32,
        completed: received,
        total: 0,
        candidate: None,
    }))
    .await
    .map_err(|_| Status::cancelled("local upload receiver disconnected"))?;
    Ok(())
}

async fn next_receive_message(
    stream: &mut Streaming<LocalReceiveRequest>,
) -> Result<LocalReceiveRequest, Status> {
    receive_message(stream.message(), LOCAL_RECEIVE_IDLE)
        .await?
        .ok_or_else(|| Status::invalid_argument("missing local update metadata"))
}

async fn receive_message<T, F>(message: F, idle: Duration) -> Result<Option<T>, Status>
where
    F: std::future::Future<Output = Result<Option<T>, Status>>,
{
    timeout(idle, message)
        .await
        .map_err(|_| Status::deadline_exceeded("local upload idle timeout"))?
}

async fn send_receive_progress(
    tx: &mpsc::Sender<Result<LocalImportResponse, Status>>,
    completed: u64,
) -> Result<(), Status> {
    tx.send(Ok(LocalImportResponse {
        phase: LocalUpdatePhase::Receiving as i32,
        completed,
        total: 0,
        candidate: None,
    }))
    .await
    .map_err(|_| Status::cancelled("local upload receiver disconnected"))
}

async fn drain_diagnostic<R: AsyncRead + Unpin>(mut reader: R, tail: Arc<Mutex<Vec<u8>>>) {
    let mut buffer = [0; 4096];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(count) => {
                let mut tail = tail.lock().expect("diagnostic lock poisoned");
                tail.extend_from_slice(&buffer[..count]);
                if tail.len() > LOCAL_DIAGNOSTIC_LIMIT {
                    let excess = tail.len() - LOCAL_DIAGNOSTIC_LIMIT;
                    tail.drain(..excess);
                }
            }
        }
    }
}

fn diagnostic_tail(tail: &Mutex<Vec<u8>>) -> String {
    String::from_utf8_lossy(&tail.lock().expect("diagnostic lock poisoned")).into_owned()
}

pub(super) async fn install(
    id: String,
    tx: mpsc::Sender<Result<ImageInstallResponse, Status>>,
) -> Result<(), Status> {
    install_with_program(Path::new("ota-update"), id, tx).await
}

async fn install_with_program(
    program: &Path,
    id: String,
    tx: mpsc::Sender<Result<ImageInstallResponse, Status>>,
) -> Result<(), Status> {
    let _ = tx.try_send(Ok(ImageInstallResponse {
        finished: false,
        output: Some("Installing verified candidate".to_owned()),
        error: None,
    }));
    let mut command = Command::new(program);
    command
        .args(["image", "local", "install", "--id", &id])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| Status::internal(format!("starting candidate installation: {error}")))?;
    let diagnostic = Arc::new(Mutex::new(Vec::new()));
    let mut pumps = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        let diagnostic = Arc::clone(&diagnostic);
        let progress = tx.clone();
        pumps.push(tokio::spawn(async move {
            drain_install_output(pipe, progress, diagnostic).await;
        }));
    }
    if let Some(pipe) = child.stderr.take() {
        let diagnostic = Arc::clone(&diagnostic);
        let progress = tx.clone();
        pumps.push(tokio::spawn(async move {
            drain_install_output(pipe, progress, diagnostic).await;
        }));
    }
    let status = child.wait().await.map_err(|error| {
        Status::internal(format!("waiting for candidate installation: {error}"))
    })?;
    for pump in pumps {
        let _ = pump.await;
    }
    if !status.success() {
        return Err(Status::unknown(format!(
            "installing candidate: {status}: {}",
            diagnostic_tail(&diagnostic)
        )));
    }
    let _ = tx
        .send(Ok(ImageInstallResponse {
            finished: true,
            output: Some("Installation complete; restart required".to_owned()),
            error: None,
        }))
        .await;
    Ok(())
}

async fn drain_install_output<R: AsyncRead + Unpin>(
    mut reader: R,
    tx: mpsc::Sender<Result<ImageInstallResponse, Status>>,
    diagnostic: Arc<Mutex<Vec<u8>>>,
) {
    let mut buffer = [0; 4096];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(count) => {
                {
                    let mut diagnostic = diagnostic.lock().expect("diagnostic lock poisoned");
                    diagnostic.extend_from_slice(&buffer[..count]);
                    if diagnostic.len() > LOCAL_DIAGNOSTIC_LIMIT {
                        let excess = diagnostic.len() - LOCAL_DIAGNOSTIC_LIMIT;
                        diagnostic.drain(..excess);
                    }
                }
                let output = String::from_utf8_lossy(&buffer[..count]).into_owned();
                let _ = tx.try_send(Ok(ImageInstallResponse {
                    finished: false,
                    output: Some(output),
                    error: None,
                }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use givc_common::pb::update::LocalMetadata;

    #[test]
    fn local_id_accepts_only_32_lowercase_hex() {
        assert!(validate_id(&"a1".repeat(16)).is_ok());
        assert!(validate_id(&"a".repeat(31)).is_err());
        assert!(validate_id(&"A".repeat(32)).is_err());
        assert!(validate_id(&"g".repeat(32)).is_err());
    }

    #[test]
    fn local_metadata_enforces_manifest_and_signature_limits() {
        let valid = LocalMetadata {
            manifest: "m".repeat(256 * 1024),
            signature: "0".repeat(128),
        };
        assert!(validate_metadata(Some(&valid)).is_ok());

        let oversized = LocalMetadata {
            manifest: "m".repeat(256 * 1024 + 1),
            signature: "0".repeat(128),
        };
        assert_eq!(
            validate_metadata(Some(&oversized))
                .expect_err("oversized manifest must be rejected")
                .code(),
            tonic::Code::InvalidArgument
        );
        let bad_signature = LocalMetadata {
            manifest: String::new(),
            signature: "0".repeat(127),
        };
        assert_eq!(
            validate_metadata(Some(&bad_signature))
                .expect_err("short signature must be rejected")
                .code(),
            tonic::Code::InvalidArgument
        );
        assert_eq!(
            validate_metadata(None)
                .expect_err("missing metadata must be rejected")
                .code(),
            tonic::Code::InvalidArgument
        );
    }

    #[test]
    fn local_role_rejects_wrong_role() {
        assert!(validate_role(Some("host"), "host").is_ok());
        assert_eq!(
            validate_role(Some("receiver"), "host")
                .expect_err("receiver cannot perform host operations")
                .code(),
            tonic::Code::PermissionDenied
        );
        assert_eq!(
            validate_role(None, "host")
                .expect_err("missing role must be denied")
                .code(),
            tonic::Code::PermissionDenied
        );
    }

    #[test]
    fn receive_requires_metadata_before_chunks() {
        let request = LocalReceiveRequest {
            id: "ab".repeat(16),
            payload: Some(ReceivePayload::Data(b"abc".to_vec())),
        };

        assert_eq!(
            validate_receive_first(request)
                .expect_err("first receive message must contain metadata")
                .code(),
            tonic::Code::InvalidArgument
        );
    }

    #[test]
    fn receive_rejects_empty_oversized_and_post_finish_chunks() {
        let empty = LocalReceiveRequest {
            id: String::new(),
            payload: Some(ReceivePayload::Data(Vec::new())),
        };
        assert_eq!(
            validate_receive_chunk(empty, false)
                .expect_err("empty chunks must be rejected")
                .code(),
            tonic::Code::InvalidArgument
        );

        let oversized = LocalReceiveRequest {
            id: String::new(),
            payload: Some(ReceivePayload::Data(vec![0; LOCAL_CHUNK_SIZE + 1])),
        };
        assert_eq!(
            validate_receive_chunk(oversized, false)
                .expect_err("oversized chunks must be rejected")
                .code(),
            tonic::Code::InvalidArgument
        );

        let after_finish = LocalReceiveRequest {
            id: String::new(),
            payload: Some(ReceivePayload::Data(b"abc".to_vec())),
        };
        assert_eq!(
            validate_receive_chunk(after_finish, true)
                .expect_err("data after finish must be rejected")
                .code(),
            tonic::Code::InvalidArgument
        );
    }

    #[tokio::test]
    async fn receive_message_times_out_when_idle() {
        let pending = std::future::pending::<Result<Option<LocalReceiveRequest>, Status>>();
        let result = receive_message(pending, Duration::from_millis(1)).await;

        assert_eq!(
            result.expect_err("idle receive must time out").code(),
            tonic::Code::DeadlineExceeded
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_local_captures_command_stdout() {
        use std::os::unix::fs::PermissionsExt;

        let directory = std::env::temp_dir().join(format!(
            "givc-local-command-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock is after Unix epoch")
                .as_nanos()
        ));
        std::fs::create_dir(&directory).expect("create temp directory");
        let program = directory.join("ota-update");
        std::fs::write(&program, "#!/bin/sh\nprintf candidate\n").expect("write mock command");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("make mock command executable");

        let output = run_local_with_program(&program, &["prepare"], None)
            .await
            .expect("local command succeeds");

        assert_eq!(output, b"candidate");
        std::fs::remove_dir_all(directory).expect("remove temp directory");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_finishes_child_after_subscriber_disconnects() {
        use std::os::unix::fs::PermissionsExt;

        let directory = std::env::temp_dir().join(format!(
            "givc-update-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let marker = directory.join("install-finished");
        let program = directory.join("ota-update");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%100000s' x\nprintf '%100000s' y >&2\nprintf done > '{}'\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (tx, rx) = mpsc::channel(1);
        drop(rx);

        install_with_program(&program, "ab".repeat(16), tx)
            .await
            .expect("disconnected subscriber must not cancel installation");

        assert_eq!(std::fs::read_to_string(marker).unwrap(), "done");
        std::fs::remove_dir_all(directory).unwrap();
    }
}
