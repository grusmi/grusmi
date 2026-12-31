use grusmi_abi::control::JobEvent;
use grusmi_abi::{
    Action, ActionOutcome, Block, BlockCause, CloneMode, Confidentiality, CoreId,
    InstructionTracker, Item, JobId, LogLine, Operation, Pid, TraceEvent, Trust, Ts, job_events,
};

fn started(job: u64, line: u32, pid: u64) -> TraceEvent {
    TraceEvent::InstructionStarted {
        job: JobId(job),
        line,
        pid: Pid(pid),
        text: format!("Step {line}"),
        item: None,
    }
}

fn ended(job: u64, line: u32, pid: u64) -> TraceEvent {
    TraceEvent::InstructionEnded {
        job: JobId(job),
        line,
        pid: Pid(pid),
        ok: true,
        core: Some(CoreId::new("cloud")),
        elapsed_ms: 1_200,
        cost_micros: 300,
        excerpt: "done".to_owned(),
        confidential: false,
        trust: Trust::Untrusted,
    }
}

fn denied(pid: u64) -> TraceEvent {
    TraceEvent::ScopeDenied {
        pid: Pid(pid),
        op: "fs.write".to_owned(),
        target: "note.txt".to_owned(),
        confidentiality: grusmi_abi::Confidentiality::Public,
    }
}

#[test]
fn an_instruction_becomes_a_start_and_an_end_event() {
    let mut tracker = InstructionTracker::new(JobId(0));
    assert_eq!(
        tracker.event(&started(0, 9, 3)),
        Some(JobEvent::InstructionStarted {
            job: JobId(0),
            line: 9,
            pid: Pid(3),
            text: "Step 9".to_owned(),
            item: None,
        })
    );
    assert_eq!(
        tracker.event(&ended(0, 9, 3)),
        Some(JobEvent::InstructionEnded {
            job: JobId(0),
            line: 9,
            pid: Pid(3),
            ok: true,
            core: Some(CoreId::new("cloud")),
            elapsed_ms: 1_200,
            cost_micros: 300,
            excerpt: "done".to_owned(),
            confidential: false,
            item: None,
        })
    );
    assert_eq!(tracker.event(&denied(3)), None);
}

#[test]
fn a_scope_denial_is_placed_under_its_instruction() {
    let mut tracker = InstructionTracker::new(JobId(0));
    tracker.event(&started(0, 9, 3));
    assert_eq!(
        tracker.event(&denied(3)),
        Some(JobEvent::ScopeDenied {
            job: JobId(0),
            pid: Pid(3),
            line: Some(9),
            op: "fs.write".to_owned(),
            target: "note.txt".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
            item: None,
        })
    );
}

#[test]
fn a_denial_in_a_job_without_instructions_has_no_line() {
    let mut tracker = InstructionTracker::new(JobId(2));
    assert_eq!(
        tracker.event(&TraceEvent::Admitted {
            job: JobId(2),
            pid: Pid(5),
        }),
        None
    );
    assert_eq!(
        tracker.event(&denied(5)),
        Some(JobEvent::ScopeDenied {
            job: JobId(2),
            pid: Pid(5),
            line: None,
            op: "fs.write".to_owned(),
            target: "note.txt".to_owned(),
            confidentiality: grusmi_abi::Confidentiality::Public,
            item: None,
        })
    );
}

#[test]
fn a_child_inherits_the_line_of_its_parent() {
    let mut tracker = InstructionTracker::new(JobId(0));
    tracker.event(&started(0, 7, 1));
    assert_eq!(
        tracker.event(&TraceEvent::Cloned {
            parent: Pid(1),
            child: Pid(4),
            mode: CloneMode::Fork,
        }),
        None
    );
    assert_eq!(
        tracker.event(&TraceEvent::Migrated {
            pid: Pid(4),
            from: CoreId::new("cloud"),
            to: CoreId::new("local"),
        }),
        Some(JobEvent::Migrated {
            job: JobId(0),
            pid: Pid(4),
            line: Some(7),
            from: CoreId::new("cloud"),
            to: CoreId::new("local"),
            item: None,
        })
    );
}

#[test]
fn events_of_another_job_are_ignored() {
    let mut tracker = InstructionTracker::new(JobId(0));
    assert_eq!(tracker.event(&started(1, 4, 8)), None);
    assert_eq!(tracker.event(&denied(8)), None);
    assert_eq!(tracker.event(&ended(1, 4, 8)), None);
    assert_eq!(
        tracker.event(&TraceEvent::CoreChanged {
            core: CoreId::new("cloud"),
            online: false,
        }),
        None
    );
}

#[test]
fn job_events_follow_the_order_of_the_log() {
    let trace = |event| LogLine::Trace { ts: Ts(1), event };
    let lines = vec![
        trace(started(0, 4, 0)),
        trace(started(1, 4, 1)),
        trace(denied(0)),
        trace(ended(0, 4, 0)),
        trace(started(0, 5, 2)),
    ];
    let lines_of = |events: Vec<JobEvent>| {
        events
            .iter()
            .map(|event| match event {
                JobEvent::InstructionStarted { line, .. } => format!("start {line}"),
                JobEvent::InstructionEnded { line, .. } => format!("end {line}"),
                JobEvent::ScopeDenied { line, .. } => format!("denied {line:?}"),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        lines_of(job_events(&lines, JobId(0))),
        ["start 4", "denied Some(4)", "end 4", "start 5"]
    );
}

#[test]
fn the_tracker_tells_the_line_of_a_known_process() {
    let mut tracker = InstructionTracker::new(JobId(0));
    tracker.event(&TraceEvent::Admitted {
        job: JobId(0),
        pid: Pid(1),
    });
    tracker.event(&started(0, 6, 2));
    assert_eq!(tracker.line_of(Pid(1)), Some(None));
    assert_eq!(tracker.line_of(Pid(2)), Some(Some(6)));
    assert_eq!(tracker.line_of(Pid(9)), None);
    tracker.event(&ended(0, 6, 2));
    assert_eq!(tracker.line_of(Pid(2)), None);
}

fn blocked(block: Block) -> Option<JobEvent> {
    Some(JobEvent::Blocked {
        job: JobId(0),
        pid: Pid(3),
        line: Some(9),
        block,
        confidentiality: grusmi_abi::Confidentiality::Public,
        item: None,
    })
}

fn decided(operation: Operation, action: Action) -> TraceEvent {
    TraceEvent::PolicyDecided {
        pid: Pid(3),
        operation,
        rule: None,
        action,
        confidentiality: grusmi_abi::Confidentiality::Public,
    }
}

#[test]
fn a_leak_becomes_a_blocked_event_without_target() {
    let mut tracker = InstructionTracker::new(JobId(0));
    let leak = TraceEvent::LeakBlocked {
        pid: Pid(3),
        tool: "http.get".to_owned(),
        sources: Vec::new(),
    };
    assert_eq!(tracker.event(&leak), None);
    tracker.event(&started(0, 9, 3));
    assert_eq!(
        tracker.event(&leak),
        Some(JobEvent::Blocked {
            job: JobId(0),
            pid: Pid(3),
            line: Some(9),
            block: Block {
                op: "http.get".to_owned(),
                target: String::new(),
                cause: BlockCause::Leak,
            },
            confidentiality: grusmi_abi::Confidentiality::Confidential,
            item: None,
        })
    );
}

#[test]
fn a_policy_denial_becomes_a_blocked_event() {
    let mut tracker = InstructionTracker::new(JobId(0));
    tracker.event(&started(0, 9, 3));
    let write = Operation::tool("fs.write", Some("migrations/001.sql"));
    assert_eq!(
        tracker.event(&decided(write.clone(), Action::Deny)),
        blocked(Block {
            op: "fs.write".to_owned(),
            target: "migrations/001.sql".to_owned(),
            cause: BlockCause::Policy,
        })
    );
    assert_eq!(tracker.event(&decided(write, Action::Ask)), None);
}

#[test]
fn a_policy_denial_shows_the_target_that_the_kernel_recorded() {
    let mut tracker = InstructionTracker::new(JobId(0));
    tracker.event(&started(0, 9, 3));
    for target in ["api.example.com", "api.example.com:8443", ""] {
        let recorded = Some(target).filter(|target| !target.is_empty());
        let operation = Operation::tool("http.get", recorded);
        assert_eq!(
            tracker.event(&decided(operation, Action::Deny)),
            blocked(Block {
                op: "http.get".to_owned(),
                target: target.to_owned(),
                cause: BlockCause::Policy,
            })
        );
    }
}

#[test]
fn what_the_operator_was_told_becomes_an_event_of_its_job() {
    let told = |job| TraceEvent::OperatorTold {
        job: JobId(job),
        line: 7,
        pid: None,
        text: "it rains".to_owned(),
        confidential: true,
    };
    let mut tracker = InstructionTracker::new(JobId(1));
    assert_eq!(tracker.event(&told(2)), None);
    let event = tracker.event(&told(1)).unwrap();
    assert_eq!(
        event,
        JobEvent::Told {
            job: JobId(1),
            line: 7,
            pid: None,
            item: None,
            text: "it rains".to_owned(),
            confidential: true,
        }
    );
    assert_eq!(event.job(), JobId(1));
    assert_eq!(event.confidentiality(), Confidentiality::Confidential);
    let public = JobEvent::Told {
        job: JobId(1),
        line: 7,
        pid: None,
        item: None,
        text: "it rains".to_owned(),
        confidential: false,
    };
    assert_eq!(public.confidentiality(), Confidentiality::Public);
}

#[test]
fn an_operation_that_was_not_declared_becomes_a_blocked_event() {
    let mut tracker = InstructionTracker::new(JobId(0));
    let denied = |confidentiality| TraceEvent::GrantDenied {
        pid: Pid(3),
        op: "mail.send".to_owned(),
        target: "a.txt".to_owned(),
        confidentiality,
    };
    assert_eq!(tracker.event(&denied(Confidentiality::Public)), None);
    tracker.event(&started(0, 9, 3));
    for confidentiality in [Confidentiality::Public, Confidentiality::Confidential] {
        assert_eq!(
            tracker.event(&denied(confidentiality)),
            Some(JobEvent::Blocked {
                job: JobId(0),
                pid: Pid(3),
                line: Some(9),
                block: Block {
                    op: "mail.send".to_owned(),
                    target: "a.txt".to_owned(),
                    cause: BlockCause::Grant,
                },
                confidentiality,
                item: None,
            })
        );
    }
}

#[test]
fn the_items_of_a_loop_and_its_progress_reach_who_follows_the_job() {
    let mut tracker = InstructionTracker::new(JobId(0));
    let item = Some(Item {
        number: 2,
        total: 3,
    });
    let start = TraceEvent::InstructionStarted {
        job: JobId(0),
        line: 5,
        pid: Pid(4),
        text: "Name it".to_owned(),
        item,
    };
    let Some(JobEvent::InstructionStarted { item: told, .. }) = tracker.event(&start) else {
        panic!("the item did not start")
    };
    assert_eq!(told, item);
    let advanced = |job| TraceEvent::LoopAdvanced {
        job: JobId(job),
        line: 4,
        text: "For each note in {notes}".to_owned(),
        done: 1,
        total: 3,
    };
    assert_eq!(
        tracker.event(&advanced(0)),
        Some(JobEvent::LoopAdvanced {
            job: JobId(0),
            line: 4,
            text: "For each note in {notes}".to_owned(),
            done: 1,
            total: 3,
        })
    );
    assert_eq!(tracker.event(&advanced(9)), None);
}

fn items_of(event: Option<JobEvent>) -> Option<Item> {
    match event.unwrap() {
        JobEvent::InstructionStarted { item, .. }
        | JobEvent::InstructionEnded { item, .. }
        | JobEvent::ScopeDenied { item, .. }
        | JobEvent::Blocked { item, .. }
        | JobEvent::Migrated { item, .. } => item,
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_event_of_a_line_tells_the_item_it_works_on() {
    let second = Some(Item {
        number: 2,
        total: 5,
    });
    let mut tracker = InstructionTracker::new(JobId(0));
    let start = TraceEvent::InstructionStarted {
        job: JobId(0),
        line: 9,
        pid: Pid(3),
        text: "Step 9".to_owned(),
        item: second,
    };
    assert_eq!(items_of(tracker.event(&start)), second);
    tracker.event(&TraceEvent::Cloned {
        parent: Pid(3),
        child: Pid(4),
        mode: CloneMode::Fork,
    });
    let leak = TraceEvent::GrantDenied {
        pid: Pid(4),
        op: "mail.send".to_owned(),
        target: String::new(),
        confidentiality: Confidentiality::Public,
    };
    let moved = TraceEvent::Migrated {
        pid: Pid(4),
        from: CoreId::new("cloud"),
        to: CoreId::new("local"),
    };
    for event in [denied(3), leak, moved, ended(0, 9, 3)] {
        assert_eq!(items_of(tracker.event(&event)), second, "{event:?}");
    }
    tracker.event(&started(0, 10, 3));
    assert_eq!(items_of(tracker.event(&denied(3))), None);
}

#[test]
fn an_action_of_an_agent_is_told_with_its_line() {
    let mut tracker = InstructionTracker::new(JobId(0));
    let begun = TraceEvent::ActionStarted {
        pid: Pid(3),
        op: "game.place".to_owned(),
        target: "cell 5".to_owned(),
        left: Some(4),
        confidentiality: Confidentiality::Public,
    };
    assert_eq!(tracker.event(&begun), None);
    tracker.event(&started(0, 9, 3));
    let event = tracker.event(&begun).unwrap();
    assert_eq!(
        event,
        JobEvent::ActionStarted {
            job: JobId(0),
            pid: Pid(3),
            line: Some(9),
            op: "game.place".to_owned(),
            target: "cell 5".to_owned(),
            left: Some(4),
            confidentiality: Confidentiality::Public,
            item: None,
        }
    );
    assert_eq!(event.confidentiality(), Confidentiality::Public);
    let over = TraceEvent::ActionEnded {
        pid: Pid(3),
        op: "game.place".to_owned(),
        target: "cell 5".to_owned(),
        outcome: ActionOutcome::Refused,
        left: None,
        confidentiality: Confidentiality::Confidential,
    };
    let event = tracker.event(&over).unwrap();
    assert_eq!(
        event,
        JobEvent::ActionEnded {
            job: JobId(0),
            pid: Pid(3),
            line: Some(9),
            op: "game.place".to_owned(),
            target: "cell 5".to_owned(),
            outcome: ActionOutcome::Refused,
            left: None,
            confidentiality: Confidentiality::Confidential,
            item: None,
        }
    );
    assert_eq!(event.confidentiality(), Confidentiality::Confidential);
}
