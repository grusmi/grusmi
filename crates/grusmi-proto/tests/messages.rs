use grusmi_proto::v1::{BlockCause, JobState, LaunchRequest};
use prost::Message;
use std::collections::HashMap;

#[test]
fn a_launch_request_round_trips_through_prost() {
    let request = LaunchRequest {
        program: "triage".to_owned(),
        digest: "abc123".to_owned(),
        arguments_json: HashMap::from([
            ("t".to_owned(), "\"ticket text\"".to_owned()),
            ("level".to_owned(), "4".to_owned()),
        ]),
        request_id: "req-1".to_owned(),
        public: vec!["level".to_owned()],
        confidential: Vec::new(),
    };

    let decoded = LaunchRequest::decode(request.encode_to_vec().as_slice()).unwrap();

    assert_eq!(decoded, request);
    assert_eq!(decoded.arguments_json.len(), 2);
    assert_eq!(decoded.public, vec!["level".to_owned()]);
}

#[test]
fn the_job_states_keep_their_wire_numbers() {
    assert_eq!(JobState::Unspecified as i32, 0);
    assert_eq!(JobState::Running as i32, 1);
    assert_eq!(JobState::Done as i32, 2);
    assert_eq!(JobState::Failed as i32, 3);
    assert_eq!(JobState::Killed as i32, 4);
    assert_eq!(JobState::Lost as i32, 5);
}

#[test]
fn the_block_causes_keep_their_wire_numbers() {
    assert_eq!(BlockCause::Unspecified as i32, 0);
    assert_eq!(BlockCause::Scope as i32, 1);
    assert_eq!(BlockCause::Leak as i32, 2);
    assert_eq!(BlockCause::Policy as i32, 3);
    assert_eq!(BlockCause::Grant as i32, 4);
}
