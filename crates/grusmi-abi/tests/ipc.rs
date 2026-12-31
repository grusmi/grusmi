use grusmi_abi::{BlockReason, SYS_CLOSE, SYS_PIPE, SYS_RECV, SYS_SEND, syscall_specs};
use serde_json::json;

#[test]
fn pipe_syscalls_are_published_with_their_parameters() {
    let specs = syscall_specs();
    let find = |name: &str| specs.iter().find(|spec| spec.name == name).unwrap();
    assert!(find(SYS_PIPE).parameters["properties"]["capacity"].is_object());
    assert_eq!(find(SYS_CLOSE).parameters["required"], json!(["fd"]));
    assert_eq!(
        find(SYS_SEND).parameters["required"],
        json!(["fd", "message"])
    );
    assert_eq!(find(SYS_RECV).parameters["required"], json!(["fd"]));
}

#[test]
fn processes_blocked_on_a_pipe_say_so() {
    assert_eq!(
        serde_json::to_value(BlockReason::Pipe).unwrap(),
        json!("pipe")
    );
}
