use serde::{Deserialize, Serialize};

use crate::{CoreId, Input, Output, Pid, TraceEvent, Ts, TurnId};

pub const LOG_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogKind {
    #[default]
    Workload,
    Daemon,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "line", rename_all = "snake_case")]
pub enum LogLine {
    Header {
        version: u32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        run: String,
        #[serde(default)]
        kind: LogKind,
        seed: u64,
        workload: String,
    },
    Input {
        ts: Ts,
        input: Input,
    },
    Output {
        ts: Ts,
        output: Output,
    },
    Trace {
        ts: Ts,
        event: TraceEvent,
    },
    Invoked {
        ts: Ts,
        pid: Pid,
        turn: TurnId,
        core: CoreId,
        digest: u64,
    },
}

impl LogLine {
    pub fn recorded(ts: Ts, output: Output) -> LogLine {
        match output {
            Output::InvokeCpu {
                pid,
                turn,
                core,
                request,
            } => LogLine::Invoked {
                ts,
                pid,
                turn,
                core,
                digest: request.digest(),
            },
            output => LogLine::Output { ts, output },
        }
    }

    pub fn normalized(&self) -> LogLine {
        match self {
            LogLine::Output {
                ts,
                output: output @ Output::InvokeCpu { .. },
            } => LogLine::recorded(*ts, output.clone()),
            line => line.clone(),
        }
    }

    pub fn ts(&self) -> Option<Ts> {
        match self {
            LogLine::Header { .. } => None,
            LogLine::Input { ts, .. }
            | LogLine::Output { ts, .. }
            | LogLine::Trace { ts, .. }
            | LogLine::Invoked { ts, .. } => Some(*ts),
        }
    }
}

pub fn to_jsonl(log: &[LogLine]) -> String {
    let mut text = String::new();
    for line in log {
        text.push_str(&serde_json::to_string(line).unwrap_or_default());
        text.push('\n');
    }
    text
}

pub fn from_jsonl(text: &str) -> Result<Vec<LogLine>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            serde_json::from_str(line).map_err(|error| format!("line {}: {error}", index + 1))
        })
        .collect()
}
