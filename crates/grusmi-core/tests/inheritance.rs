mod support;

use grusmi_abi::{Input, Pid, SYS_MEM_READ};
use grusmi_core::data_frame;
use serde_json::json;
use support::{Run, Setup, submitted, task};

fn started() -> Run {
    let started = |window: u64| {
        let mut core = support::core("c1", 8);
        core.context_window = window;
        let mut run = Run::new(
            Setup {
                cores: vec![core],
                multiprogramming: 8,
                ..Setup::default()
            }
            .build(),
        );
        run.step(submitted(0, task("fs.read, sys_clone")));
        run
    };
    let base = started(128_000).kernel.request_tokens(Pid(0));
    started((base + 2_300) * 4 / 3)
}

fn read(run: &mut Run, pid: u64, output: &str) {
    let turn = run.turns[&pid];
    run.call(pid, "fs.read", json!({ "path": "x" }));
    run.step(Input::ToolCompleted {
        pid: Pid(pid),
        call_id: format!("{pid}-{turn}-0"),
        output: output.to_owned(),
        failed: false,
    });
}

fn hide_a_page(run: &mut Run) {
    read(run, 0, &"a".repeat(6_000));
    read(run, 0, &"b".repeat(6_000));
}

fn clone(run: &mut Run, mode: &str) -> u64 {
    run.call(0, "sys_clone", json!({ "mode": mode }));
    1
}

fn read_page(run: &mut Run, pid: u64, address: &str) -> String {
    run.call(pid, SYS_MEM_READ, json!({ "address": address }));
    run.answer(pid)
}

#[test]
fn a_fork_reads_the_pages_its_parent_had_at_the_clone() {
    let mut run = started();
    hide_a_page(&mut run);
    let child = clone(&mut run, "fork");
    assert_eq!(
        read_page(&mut run, child, "result:0:3"),
        data_frame("fs.read", &"a".repeat(6_000))
    );
    assert_eq!(
        run.kernel
            .process_faults(Pid(child))
            .map(|(faults, _)| faults),
        Some(1)
    );
}

#[test]
fn a_child_names_its_new_pages_with_its_own_pid() {
    let mut run = started();
    hide_a_page(&mut run);
    let child = clone(&mut run, "fork");
    read(&mut run, child, "the child's own page");
    let address = run
        .kernel
        .process_page_addresses(Pid(child))
        .unwrap()
        .last()
        .cloned()
        .unwrap();
    assert!(address.starts_with("result:1:"), "{address}");
    assert_eq!(
        read_page(&mut run, child, &address),
        data_frame("fs.read", "the child's own page")
    );
}

#[test]
fn a_child_never_reads_the_pages_its_parent_made_after_the_clone() {
    for mode in ["thread", "fork"] {
        let mut run = started();
        hide_a_page(&mut run);
        let child = clone(&mut run, mode);
        read(&mut run, 0, "written after the clone");
        let address = run
            .kernel
            .process_page_addresses(Pid(0))
            .unwrap()
            .last()
            .cloned()
            .unwrap();
        assert_eq!(
            read_page(&mut run, child, &address),
            format!("error: EINVAL: no page at address `{address}`"),
            "{mode}"
        );
    }
}
