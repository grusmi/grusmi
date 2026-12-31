mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use grusmi_abi::command::{Command, CommandOn, CommandResult, command_op};
use grusmi_abi::device::{OpClass, OpSpec};
use grusmi_abi::exe::Capability;
use grusmi_abi::review::review;
use grusmi_abi::{Executable, Step};
use grusmi_lang::{CompileError, Phrases, compile};
use support::{op, with_mode, workshop};

const PROGRAMS: u64 = 600;
const COPY_TOOLS: [&str; 3] = ["list", "read", "write"];
const MAIN: &str = "Program p
Input file: a file name

Tell the operator \"mine\"
Save {file} to mine/{file}
Send \"mine\" to me@example.com
Copy mine/, into name_1
Copy mine/, into name_3
Agent using name_1, name_3 to change, up to 9 actions:
  Look at {file}.
Decide what {file} is: a or b, into name_2
Do it with {file}, using ana/part
Think about {name_2}
";
const LINES_THAT_ACT_IN_MAIN: usize = 6;
const MACHINES: [&str; 2] = ["web-1", "web-2"];
const HOSTS: [&str; 2] = ["one.example.com", "two.example.com"];
const FOLDERS: [&str; 3] = ["one", "two", "three"];
const PEOPLE: [&str; 3] = ["ana@example.com", "bob@example.com", "eve@example.com"];

struct Chance(u64);

impl Chance {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % limit as u64).unwrap()
    }

    fn one<'a>(&mut self, words: &[&'a str]) -> &'a str {
        words[self.below(words.len())]
    }
}

#[derive(Clone, Debug)]
enum Doing {
    Think,
    Read(&'static str),
    Save(&'static str),
    Store(&'static str),
    Tell,
    Ask,
    Send(&'static str),
    Agent {
        folder: &'static str,
        changes: bool,
        to: Option<&'static str>,
        actions: usize,
    },
    AgentOnACopy {
        folder: &'static str,
        tests: bool,
        actions: usize,
    },
    Pay(&'static str),
    Restart(&'static str),
    Fetch(&'static str),
    Count,
    StoreByKind(&'static str),
    AgentOnTwoCopies {
        folders: [&'static str; 2],
        actions: usize,
    },
    AgentOnEither {
        folders: [&'static str; 2],
        actions: usize,
    },
    Together(Vec<Doing>),
    Branch(Vec<Doing>, Vec<Doing>),
    Loop {
        body: Vec<Doing>,
        messages: usize,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Much {
    times: usize,
    messages: usize,
}

type Power = BTreeMap<(String, bool), Much>;

fn some_agent(chance: &mut Chance) -> Doing {
    Doing::Agent {
        folder: chance.one(&FOLDERS),
        changes: chance.below(2) == 0,
        to: (chance.below(2) == 0).then(|| chance.one(&PEOPLE)),
        actions: 1 + chance.below(3),
    }
}

fn some_action(chance: &mut Chance) -> Doing {
    match chance.below(7) {
        0 => Doing::Save(chance.one(&FOLDERS)),
        1 => Doing::Store(chance.one(&FOLDERS)),
        2 => Doing::Tell,
        3 => Doing::Send(chance.one(&PEOPLE)),
        4 => Doing::Restart(chance.one(&MACHINES)),
        5 => some_agent(chance),
        _ => Doing::Think,
    }
}

fn some_branch(chance: &mut Chance) -> Doing {
    match some_action(chance) {
        Doing::Agent {
            folder, actions, ..
        } => Doing::Agent {
            folder,
            changes: false,
            to: None,
            actions,
        },
        action => action,
    }
}

fn some_doing_once(chance: &mut Chance) -> Doing {
    match chance.below(6) {
        0 => Doing::Ask,
        1 => Doing::Pay(chance.one(&FOLDERS)),
        2 => Doing::AgentOnACopy {
            folder: chance.one(&FOLDERS),
            tests: chance.below(2) == 0,
            actions: 1 + chance.below(3),
        },
        3 => Doing::AgentOnTwoCopies {
            folders: [chance.one(&FOLDERS), chance.one(&FOLDERS)],
            actions: 1 + chance.below(3),
        },
        4 => Doing::AgentOnEither {
            folders: [chance.one(&FOLDERS), chance.one(&FOLDERS)],
            actions: 1 + chance.below(3),
        },
        _ => {
            let count = 2 + chance.below(2);
            Doing::Together((0..count).map(|_| some_branch(chance)).collect())
        }
    }
}

fn some_doing(chance: &mut Chance, depth: usize, in_a_loop: bool) -> Doing {
    match chance.below(12) {
        0 => Doing::Read(chance.one(&FOLDERS)),
        1 => Doing::Fetch(chance.one(&HOSTS)),
        2 => Doing::Count,
        3 => Doing::StoreByKind(chance.one(&FOLDERS)),
        4..=6 if !in_a_loop => some_doing_once(chance),
        7 | 8 if depth > 0 => Doing::Branch(
            some_block(chance, depth - 1, in_a_loop),
            some_block(chance, depth - 1, in_a_loop),
        ),
        9 if depth > 0 && !in_a_loop => Doing::Loop {
            body: some_block(chance, depth - 1, true),
            messages: 1 + chance.below(1000),
        },
        _ => some_action(chance),
    }
}

fn some_block(chance: &mut Chance, depth: usize, in_a_loop: bool) -> Vec<Doing> {
    let count = 1 + chance.below(3);
    (0..count)
        .map(|_| some_doing(chance, depth, in_a_loop))
        .collect()
}

fn sends(body: &[Doing]) -> bool {
    body.iter().any(|doing| match doing {
        Doing::Send(_) | Doing::Agent { to: Some(_), .. } => true,
        Doing::Branch(then, otherwise) => sends(then) || sends(otherwise),
        _ => false,
    })
}

struct Writer {
    text: String,
    names: usize,
}

impl Writer {
    fn line(&mut self, depth: usize, text: &str) {
        self.text.push_str(&"  ".repeat(depth));
        self.text.push_str(text);
        self.text.push('\n');
    }

    fn name(&mut self) -> String {
        self.names += 1;
        format!("name_{}", self.names)
    }

    fn block(&mut self, depth: usize, body: &[Doing]) {
        for doing in body {
            self.doing(depth, doing);
        }
    }

    fn doing(&mut self, depth: usize, doing: &Doing) {
        match doing {
            Doing::Think => self.line(depth, "Think about {file}"),
            Doing::Read(folder) => {
                let name = self.name();
                self.line(depth, &format!("Read {folder}/{{file}}, into {name}"));
                self.line(depth, &format!("Think about {{{name}}}"));
            }
            Doing::Save(folder) => self.line(depth, &format!("Save {{file}} to {folder}/{{file}}")),
            Doing::Store(table) => self.line(depth, &format!("Store {{file}} in {table}")),
            Doing::Tell => self.line(depth, "Tell the operator {file}"),
            Doing::Ask => {
                let name = self.name();
                self.line(depth, &format!("Ask the operator \"why?\", into {name}"));
                self.line(depth, &format!("Think about {{{name}}}"));
            }
            Doing::Send(to) => self.line(depth, &format!("Send \"hi\" to {to}")),
            Doing::Agent {
                folder,
                changes,
                to,
                actions,
            } => {
                let change = if *changes { " to change" } else { "" };
                let mail = to.map_or_else(String::new, |to| format!(", mail to send to {to}"));
                let messages = to.map_or("", |_| " and 1 message");
                self.line(
                    depth,
                    &format!(
                        "Agent using {folder}/{change}{mail}, up to {actions} actions{messages}:"
                    ),
                );
                self.line(depth + 1, "Look at {file}.");
            }
            Doing::AgentOnACopy {
                folder,
                tests,
                actions,
            } => {
                let name = self.name();
                let tests = if *tests { ", tests to run" } else { "" };
                self.line(depth, &format!("Copy {folder}/, into {name}"));
                let using = format!("{name} to change{tests}");
                self.line(
                    depth,
                    &format!("Agent using {using}, up to {actions} actions:"),
                );
                self.line(depth + 1, "Look at {file}.");
            }
            Doing::Pay(account) => self.line(depth, &format!("Pay \"5\" into {account}")),
            Doing::Restart(machine) => self.line(depth, &format!("Restart {machine}")),
            Doing::Fetch(host) => {
                let name = self.name();
                self.line(depth, &format!("Fetch https://{host}/a, into {name}"));
                self.line(depth, &format!("Think about {{{name}}}"));
            }
            Doing::Count => {
                let name = self.name();
                self.line(depth, &format!("Run count on {{file}}, into {name}"));
                self.line(depth, &format!("Think about {{{name}}}"));
            }
            Doing::StoreByKind(table) => {
                let name = self.name();
                self.line(
                    depth,
                    &format!("Decide what {{file}} is: a or b, into {name}"),
                );
                self.line(depth, &format!("Store {{file}} in {table}_{{{name}}}"));
            }
            Doing::AgentOnTwoCopies {
                folders: [first, second],
                actions,
            } => {
                let (one, two) = (self.name(), self.name());
                self.line(depth, &format!("Copy {first}/, into {one}"));
                self.line(depth, &format!("Copy {second}/, into {two}"));
                let using = format!("{two}, {one} to change");
                self.line(
                    depth,
                    &format!("Agent using {using}, up to {actions} actions:"),
                );
                self.line(depth + 1, "Look at {file}.");
            }
            Doing::AgentOnEither {
                folders: [first, second],
                actions,
            } => {
                let (kind, copy) = (self.name(), self.name());
                self.line(
                    depth,
                    &format!("Decide what {{file}} is: a or b, into {kind}"),
                );
                let either = [format!("If {kind} is a:"), "Otherwise:".to_owned()];
                for (header, folder) in either.iter().zip([first, second]) {
                    self.line(depth, header);
                    self.line(depth + 1, &format!("Copy {folder}/, into {copy}"));
                    let using = format!("{copy} to change");
                    let agent = format!("Agent using {using}, up to {actions} actions:");
                    self.line(depth + 1, &agent);
                    self.line(depth + 2, "Look at {file}.");
                }
            }
            Doing::Together(branches) => {
                self.line(depth, "In parallel:");
                self.block(depth + 1, branches);
            }
            Doing::Branch(then, otherwise) => {
                let name = self.name();
                self.line(
                    depth,
                    &format!("Decide what {{file}} is: a or b, into {name}"),
                );
                self.line(depth, &format!("If {name} is a:"));
                self.block(depth + 1, then);
                self.line(depth, "Otherwise:");
                self.block(depth + 1, otherwise);
            }
            Doing::Loop { body, messages } => {
                let (list, each) = (self.name(), self.name());
                self.line(
                    depth,
                    &format!("List three words, as a list of text, into {list}"),
                );
                let quota = if sends(body) {
                    format!(", up to {messages} messages")
                } else {
                    String::new()
                };
                self.line(depth, &format!("For each {each} in {{{list}}}{quota}:"));
                self.line(depth + 1, &format!("Think about {{{each}}}"));
                self.block(depth + 1, body);
            }
        }
    }
}

fn written(body: &[Doing]) -> String {
    let mut writer = Writer {
        text: "To do it with {file}\nInput file: a file name\n\nThink about {file}\n".to_owned(),
        names: 0,
    };
    writer.block(0, body);
    writer.text
}

fn agent_with(mut tools: Vec<String>, actions: usize) -> String {
    tools.sort();
    let tools = grusmi_abi::join_with(&tools, "and");
    let plural = if actions == 1 { "" } else { "s" };
    format!("agent using {tools}, up to {actions} action{plural}")
}

fn power_of(doing: &Doing) -> Power {
    let once = Much {
        times: 1,
        messages: 0,
    };
    let one = |what: String| Power::from([((what, false), once)]);
    match doing {
        Doing::Think => Power::new(),
        Doing::Read(folder) => one(format!("fs.read in {folder}/")),
        Doing::Save(folder) => one(format!("fs.write in {folder}/")),
        Doing::Store(table) => one(format!("db.write to {table}")),
        Doing::Tell => one("sys_tell".to_owned()),
        Doing::Ask => one("sys_request_human".to_owned()),
        Doing::Send(to) => Power::from([(
            (format!("mail.send to {to}"), false),
            Much {
                times: 1,
                messages: 1,
            },
        )]),
        Doing::Agent {
            folder,
            changes,
            to,
            actions,
        } => {
            let mut tools: Vec<String> = ["list", "read", "write"]
                .iter()
                .filter(|name| **name != "write" || *changes)
                .map(|name| format!("fs.{name} in {folder}/"))
                .collect();
            let mut limits = format!("{actions} action{}", if *actions == 1 { "" } else { "s" });
            if let Some(to) = to {
                tools.push(format!("mail.send to {to}"));
                limits.push_str(" and 1 message");
            }
            one(format!(
                "agent using {}, up to {limits}",
                grusmi_abi::join_with(&tools, "and")
            ))
        }
        Doing::AgentOnACopy {
            folder,
            tests,
            actions,
        } => {
            let from = format!("in a copy from {folder}/ of fs");
            let mut tools = COPY_TOOLS
                .map(|name| format!("copy.{name} {from}"))
                .to_vec();
            tools.extend(tests.then(|| format!("run.tests {from}")));
            let mut power = one(format!("fs.copy in {folder}/"));
            power.extend(one(agent_with(tools, *actions)));
            power
        }
        Doing::Pay(account) => one(format!("bank.pay to {account}")),
        Doing::Restart(machine) => one(format!("vm.restart to {machine}")),
        Doing::Fetch(host) => one(format!("http.get on {host}")),
        Doing::Count => one("run.count".to_owned()),
        Doing::StoreByKind(table) => one(format!("db.write to {table}_{{...}}")),
        Doing::AgentOnTwoCopies { folders, actions } => {
            let mut power = Power::new();
            let mut tools = Vec::new();
            for (folder, held) in folders.iter().zip([&COPY_TOOLS[..], &COPY_TOOLS[..2]]) {
                let known = power.entry((format!("fs.copy in {folder}/"), false));
                known.or_default().times += 1;
                let from = format!("in a copy from {folder}/ of fs");
                tools.extend(held.iter().map(|name| format!("copy.{name} {from}")));
            }
            power.extend(one(agent_with(tools, *actions)));
            power
        }
        Doing::AgentOnEither { folders, actions } => {
            let mut power = Power::new();
            for folder in folders {
                power.extend(one(format!("fs.copy in {folder}/")));
            }
            let origins: BTreeSet<String> = folders
                .iter()
                .map(|folder| format!("from {folder}/ of fs"))
                .collect();
            let origins = Vec::from_iter(origins).join(" or ");
            let tools = COPY_TOOLS.map(|name| format!("copy.{name} in a copy {origins}"));
            power.extend(one(agent_with(tools.to_vec(), *actions)));
            power
        }
        Doing::Together(branches) => power_of_all(branches),
        Doing::Branch(then, otherwise) => {
            let mut power = power_of_all(then);
            for (what, much) in power_of_all(otherwise) {
                let known = power.entry(what).or_default();
                known.times = known.times.max(much.times);
                known.messages = known.messages.max(much.messages);
            }
            power
        }
        Doing::Loop { body, messages } => power_of_all(body)
            .into_iter()
            .map(|((what, _), much)| {
                let messages = if what.contains("mail.send") {
                    *messages
                } else {
                    0
                };
                ((what, true), Much { messages, ..much })
            })
            .collect(),
    }
}

fn power_of_all(body: &[Doing]) -> Power {
    let mut power = Power::new();
    for (what, much) in body.iter().flat_map(power_of) {
        let known = power.entry(what).or_default();
        known.times += much.times;
        known.messages += much.messages;
    }
    power
}

fn allowed(line: &str) -> ((String, bool), Much) {
    let mut what = line
        .strip_prefix("Allow ana/part to ")
        .unwrap_or_else(|| panic!("{line}"));
    let mut much = Much {
        times: 1,
        messages: 0,
    };
    let is_an_agent = what.starts_with("agent using ");
    let ends_with_messages = what.ends_with(" message") || what.ends_with(" messages");
    let has_its_own = !is_an_agent || what.contains(", for each item");
    if ends_with_messages && has_its_own {
        let (head, count) = what.rsplit_once(", up to ").unwrap();
        much.messages = count.split(' ').next().unwrap().parse().unwrap();
        what = head;
    }
    if let Some((head, count)) = what
        .strip_suffix(" times")
        .and_then(|told| told.rsplit_once(", "))
    {
        much.times = count.parse().unwrap();
        what = head;
    }
    let in_a_loop = what.strip_suffix(", for each item");
    let key = (in_a_loop.unwrap_or(what).to_owned(), in_a_loop.is_some());
    (key, much)
}

fn command(name: &str, on: CommandOn) -> OpSpec {
    let command = Command {
        image: format!("sha256:{}", "a".repeat(64)),
        run: vec![name.to_owned()],
        phrase: on.phrase(name, false),
        result: CommandResult::Check,
        confidential: false,
        memory_mb: NonZeroU64::new(256).unwrap(),
        seconds: NonZeroU64::new(60).unwrap(),
        on,
        protected: Vec::new(),
        free: false,
    };
    command_op(name, &command)
}

fn ops() -> Vec<OpSpec> {
    let mut ops: Vec<OpSpec> = workshop()
        .into_iter()
        .map(|op| match op.name.as_str() {
            "mail.send" => with_mode("send", op),
            _ => op,
        })
        .collect();
    let reaching = |class: OpClass, to: &str, op: OpSpec| OpSpec {
        class,
        destinations: vec![to.to_owned()],
        ..op
    };
    ops.extend([
        reaching(
            OpClass::Change,
            "table",
            op("db.write", "Store {text} in {table}", &["text", "table"]),
        ),
        reaching(
            OpClass::Commit,
            "account",
            op(
                "bank.pay",
                "Pay {amount} into {account}",
                &["amount", "account"],
            ),
        ),
        reaching(
            OpClass::Execute,
            "machine",
            op("vm.restart", "Restart {machine}", &["machine"]),
        ),
        command("count", CommandOn::Data),
        command("tests", CommandOn::Copy),
    ]);
    ops
}

fn built(ops: &[OpSpec], part: &str, allows: &[String]) -> Result<Executable, CompileError> {
    let phrases = Phrases::new(ops)
        .unwrap()
        .with_parts([("ana/part".to_owned(), part.to_owned())].into());
    let header: String = allows.iter().map(|line| format!("{line}\n")).collect();
    let share = "Share file with me@example.com\n";
    let source = MAIN.replacen("name\n\n", &format!("name\n{header}\n"), 1);
    assert!(!source.contains(share));
    compile(&source, &phrases)
}

fn missing(error: &CompileError) -> Vec<String> {
    let is_about_allows = error
        .message
        .contains("the header of the program allows; add:");
    assert!(is_about_allows, "{error}");
    let lines = error.message.lines().skip(1);
    lines.map(str::to_owned).collect()
}

fn acting_steps(body: &[Step]) -> Vec<&Step> {
    body.iter()
        .flat_map(|step| match step {
            Step::If {
                then, otherwise, ..
            } => [acting_steps(then), acting_steps(otherwise)].concat(),
            Step::Parallel { branches, .. } => acting_steps(branches),
            Step::ForEach(repeated) => acting_steps(&repeated.body),
            Step::Act { .. } | Step::Agent { .. } => vec![step],
            _ => Vec::new(),
        })
        .collect()
}

fn held_text(held: &Capability) -> String {
    match held.copy() {
        Some(_) => format!("{} in a copy from ", held.op),
        None => held.to_string(),
    }
}

fn is_covered(step: &Step, allows: &[String]) -> bool {
    let (can, starts) = match step {
        Step::Act { can, .. } => (can, "Allow ana/part to "),
        Step::Agent { can, .. } => (can, "Allow ana/part to agent using "),
        _ => return false,
    };
    let is_an_agent = matches!(step, Step::Agent { .. });
    allows.iter().any(|line| {
        line.contains("to agent using ") == is_an_agent
            && line.starts_with(starts)
            && can.iter().all(|held| line.contains(&held_text(held)))
    })
}

#[test]
fn what_a_part_by_others_can_do_is_exactly_what_the_header_allows() {
    let ops = ops();
    let find = |name: &str| ops.iter().find(|op| op.name == name);
    let mut every_line = Vec::new();
    for seed in 1..=PROGRAMS {
        let mut chance = Chance(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let body = some_block(&mut chance, 2, false);
        let part = written(&body);
        let power = power_of_all(&body);
        let allows = match built(&ops, &part, &[]) {
            Ok(_) => Vec::new(),
            Err(error) => missing(&error),
        };
        let told: Power = allows.iter().map(|line| allowed(line)).collect();
        assert_eq!(told, normal(&power), "{part}\n{allows:#?}");
        assert_eq!(told.len(), allows.len(), "{part}");
        let joined = built(&ops, &part, &allows)
            .unwrap_or_else(|error| panic!("{part}\n{allows:#?}\n{error}"));
        let table = &joined.line_table;
        let is_foreign = |step: &&Step| {
            let found = table.find(step.line());
            found.is_some_and(|(file, _)| file == "ana/part")
        };
        let (foreign, own): (Vec<&Step>, Vec<&Step>) =
            acting_steps(&joined.body).into_iter().partition(is_foreign);
        assert_eq!(own.len(), LINES_THAT_ACT_IN_MAIN, "{part}");
        for step in foreign {
            assert!(is_covered(step, &allows), "{step:?}\n{allows:#?}");
        }
        let shown = review(&joined, &find);
        assert_eq!(shown.by_others[0].allows, allows, "{part}");
        for index in 0..allows.len() {
            let mut fewer = allows.clone();
            let removed = fewer.remove(index);
            let error = built(&ops, &part, &fewer).expect_err(&part);
            assert_eq!(missing(&error), [removed], "{part}");
        }
        every_line.extend(allows);
    }
    assert!(every_line.len() > 1000, "{}", every_line.len());
    for told in [
        "bank.pay to",
        "vm.restart to",
        "http.get on",
        "run.count",
        "run.tests in a copy",
        "db.write to one_{...}",
        " of fs or from ",
        ", for each item",
        " messages",
        " times",
    ] {
        let count = every_line.iter().filter(|line| line.contains(told)).count();
        assert!(count > 10, "{told}: {count}");
    }
}

fn normal(power: &Power) -> Power {
    let told = |((what, in_a_loop), much): (&(String, bool), &Much)| {
        let sends_directly = what.starts_with("mail.send");
        let times = if sends_directly { 1 } else { much.times };
        let messages = much.messages;
        ((what.clone(), *in_a_loop), Much { times, messages })
    };
    power.iter().map(told).collect()
}
