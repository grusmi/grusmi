use std::io;
use std::num::NonZeroU32;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};

use grusmi_abi::control::{Client, JobEvent, JobStatus, JobSummary};
use grusmi_abi::review::AgentTerms;
use grusmi_abi::{
    ActionOutcome, Block, BlockCause, Confidentiality, Item, JobBlock, JobId, SYS_REQUEST_HUMAN,
    Schema,
};
use grusmi_proto::v1::kernel_server::{Kernel, KernelServer};
use grusmi_proto::v1::{self, job_event::Event};
use grusmi_proto::v1::{
    CancelReply, CancelRequest, DescribeReply, DescribeRequest, EventsRequest, JobFinished,
    JobResult, JobState, LaunchReply, LaunchRequest, Permission, ProgramInput, StatusReply,
    StatusRequest, WaitRequest,
};
use grusmi_proto::{MAX_MESSAGE_BYTES, Message};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream;
use tokio::sync::mpsc::Receiver;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::sleep;
use tokio_stream::wrappers::UnixListenerStream;
use tokio_stream::{Stream, StreamExt};
use tonic::transport::Server;
use tonic::transport::server::Connected;
use tonic::{Request, Response, Status};
use tower::layer::layer_fn;
use tracing::warn;

use crate::arrivals::Arrivals;
use crate::daemon::{ApiError, Arguments, Described, Handle, Launch};
use crate::observers::{Attached, Next, Observed};
use crate::operators::{Operators, Refusals, note_refusal};
use crate::peer::peer_client;
use crate::room::{Room, Seat, Turns};
use crate::server::{ACCEPT_PAUSE, bind};

const EVENT_FAILURE_BYTES: usize = 4 * 1024;
const CONFIDENTIAL_FAILURE: &str = "the reason is confidential; wait for the job to read it";
const CONNECTION_STREAMS: u32 = 256;
const CONNECTION_WINDOW: u32 = 256 * 1024;
const REQUESTS_READ_AT_ONCE: usize = 8;

#[derive(Clone)]
pub(crate) struct Peer {
    pub(crate) uid: u32,
    client: Result<Client, String>,
}

struct Connection {
    stream: UnixStream,
    peer: Peer,
    _seat: Seat,
}

struct Door {
    room: Room,
    refusals: Mutex<Refusals>,
}

impl Door {
    async fn admit(&self, stream: UnixStream) -> Option<Connection> {
        let uid = stream.peer_cred().ok()?.uid();
        let Some(seat) = self.room.take(uid) else {
            if note_refusal(&self.refusals, uid) {
                warn!(uid, "too many api connections");
            }
            return None;
        };
        let identified = spawn_blocking(move || (peer_client(&stream), stream)).await;
        let (client, stream) = identified.ok()?;
        Some(Connection {
            stream,
            peer: Peer { uid, client },
            _seat: seat,
        })
    }
}

impl Connected for Connection {
    type ConnectInfo = Peer;

    fn connect_info(&self) -> Peer {
        self.peer.clone()
    }
}

impl AsyncRead for Connection {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

fn caller<T>(request: &Request<T>) -> Result<Client, Status> {
    match request.extensions().get::<Peer>() {
        Some(Peer { client, .. }) => client.clone().map_err(|error| {
            Status::permission_denied(format!("cannot identify the client: {error}"))
        }),
        None => Err(Status::internal(
            "the connection carries no peer information",
        )),
    }
}

fn status_of(error: ApiError) -> Status {
    match error {
        ApiError::NotFound(message) => Status::not_found(message),
        ApiError::PermissionDenied(message) => Status::permission_denied(message),
        ApiError::FailedPrecondition(message) => Status::failed_precondition(message),
        ApiError::InvalidArgument(message) => Status::invalid_argument(message),
        ApiError::AlreadyExists(message) => Status::already_exists(message),
        ApiError::Internal(message) => Status::internal(message),
        ApiError::Unavailable(message) => Status::unavailable(message),
    }
}

fn numbered(job: u64) -> Result<JobId, Status> {
    if job == 0 {
        return Err(Status::invalid_argument("a job number is 1 or more"));
    }
    Ok(JobId(job))
}

pub fn describe_reply(described: &Described) -> DescribeReply {
    let Described { executable, review } = described;
    DescribeReply {
        program: executable.name.clone(),
        digest: executable.digest(),
        can: executable.can_text(),
        inputs: executable
            .inputs
            .iter()
            .map(|input| ProgramInput {
                name: input.name.clone(),
                description: input.description.clone(),
                schema_json: schema_json(&input.schema),
                public: input.public,
            })
            .collect(),
        output_schema_json: schema_json(&executable.output),
        permissions: executable
            .permissions()
            .into_iter()
            .map(|permission| Permission {
                can: permission.can,
                lines: permission.lines,
                repeats: permission.repeats,
            })
            .collect(),
        actions: review
            .actions
            .iter()
            .map(|action| v1::Action {
                class: action.class_label().to_owned(),
                can: action.can.clone(),
                destinations: action.destinations.clone(),
                lines: action.lines.clone(),
                repeats: review.repeated(&action.lines),
            })
            .collect(),
        flows: review
            .flows
            .iter()
            .map(|flow| v1::DataFlow {
                source: flow.source.clone(),
                destination: flow.destination.clone(),
                confidential: flow.confidential,
                untrusted: flow.untrusted,
                shares: flow.shares.clone(),
                lines: flow.lines.clone(),
                repeats: review.repeated(&flow.lines),
            })
            .collect(),
        models: review
            .models
            .iter()
            .map(|model| v1::ModelStep {
                line: model.line,
                tools: model.tools.clone(),
                can_send: model.can_send,
                repeats: !review.repeated(&[model.line]).is_empty(),
                agent: model.agent.as_ref().map(agent_message),
            })
            .collect(),
        sending: review
            .sending
            .iter()
            .map(|sending| v1::Sending {
                line: sending.line,
                to: sending.to.clone(),
                most: sending.most.get(),
            })
            .collect(),
        unused_shares: review.unused_shares.clone(),
    }
}

fn agent_message(terms: &AgentTerms) -> v1::Agent {
    v1::Agent {
        resources: terms
            .resources
            .iter()
            .map(|resource| v1::Resource {
                place: resource.place.clone(),
                modes: resource.modes.clone(),
                destinations: resource.destinations.clone(),
            })
            .collect(),
        actions: terms.limits.actions.map(NonZeroU32::get),
        minutes: terms.limits.minutes.map(NonZeroU32::get),
        messages: terms.limits.messages.map(NonZeroU32::get),
        sends_to: terms.sends_to.clone(),
    }
}

fn schema_json(schema: &Schema) -> String {
    Value::from(schema.clone()).to_string()
}

fn state_of(status: Option<JobStatus>) -> JobState {
    match status {
        None => JobState::Running,
        Some(JobStatus::Done) => JobState::Done,
        Some(JobStatus::Failed) => JobState::Failed,
        Some(JobStatus::Killed) => JobState::Killed,
        Some(JobStatus::Lost) => JobState::Lost,
    }
}

fn block_message(block: Block) -> v1::Block {
    let cause = match block.cause {
        BlockCause::Scope => v1::BlockCause::Scope,
        BlockCause::Leak => v1::BlockCause::Leak,
        BlockCause::Policy => v1::BlockCause::Policy,
        BlockCause::Grant => v1::BlockCause::Grant,
    };
    v1::Block {
        operation: block.op,
        target: block.target,
        cause: cause.into(),
    }
}

fn block_messages(blocks: Vec<JobBlock>) -> Vec<v1::Block> {
    blocks
        .into_iter()
        .map(|blocked| block_message(blocked.block))
        .collect()
}

fn result_message(summary: JobSummary) -> JobResult {
    let state = state_of(Some(summary.status));
    let (output_json, failure) = if state == JobState::Done {
        let value = summary
            .value
            .unwrap_or_else(|| Value::from(summary.output.unwrap_or_default()));
        (value.to_string(), String::new())
    } else {
        (String::new(), summary.failure.unwrap_or_default())
    };
    JobResult {
        job: summary.job.0,
        state: state.into(),
        output_json,
        failure,
        blocked: block_messages(summary.blocked),
    }
}

fn fitting(result: JobResult) -> Result<JobResult, Status> {
    let size = result.encoded_len();
    if size <= MAX_MESSAGE_BYTES {
        return Ok(result);
    }
    Err(Status::resource_exhausted(format!(
        "the result of job {} takes {size} bytes and a message carries at most {MAX_MESSAGE_BYTES}",
        result.job
    )))
}

fn shortened(mut failure: String) -> String {
    if failure.len() > EVENT_FAILURE_BYTES {
        failure.truncate(failure.floor_char_boundary(EVENT_FAILURE_BYTES));
        failure.push('…');
    }
    failure
}

fn without_secrets(observed: Observed) -> Option<Observed> {
    match observed {
        Observed::Event(event) if event.confidentiality() == Confidentiality::Public => {
            Some(Observed::Event(event))
        }
        Observed::Event(event) => hidden_event(event).map(Observed::Event),
        Observed::Finished(summary) => Some(Observed::Finished(Box::new(hidden_summary(*summary)))),
    }
}

fn hidden_event(mut event: JobEvent) -> Option<JobEvent> {
    match &mut event {
        JobEvent::InstructionStarted { .. }
        | JobEvent::ToolStarted { .. }
        | JobEvent::ToolFinished { .. }
        | JobEvent::Migrated { .. }
        | JobEvent::LoopAdvanced { .. } => {}
        JobEvent::InstructionEnded { excerpt, .. } => excerpt.clear(),
        JobEvent::ScopeDenied { target, .. }
        | JobEvent::ActionStarted { target, .. }
        | JobEvent::ActionEnded { target, .. } => target.clear(),
        JobEvent::Blocked { block, .. } => block.target.clear(),
        JobEvent::Question { question, .. } => SYS_REQUEST_HUMAN.clone_into(question),
        JobEvent::Approval {
            request, operation, ..
        } => operation.clone_into(request),
        _ => return None,
    }
    Some(event)
}

fn hidden_summary(mut summary: JobSummary) -> JobSummary {
    for blocked in &mut summary.blocked {
        if blocked.confidentiality == Confidentiality::Confidential {
            blocked.block.target.clear();
        }
    }
    if summary.confidential_failure
        && let Some(failure) = &mut summary.failure
    {
        CONFIDENTIAL_FAILURE.clone_into(failure);
    }
    summary
}

fn client_event(observed: Observed) -> Option<Event> {
    match without_secrets(observed)? {
        Observed::Event(event) => kind_of(event),
        Observed::Finished(summary) => Some(Event::Finished(JobFinished {
            state: state_of(Some(summary.status)).into(),
            failure: shortened(summary.failure.unwrap_or_default()),
            blocked: block_messages(summary.blocked),
        })),
    }
}

fn kind_of(event: JobEvent) -> Option<Event> {
    Some(match event {
        JobEvent::InstructionStarted {
            line, text, item, ..
        } => Event::InstructionStarted(v1::InstructionStarted {
            line,
            text,
            item: item.map(item_message),
        }),
        JobEvent::LoopAdvanced {
            line,
            text,
            done,
            total,
            ..
        } => Event::LoopAdvanced(v1::LoopAdvanced {
            line,
            text,
            done,
            total,
        }),
        JobEvent::InstructionEnded {
            line,
            ok,
            core,
            elapsed_ms,
            cost_micros,
            excerpt,
            item,
            ..
        } => Event::InstructionEnded(v1::InstructionEnded {
            line,
            ok,
            core: core.map(|core| core.0).unwrap_or_default(),
            elapsed_ms,
            cost_micros,
            excerpt,
            item: item.map(item_message),
        }),
        JobEvent::ToolStarted { tool, .. } => Event::ToolStarted(v1::ToolStarted {
            tool,
            ..v1::ToolStarted::default()
        }),
        JobEvent::ToolFinished { tool, .. } => Event::ToolFinished(v1::ToolFinished {
            tool,
            ..v1::ToolFinished::default()
        }),
        JobEvent::ActionStarted {
            line,
            op,
            target,
            left,
            item,
            ..
        } => Event::ToolStarted(v1::ToolStarted {
            tool: op,
            line,
            target,
            actions_left: left,
            item: item.map(item_message),
        }),
        JobEvent::ActionEnded {
            line,
            op,
            target,
            outcome,
            left,
            item,
            ..
        } => Event::ToolFinished(v1::ToolFinished {
            tool: op,
            line,
            target,
            actions_left: left,
            outcome: outcome_of(outcome).into(),
            item: item.map(item_message),
        }),
        JobEvent::ScopeDenied {
            line,
            op,
            target,
            item,
            ..
        } => {
            let cause = BlockCause::Scope;
            blocked_event(line, Block { op, target, cause }, item)
        }
        JobEvent::Blocked {
            line, block, item, ..
        } => blocked_event(line, block, item),
        JobEvent::Migrated {
            line,
            from,
            to,
            item,
            ..
        } => Event::Migrated(v1::Migrated {
            line,
            from: from.0,
            to: to.0,
            item: item.map(item_message),
        }),
        JobEvent::Question { question, item, .. } => Event::Waiting(v1::Waiting {
            request: question,
            approval: false,
            item: item.map(item_message),
        }),
        JobEvent::Approval { request, item, .. } => Event::Waiting(v1::Waiting {
            request,
            approval: true,
            item: item.map(item_message),
        }),
        JobEvent::TurnStarted { .. }
        | JobEvent::Resolved { .. }
        | JobEvent::Told { .. }
        | JobEvent::ServerStartedAgain { .. } => {
            return None;
        }
    })
}

fn item_message(item: Item) -> v1::Item {
    v1::Item {
        number: item.number,
        total: item.total,
    }
}

fn outcome_of(outcome: ActionOutcome) -> v1::ActionOutcome {
    match outcome {
        ActionOutcome::Done => v1::ActionOutcome::Done,
        ActionOutcome::Refused => v1::ActionOutcome::Refused,
        ActionOutcome::Blocked => v1::ActionOutcome::Blocked,
    }
}

fn blocked_event(line: Option<u32>, block: Block, item: Option<Item>) -> Event {
    Event::Blocked(v1::Blocked {
        line,
        block: Some(block_message(block)),
        item: item.map(item_message),
    })
}

enum Source {
    Job(Attached),
    Client(Receiver<Observed>),
}

impl Source {
    fn poll_next(&mut self, context: &mut Context<'_>) -> Poll<Next> {
        match self {
            Source::Job(attached) => attached.poll_next(context),
            Source::Client(observed) => observed.poll_recv(context).map(Next::from),
        }
    }
}

struct EventStream {
    handle: Handle,
    source: Source,
    over: bool,
    _seat: Seat,
}

impl EventStream {
    fn stopped(&self) -> Status {
        if self.handle.is_stopped() {
            Status::unavailable("the daemon stopped")
        } else {
            Status::resource_exhausted("the client reads too slowly; subscribe again")
        }
    }
}

fn event_message(job: u64, event: Event) -> v1::JobEvent {
    v1::JobEvent {
        job,
        event: Some(event),
    }
}

impl Stream for EventStream {
    type Item = Result<v1::JobEvent, Status>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.over {
            return Poll::Ready(None);
        }
        loop {
            let observed = match ready!(self.source.poll_next(context)) {
                Next::Event(event) => Observed::Event(event),
                Next::Finished(summary) => {
                    self.over = matches!(self.source, Source::Job(_));
                    Observed::Finished(summary)
                }
                Next::Stopped => {
                    self.over = true;
                    return Poll::Ready(Some(Err(self.stopped())));
                }
            };
            let job = match &observed {
                Observed::Event(event) => event.job(),
                Observed::Finished(summary) => summary.job,
            };
            if let Some(event) = client_event(observed) {
                return Poll::Ready(Some(Ok(event_message(job.0, event))));
            }
        }
    }
}

struct KernelService {
    handle: Handle,
    streams: Room,
}

#[tonic::async_trait]
impl Kernel for KernelService {
    type EventsStream = Pin<Box<dyn Stream<Item = Result<v1::JobEvent, Status>> + Send>>;

    async fn events(
        &self,
        request: Request<EventsRequest>,
    ) -> Result<Response<Self::EventsStream>, Status> {
        let client = caller(&request)?;
        let job = request.into_inner().job;
        let seat = self.streams.take(client.uid).ok_or_else(|| {
            Status::resource_exhausted(format!(
                "uid {} has too many event streams open",
                client.uid
            ))
        })?;
        let source = match job {
            Some(job) => {
                let observed = self.handle.observe(client, numbered(job)?).await;
                Source::Job(observed.map_err(status_of)?)
            }
            None => Source::Client(self.handle.subscribe(client).await.map_err(status_of)?),
        };
        let subscribed = event_message(
            job.unwrap_or_default(),
            Event::Subscribed(v1::Subscribed {}),
        );
        let events = EventStream {
            handle: self.handle.clone(),
            source,
            over: false,
            _seat: seat,
        };
        let stream = tokio_stream::once(Ok(subscribed)).chain(events);
        Ok(Response::new(Box::pin(stream)))
    }

    async fn describe(
        &self,
        request: Request<DescribeRequest>,
    ) -> Result<Response<DescribeReply>, Status> {
        let client = caller(&request)?;
        let program = request.into_inner().program;
        let described = self
            .handle
            .describe(client, program)
            .await
            .map_err(status_of)?;
        Ok(Response::new(describe_reply(&described)))
    }

    async fn run(&self, request: Request<LaunchRequest>) -> Result<Response<JobResult>, Status> {
        let client = caller(&request)?;
        let job = self.start(&client, request.into_inner()).await?;
        self.result(client, job).await.map(Response::new)
    }

    async fn launch(
        &self,
        request: Request<LaunchRequest>,
    ) -> Result<Response<LaunchReply>, Status> {
        let client = caller(&request)?;
        let job = self.start(&client, request.into_inner()).await?;
        Ok(Response::new(LaunchReply { job: job.0 }))
    }

    async fn wait(&self, request: Request<WaitRequest>) -> Result<Response<JobResult>, Status> {
        let client = caller(&request)?;
        let job = numbered(request.into_inner().job)?;
        self.result(client, job).await.map(Response::new)
    }

    async fn cancel(
        &self,
        request: Request<CancelRequest>,
    ) -> Result<Response<CancelReply>, Status> {
        let client = caller(&request)?;
        let job = numbered(request.into_inner().job)?;
        self.handle.cancel(client, job).await.map_err(status_of)?;
        Ok(Response::new(CancelReply {}))
    }

    async fn status(
        &self,
        request: Request<StatusRequest>,
    ) -> Result<Response<StatusReply>, Status> {
        let client = caller(&request)?;
        let job = numbered(request.into_inner().job)?;
        let standing = self.handle.status(client, job).await.map_err(status_of)?;
        Ok(Response::new(StatusReply {
            job: job.0,
            state: state_of(standing.status).into(),
            program: standing.program,
            digest: standing.digest,
            terminal: standing.status.is_some(),
        }))
    }
}

impl KernelService {
    async fn start(&self, client: &Client, request: LaunchRequest) -> Result<JobId, Status> {
        let launch = Launch {
            program: request.program,
            digest: request.digest,
            arguments: Arguments::Json(request.arguments_json.into_iter().collect()),
            request_id: request.request_id,
            public: request.public,
            confidential: request.confidential,
        };
        self.handle
            .launch(client.clone(), launch)
            .await
            .map_err(status_of)
    }

    async fn result(&self, client: Client, job: JobId) -> Result<JobResult, Status> {
        let ended = self.handle.wait(client, job).await.map_err(status_of)?;
        let summary = ended
            .await
            .map_err(|_| Status::unavailable("the daemon stopped"))?;
        fitting(result_message(summary))
    }
}

pub async fn launch_api(
    handle: Handle,
    socket: &Path,
    operators: &Operators,
) -> Result<JoinHandle<()>, String> {
    let listener = bind(socket, operators.api_socket()).await?;
    let door = Arc::new(Door {
        room: Room::new(operators.api_connections()),
        refusals: Mutex::default(),
    });
    let incoming = UnixListenerStream::new(listener)
        .then(move |accepted| {
            let door = Arc::clone(&door);
            async move {
                match accepted {
                    Ok(stream) => door.admit(stream).await,
                    Err(error) => {
                        warn!("cannot accept an api connection: {error}");
                        sleep(ACCEPT_PAUSE).await;
                        None
                    }
                }
            }
        })
        .filter_map(|admitted| admitted.map(Ok::<_, io::Error>));
    let (calls, turns) = (
        Room::new(operators.api_calls()),
        Turns::new(REQUESTS_READ_AT_ONCE),
    );
    let service = KernelServer::new(KernelService {
        handle,
        streams: Room::new(operators.api_streams()),
    })
    .max_decoding_message_size(MAX_MESSAGE_BYTES)
    .max_encoding_message_size(MAX_MESSAGE_BYTES);
    let server = Server::builder()
        .max_concurrent_streams(CONNECTION_STREAMS)
        .initial_connection_window_size(CONNECTION_WINDOW)
        .layer(layer_fn(move |inner| Arrivals {
            inner,
            calls: calls.clone(),
            turns: turns.clone(),
        }))
        .add_service(service);
    Ok(tokio::spawn(async move {
        if let Err(error) = server.serve_with_incoming(incoming).await {
            warn!("the api server stopped: {error}");
        }
    }))
}
