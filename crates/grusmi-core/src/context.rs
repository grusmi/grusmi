use std::num::NonZeroU32;

use grusmi_abi::{Message, ToolSpec};

pub const RESPONSE_RESERVE: u64 = 1_024;
const LEAST_OUTPUT_LIMIT: u64 = 8_192;
const MOST_OUTPUT_LIMIT: u64 = 32_000;
const RESERVED_FRACTION: u64 = 10;
const MOST_CHARS_PER_TOKEN: u64 = 4;
const LIKELY_TOKENS_PER_100_CHARS: u64 = 33;

pub fn reserve(window: u64) -> u64 {
    RESPONSE_RESERVE.max(window.div_ceil(RESERVED_FRACTION))
}

pub fn output_limit(window: u64, wanted: Option<NonZeroU32>) -> u32 {
    let limit = wanted.map_or_else(
        || reserve(window).clamp(LEAST_OUTPUT_LIMIT, MOST_OUTPUT_LIMIT),
        |wanted| u64::from(wanted.get()),
    );
    u32::try_from(limit.min(window)).unwrap_or(u32::MAX)
}

pub fn room(window: u64) -> u64 {
    window.saturating_sub(reserve(window))
}

pub fn likely_tokens(chars: u64) -> u64 {
    chars
        .saturating_mul(LIKELY_TOKENS_PER_100_CHARS)
        .div_ceil(100)
}

pub fn may_fit(chars: u64, window: u64) -> bool {
    chars.div_ceil(MOST_CHARS_PER_TOKEN) <= room(window)
}

pub fn surely_fits(chars: u64, window: u64) -> bool {
    likely_tokens(chars) <= room(window)
}

fn chars(text: &str) -> u64 {
    text.chars().count() as u64
}

fn message_chars(message: &Message) -> u64 {
    let calls: u64 = message
        .tool_calls
        .iter()
        .map(|call| chars(&call.name) + chars(&call.arguments.to_string()))
        .sum();
    let kept = |text: &Option<String>| text.as_deref().map_or(0, chars);
    kept(&message.text) + kept(&message.echo) + calls
}

pub fn message_tokens(message: &Message) -> u64 {
    message_chars(message) / 4
}

fn tool_chars(tool: &ToolSpec) -> u64 {
    chars(&tool.name) + chars(&tool.description) + chars(&tool.parameters.to_string())
}

pub fn request_chars<'a>(
    messages: &[Message],
    tools: impl IntoIterator<Item = &'a ToolSpec>,
) -> u64 {
    messages.iter().map(message_chars).sum::<u64>() + tools.into_iter().map(tool_chars).sum::<u64>()
}

pub fn conversation_tokens(chars: u64) -> u64 {
    chars / 4 + RESPONSE_RESERVE
}

pub fn estimate_tokens<'a>(
    messages: &[Message],
    tools: impl IntoIterator<Item = &'a ToolSpec>,
) -> u64 {
    conversation_tokens(request_chars(messages, tools))
}
