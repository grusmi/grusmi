use std::os::fd::AsFd;
use std::os::unix::net::UnixListener;
use std::thread;
use std::time::Duration;

use grusmi_cli::dial;
use rustix::io::Errno;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with};
use tempfile::TempDir;

#[tokio::test]
async fn a_full_queue_makes_the_client_wait_for_its_turn() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("grusmi.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    rustix::net::listen(listener.as_fd(), 1).unwrap();
    let address = SocketAddrUnix::new(&socket).unwrap();
    let mut waiting = Vec::new();
    loop {
        let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
        let client = socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None).unwrap();
        match connect(&client, &address) {
            Ok(()) => waiting.push(client),
            Err(error) => {
                assert_eq!(error, Errno::AGAIN);
                break;
            }
        }
    }
    let server = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        listener.accept().unwrap();
        listener
    });

    let connected = dial(&socket).await;

    assert!(connected.is_ok());
    drop(server.join().unwrap());
}
