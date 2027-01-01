use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand};
use grusmi_abi::control::Call;
use grusmi_abi::join_with;
use grusmi_abi::session::{
    BrowserAnswer, REDIRECT_PORTS, SessionBegun, SessionEnded, SessionGranted, SessionKept,
    SessionLook, SessionOffer, SessionRow, Wanted, never_started, start_command,
};
use serde_json::json;
use tokio::time::{Instant, sleep};

use crate::callback::Door;
use crate::client::Client;
use crate::context::Context;
use crate::draft::readable;
use crate::error::{ErrorCode, Failure};
use crate::install::quoted;
use crate::live::printable;
use crate::output::{print_text, print_value};
use crate::prompt::Typed;
use crate::render::table;
use crate::{decode, request};

const TIME_TO_SIGN_IN: Duration = Duration::from_secs(10 * 60);
const TICK: Duration = Duration::from_millis(100);
const MOST_PLACES: usize = 3;
const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

#[derive(Debug, Args)]
pub struct NewSession {
    #[arg(help = "Name of the session, which a node writes in `session`")]
    pub name: String,
    #[arg(
        long,
        value_name = "URL",
        help = "Address of the server; needed only the first time"
    )]
    pub mcp: Option<String>,
    #[arg(
        long = "scope",
        value_name = "SCOPE",
        value_delimiter = ',',
        conflicts_with = "add_scopes",
        help = "Ask for exactly this permission; repeat it or separate with commas. Without it, those of the last time or those the server asks for"
    )]
    pub scopes: Vec<String>,
    #[arg(
        long = "add-scope",
        value_name = "SCOPE",
        value_delimiter = ',',
        help = "Ask for this permission too, with those of the last time"
    )]
    pub add_scopes: Vec<String>,
    #[arg(
        long,
        value_name = "ID",
        help = "Id of your own app in that service; without it, the public page of Grusmi"
    )]
    pub client: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        help = "Secret of daemon.toml with the secret of your own app"
    )]
    pub client_secret: Option<String>,
    #[arg(
        long,
        value_name = "RULE",
        help = "Address of your own network that signing in may use, as in tools.lan:8443/private"
    )]
    pub network: Vec<String>,
    #[arg(
        long,
        value_name = "FILE",
        help = "Certificate authority of the server, if it has its own"
    )]
    pub ca_file: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    #[command(about = "Sign in to a server with your browser; only a person can, in a terminal")]
    Start(Box<NewSession>),
    #[command(about = "List the sessions with their account and state")]
    List,
    #[command(about = "Show the account, permissions and nodes of a session")]
    Show {
        #[arg(help = "Session name")]
        name: String,
    },
    #[command(about = "Renew a session now; only a person can, in a terminal")]
    Renew {
        #[arg(help = "Session name")]
        name: String,
    },
    #[command(about = "Close a session in its server and forget its keys")]
    End {
        #[arg(help = "Session name")]
        name: String,
    },
}

impl SessionCommand {
    pub(crate) fn check(&self, interactive: bool) -> Result<(), Failure> {
        let (action, command) = match self {
            SessionCommand::Start(new) => ("signs in to a server", new.command()),
            SessionCommand::Renew { name } => {
                ("renews a session", format!("grusmi session renew {name}"))
            }
            _ => return Ok(()),
        };
        if interactive {
            return Ok(());
        }
        Err(Failure::new(
            ErrorCode::PendingApproval,
            format!("only a person {action}, in a terminal"),
        )
        .with_hint(format!("a person can run: {command}")))
    }
}

impl NewSession {
    fn options(&self) -> Vec<String> {
        let ca_file = self.ca_file.as_ref().map(|path| path.display().to_string());
        let given = [
            ("--mcp", self.mcp.iter().collect::<Vec<_>>()),
            ("--scope", self.scopes.iter().collect()),
            ("--add-scope", self.add_scopes.iter().collect()),
            ("--client", self.client.iter().collect()),
            ("--client-secret", self.client_secret.iter().collect()),
            ("--network", self.network.iter().collect()),
            ("--ca-file", ca_file.iter().collect()),
        ];
        given
            .into_iter()
            .flat_map(|(option, values)| {
                let values = values.into_iter();
                values.map(move |value| format!("{option} {}", quoted(value)))
            })
            .collect()
    }

    fn command(&self) -> String {
        let words = [vec![start_command(&self.name)], self.options()].concat();
        words.join(" ")
    }

    fn wanted(self) -> Result<Wanted, Failure> {
        let ca_file = self.ca_file.as_ref().map(readable).transpose()?;
        Ok(Wanted {
            name: self.name,
            url: self.mcp,
            network: self.network,
            ca_file,
            client: self.client,
            client_secret: self.client_secret,
            scopes: self.scopes,
            add_scopes: self.add_scopes,
        })
    }
}

fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

fn span(seconds: u64) -> String {
    let (count, unit) = match seconds {
        0..MINUTE => return "less than a minute".to_owned(),
        MINUTE..HOUR => (seconds / MINUTE, "minute"),
        HOUR..DAY => (seconds / HOUR, "hour"),
        _ => (seconds / DAY, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}

fn ago(then_ms: u64, now_ms: u64) -> String {
    format!("{} ago", span(now_ms.saturating_sub(then_ms) / 1_000))
}

fn not_done(what: &str) -> Failure {
    Failure::new(
        ErrorCode::PendingApproval,
        format!("{what}: you did not accept it"),
    )
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest).to_owned()
}

fn permissions(scopes: &[String]) -> String {
    match scopes {
        [] => "the server names none".to_owned(),
        [one] => format!("{one} (the server does not say what it covers)"),
        several => format!(
            "{} (the server does not say what they cover)",
            join_with(several, "and")
        ),
    }
}

fn client_told(client: &str, secret: Option<&str>) -> String {
    let secret = secret.map(|name| format!(" with the secret `{name}`"));
    format!("{client}{}", secret.unwrap_or_default())
}

pub fn offer_text(offer: &SessionOffer) -> String {
    let mut lines = vec![
        format!("{} asks you to sign in", host_of(&offer.url)),
        format!("  sign in at:   {}", offer.sign_in_at),
        format!("  keys from:    {}", offer.keys_from),
    ];
    let issuer = host_of(&offer.issuer);
    if issuer != offer.sign_in_at {
        lines.push(format!("  issuer:       {issuer}"));
    }
    lines.push(format!("  permissions:  {}", permissions(&offer.scopes)));
    let client = client_told(&offer.client, offer.client_secret.as_deref());
    lines.push(format!("  as client:    {client}"));
    if !offer.changes.is_empty() {
        lines.push("changes since the last time:".to_owned());
        lines.extend(offer.changes.iter().map(|change| format!("  {change}")));
    }
    lines.extend(offer.notes.iter().map(|note| format!("note: {note}")));
    let lines: Vec<String> = lines.iter().map(|line| printable(line)).collect();
    lines.join("\n")
}

pub fn granted_text(granted: &SessionGranted) -> String {
    let signed_in = &granted.signed_in;
    let mut lines = vec![
        format!("signed in as {}", signed_in.account),
        format!("  permissions:  {}", signed_in.permissions()),
    ];
    if !granted.missing.is_empty() {
        lines.push(format!(
            "  you asked for {} and the server did not give it",
            join_with(&granted.missing, "and")
        ));
    }
    lines.extend(granted.changes.iter().map(|change| format!("  {change}")));
    if !granted.renews {
        lines.push(
            "  the server gave no way to renew it: when its time ends, you sign in again"
                .to_owned(),
        );
    }
    let lines: Vec<String> = lines.iter().map(|line| printable(line)).collect();
    lines.join("\n")
}

fn state_of(row: &SessionRow) -> &'static str {
    if row.problem.is_some() {
        "ended"
    } else {
        "open"
    }
}

fn nodes_of(row: &SessionRow) -> String {
    match row.nodes.as_slice() {
        [] => "-".to_owned(),
        nodes => nodes.join(", "),
    }
}

fn sessions_table(rows: &[SessionRow]) -> String {
    if rows.is_empty() {
        return "no sessions".to_owned();
    }
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            vec![
                row.name.clone(),
                host_of(&row.url),
                printable(&row.signed_in.account.to_string()),
                nodes_of(row),
                state_of(row).to_owned(),
            ]
        })
        .collect();
    let mut lines = vec![table(
        &["NAME", "SERVER", "ACCOUNT", "NODES", "STATE"],
        &body,
    )];
    for row in rows {
        if let Some(problem) = &row.problem {
            lines.push(format!("{}: {}", row.name, printable(problem)));
            lines.push(format!("next: {}", start_command(&row.name)));
        }
    }
    lines.join("\n")
}

pub fn session_text(row: &SessionRow, now_ms: u64) -> String {
    let key = match row.expires_ms {
        Some(expires) if expires > now_ms => {
            format!("lasts {} more", span((expires - now_ms) / 1_000))
        }
        Some(_) => "its time passed".to_owned(),
        None => "the server gives it no end".to_owned(),
    };
    let renews = if row.renews {
        "Grusmi renews it by itself"
    } else {
        "it cannot be renewed"
    };
    let mut lines = vec![
        format!("session {} ({})", row.name, state_of(row)),
        format!("  account:      {}", row.signed_in.account),
        format!("  server:       {}", row.url),
        format!("  signed in at: {}", row.sign_in_at),
        format!("  keys from:    {}", row.keys_from),
        format!("  permissions:  {}", row.signed_in.permissions()),
        format!(
            "  as client:    {}",
            client_told(&row.client, row.client_secret.as_deref())
        ),
        format!("  nodes:        {}", nodes_of(row)),
        format!("  started:      {}", ago(row.started_ms, now_ms)),
    ];
    match &row.problem {
        Some(problem) => {
            lines.push(format!("  ended:        {problem}"));
            lines.push(format!("next: {}", start_command(&row.name)));
        }
        None => {
            lines.push(format!("  renewed:      {}", ago(row.renewed_ms, now_ms)));
            lines.push(format!("  key:          {key}; {renews}"));
        }
    }
    let lines: Vec<String> = lines.iter().map(|line| printable(line)).collect();
    lines.join("\n")
}

async fn rows(client: &mut Client) -> Result<Vec<SessionRow>, Failure> {
    decode(request(client, Call::Sessions).await?)
}

async fn row(client: &mut Client, name: &str) -> Result<SessionRow, Failure> {
    let found = rows(client).await?.into_iter().find(|row| row.name == name);
    found.ok_or_else(|| Failure::new(ErrorCode::NotFound, never_started(name)))
}

async fn offered(
    client: &mut Client,
    wanted: &Wanted,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<SessionOffer, Failure> {
    let mut accepted = Vec::new();
    loop {
        let call = Call::SessionLook {
            wanted: Box::new(wanted.clone()),
            accepted: accepted.clone(),
        };
        let (address, reason) = match decode(request(client, call).await?)? {
            SessionLook::Offer(offer) => return Ok(*offer),
            SessionLook::Leave { address, reason } => (address, reason),
        };
        if accepted.len() >= MOST_PLACES || accepted.contains(&address) {
            return Err(Failure::daemon(
                "the server sends from one address to another without end",
            ));
        }
        let question = format!("Go to {}? {}", printable(&address), printable(&reason));
        if !context.asks(&question, out)? {
            return Err(not_done("nothing was asked there"));
        }
        accepted.push(address);
    }
}

fn to_choose(offer: &SessionOffer, command: &str) -> Failure {
    let offered: Vec<String> = offer.offered.iter().map(|scope| printable(scope)).collect();
    Failure::usage(format!(
        "the server does not say which permissions it needs, and it offers: {}",
        offered.join(", ")
    ))
    .with_hint(format!(
        "choose only those you need: {command} --scope <scope>"
    ))
}

async fn answered(
    door: Door,
    begun: &SessionBegun,
    context: &mut Context<'_>,
    out: &mut impl Write,
) -> Result<String, Failure> {
    let mut doorman = door.wait_for(&begun.state);
    let deadline = Instant::now() + TIME_TO_SIGN_IN;
    let mut can_type = true;
    while Instant::now() < deadline {
        tokio::select! {
            Some(answer) = doorman.answer() => return Ok(answer),
            () = sleep(TICK) => {}
        }
        let Some(answers) = context.answers.as_mut().filter(|_| can_type) else {
            continue;
        };
        let typed = answers
            .poll()
            .map_err(|error| Failure::daemon(format!("cannot read the answer: {error}")))?;
        match typed {
            Typed::Nothing => {}
            Typed::Closed => can_type = false,
            Typed::Line(line) if line.trim().is_empty() => {}
            Typed::Line(line) => {
                if BrowserAnswer::read(&line).is_some_and(|answer| answer.state == begun.state) {
                    return Ok(line.trim().to_owned());
                }
                print_text(
                    out,
                    "that is not the answer of this sign-in: copy the whole address of the last page of the browser",
                )?;
            }
        }
    }
    Err(Failure::new(
        ErrorCode::PendingApproval,
        "nobody signed in within 10 minutes: nothing was kept",
    ))
}

fn draft_command(wanted: &Wanted, url: &str) -> String {
    let name = &wanted.name;
    let network = wanted.network.iter().map(|rule| ("--network", rule));
    let ca_file = wanted.ca_file.iter().map(|path| ("--ca-file", path));
    let more = network.chain(ca_file);
    let more: String = more
        .map(|(option, value)| format!(" {option} {}", quoted(value)))
        .collect();
    format!(
        "grusmi node draft {name} --mcp {} --session {name}{more}",
        quoted(url)
    )
}

async fn start(
    new: NewSession,
    mut context: Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    let command = new.command();
    let wanted = new.wanted()?;
    let name = wanted.name.clone();
    let mut client = Client::connect(&context.socket).await?;
    let offer = offered(&mut client, &wanted, &mut context, out).await?;
    if offer.must_choose {
        return Err(to_choose(&offer, &command));
    }
    print_text(out, &offer_text(&offer))?;
    if !context.asks("Go on?", out)? {
        return Err(not_done("nothing was done"));
    }
    let door = Door::open(&REDIRECT_PORTS).await.ok_or_else(|| {
        let ports = REDIRECT_PORTS.map(|port| port.to_string());
        Failure::daemon(format!(
            "the browser answers to one of the ports {} of this machine, and all are in use",
            join_with(&ports, "and")
        ))
        .with_hint("close what uses them and run the command again")
    })?;
    let call = Call::SessionBegin {
        name: name.clone(),
        digest: offer.digest.clone(),
        port: door.port(),
    };
    let begun: SessionBegun = decode(request(&mut client, call).await?)?;
    if let Some(answers) = context.answers.as_mut() {
        answers.discard();
    }
    print_text(
        out,
        &format!(
            "\nOpen this address in your browser, within 10 minutes:\n\n{}\n\nIf the browser is in another machine, its last page does not load: copy the address of that page and paste it here.",
            begun.url
        ),
    )?;
    let answer = answered(door, &begun, &mut context, out).await?;
    let call = Call::SessionFinish {
        name: name.clone(),
        answer,
    };
    let granted: SessionGranted = decode(request(&mut client, call).await?)?;
    print_text(out, &format!("\n{}", granted_text(&granted)))?;
    let keep = context.asks("Keep this session?", out)?;
    let call = Call::SessionKeep {
        name: name.clone(),
        digest: granted.digest,
        keep,
    };
    let answer = request(&mut client, call).await?;
    if !keep {
        let ended: SessionEnded = decode(answer)?;
        print_text(out, &closed_text(&ended))?;
        return Err(not_done("nothing was kept"));
    }
    let kept: SessionKept = decode(answer)?;
    let row = row(&mut client, &name).await?;
    let next = match (kept.waiting.first(), row.nodes.is_empty()) {
        (Some(node), _) => format!("next: grusmi node approve {node}"),
        (None, true) => format!("next: {}", draft_command(&wanted, &row.url)),
        (None, false) => format!("its nodes go on: {}", nodes_of(&row)),
    };
    print_text(out, &format!("session {name} kept\n{next}"))?;
    Ok(0)
}

fn closed_text(ended: &SessionEnded) -> String {
    match &ended.reason {
        None => "its keys were closed in the server".to_owned(),
        Some(reason) => format!("its keys are forgotten here; {}", printable(reason)),
    }
}

fn end_text(name: &str, ended: &SessionEnded) -> String {
    let mut lines = vec![format!("session {name} ended"), closed_text(ended)];
    if !ended.nodes.is_empty() {
        lines.push(format!(
            "these nodes cannot work without it: {}",
            ended.nodes.join(", ")
        ));
    }
    lines.join("\n")
}

pub(crate) async fn run(
    command: SessionCommand,
    mut context: Context<'_>,
    out: &mut impl Write,
) -> Result<u8, Failure> {
    command.check(context.interactive())?;
    match command {
        SessionCommand::Start(new) => return start(*new, context, out).await,
        SessionCommand::List => {
            let mut client = Client::connect(&context.socket).await?;
            let rows = rows(&mut client).await?;
            if context.json {
                print_value(out, json!({ "sessions": rows }))?;
            } else {
                print_text(out, &sessions_table(&rows))?;
            }
        }
        SessionCommand::Show { name } => {
            let mut client = Client::connect(&context.socket).await?;
            let row = row(&mut client, &name).await?;
            if context.json {
                print_value(out, json!({ "session": row }))?;
            } else {
                print_text(out, &session_text(&row, now_ms()))?;
            }
        }
        SessionCommand::Renew { name } => {
            let mut client = Client::connect(&context.socket).await?;
            let known = row(&mut client, &name).await?;
            let account = printable(&known.signed_in.account.to_string());
            let question = format!("Renew the session {name} of {account} now?");
            if !context.asks(&question, out)? {
                return Err(not_done("nothing was renewed"));
            }
            request(&mut client, Call::SessionRenew { name: name.clone() }).await?;
            print_text(out, &format!("session {name} renewed"))?;
        }
        SessionCommand::End { name } => {
            let mut client = Client::connect(&context.socket).await?;
            let call = Call::SessionEnd { name: name.clone() };
            let ended: SessionEnded = decode(request(&mut client, call).await?)?;
            if context.json {
                print_value(out, json!({ "name": name, "ended": ended }))?;
            } else {
                print_text(out, &end_text(&name, &ended))?;
            }
        }
    }
    Ok(0)
}
