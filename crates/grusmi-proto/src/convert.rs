use std::fmt;

use grusmi_abi::device::{DriverClass, Manifest, OpClass, OpSpec};
use grusmi_abi::{
    CacheHint, Confidentiality, CpuRequest, Finish, ImageRef, Message, MessageImage, OutputSchema,
    Role, Schema, ToolCall, ToolSpec, Usage,
};
use serde_json::Value;

use crate::driver;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvertError(pub String);

impl fmt::Display for ConvertError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ConvertError {}

fn json(text: &str, what: &str) -> Result<Value, ConvertError> {
    serde_json::from_str(text)
        .map_err(|error| ConvertError(format!("invalid JSON in {what}: {error}")))
}

fn result_type(text: &str) -> Result<Schema, ConvertError> {
    let what = "the result type";
    Schema::try_from(json(text, what)?).map_err(|error| ConvertError(format!("{what}: {error}")))
}

fn text_of(value: &Value) -> String {
    serde_json::to_string(value).expect("a JSON value always serializes")
}

pub fn confidentiality_from_wire(value: i32) -> Confidentiality {
    match driver::Confidentiality::try_from(value) {
        Ok(driver::Confidentiality::Public) => Confidentiality::Public,
        _ => Confidentiality::Confidential,
    }
}

impl From<Confidentiality> for driver::Confidentiality {
    fn from(level: Confidentiality) -> driver::Confidentiality {
        match level {
            Confidentiality::Public => driver::Confidentiality::Public,
            Confidentiality::Confidential => driver::Confidentiality::Confidential,
        }
    }
}

impl From<driver::Confidentiality> for Confidentiality {
    fn from(level: driver::Confidentiality) -> Confidentiality {
        confidentiality_from_wire(level as i32)
    }
}

fn op_class_from_wire(value: i32) -> OpClass {
    match driver::OpClass::try_from(value) {
        Ok(driver::OpClass::Observe) => OpClass::Observe,
        Ok(driver::OpClass::Change) => OpClass::Change,
        Ok(driver::OpClass::Execute) => OpClass::Execute,
        Ok(driver::OpClass::Emit) => OpClass::Emit,
        Ok(driver::OpClass::Commit | driver::OpClass::Unspecified) | Err(_) => OpClass::Commit,
    }
}

impl From<OpClass> for driver::OpClass {
    fn from(class: OpClass) -> driver::OpClass {
        match class {
            OpClass::Observe => driver::OpClass::Observe,
            OpClass::Change => driver::OpClass::Change,
            OpClass::Execute => driver::OpClass::Execute,
            OpClass::Emit => driver::OpClass::Emit,
            OpClass::Commit => driver::OpClass::Commit,
        }
    }
}

impl From<DriverClass> for driver::DriverClass {
    fn from(class: DriverClass) -> driver::DriverClass {
        match class {
            DriverClass::Core => driver::DriverClass::Core,
            DriverClass::Accelerator => driver::DriverClass::Accelerator,
            DriverClass::Device => driver::DriverClass::Device,
        }
    }
}

impl TryFrom<driver::DriverClass> for DriverClass {
    type Error = ConvertError;

    fn try_from(class: driver::DriverClass) -> Result<DriverClass, ConvertError> {
        match class {
            driver::DriverClass::Core => Ok(DriverClass::Core),
            driver::DriverClass::Accelerator => Ok(DriverClass::Accelerator),
            driver::DriverClass::Device => Ok(DriverClass::Device),
            driver::DriverClass::Unspecified => {
                Err(ConvertError("the driver class is missing".to_owned()))
            }
        }
    }
}

impl From<Role> for driver::Role {
    fn from(role: Role) -> driver::Role {
        match role {
            Role::System => driver::Role::System,
            Role::User => driver::Role::User,
            Role::Assistant => driver::Role::Assistant,
            Role::Tool => driver::Role::Tool,
        }
    }
}

impl TryFrom<driver::Role> for Role {
    type Error = ConvertError;

    fn try_from(role: driver::Role) -> Result<Role, ConvertError> {
        match role {
            driver::Role::System => Ok(Role::System),
            driver::Role::User => Ok(Role::User),
            driver::Role::Assistant => Ok(Role::Assistant),
            driver::Role::Tool => Ok(Role::Tool),
            driver::Role::Unspecified => {
                Err(ConvertError("the message role is missing".to_owned()))
            }
        }
    }
}

impl From<Finish> for driver::Finish {
    fn from(finish: Finish) -> driver::Finish {
        match finish {
            Finish::Stop => driver::Finish::Stop,
            Finish::ToolCalls => driver::Finish::ToolCalls,
            Finish::Length => driver::Finish::Length,
            Finish::Other => driver::Finish::Other,
        }
    }
}

impl From<driver::Finish> for Finish {
    fn from(finish: driver::Finish) -> Finish {
        match finish {
            driver::Finish::Stop => Finish::Stop,
            driver::Finish::ToolCalls => Finish::ToolCalls,
            driver::Finish::Length => Finish::Length,
            driver::Finish::Other | driver::Finish::Unspecified => Finish::Other,
        }
    }
}

impl From<Usage> for driver::Usage {
    fn from(usage: Usage) -> driver::Usage {
        driver::Usage {
            input: usage.input,
            output: usage.output,
            cached_input: usage.cached_input,
            cache_written: usage.cache_written,
        }
    }
}

impl From<driver::Usage> for Usage {
    fn from(usage: driver::Usage) -> Usage {
        Usage {
            input: usage.input,
            output: usage.output,
            cached_input: usage.cached_input,
            cache_written: usage.cache_written,
        }
    }
}

impl From<ToolCall> for driver::ToolCall {
    fn from(call: ToolCall) -> driver::ToolCall {
        driver::ToolCall {
            id: call.id,
            name: call.name,
            arguments_json: text_of(&call.arguments),
        }
    }
}

impl TryFrom<driver::ToolCall> for ToolCall {
    type Error = ConvertError;

    fn try_from(call: driver::ToolCall) -> Result<ToolCall, ConvertError> {
        Ok(ToolCall {
            arguments: json(&call.arguments_json, "the tool call arguments")?,
            id: call.id,
            name: call.name,
        })
    }
}

impl From<ToolSpec> for driver::ToolSpec {
    fn from(spec: ToolSpec) -> driver::ToolSpec {
        driver::ToolSpec {
            name: spec.name,
            description: spec.description,
            parameters_json: text_of(&spec.parameters),
        }
    }
}

impl TryFrom<driver::ToolSpec> for ToolSpec {
    type Error = ConvertError;

    fn try_from(spec: driver::ToolSpec) -> Result<ToolSpec, ConvertError> {
        Ok(ToolSpec {
            parameters: json(&spec.parameters_json, "the tool parameters")?,
            name: spec.name,
            description: spec.description,
        })
    }
}

impl From<CacheHint> for driver::CacheHint {
    fn from(hint: CacheHint) -> driver::CacheHint {
        driver::CacheHint {
            message_index: hint.message_index as u64,
        }
    }
}

impl TryFrom<driver::CacheHint> for CacheHint {
    type Error = ConvertError;

    fn try_from(hint: driver::CacheHint) -> Result<CacheHint, ConvertError> {
        usize::try_from(hint.message_index)
            .map(|message_index| CacheHint { message_index })
            .map_err(|_| ConvertError("the cache hint index does not fit".to_owned()))
    }
}

impl From<MessageImage> for driver::Image {
    fn from(shown: MessageImage) -> driver::Image {
        driver::Image {
            name: shown.name,
            text_offset: shown.at as u64,
            media_type: shown.image.format.media_type().to_owned(),
            content: shown.content,
        }
    }
}

impl TryFrom<driver::Image> for MessageImage {
    type Error = ConvertError;

    fn try_from(shown: driver::Image) -> Result<MessageImage, ConvertError> {
        let refused =
            |problem: String| ConvertError(format!("the image `{}` {problem}", shown.name));
        let image = ImageRef::of(&shown.content).map_err(refused)?;
        let at = usize::try_from(shown.text_offset)
            .map_err(|_| refused("is not inside the text of its message".to_owned()))?;
        Ok(MessageImage {
            name: shown.name,
            at,
            image,
            content: shown.content,
        })
    }
}

impl From<Message> for driver::Message {
    fn from(message: Message) -> driver::Message {
        driver::Message {
            role: driver::Role::from(message.role) as i32,
            text: message.text,
            tool_calls: message.tool_calls.into_iter().map(Into::into).collect(),
            tool_call_id: message.tool_call_id,
            images: message.images.into_iter().map(Into::into).collect(),
            echo: message.echo,
        }
    }
}

impl TryFrom<driver::Message> for Message {
    type Error = ConvertError;

    fn try_from(message: driver::Message) -> Result<Message, ConvertError> {
        let role = driver::Role::try_from(message.role)
            .map_err(|_| ConvertError(format!("unknown message role {}", message.role)))
            .and_then(Role::try_from)?;
        let message = Message {
            role,
            text: message.text,
            tool_calls: message
                .tool_calls
                .into_iter()
                .map(ToolCall::try_from)
                .collect::<Result<_, _>>()?,
            tool_call_id: message.tool_call_id,
            images: message
                .images
                .into_iter()
                .map(MessageImage::try_from)
                .collect::<Result<_, _>>()?,
            echo: message.echo,
        };
        message.parts().map_err(ConvertError)?;
        Ok(message)
    }
}

impl From<OutputSchema> for driver::OutputSchema {
    fn from(output: OutputSchema) -> driver::OutputSchema {
        driver::OutputSchema {
            name: output.name,
            schema_json: text_of(&output.schema),
        }
    }
}

impl TryFrom<driver::OutputSchema> for OutputSchema {
    type Error = ConvertError;

    fn try_from(output: driver::OutputSchema) -> Result<OutputSchema, ConvertError> {
        Ok(OutputSchema {
            name: output.name,
            schema: json(&output.schema_json, "an output schema")?,
        })
    }
}

impl From<CpuRequest> for driver::GenerateRequest {
    fn from(request: CpuRequest) -> driver::GenerateRequest {
        driver::GenerateRequest {
            messages: request.messages.into_iter().map(Into::into).collect(),
            tools: request.tools.into_iter().map(Into::into).collect(),
            max_tokens: request.max_tokens,
            temperature: request.temperature,
            seed: request.seed,
            cache_hints: request.cache_hints.into_iter().map(Into::into).collect(),
            output: request.output.map(Into::into),
        }
    }
}

impl TryFrom<driver::GenerateRequest> for CpuRequest {
    type Error = ConvertError;

    fn try_from(request: driver::GenerateRequest) -> Result<CpuRequest, ConvertError> {
        Ok(CpuRequest {
            messages: request
                .messages
                .into_iter()
                .map(Message::try_from)
                .collect::<Result<_, _>>()?,
            tools: request
                .tools
                .into_iter()
                .map(ToolSpec::try_from)
                .collect::<Result<_, _>>()?,
            max_tokens: request.max_tokens,
            temperature: request.temperature,
            seed: request.seed,
            cache_hints: request
                .cache_hints
                .into_iter()
                .map(CacheHint::try_from)
                .collect::<Result<_, _>>()?,
            output: request.output.map(OutputSchema::try_from).transpose()?,
        })
    }
}

impl From<OpSpec> for driver::OpSpec {
    fn from(spec: OpSpec) -> driver::OpSpec {
        driver::OpSpec {
            name: spec.name,
            description: spec.description,
            parameters_json: text_of(&spec.parameters),
            confidentiality: driver::Confidentiality::from(spec.confidentiality) as i32,
            exports: spec.exports,
            pure: !spec.effects,
            phrases: spec.phrases,
            class: driver::OpClass::from(spec.class) as i32,
            mode: spec.mode,
            destinations: spec.destinations,
            returns_json: spec.returns.map(|schema| text_of(&Value::from(schema))),
        }
    }
}

impl TryFrom<driver::OpSpec> for OpSpec {
    type Error = ConvertError;

    fn try_from(spec: driver::OpSpec) -> Result<OpSpec, ConvertError> {
        Ok(OpSpec {
            parameters: json(&spec.parameters_json, "the operation parameters")?,
            confidentiality: confidentiality_from_wire(spec.confidentiality),
            name: spec.name,
            description: spec.description,
            exports: spec.exports,
            effects: !spec.pure,
            class: op_class_from_wire(spec.class),
            mode: spec.mode,
            destinations: spec.destinations,
            phrases: spec.phrases,
            returns: spec.returns_json.as_deref().map(result_type).transpose()?,
        })
    }
}

impl From<Manifest> for driver::Manifest {
    fn from(manifest: Manifest) -> driver::Manifest {
        driver::Manifest {
            driver: manifest.driver,
            version: manifest.version,
            class: driver::DriverClass::from(manifest.class) as i32,
            abi: manifest.abi,
            flags: manifest.flags,
            ops: manifest.ops.into_iter().map(Into::into).collect(),
        }
    }
}

impl TryFrom<driver::Manifest> for Manifest {
    type Error = ConvertError;

    fn try_from(manifest: driver::Manifest) -> Result<Manifest, ConvertError> {
        let class = driver::DriverClass::try_from(manifest.class)
            .map_err(|_| ConvertError(format!("unknown driver class {}", manifest.class)))
            .and_then(DriverClass::try_from)?;
        Ok(Manifest {
            class,
            driver: manifest.driver,
            version: manifest.version,
            abi: manifest.abi,
            flags: manifest.flags,
            ops: manifest
                .ops
                .into_iter()
                .map(OpSpec::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}
