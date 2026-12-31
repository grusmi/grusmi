use std::collections::BTreeSet;

use grusmi_abi::{ClassSpec, JobId, LockClass, LockMode, Pid};
use grusmi_core::process::{Wait, Waits};
use grusmi_core::resources::{Acquired, Granted, Manager, Wanted};

fn lock(name: &str, capacity: u32, rw: bool) -> ClassSpec {
    ClassSpec {
        name: name.to_owned(),
        lock: LockClass { capacity, rw },
    }
}

fn manager() -> Manager {
    Manager::new(vec![
        lock("a", 1, false),
        lock("b", 1, false),
        lock("seats", 2, false),
        lock("db", 3, true),
    ])
    .unwrap()
}

fn pid(n: u64) -> Pid {
    Pid(n)
}

fn job(n: u64) -> JobId {
    JobId(n)
}

fn request(
    manager: &mut Manager,
    process: u64,
    name: &str,
    mode: Option<LockMode>,
    wait: bool,
) -> Acquired {
    request_among(manager, process, name, mode, wait, &Waits::new())
}

fn request_among(
    manager: &mut Manager,
    process: u64,
    name: &str,
    mode: Option<LockMode>,
    wait: bool,
    waits: &Waits,
) -> Acquired {
    let wanted = Wanted { name, mode, wait };
    let acquired = manager.acquire_with(job(process), pid(process), &wanted, waits);
    manager.check().unwrap();
    acquired
}

fn release(manager: &mut Manager, process: u64, name: &str) -> Result<Vec<(Pid, bool)>, String> {
    let grants = manager.release(job(process), pid(process), name)?;
    manager.check().unwrap();
    Ok(granted(&grants))
}

fn granted(grants: &[Granted]) -> Vec<(Pid, bool)> {
    grants
        .iter()
        .map(|grant| (grant.pid, grant.owner_died))
        .collect()
}

#[test]
fn duplicate_or_malformed_classes_are_rejected() {
    assert!(Manager::new(vec![lock("a", 1, false), lock("a", 1, false)]).is_err());
    assert!(Manager::new(vec![lock("a", 0, false)]).is_err());
    assert!(Manager::new(vec![lock("job/a", 1, false)]).is_err());
}

#[test]
fn a_semaphore_grants_up_to_its_capacity_in_fifo_order() {
    let mut manager = manager();
    let granted_now = Acquired::Granted { owner_died: false };
    assert_eq!(request(&mut manager, 1, "seats", None, true), granted_now);
    assert_eq!(request(&mut manager, 2, "seats", None, true), granted_now);
    assert_eq!(
        request(&mut manager, 3, "seats", None, true),
        Acquired::Queued
    );
    assert_eq!(
        request(&mut manager, 4, "seats", None, true),
        Acquired::Queued
    );
    let released = release(&mut manager, 2, "seats").unwrap();
    assert_eq!(released, [(pid(3), false)]);
    manager.check().unwrap();
}

#[test]
fn a_trylock_answers_busy_instead_of_queueing() {
    let mut manager = manager();
    request(&mut manager, 1, "a", None, true);
    assert_eq!(request(&mut manager, 2, "a", None, false), Acquired::Busy);
    assert!(manager.waiting(pid(2)).is_none());
}

#[test]
fn readers_share_and_a_waiting_writer_stops_new_readers() {
    let mut manager = manager();
    let now = Acquired::Granted { owner_died: false };
    assert_eq!(
        request(&mut manager, 1, "db", Some(LockMode::Read), true),
        now
    );
    assert_eq!(
        request(&mut manager, 2, "db", Some(LockMode::Read), true),
        now
    );
    assert_eq!(request(&mut manager, 3, "db", None, true), Acquired::Queued);
    assert_eq!(
        request(&mut manager, 4, "db", Some(LockMode::Read), true),
        Acquired::Queued
    );
    assert!(release(&mut manager, 1, "db").unwrap().is_empty());
    assert_eq!(release(&mut manager, 2, "db").unwrap(), [(pid(3), false)]);
    assert_eq!(release(&mut manager, 3, "db").unwrap(), [(pid(4), false)]);
}

#[test]
fn invalid_requests_are_refused() {
    let mut manager = manager();
    assert!(matches!(
        request(&mut manager, 1, "nope", None, true),
        Acquired::Invalid(_)
    ));
    assert!(matches!(
        request(&mut manager, 1, "a", Some(LockMode::Read), true),
        Acquired::Invalid(_)
    ));
    assert_eq!(
        request(&mut manager, 1, "a", None, true),
        Acquired::Granted { owner_died: false }
    );
    assert_eq!(request(&mut manager, 1, "a", None, true), Acquired::Held);
    assert!(release(&mut manager, 1, "b").is_err());
}

#[test]
fn a_holder_that_dies_hands_the_mutex_over_with_owner_died() {
    let mut manager = manager();
    request(&mut manager, 1, "a", None, true);
    assert_eq!(request(&mut manager, 2, "a", None, true), Acquired::Queued);
    assert_eq!(granted(&manager.process_gone(pid(1))), [(pid(2), true)]);
    release(&mut manager, 2, "a").unwrap();
    assert_eq!(
        request(&mut manager, 3, "a", None, true),
        Acquired::Granted { owner_died: false }
    );
}

#[test]
fn an_abandoned_mutex_reports_owner_died_to_the_next_taker() {
    let mut manager = manager();
    request(&mut manager, 1, "a", None, true);
    manager.process_gone(pid(1));
    assert_eq!(
        request(&mut manager, 2, "a", None, true),
        Acquired::Granted { owner_died: true }
    );
}

#[test]
fn a_crossed_wait_is_a_deadlock() {
    let mut manager = manager();
    request(&mut manager, 1, "a", None, true);
    request(&mut manager, 2, "b", None, true);
    assert_eq!(request(&mut manager, 1, "b", None, true), Acquired::Queued);
    let Acquired::Deadlock(cycle) = request(&mut manager, 2, "a", None, true) else {
        panic!("expected a deadlock");
    };
    assert!(cycle.contains("agent 1 waits for `b`"), "{cycle}");
    assert!(cycle.contains("agent 2 waits for `a`"), "{cycle}");
    assert!(manager.waiting(pid(2)).is_none());
    manager.check().unwrap();
}

#[test]
fn a_semaphore_with_a_spare_unit_is_not_a_deadlock() {
    let mut manager = manager();
    request(&mut manager, 1, "seats", None, true);
    request(&mut manager, 2, "seats", None, true);
    request(&mut manager, 3, "b", None, true);
    assert_eq!(
        request(&mut manager, 3, "seats", None, true),
        Acquired::Queued
    );
    assert_eq!(request(&mut manager, 1, "b", None, true), Acquired::Queued);
}

#[test]
fn a_writer_queued_ahead_can_close_the_cycle() {
    let mut manager = manager();
    request(&mut manager, 1, "db", Some(LockMode::Read), true);
    request(&mut manager, 3, "a", None, true);
    assert_eq!(
        request(&mut manager, 2, "db", Some(LockMode::Write), true),
        Acquired::Queued
    );
    assert_eq!(
        request(&mut manager, 3, "db", Some(LockMode::Read), true),
        Acquired::Queued
    );
    assert!(matches!(
        request(&mut manager, 1, "a", None, true),
        Acquired::Deadlock(_)
    ));
}

#[test]
fn a_timed_out_wait_leaves_the_queue_and_unblocks_the_ones_behind() {
    let mut manager = manager();
    request(&mut manager, 1, "db", Some(LockMode::Read), true);
    request(&mut manager, 2, "db", Some(LockMode::Write), true);
    request(&mut manager, 3, "db", Some(LockMode::Read), true);
    let effects = manager.cancel_wait(pid(2)).unwrap();
    assert_eq!(granted(&effects), [(pid(3), false)]);
    assert!(manager.cancel_wait(pid(2)).is_none());
}

#[test]
fn job_locks_are_created_on_demand_and_scoped_to_their_job() {
    let mut manager = manager();
    let now = Acquired::Granted { owner_died: false };
    assert_eq!(request(&mut manager, 1, "job/schema", None, true), now);
    assert_eq!(request(&mut manager, 2, "job/schema", None, true), now);
    let scoped = |manager: &Manager| {
        manager
            .locks()
            .into_iter()
            .filter(|lock| lock.job.is_some())
            .count()
    };
    assert_eq!(scoped(&manager), 2);
    manager.process_gone(pid(1));
    manager.job_gone(job(1));
    assert_eq!(scoped(&manager), 1);
}

fn waits(waiting: &[(u64, Wait)]) -> Waits {
    waiting
        .iter()
        .map(|(id, wait)| (pid(*id), wait.clone()))
        .collect()
}

fn children(ids: &[u64]) -> Wait {
    Wait::Children(ids.iter().map(|id| pid(*id)).collect::<BTreeSet<_>>())
}

#[test]
fn a_lock_request_that_closes_a_cycle_through_a_wait_is_a_deadlock() {
    let mut manager = manager();
    request(&mut manager, 1, "a", None, true);
    let parent_waits = waits(&[(1, children(&[2]))]);
    assert!(matches!(
        request_among(&mut manager, 2, "a", None, true, &parent_waits),
        Acquired::Deadlock(cycle) if cycle.contains("agent 1 waits for agent 2")
    ));
    assert!(manager.waiting(pid(2)).is_none());
    assert_eq!(
        request_among(&mut manager, 2, "a", None, true, &waits(&[])),
        Acquired::Queued
    );
}

#[test]
fn a_wait_on_a_child_that_needs_the_parents_lock_is_a_deadlock() {
    let mut manager = manager();
    request(&mut manager, 1, "a", None, true);
    assert_eq!(request(&mut manager, 2, "a", None, true), Acquired::Queued);
    let live = waits(&[]);
    assert!(
        manager
            .would_deadlock(pid(1), &children(&[2]), &live)
            .is_some_and(|cycle| cycle.contains("agent 2 waits for `a`"))
    );
    assert_eq!(
        manager.would_deadlock(pid(1), &children(&[2, 3]), &live),
        None
    );
    assert_eq!(manager.would_deadlock(pid(3), &children(&[2]), &live), None);
}

fn pipe(receiving: bool, peers: &[u64]) -> Wait {
    Wait::Pipe {
        pipe: 7,
        receiving,
        peers: peers.iter().map(|peer| pid(*peer)).collect(),
    }
}

#[test]
fn a_pipe_wait_is_a_deadlock_only_when_no_one_holding_the_other_end_can_move() {
    let manager = manager();
    let live = waits(&[]);
    assert!(
        manager
            .would_deadlock(pid(1), &pipe(true, &[1]), &live)
            .is_some_and(|cycle| cycle.contains("agent 1 waits to receive from pipe 7"))
    );
    assert_eq!(
        manager.would_deadlock(pid(1), &pipe(true, &[1, 2]), &live),
        None
    );
    let crossed = waits(&[(2, pipe(false, &[1]))]);
    assert!(
        manager
            .would_deadlock(pid(1), &pipe(true, &[2]), &crossed)
            .is_some_and(|cycle| cycle.contains("agent 2 waits to send to pipe 7"))
    );
}
