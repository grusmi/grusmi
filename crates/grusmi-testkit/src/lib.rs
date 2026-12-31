pub mod elf;
pub mod images;
pub mod processes;
pub mod site;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::thread;

use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::exe::{Capability, Share};
use grusmi_abi::{Confidentiality, Executable, FenceKind};
use grusmi_lang::{CompileError, Phrases, settle_shares};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, apply_filter,
};
use serde_json::{Map, json};

pub const SKIP_FENCES: &str = "GRUSMI_SKIP_FENCES";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Bin(&'static str),
    Example(&'static str),
}

static BUILT: LazyLock<Mutex<HashMap<(String, Target), PathBuf>>> = LazyLock::new(Mutex::default);

pub fn static_binary(package: &str, target: Target) -> PathBuf {
    let mut built = BUILT.lock().unwrap_or_else(PoisonError::into_inner);
    built
        .entry((package.to_owned(), target))
        .or_insert_with(|| build(package, target))
        .clone()
}

pub fn native_example(package: &str, name: &'static str) -> PathBuf {
    let output = workspace().join("target");
    compile(package, Target::Example(name), &output, None);
    output.join("debug/examples").join(name)
}

pub fn compile_with_tools(source: &str) -> Executable {
    compile_granting(source, &Phrases::builtin()).expect("the program of the test compiles")
}

pub fn opening(mut executable: Executable, public: &[&str]) -> Executable {
    for name in public {
        let input = executable
            .inputs
            .iter_mut()
            .find(|input| input.name == *name)
            .expect("the program of the test has the input");
        input.public = true;
    }
    executable
}

pub fn compile_granting(source: &str, phrases: &Phrases) -> Result<Executable, CompileError> {
    let mut lines: Vec<&str> = source.lines().collect();
    let granted = lines
        .iter()
        .zip(1u32..)
        .find_map(|(line, number)| Some((number, line.strip_prefix("Can ")?)));
    let Some((number, list)) = granted else {
        return grusmi_lang::compile(source, phrases);
    };
    let tools = list
        .split(',')
        .map(|tool| tool.trim().parse())
        .collect::<Result<Vec<Capability>, String>>()
        .map_err(|message| CompileError {
            file: None,
            line: number,
            message,
        })?;
    lines[number as usize - 1] = "";
    let shares = take_shares(&mut lines);
    let mut program = grusmi_lang::compile(&lines.join("\n"), phrases)?.with_tools(tools);
    program.shares = shares;
    settle_shares(&mut program, phrases)?;
    Ok(program)
}

fn take_shares(lines: &mut [&str]) -> Vec<Share> {
    let mut shares = Vec::new();
    for (line, number) in lines.iter_mut().zip(1u32..) {
        let written = line
            .strip_prefix("Share ")
            .and_then(|rest| rest.split_once(" with "));
        if let Some((source, destination)) = written {
            shares.push(Share {
                line: number,
                source: source.to_owned(),
                source_node: None,
                destination: destination.to_owned(),
                destination_node: None,
            });
            *line = "";
        }
    }
    shares
}

fn mail_op(name: &str, class: OpClass, phrase: &str, holes: &[&str]) -> OpSpec {
    let properties: Map<String, serde_json::Value> = holes
        .iter()
        .map(|hole| ((*hole).to_owned(), json!({ "type": "string" })))
        .collect();
    OpSpec {
        name: name.to_owned(),
        description: format!("the {name} operation"),
        parameters: json!({ "type": "object", "properties": properties, "required": holes }),
        confidentiality: if class == OpClass::Observe {
            Confidentiality::Confidential
        } else {
            Confidentiality::Public
        },
        exports: class == OpClass::Emit,
        effects: class != OpClass::Observe,
        class,
        mode: (class == OpClass::Emit).then(|| "send".to_owned()),
        destinations: holes
            .iter()
            .filter(|hole| **hole != "content")
            .map(|hole| (*hole).to_owned())
            .collect(),
        phrases: vec![phrase.to_owned()],
        returns: None,
    }
}

pub fn mail_manifest() -> Manifest {
    Manifest {
        driver: "mail".to_owned(),
        version: 1,
        class: DriverClass::Device,
        abi: vec![1],
        flags: Vec::new(),
        ops: vec![
            mail_op("mail.look", OpClass::Observe, "Check the mail", &[]),
            mail_op(
                "mail.send",
                OpClass::Emit,
                "Send {content} to {to}",
                &["content", "to"],
            ),
            mail_op(
                "mail.erase",
                OpClass::Commit,
                "Erase the messages of {box}",
                &["box"],
            ),
        ],
    }
}

fn workspace() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate lives in <workspace>/crates")
}

fn build(package: &str, target: Target) -> PathBuf {
    let output = workspace().join("target/static");
    let triple = format!("{}-unknown-linux-musl", std::env::consts::ARCH);
    compile(package, target, &output, Some(&triple));
    let (folder, name) = match target {
        Target::Bin(name) => ("", name),
        Target::Example(name) => ("examples", name),
    };
    output.join(triple).join("debug").join(folder).join(name)
}

fn compile(package: &str, target: Target, output: &Path, triple: Option<&str>) {
    let (kind, name) = match target {
        Target::Bin(name) => ("--bin", name),
        Target::Example(name) => ("--example", name),
    };
    let result = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(workspace())
        .args(["build", "--package", package, kind, name])
        .args(triple.iter().flat_map(|triple| ["--target", triple]))
        .envs(triple.map(|_| ("CARGO_PROFILE_DEV_DEBUG", "0")))
        .arg("--target-dir")
        .arg(output)
        .stdin(Stdio::null())
        .output()
        .expect("cargo runs");
    assert!(
        result.status.success(),
        "cannot build {name} of {package}:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

pub fn require(kind: FenceKind) -> bool {
    let skipped = std::env::var(SKIP_FENCES).unwrap_or_default();
    let runs = !skips(&skipped, kind);
    if !runs {
        eprintln!("{SKIP_FENCES} leaves out {kind:?}");
    }
    runs
}

fn refusal(syscall: i64, rules: Vec<SeccompRule>, errno: u32) -> BpfProgram {
    SeccompFilter::new(
        BTreeMap::from([(syscall, rules)]),
        SeccompAction::Allow,
        SeccompAction::Errno(errno),
        std::env::consts::ARCH.try_into().expect("a known machine"),
    )
    .and_then(BpfProgram::try_from)
    .expect("the filter compiles")
}

fn under<T: Send>(filters: &[BpfProgram], run: impl FnOnce() -> T + Send) -> T {
    thread::scope(|scope| {
        scope
            .spawn(|| {
                for filter in filters {
                    apply_filter(filter).expect("the filter applies");
                }
                run()
            })
            .join()
            .expect("the test under the filter passes")
    })
}

pub fn denying<T: Send>(syscalls: &[(i64, u32)], run: impl FnOnce() -> T + Send) -> T {
    let filters: Vec<BpfProgram> = syscalls
        .iter()
        .map(|(syscall, errno)| refusal(*syscall, Vec::new(), *errno))
        .collect();
    under(&filters, run)
}

pub fn denying_flag<T: Send>(
    (syscall, errno): (i64, u32),
    argument: u8,
    flag: u64,
    run: impl FnOnce() -> T + Send,
) -> T {
    let given = SeccompCondition::new(
        argument,
        SeccompCmpArgLen::Dword,
        SeccompCmpOp::MaskedEq(flag),
        flag,
    )
    .and_then(|condition| SeccompRule::new(vec![condition]))
    .expect("the rule is valid");
    under(&[refusal(syscall, vec![given], errno)], run)
}

fn skips(skipped: &str, kind: FenceKind) -> bool {
    skipped
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| match name {
            "landlock" => FenceKind::Landlock,
            "mount_namespace" => FenceKind::MountNamespace,
            other => panic!("{SKIP_FENCES} names an unknown fence `{other}`"),
        })
        .any(|named| named == kind)
}

#[cfg(test)]
mod tests {
    use grusmi_abi::Step;

    use super::*;

    #[test]
    fn only_a_named_fence_is_left_out() {
        assert!(!skips("", FenceKind::Landlock));
        assert!(!skips("mount_namespace", FenceKind::Landlock));
        assert!(skips("mount_namespace", FenceKind::MountNamespace));
        assert!(skips("mount_namespace, landlock", FenceKind::Landlock));
    }

    #[test]
    #[should_panic(expected = "unknown fence `lendlock`")]
    fn a_misspelled_fence_is_not_ignored() {
        skips("lendlock", FenceKind::Landlock);
    }

    const TOOLS: &str =
        "Program p\nGoal: x\nCan fs.read in b/, sys_clone\n\nThink, into thought\nReturn thought\n";

    #[test]
    fn the_tools_of_a_test_reach_its_instructions_and_keep_the_lines() {
        let plain = compile_with_tools(&TOOLS.replace("Can fs.read in b/, sys_clone", ""));
        assert!(plain.can.is_empty());
        let can = vec![
            "fs.read in b/".parse().unwrap(),
            "sys_clone".parse().unwrap(),
        ];
        let granted = compile_with_tools(TOOLS);
        assert_eq!(granted, plain.with_tools(can));
        assert!(matches!(granted.body[0], Step::Instruct { line: 5, .. }));
    }

    #[test]
    fn a_program_without_tools_is_what_the_compiler_gives() {
        let source = "Program p\n\nThink, into thought\nReturn thought\n";
        let phrases = Phrases::builtin();
        assert_eq!(
            compile_granting(source, &phrases),
            grusmi_lang::compile(source, &phrases)
        );
    }

    #[test]
    fn the_mail_of_the_tests_is_a_valid_driver() {
        assert_eq!(mail_manifest().check(), Ok(()));
    }

    #[test]
    fn a_wrong_tool_names_its_line() {
        let source = TOOLS.replace("sys_clone", "sys_exec");
        let error = compile_granting(&source, &Phrases::builtin()).unwrap_err();
        assert_eq!(error.line, 3);
        assert!(error.message.contains("sys_exec"), "{error}");
    }
}
