use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{FileTypeExt, PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use grusmi_abi::PACKAGE_BYTES;
use grusmi_abi::control::{
    Call, Client, INTERNAL_ERROR, INVALID_REQUEST, NOT_OPERATOR, OBSERVER_BEHIND, PlacedEvent,
    REJECTED, Request, Response, RpcError,
};
use grusmi_abi::registry::{AuditLine, Channel};
use grusmi_runtime::wall_ms;
use rustix::fs::{Mode, fchmod};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixSocket, UnixStream};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::sleep;
use tracing::warn;

use crate::api::launch_api;
use crate::daemon::{DRIVERS_DIR, DaemonOptions, Handle, start};
use crate::drivers::Drivers;
use crate::observers::Next;
use crate::operators::{Doorway, Operators, Refusals, SocketAccess, note_refusal};
use crate::peer::peer_client;
use crate::registry::append_audit;
use crate::room::{Room, Seat};

const BACKLOG: u32 = 1024;
const REQUEST_BYTES: usize = PACKAGE_BYTES / 3 * 4 + (1 << 20);
pub(crate) const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

pub struct Service {
    pub handle: Handle,
    pub warnings: Vec<String>,
    pub daemon: JoinHandle<Result<(), String>>,
    pub server: JoinHandle<()>,
    pub socket: PathBuf,
    pub api: Option<JoinHandle<()>>,
    pub api_socket: Option<PathBuf>,
}

impl Service {
    pub async fn stop(self) -> Result<(), String> {
        self.server.abort();
        if let Some(api) = &self.api {
            api.abort();
        }
        self.handle.stop();
        let _ = fs::remove_file(&self.socket);
        if let Some(api_socket) = &self.api_socket {
            let _ = fs::remove_file(api_socket);
        }
        self.daemon
            .await
            .map_err(|error| format!("the daemon task failed: {error}"))?
    }
}

fn listen(path: &Path, access: SocketAccess) -> std::io::Result<UnixListener> {
    let socket = UnixSocket::new_stream()?;
    fchmod(&socket, Mode::from_raw_mode(0o600))?;
    socket.bind(path)?;
    let listening = match access.gid {
        Some(gid) => chown(path, None, Some(gid)),
        None => Ok(()),
    }
    .and_then(|()| fs::set_permissions(path, fs::Permissions::from_mode(access.mode)))
    .and_then(|()| socket.listen(BACKLOG));
    if listening.is_err() {
        let _ = fs::remove_file(path);
    }
    listening
}

async fn is_served(socket: &Path) -> bool {
    match UnixStream::connect(socket).await {
        Ok(_) => true,
        Err(error) => error.kind() == ErrorKind::WouldBlock,
    }
}

pub async fn bind(socket: &Path, access: SocketAccess) -> Result<UnixListener, String> {
    if let Ok(metadata) = fs::symlink_metadata(socket) {
        if !metadata.file_type().is_socket() {
            return Err(format!("`{}` exists and is not a socket", socket.display()));
        }
        if is_served(socket).await {
            return Err(format!(
                "another grusmid is listening on `{}`",
                socket.display()
            ));
        }
        fs::remove_file(socket)
            .map_err(|error| format!("cannot remove `{}`: {error}", socket.display()))?;
    }
    if let Some(parent) = socket.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create `{}`: {error}", parent.display()))?;
    }
    listen(socket, access)
        .map_err(|error| format!("cannot listen on `{}`: {error}", socket.display()))
}

pub async fn launch(
    options: DaemonOptions,
    socket: &Path,
    drivers: impl Drivers,
) -> Result<Service, String> {
    launch_serving(options, socket, None, drivers).await
}

pub async fn launch_with_api(
    options: DaemonOptions,
    socket: &Path,
    api_socket: &Path,
    drivers: impl Drivers,
) -> Result<Service, String> {
    launch_serving(options, socket, Some(api_socket), drivers).await
}

async fn launch_serving(
    options: DaemonOptions,
    socket: &Path,
    api_socket: Option<&Path>,
    drivers: impl Drivers,
) -> Result<Service, String> {
    let operators = Arc::new(Operators::configured(options.file.operators.as_ref())?);
    let gate = Arc::new(Gate {
        operators: Arc::clone(&operators),
        refusals: Mutex::default(),
        crowded: Mutex::default(),
        doorway: Doorway::new(Arc::clone(&operators)),
        admitted: Room::new(operators.control_connections()),
        audit: options.state_dir.join(DRIVERS_DIR),
    });
    let listener = bind(socket, operators.socket()).await?;
    let started = match start(options, drivers).await {
        Ok(started) => started,
        Err(error) => {
            let _ = fs::remove_file(socket);
            return Err(error);
        }
    };
    let handle = started.handle.clone();
    let server = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    tokio::spawn(connection(stream, handle.clone(), Arc::clone(&gate)));
                }
                Err(error) => {
                    warn!("cannot accept a connection: {error}");
                    sleep(ACCEPT_PAUSE).await;
                }
            }
        }
    });
    let mut service = Service {
        handle: started.handle,
        warnings: started.warnings,
        daemon: started.task,
        server,
        socket: socket.to_path_buf(),
        api: None,
        api_socket: None,
    };
    if let Some(api_socket) = api_socket {
        match launch_api(service.handle.clone(), api_socket, &operators).await {
            Ok(api) => {
                service.api = Some(api);
                service.api_socket = Some(api_socket.to_path_buf());
            }
            Err(error) => {
                let _ = service.stop().await;
                return Err(error);
            }
        }
    }
    Ok(service)
}

async fn send(writer: &mut OwnedWriteHalf, line: String) -> bool {
    writer
        .write_all(format!("{line}\n").as_bytes())
        .await
        .is_ok()
}

fn closed(handle: &Handle, observed: &str, again: &str) -> RpcError {
    if handle.is_stopped() {
        return RpcError::new(INTERNAL_ERROR, "the daemon stopped");
    }
    RpcError::new(
        OBSERVER_BEHIND,
        format!(
            "{observed} was closed because it fell behind; the work goes on, follow it again with: {again}"
        ),
    )
}

async fn watch(writer: &mut OwnedWriteHalf, handle: &Handle, request: Request) -> bool {
    let mut events = match handle.watch().await {
        Ok(events) => events,
        Err(error) => {
            return send(writer, Response::error(json!(request.id), error).to_line()).await;
        }
    };
    while let Some(event) = events.recv().await {
        if !send(writer, event.to_line()).await {
            return false;
        }
    }
    if handle.is_stopped() {
        return false;
    }
    let error = closed(handle, "this observer of every job", "grusmi job watch");
    send(writer, Response::error(json!(request.id), error).to_line()).await
}

async fn answer(
    writer: &mut OwnedWriteHalf,
    handle: &Handle,
    peer: &Client,
    request: Request,
) -> bool {
    if request.call.needs_identity() {
        let response = match handle.registry(peer.clone(), request.call).await {
            Ok(value) => Response::result(request.id, value),
            Err(error) => Response::error(json!(request.id), error),
        };
        return send(writer, response.to_line()).await;
    }
    if request.call == Call::Watch {
        return watch(writer, handle, request).await;
    }
    let Call::Attach { job } = request.call else {
        let response = match handle.call(request.call).await {
            Ok(value) => Response::result(request.id, value),
            Err(error) => Response::error(json!(request.id), error),
        };
        return send(writer, response.to_line()).await;
    };
    let mut attached = match handle.attach(job).await {
        Ok(attached) => attached,
        Err(error) => {
            return send(writer, Response::error(json!(request.id), error).to_line()).await;
        }
    };
    loop {
        let response = match attached.next().await {
            Next::Event(event) => {
                let placed = PlacedEvent::new(event, &attached.line_table);
                if !send(writer, placed.to_line()).await {
                    return false;
                }
                continue;
            }
            Next::Finished(summary) => Response::result(request.id, json!(summary)),
            Next::Stopped => {
                let observed = format!("this observer of job {}", job.0);
                let again = format!("grusmi job watch {}", job.0);
                Response::error(json!(request.id), closed(handle, &observed, &again))
            }
        };
        return send(writer, response.to_line()).await;
    }
}

struct Gate {
    operators: Arc<Operators>,
    refusals: Mutex<Refusals>,
    crowded: Mutex<Refusals>,
    doorway: Doorway,
    admitted: Room,
    audit: PathBuf,
}

impl Gate {
    fn crowd_error(&self, uid: u32) -> RpcError {
        if note_refusal(&self.crowded, uid) {
            warn!(uid, "too many control connections");
        }
        rejected(format!("uid {uid} has too many connections open"))
    }

    fn client(&self, stream: &UnixStream, uid: u32) -> Result<Client, RpcError> {
        if self.operators.admits(uid) {
            return peer_client(stream)
                .map_err(|reason| rejected(format!("cannot identify the client: {reason}")));
        }
        self.note(uid);
        Err(RpcError::new(
            NOT_OPERATOR,
            format!(
                "uid {uid} is not an operator of this grusmid, so it cannot approve, install or control jobs"
            ),
        ))
    }

    fn note(&self, uid: u32) {
        if !note_refusal(&self.refusals, uid) {
            return;
        }
        warn!(uid, "refused a control connection");
        let line = AuditLine {
            ts_ms: wall_ms(),
            event: "refused".to_owned(),
            channel: Some(Channel::Grusmi),
            client: Some(Client { uid, exe: None }),
            kind: None,
            name: None,
            digest: String::new(),
            request: None,
            taint: Vec::new(),
        };
        if let Err(error) = append_audit(&self.audit, &line) {
            warn!("{error}");
        }
    }
}

fn rejected(reason: String) -> RpcError {
    RpcError::new(REJECTED, reason)
}

struct Admitted {
    stream: UnixStream,
    peer: Client,
    _seat: Seat,
}

async fn admit(mut stream: UnixStream, gate: Arc<Gate>) -> Option<Admitted> {
    let uid = stream.peer_cred().ok()?.uid();
    let decided = match gate.doorway.enter(uid) {
        None => Err(gate.crowd_error(uid)),
        Some(_waiting) => {
            let asked = Arc::clone(&gate);
            let (decided, returned) = spawn_blocking(move || (asked.client(&stream, uid), stream))
                .await
                .ok()?;
            stream = returned;
            decided
        }
    };
    let seated = decided.and_then(|peer| {
        let seat = gate.admitted.take(uid);
        seat.map(|seat| (peer, seat))
            .ok_or_else(|| gate.crowd_error(uid))
    });
    match seated {
        Ok((peer, seat)) => Some(Admitted {
            stream,
            peer,
            _seat: seat,
        }),
        Err(error) => {
            let refusal = Response::error(Value::Null, error);
            let _ = stream
                .write_all(format!("{}\n", refusal.to_line()).as_bytes())
                .await;
            None
        }
    }
}

enum Line {
    Whole(String),
    TooLong,
    Ended,
}

async fn next_line(reader: &mut BufReader<OwnedReadHalf>) -> Line {
    let mut bytes = Vec::new();
    let mut bounded = reader.take(REQUEST_BYTES as u64 + 1);
    match bounded.read_until(b'\n', &mut bytes).await {
        Ok(0) | Err(_) => Line::Ended,
        Ok(_) if bytes.len() > REQUEST_BYTES => Line::TooLong,
        Ok(_) => String::from_utf8(bytes).map_or(Line::Ended, Line::Whole),
    }
}

async fn connection(stream: UnixStream, handle: Handle, gate: Arc<Gate>) {
    let Some(Admitted {
        stream,
        peer,
        _seat,
    }) = admit(stream, gate).await
    else {
        return;
    };
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    loop {
        let request = match next_line(&mut reader).await {
            Line::Whole(line) if line.trim().is_empty() => continue,
            Line::Whole(line) => Request::parse(&line),
            Line::TooLong => {
                let reason = format!("a request takes at most {REQUEST_BYTES} bytes");
                let error = RpcError::new(INVALID_REQUEST, reason);
                send(&mut writer, Response::error(Value::Null, error).to_line()).await;
                return;
            }
            Line::Ended => return,
        };
        let proceed = match request {
            Ok(request) => answer(&mut writer, &handle, &peer, request).await,
            Err(response) => send(&mut writer, response.to_line()).await,
        };
        if !proceed {
            return;
        }
    }
}
