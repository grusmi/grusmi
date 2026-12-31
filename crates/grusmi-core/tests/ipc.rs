use grusmi_abi::{JobId, Pid};
use grusmi_core::ipc::{End, Event, Ipc, MAX_MESSAGE_BYTES, Message, Received, Refused, Sent};

fn pid(n: u64) -> Pid {
    Pid(n)
}

fn message(from: u64, text: &str) -> Message {
    Message {
        from: pid(from),
        job: JobId(0),
        text: text.to_owned(),
        origins: Default::default(),
    }
}

fn received(ipc: &mut Ipc, process: u64, fd: u32) -> Received {
    let (received, events) = ipc.recv(pid(process), fd).unwrap();
    assert!(events.is_empty(), "{events:?}");
    ipc.check().unwrap();
    received
}

fn sent(ipc: &mut Ipc, process: u64, fd: u32, text: &str) -> Sent {
    let (sent, _) = ipc.send(pid(process), fd, message(process, text)).unwrap();
    ipc.check().unwrap();
    sent
}

#[test]
fn descriptors_start_at_three_and_reuse_the_lowest_free_one() {
    let mut ipc = Ipc::default();
    assert_eq!(ipc.pipe(pid(0), 4), (3, 4));
    assert_eq!(ipc.pipe(pid(0), 4), (5, 6));
    ipc.close(pid(0), 4).unwrap();
    assert_eq!(ipc.pipe(pid(0), 4), (4, 7));
    assert_eq!(ipc.pipe(pid(1), 4), (3, 4));
    assert_eq!(ipc.close(pid(0), 9), Err(Refused::BadFd(9)));
    ipc.check().unwrap();
}

#[test]
fn messages_arrive_in_order_with_their_sender() {
    let mut ipc = Ipc::default();
    let (read, write) = ipc.pipe(pid(0), 4);
    assert_eq!(sent(&mut ipc, 0, write, "one"), Sent::Sent);
    assert_eq!(sent(&mut ipc, 0, write, "two"), Sent::Sent);
    assert_eq!(
        received(&mut ipc, 0, read),
        Received::Message(message(0, "one"))
    );
    assert_eq!(
        received(&mut ipc, 0, read),
        Received::Message(message(0, "two"))
    );
    assert_eq!(received(&mut ipc, 0, read), Received::Empty);
}

#[test]
fn each_end_only_works_in_its_direction_and_messages_have_a_size_limit() {
    let mut ipc = Ipc::default();
    let (read, write) = ipc.pipe(pid(0), 4);
    assert_eq!(
        ipc.send(pid(0), read, message(0, "x")),
        Err(Refused::BadFd(read))
    );
    assert_eq!(ipc.recv(pid(0), write), Err(Refused::BadFd(write)));
    let big = "x".repeat(MAX_MESSAGE_BYTES + 1);
    assert_eq!(
        ipc.send(pid(0), write, message(0, &big)),
        Err(Refused::TooLarge(MAX_MESSAGE_BYTES + 1))
    );
}

#[test]
fn a_fork_copies_the_table_and_the_pipe_ends_when_every_writer_is_gone() {
    let mut ipc = Ipc::default();
    let (read, write) = ipc.pipe(pid(0), 4);
    ipc.inherit(pid(0), pid(1));
    ipc.close(pid(0), write).unwrap();
    ipc.close(pid(1), read).unwrap();
    assert_eq!(received(&mut ipc, 0, read), Received::Empty);
    assert_eq!(sent(&mut ipc, 1, write, "result"), Sent::Sent);
    let events = ipc.exit(pid(1));
    assert!(events.is_empty(), "{events:?}");
    ipc.check().unwrap();
    assert_eq!(
        received(&mut ipc, 0, read),
        Received::Message(message(1, "result"))
    );
    assert_eq!(received(&mut ipc, 0, read), Received::Ended);
}

#[test]
fn a_receiver_waiting_for_a_message_gets_it_directly_or_sees_the_end() {
    let mut ipc = Ipc::default();
    let (read, write) = ipc.pipe(pid(0), 4);
    ipc.inherit(pid(0), pid(1));
    ipc.close(pid(0), write).unwrap();
    ipc.park(pid(0), pid(0), read, None).unwrap();
    assert_eq!(
        ipc.waiting_on(pid(0)),
        Some((ipc.pipe_of(pid(0), read).unwrap(), End::Read))
    );
    let (outcome, events) = ipc.send(pid(1), write, message(1, "hi")).unwrap();
    assert_eq!(outcome, Sent::Sent);
    assert_eq!(
        events,
        [Event::Delivered {
            pid: pid(0),
            message: message(1, "hi")
        }]
    );
    assert_eq!(ipc.waiting_on(pid(0)), None);
    ipc.park(pid(0), pid(0), read, None).unwrap();
    let events = ipc.exit(pid(1));
    assert_eq!(events, [Event::Ended { pid: pid(0) }]);
    ipc.check().unwrap();
}

#[test]
fn a_full_pipe_holds_the_sender_until_a_message_is_received() {
    let mut ipc = Ipc::default();
    let (read, write) = ipc.pipe(pid(0), 1);
    assert_eq!(sent(&mut ipc, 0, write, "first"), Sent::Sent);
    assert_eq!(sent(&mut ipc, 0, write, "second"), Sent::Full);
    ipc.inherit(pid(0), pid(1));
    ipc.park(pid(1), pid(1), write, Some(message(1, "second")))
        .unwrap();
    let (outcome, events) = ipc.recv(pid(0), read).unwrap();
    assert_eq!(outcome, Received::Message(message(0, "first")));
    assert_eq!(events, [Event::Accepted { pid: pid(1) }]);
    assert_eq!(
        received(&mut ipc, 0, read),
        Received::Message(message(1, "second"))
    );
}

#[test]
fn writing_without_readers_breaks_the_pipe() {
    let mut ipc = Ipc::default();
    let (read, write) = ipc.pipe(pid(0), 1);
    ipc.inherit(pid(0), pid(1));
    ipc.close(pid(1), read).unwrap();
    assert_eq!(sent(&mut ipc, 1, write, "a"), Sent::Sent);
    ipc.park(pid(1), pid(1), write, Some(message(1, "b")))
        .unwrap();
    let events = ipc.close(pid(0), read).unwrap();
    assert_eq!(events, [Event::Broken { pid: pid(1) }]);
    assert_eq!(sent(&mut ipc, 1, write, "c"), Sent::Broken);
}

#[test]
fn threads_share_the_table_so_nothing_is_copied() {
    let mut ipc = Ipc::default();
    let (read, _) = ipc.pipe(pid(0), 4);
    assert_eq!(ipc.pipe_of(pid(0), read), ipc.pipe_of(pid(0), read));
    assert_eq!(ipc.pipe_of(pid(1), read), None);
}

#[test]
fn waits_list_the_processes_that_hold_the_other_end() {
    let mut ipc = Ipc::default();
    let (read, _) = ipc.pipe(pid(0), 4);
    ipc.inherit(pid(0), pid(1));
    ipc.park(pid(0), pid(0), read, None).unwrap();
    let waits = ipc.waits();
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].pid, pid(0));
    assert_eq!(waits[0].end, End::Read);
    assert_eq!(waits[0].peers, [pid(0), pid(1)].into());
    assert!(ipc.cancel(pid(0)));
    assert!(ipc.waits().is_empty());
}
