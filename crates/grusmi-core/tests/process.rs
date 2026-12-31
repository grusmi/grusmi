use std::collections::BTreeSet;

use grusmi_abi::{Budget, CloneMode, JobId, Pid};
use grusmi_core::process::{Event, Life, Refused, Table, Wait, WaitOutcome, Waits};

fn pid(n: u64) -> Pid {
    Pid(n)
}

fn budget(hard_tokens: u64) -> Budget {
    Budget {
        soft_tokens: hard_tokens,
        hard_tokens,
    }
}

fn never(_: Pid, _: &Wait, _: &Waits) -> Option<String> {
    None
}

fn always(_: Pid, _: &Wait, _: &Waits) -> Option<String> {
    Some("cycle".to_owned())
}

fn table() -> Table {
    let mut table = Table::default();
    table.admit(JobId(0), pid(0), 4, budget(1_000));
    table
}

fn exit(table: &mut Table, id: u64) -> Vec<Event> {
    let events = table.exit(pid(id), true, 0, format!("done {id}"));
    table.check().unwrap();
    events
}

#[test]
fn clones_build_a_tree_of_processes_and_threads() {
    let mut table = table();
    for (parent, child, mode, max_tokens) in [
        (0, 1, CloneMode::Thread, None),
        (1, 2, CloneMode::Fork, Some(300)),
        (2, 3, CloneMode::Fork, None),
    ] {
        table
            .clone_process(pid(parent), pid(child), mode, max_tokens)
            .unwrap();
    }
    table.check().unwrap();
    let info = |id| table.info(pid(id)).unwrap();
    assert_eq!((info(1).ppid, info(1).tgid), (None, pid(0)));
    assert_eq!((info(2).ppid, info(2).tgid), (Some(pid(0)), pid(2)));
    assert_eq!((info(3).ppid, info(3).tgid), (Some(pid(2)), pid(3)));
}

#[test]
fn the_process_limit_counts_live_processes_only() {
    let mut table = Table::default();
    table.admit(JobId(0), pid(0), 2, budget(1_000));
    table
        .clone_process(pid(0), pid(1), CloneMode::Thread, None)
        .unwrap();
    assert!(matches!(
        table.clone_process(pid(0), pid(2), CloneMode::Fork, None),
        Err(Refused::Again(_))
    ));
    exit(&mut table, 1);
    table
        .clone_process(pid(0), pid(2), CloneMode::Fork, None)
        .unwrap();
}

#[test]
fn a_child_budget_cannot_exceed_what_the_parent_has_left() {
    let mut table = table();
    assert!(table.charge(pid(0), 700).is_empty());
    assert!(matches!(
        table.clone_process(pid(0), pid(1), CloneMode::Fork, Some(301)),
        Err(Refused::Again(_))
    ));
    table
        .clone_process(pid(0), pid(1), CloneMode::Fork, Some(300))
        .unwrap();
    assert_eq!(table.remaining(pid(1)), 300);
}

#[test]
fn a_subtree_over_its_cap_falls_alone() {
    let mut table = table();
    table
        .clone_process(pid(0), pid(1), CloneMode::Fork, Some(100))
        .unwrap();
    table
        .clone_process(pid(1), pid(2), CloneMode::Thread, None)
        .unwrap();
    table
        .clone_process(pid(1), pid(3), CloneMode::Fork, None)
        .unwrap();
    assert!(table.charge(pid(2), 60).is_empty());
    let killed: BTreeSet<Pid> = table.charge(pid(3), 40).into_iter().collect();
    assert_eq!(killed, BTreeSet::from([pid(1), pid(2), pid(3)]));
    assert_eq!(table.used(JobId(0)), 100);
}

#[test]
fn a_tree_over_the_job_budget_takes_the_whole_job_down() {
    let mut table = table();
    table
        .clone_process(pid(0), pid(1), CloneMode::Fork, None)
        .unwrap();
    assert!(table.charge(pid(1), 900).is_empty());
    let killed: BTreeSet<Pid> = table.charge(pid(0), 100).into_iter().collect();
    assert_eq!(killed, BTreeSet::from([pid(0), pid(1)]));
}

#[test]
fn waiting_collects_a_fork_and_its_result() {
    let mut table = table();
    table
        .clone_process(pid(0), pid(1), CloneMode::Fork, None)
        .unwrap();
    assert_eq!(table.wait(pid(0), None, &never), Ok(WaitOutcome::Blocked));
    let events = exit(&mut table, 1);
    assert_eq!(
        events,
        [Event::Wake {
            waiter: pid(0),
            child: pid(1),
        }]
    );
    assert_eq!(table.info(pid(1)).unwrap().life, Life::Zombie);
    let reaped = table.reap(pid(0), pid(1)).unwrap();
    assert_eq!(reaped.result, "done 1");
    assert_eq!(table.info(pid(1)).unwrap().life, Life::Reaped);
    assert_eq!(
        table.wait(pid(0), None, &never),
        Err(Refused::NoChild("no child to wait for".to_owned()))
    );
}

#[test]
fn a_zombie_ready_before_the_wait_is_collected_at_once() {
    let mut table = table();
    table
        .clone_process(pid(0), pid(1), CloneMode::Fork, None)
        .unwrap();
    assert!(exit(&mut table, 1).is_empty());
    assert_eq!(
        table.wait(pid(0), Some(pid(1)), &never),
        Ok(WaitOutcome::Ready(pid(1)))
    );
}

#[test]
fn any_thread_of_the_parent_process_can_wait_but_strangers_cannot() {
    let mut table = table();
    table
        .clone_process(pid(0), pid(1), CloneMode::Thread, None)
        .unwrap();
    table
        .clone_process(pid(1), pid(2), CloneMode::Fork, None)
        .unwrap();
    table
        .clone_process(pid(0), pid(3), CloneMode::Fork, None)
        .unwrap();
    assert_eq!(
        table.wait(pid(3), Some(pid(2)), &never),
        Err(Refused::NoChild(
            "agent 2 is not a child of agent 3".to_owned()
        ))
    );
    assert_eq!(
        table.wait(pid(0), Some(pid(2)), &never),
        Ok(WaitOutcome::Blocked)
    );
}

#[test]
fn threads_are_joined_and_the_leader_takes_the_group_down() {
    let mut table = table();
    table
        .clone_process(pid(0), pid(1), CloneMode::Thread, None)
        .unwrap();
    table
        .clone_process(pid(0), pid(2), CloneMode::Thread, None)
        .unwrap();
    assert_eq!(
        table.wait(pid(0), Some(pid(1)), &never),
        Ok(WaitOutcome::Blocked)
    );
    let events = exit(&mut table, 1);
    assert_eq!(
        events,
        [Event::Wake {
            waiter: pid(0),
            child: pid(1),
        }]
    );
    table.reap(pid(0), pid(1)).unwrap();
    let events = exit(&mut table, 0);
    assert_eq!(events, [Event::Kill(pid(2))]);
    let events = exit(&mut table, 2);
    assert_eq!(events, [Event::JobEnded(JobId(0))]);
}

#[test]
fn orphans_go_to_init_and_the_job_ends_with_the_last_one() {
    let mut table = table();
    table
        .clone_process(pid(0), pid(1), CloneMode::Fork, None)
        .unwrap();
    table
        .clone_process(pid(1), pid(2), CloneMode::Fork, None)
        .unwrap();
    assert_eq!(exit(&mut table, 1), [Event::Reparented(pid(2))]);
    assert_eq!(table.info(pid(2)).unwrap().ppid, None);
    assert!(!exit(&mut table, 0).contains(&Event::JobEnded(JobId(0))));
    assert_eq!(table.info(pid(1)).unwrap().life, Life::Reaped);
    assert_eq!(exit(&mut table, 2), [Event::JobEnded(JobId(0))]);
    assert_eq!(table.info(pid(2)).unwrap().life, Life::Reaped);
}

#[test]
fn a_wait_that_would_deadlock_is_refused_without_blocking() {
    let mut table = table();
    table
        .clone_process(pid(0), pid(1), CloneMode::Fork, None)
        .unwrap();
    assert_eq!(
        table.wait(pid(0), None, &always),
        Ok(WaitOutcome::Deadlock("cycle".to_owned()))
    );
    assert!(table.waits().is_empty());
    assert_eq!(table.wait(pid(0), None, &never), Ok(WaitOutcome::Blocked));
    let waits = table.waits();
    assert_eq!(
        waits.get(&pid(0)),
        Some(&Wait::Children(BTreeSet::from([pid(1)])))
    );
}
