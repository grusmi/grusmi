use grusmi_abi::command::check_schema;
use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::{
    CacheHint, Confidentiality, CpuRequest, Finish, Message, Role, ToolCall, ToolSpec, Usage,
};
use grusmi_proto::driver;
use grusmi_proto::{confidentiality_from_wire, driver_interface_hash, interface_hash_of};
use prost::Message as _;
use serde_json::json;

#[test]
fn interface_hash_is_stable_within_a_build() {
    let first = driver_interface_hash();
    assert_eq!(first, driver_interface_hash());
    assert_eq!(first.len(), 64);
    assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn interface_hash_ignores_source_info() {
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/driver_descriptor.bin"));
    let mut set = prost_types::FileDescriptorSet::decode(bytes.as_slice()).unwrap();
    let plain = interface_hash_of(&set.encode_to_vec()).unwrap();
    for file in &mut set.file {
        file.source_code_info = Some(prost_types::SourceCodeInfo {
            location: vec![prost_types::source_code_info::Location {
                path: vec![4, 0],
                span: vec![1, 2, 3],
                leading_comments: Some("anything".to_owned()),
                ..Default::default()
            }],
        });
    }
    assert_eq!(interface_hash_of(&set.encode_to_vec()).unwrap(), plain);
    assert_eq!(plain, driver_interface_hash());
}

#[test]
fn an_undecodable_descriptor_has_no_hash() {
    assert!(interface_hash_of(&[0xff, 0xff, 0xff]).is_err());
}

#[test]
fn unspecified_confidentiality_reads_as_confidential() {
    assert_eq!(
        confidentiality_from_wire(driver::Confidentiality::Unspecified as i32),
        Confidentiality::Confidential
    );
    assert_eq!(confidentiality_from_wire(0), Confidentiality::Confidential);
    assert_eq!(confidentiality_from_wire(99), Confidentiality::Confidential);
    assert_eq!(confidentiality_from_wire(-1), Confidentiality::Confidential);
    assert_eq!(
        confidentiality_from_wire(driver::Confidentiality::Public as i32),
        Confidentiality::Public
    );
    assert_eq!(
        confidentiality_from_wire(driver::Confidentiality::Confidential as i32),
        Confidentiality::Confidential
    );
}

#[test]
fn a_missing_confidentiality_in_a_call_decodes_as_confidential() {
    let request = driver::CallRequest {
        op: "fs.read".to_owned(),
        arguments_json: "{}".to_owned(),
        idempotency_key: None,
        confidentiality: 0,
        scope: Vec::new(),
        resolved: None,
    };
    let decoded = driver::CallRequest::decode(request.encode_to_vec().as_slice()).unwrap();
    assert_eq!(
        confidentiality_from_wire(decoded.confidentiality),
        Confidentiality::Confidential
    );
}

#[test]
fn the_scope_of_a_call_keeps_its_canonical_texts() {
    let request = driver::CallRequest {
        op: "fs.write".to_owned(),
        arguments_json: "{}".to_owned(),
        idempotency_key: None,
        confidentiality: 1,
        scope: vec!["in reports/".to_owned(), "on api.example.com".to_owned()],
        resolved: None,
    };
    let decoded = driver::CallRequest::decode(request.encode_to_vec().as_slice()).unwrap();
    assert_eq!(decoded.scope, request.scope);
}

#[test]
fn confidentiality_levels_keep_their_wire_numbers() {
    assert_eq!(
        driver::Confidentiality::from(Confidentiality::Public) as i32,
        1
    );
    assert_eq!(
        driver::Confidentiality::from(Confidentiality::Confidential) as i32,
        2
    );
}

fn request() -> CpuRequest {
    CpuRequest {
        messages: vec![
            Message::system("Eres un agente — sé breve ✓"),
            Message::user("¿Qué tal? 🙂 日本語"),
            Message::assistant(
                Some("Voy a buscar".to_owned()),
                vec![
                    ToolCall {
                        id: "c1".to_owned(),
                        name: "fs.read".to_owned(),
                        arguments: json!(["a", "b", 3]),
                    },
                    ToolCall {
                        id: "c2".to_owned(),
                        name: "fs.read".to_owned(),
                        arguments: json!("plain string ñ"),
                    },
                    ToolCall {
                        id: "c3".to_owned(),
                        name: "fs.list".to_owned(),
                        arguments: json!({ "path": "información/✓", "n": 1.5 }),
                    },
                    ToolCall {
                        id: "c4".to_owned(),
                        name: "noop".to_owned(),
                        arguments: json!(42),
                    },
                ],
            ),
            Message::tool("c1", "resultado ✓"),
            Message::assistant(None, Vec::new()),
        ],
        tools: vec![ToolSpec {
            name: "fs.read".to_owned(),
            description: "Lee un archivo".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        }],
        max_tokens: Some(256),
        temperature: Some(0.5),
        seed: Some(7),
        cache_hints: vec![CacheHint { message_index: 1 }],
        output: None,
    }
}

#[test]
fn cpu_request_round_trips() {
    let original = request();
    let wire = driver::GenerateRequest::from(original.clone());
    let bytes = wire.encode_to_vec();
    let decoded = driver::GenerateRequest::decode(bytes.as_slice()).unwrap();
    let back = CpuRequest::try_from(decoded).unwrap();
    assert_eq!(back, original);
}

#[test]
fn cpu_request_without_options_round_trips() {
    let original = CpuRequest {
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
        max_tokens: None,
        temperature: None,
        seed: None,
        cache_hints: Vec::new(),
        output: None,
    };
    let back = CpuRequest::try_from(driver::GenerateRequest::from(original.clone())).unwrap();
    assert_eq!(back, original);
}

#[test]
fn every_role_round_trips() {
    for role in [Role::System, Role::User, Role::Assistant, Role::Tool] {
        let wire = driver::Role::from(role);
        assert_eq!(Role::try_from(wire).unwrap(), role);
    }
    assert!(Role::try_from(driver::Role::Unspecified).is_err());
}

#[test]
fn every_finish_and_usage_round_trips() {
    for finish in [
        Finish::Stop,
        Finish::ToolCalls,
        Finish::Length,
        Finish::Other,
    ] {
        assert_eq!(Finish::from(driver::Finish::from(finish)), finish);
    }
    assert_eq!(Finish::from(driver::Finish::Unspecified), Finish::Other);
    let usage = Usage {
        input: 10,
        output: 5,
        cached_input: Some(3),
        cache_written: Some(2),
    };
    assert_eq!(Usage::from(driver::Usage::from(usage)), usage);
    let bare = Usage {
        input: 1,
        output: 2,
        cached_input: None,
        cache_written: None,
    };
    assert_eq!(Usage::from(driver::Usage::from(bare)), bare);
}

#[test]
fn broken_json_in_a_wire_message_is_an_error() {
    let mut wire = driver::GenerateRequest::from(request());
    wire.messages[2].tool_calls[0].arguments_json = "{not json".to_owned();
    assert!(CpuRequest::try_from(wire).is_err());
    let mut wire = driver::GenerateRequest::from(request());
    wire.messages[0].role = driver::Role::Unspecified as i32;
    assert!(CpuRequest::try_from(wire).is_err());
}

fn manifest() -> Manifest {
    Manifest {
        driver: "dev.example.files".to_owned(),
        version: 3,
        class: DriverClass::Device,
        abi: vec![1, 2],
        flags: vec!["x-events".to_owned(), "streaming".to_owned()],
        ops: vec![
            OpSpec {
                name: "fs.read".to_owned(),
                description: "Lee un archivo".to_owned(),
                parameters: json!({ "type": "object", "properties": {} }),
                confidentiality: Confidentiality::Confidential,
                exports: false,
                effects: false,
                class: OpClass::Observe,
                mode: None,
                destinations: vec!["path".to_owned()],
                phrases: vec!["Read {path}".to_owned()],
                returns: None,
            },
            OpSpec {
                name: "fs.write".to_owned(),
                description: "Escribe".to_owned(),
                parameters: json!({ "type": "object", "required": ["path"] }),
                confidentiality: Confidentiality::Public,
                exports: true,
                effects: true,
                class: OpClass::Emit,
                mode: Some("change".to_owned()),
                destinations: vec!["path".to_owned(), "copy".to_owned()],
                phrases: Vec::new(),
                returns: None,
            },
        ],
    }
}

#[test]
fn an_operation_without_the_purity_flag_on_the_wire_has_effects() {
    let wire = driver::OpSpec {
        parameters_json: "{}".to_owned(),
        ..driver::OpSpec::default()
    };
    let spec = OpSpec::try_from(wire).unwrap();
    assert!(spec.effects);
}

#[test]
fn purity_survives_the_wire_in_both_directions() {
    for effects in [true, false] {
        let mut original = manifest().ops.remove(0);
        original.effects = effects;
        let back = OpSpec::try_from(driver::OpSpec::from(original.clone())).unwrap();
        assert_eq!(back.effects, effects);
    }
}

#[test]
fn manifest_round_trips() {
    let original = manifest();
    let wire = driver::Manifest::from(original.clone());
    let decoded = driver::Manifest::decode(wire.encode_to_vec().as_slice()).unwrap();
    let back = Manifest::try_from(decoded).unwrap();
    assert_eq!(back, original);
    assert_eq!(back.digest(), original.digest());
}

#[test]
fn every_class_round_trips() {
    for class in [
        DriverClass::Core,
        DriverClass::Accelerator,
        DriverClass::Device,
    ] {
        let mut original = manifest();
        original.class = class;
        let back = Manifest::try_from(driver::Manifest::from(original.clone())).unwrap();
        assert_eq!(back.class, class);
    }
}

#[test]
fn an_unspecified_class_is_refused() {
    let mut wire = driver::Manifest::from(manifest());
    wire.class = driver::DriverClass::Unspecified as i32;
    assert!(Manifest::try_from(wire).is_err());
}

#[test]
fn an_op_without_a_label_reads_as_confidential() {
    let mut wire = driver::Manifest::from(manifest());
    wire.ops[1].confidentiality = 0;
    let back = Manifest::try_from(wire).unwrap();
    assert_eq!(back.ops[1].confidentiality, Confidentiality::Confidential);
}

#[test]
fn the_output_schema_round_trips_through_the_driver_contract() {
    let original = CpuRequest {
        output: Some(grusmi_abi::OutputSchema {
            name: "diagnosis".to_owned(),
            schema: json!({
                "type": "object",
                "properties": { "severity": { "anyOf": [{ "type": "integer", "minimum": 1, "maximum": 5 }, { "type": "null" }] }, "cause": { "type": ["string", "null"] } },
                "required": ["severity", "cause"],
                "additionalProperties": false
            }),
        }),
        ..request()
    };
    let wire = driver::GenerateRequest::from(original.clone());
    assert_eq!(wire.output.as_ref().unwrap().name, "diagnosis");
    let decoded = driver::GenerateRequest::decode(wire.encode_to_vec().as_slice()).unwrap();
    assert_eq!(CpuRequest::try_from(decoded).unwrap(), original);
    let mut broken = driver::GenerateRequest::from(original);
    broken.output.as_mut().unwrap().schema_json = "{\"type\":".to_owned();
    assert!(CpuRequest::try_from(broken).is_err());
}

#[test]
fn an_operation_without_a_class_on_the_wire_commits() {
    for class in [driver::OpClass::Unspecified as i32, 77] {
        let wire = driver::OpSpec {
            parameters_json: "{}".to_owned(),
            class,
            ..driver::OpSpec::default()
        };
        assert_eq!(OpSpec::try_from(wire).unwrap().class, OpClass::Commit);
    }
}

#[test]
fn every_class_survives_the_wire() {
    for class in [
        OpClass::Observe,
        OpClass::Change,
        OpClass::Execute,
        OpClass::Emit,
        OpClass::Commit,
    ] {
        let mut original = manifest().ops.remove(0);
        original.class = class;
        let wire = driver::OpSpec::from(original.clone());
        assert_ne!(wire.class, driver::OpClass::Unspecified as i32);
        assert_eq!(OpSpec::try_from(wire).unwrap(), original);
    }
}

#[test]
fn the_type_of_a_result_survives_the_wire() {
    let mut original = manifest().ops.remove(0);
    original.returns = Some(check_schema());
    let back = OpSpec::try_from(driver::OpSpec::from(original.clone())).unwrap();
    assert_eq!(back, original);
}

#[test]
fn a_result_type_that_is_not_a_schema_is_refused() {
    let refused = |returns: &str| {
        let wire = driver::OpSpec {
            returns_json: Some(returns.to_owned()),
            ..driver::OpSpec::from(manifest().ops.remove(0))
        };
        OpSpec::try_from(wire).unwrap_err().0
    };
    assert!(refused("{").starts_with("invalid JSON in the result type: "));
    assert!(refused("{\"type\":\"null\"}").starts_with("the result type: "));
}
