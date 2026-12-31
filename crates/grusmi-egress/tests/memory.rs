mod support;

use std::sync::Arc;
use std::time::Duration;

use grusmi_egress::Limits;
use support::{FakeNetwork, PUBLIC, serve};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, UnixStream};
use tokio::time::{sleep, timeout};

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const EMPTY_SETTINGS: &[u8] = &[0, 0, 0, 4, 0, 0, 0, 0, 0];
const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RESET: u8 = 3;
const CANCEL: [u8; 4] = [0, 0, 0, 8];
const END_OF_HEADERS: u8 = 4;
const PIECE: usize = 16 * 1024;
const ROUNDS: usize = 900;
const SMALL_FRAMES: usize = 50;
const MOST_KIB: u64 = 3 * 1024;

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let size = u32::try_from(payload.len()).unwrap().to_be_bytes();
    let mut bytes = vec![size[1], size[2], size[3], kind, flags];
    bytes.extend(stream.to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

fn connect(stream: u32) -> Vec<u8> {
    let block = b"\x02\x07CONNECT\x01\x0aa.test:443";
    frame(HEADERS, END_OF_HEADERS, stream, block)
}

fn resident_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .unwrap();
    line.split_whitespace().next().unwrap().parse().unwrap()
}

fn deaf_server() -> TcpListener {
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    socket.listen(1024).unwrap()
}

async fn still_open(raw: &mut UnixStream) -> bool {
    let mut sink = [0; 4096];
    loop {
        match timeout(Duration::from_millis(1), raw.read(&mut sink)).await {
            Ok(Ok(1..)) => {}
            Ok(_) => return false,
            Err(_) => return true,
        }
    }
}

#[tokio::test]
async fn a_driver_that_sends_one_byte_at_a_time_cannot_pile_up_frames() {
    let deaf = deaf_server();
    let network = FakeNetwork::to(deaf.local_addr().unwrap())
        .answering(&[PUBLIC])
        .with_send_buffer(4096);
    let (mut raw, _proxy) = serve(&["a.test"], Limits::default(), &Arc::new(network));
    let opening = [PREFACE, EMPTY_SETTINGS, &connect(1)].concat();
    raw.write_all(&opening).await.unwrap();
    raw.write_all(&frame(DATA, 0, 1, &[b'x'; PIECE]))
        .await
        .unwrap();
    sleep(Duration::from_millis(100)).await;

    let small = frame(DATA, 0, 1, b"x").repeat(SMALL_FRAMES);
    let before = resident_kib();
    for round in 0..ROUNDS {
        let helper = 3 + 2 * u32::try_from(round).unwrap();
        let mut bytes = connect(helper);
        bytes.extend(frame(DATA, 0, helper, &[b'x'; PIECE]));
        bytes.extend(&small);
        raw.write_all(&bytes).await.unwrap();
        assert!(still_open(&mut raw).await, "the proxy hung up at {round}");
        raw.write_all(&frame(RESET, 0, helper, &CANCEL))
            .await
            .unwrap();
    }
    sleep(Duration::from_millis(100)).await;
    let grown = resident_kib().saturating_sub(before);
    assert!(
        grown < MOST_KIB,
        "{} frames of one byte take {grown} KiB",
        ROUNDS * SMALL_FRAMES
    );
}
