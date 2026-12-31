use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use grusmi_abi::device::Manifest;
use grusmi_abi::{
    CoreSpec, CpuError, CpuRequest, CpuResponse, Dur, Finish, Message, Role, SYS_EXIT,
    SYS_REQUEST_HUMAN, ToolCall, Ts, Usage,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::driver::{CoreDriver, CoreStream, Driver, core_manifest, stream_of};
use crate::rng::Rng;

pub const BEHAVIOR_PREFIX: &str = "grusmi-fake-script:";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Instr {
    Tool {
        name: String,
        count: u32,
        out: u64,
    },
    AskHuman {
        out: u64,
    },
    Exit {
        out: u64,
        implicit: bool,
    },
    Answer {
        contains: String,
        result: String,
        out: u64,
    },
}

pub fn encode_behavior(instrs: &[Instr]) -> String {
    let body = serde_json::to_string(instrs).unwrap_or_else(|_| "[]".to_owned());
    format!("{BEHAVIOR_PREFIX}{body}")
}

pub fn decode_behavior(system_prompt: &str) -> Option<Vec<Instr>> {
    system_prompt
        .lines()
        .find_map(|line| line.strip_prefix(BEHAVIOR_PREFIX))
        .and_then(|body| serde_json::from_str(body).ok())
}

pub fn estimate_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4) + 4
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outage {
    pub start: Ts,
    pub end: Ts,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FakeProfile {
    pub base_latency: Dur,
    pub prefill_factor: f64,
    pub jitter: f64,
    pub failure_rate: f64,
    pub outages: Vec<Outage>,
}

impl Default for FakeProfile {
    fn default() -> Self {
        FakeProfile {
            base_latency: Dur::from_millis(300),
            prefill_factor: 20.0,
            jitter: 0.1,
            failure_rate: 0.0,
            outages: Vec::new(),
        }
    }
}

struct FakeState {
    attempts: HashMap<(u64, u64), u64>,
    cache: HashMap<u64, Ts>,
}

pub struct FakeCpu {
    spec: CoreSpec,
    profile: FakeProfile,
    seed: u64,
    state: Mutex<FakeState>,
    started: Instant,
}

fn prefixes(messages: &[Message]) -> Vec<(u64, u64)> {
    let mut hasher = DefaultHasher::new();
    let mut total = 0;
    messages
        .iter()
        .map(|message| {
            let encoded = serde_json::to_string(message).unwrap_or_default();
            encoded.hash(&mut hasher);
            total += estimate_tokens(&encoded);
            (hasher.finish(), total)
        })
        .collect()
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn turn_key(request: &CpuRequest) -> (u64, u64) {
    let job_spec = request
        .messages
        .iter()
        .take_while(|message| message.role != Role::Assistant)
        .filter_map(|message| message.text.as_deref())
        .fold(String::new(), |joined, text| joined + text + "\n");
    let instruction = request
        .messages
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .count();
    (fnv1a(job_spec.as_bytes()), instruction as u64)
}

fn exit_call(instruction: usize) -> ToolCall {
    ToolCall {
        id: format!("call-{instruction}-0"),
        name: SYS_EXIT.to_owned(),
        arguments: json!({ "result": "done" }),
    }
}

fn scripted(request: &CpuRequest) -> (Option<String>, Vec<ToolCall>, u64) {
    let behavior = request
        .messages
        .iter()
        .find(|message| message.role == Role::System)
        .and_then(|message| message.text.as_deref())
        .and_then(decode_behavior)
        .unwrap_or_default();
    let instruction = request
        .messages
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .count();
    let user = request
        .messages
        .iter()
        .find(|message| message.role == Role::User)
        .and_then(|message| message.text.as_deref())
        .unwrap_or_default();
    let answer = behavior.iter().find_map(|instr| match instr {
        Instr::Answer {
            contains,
            result,
            out,
        } if user.contains(contains.as_str()) => Some((result, *out)),
        _ => None,
    });
    if let Some((result, out)) = answer {
        let call = ToolCall {
            id: format!("call-{instruction}-0"),
            name: SYS_EXIT.to_owned(),
            arguments: json!({ "result": result }),
        };
        return (None, vec![call], out);
    }
    let script: Vec<&Instr> = behavior
        .iter()
        .filter(|instr| !matches!(instr, Instr::Answer { .. }))
        .collect();
    match script.get(instruction).copied() {
        Some(Instr::Tool { name, count, out }) => {
            let calls = (0..*count)
                .map(|index| ToolCall {
                    id: format!("call-{instruction}-{index}"),
                    name: name.clone(),
                    arguments: json!({}),
                })
                .collect();
            (None, calls, *out)
        }
        Some(Instr::AskHuman { out }) => {
            let call = ToolCall {
                id: format!("call-{instruction}-0"),
                name: SYS_REQUEST_HUMAN.to_owned(),
                arguments: json!({ "question": "May I proceed?" }),
            };
            (None, vec![call], *out)
        }
        Some(Instr::Exit {
            out,
            implicit: true,
        }) => (Some("done".to_owned()), Vec::new(), *out),
        Some(Instr::Exit {
            out,
            implicit: false,
        }) => (None, vec![exit_call(instruction)], *out),
        Some(Instr::Answer { .. }) | None => (None, vec![exit_call(instruction)], 1),
    }
}

impl FakeCpu {
    pub fn new(spec: CoreSpec, profile: FakeProfile, seed: u64) -> FakeCpu {
        FakeCpu {
            spec,
            profile,
            seed,
            state: Mutex::new(FakeState {
                attempts: HashMap::new(),
                cache: HashMap::new(),
            }),
            started: Instant::now(),
        }
    }

    pub fn respond(&self, now: Ts, request: &CpuRequest) -> (Result<CpuResponse, CpuError>, Dur) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self
            .profile
            .outages
            .iter()
            .any(|outage| outage.start <= now && now < outage.end)
        {
            return (Err(CpuError::Unavailable), self.profile.base_latency);
        }
        let turn_key = turn_key(request);
        let attempt = state.attempts.entry(turn_key).or_insert(0);
        let mut rng = Rng::derive(self.seed, &[turn_key.0, turn_key.1, *attempt]);
        *attempt += 1;
        if rng.chance(self.profile.failure_rate) {
            return (
                Err(CpuError::Transient { retry_after: None }),
                self.profile.base_latency,
            );
        }
        let prefixes = prefixes(&request.messages);
        let input = prefixes.last().map_or(0, |(_, tokens)| *tokens);
        let cached = self.spec.cache.ttl().map(|ttl| {
            let hit = prefixes
                .iter()
                .rev()
                .find(|(hash, _)| {
                    state
                        .cache
                        .get(hash)
                        .is_some_and(|seen| now.since(*seen) <= ttl)
                })
                .map_or(0, |(_, tokens)| *tokens);
            for (hash, _) in &prefixes {
                state.cache.insert(*hash, now);
            }
            hit
        });
        let (text, tool_calls, output) = scripted(request);
        let usage = Usage {
            input,
            output,
            cached_input: cached,
            cache_written: None,
        };
        let speed = self.spec.speed_tps.max(1.0);
        let seconds = usage.uncached_input() as f64 / (speed * self.profile.prefill_factor)
            + output as f64 / speed;
        let jitter = 1.0 + self.profile.jitter * (2.0 * rng.unit() - 1.0);
        let latency =
            Dur(self.profile.base_latency.0 + (seconds * 1_000.0 * jitter).round().max(0.0) as u64);
        let finish = if tool_calls.is_empty() {
            Finish::Stop
        } else {
            Finish::ToolCalls
        };
        (
            Ok(CpuResponse {
                text,
                tool_calls,
                finish,
                usage,
                echo: None,
            }),
            latency,
        )
    }
}

impl Driver for FakeCpu {
    fn describe(&self) -> Manifest {
        core_manifest("fake")
    }
}

impl CoreDriver for FakeCpu {
    fn generate(&self, request: CpuRequest) -> CoreStream {
        let now = Ts(u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX));
        stream_of(self.respond(now, &request).0)
    }
}
