use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use grusmi_abi::{Finish, ToolCall, Usage};
use grusmi_hal::{
    ARGUMENTS_MESSAGE, CoreEvent, CoreStream, DriverError, TEXT_PIECE, json_cost, within_arguments,
    within_message,
};
use grusmi_proto::Message;
use grusmi_proto::driver as wire;
use grusmi_proto::driver::core_event::Event;
use tokio_stream::Stream;

fn pieces(mut text: String) -> VecDeque<CoreEvent> {
    let mut pieces = VecDeque::new();
    while text.len() > TEXT_PIECE {
        let mut end = TEXT_PIECE;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let rest = text.split_off(end);
        pieces.push_back(CoreEvent::Text(text));
        text = rest;
    }
    pieces.push_back(CoreEvent::Text(text));
    pieces
}

pub(crate) struct Outgoing {
    events: CoreStream,
    waiting: VecDeque<CoreEvent>,
}

impl Outgoing {
    pub(crate) fn new(events: CoreStream) -> Outgoing {
        Outgoing {
            events,
            waiting: VecDeque::new(),
        }
    }
}

impl Stream for Outgoing {
    type Item = Result<wire::CoreEvent, DriverError>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(event) = self.waiting.pop_front() {
                let event = event_to_wire(event);
                let fits = within_message("a tool call", event.encoded_len(), ARGUMENTS_MESSAGE);
                return Poll::Ready(Some(fits.map(|()| event)));
            }
            match self.events.as_mut().poll_next(context) {
                Poll::Ready(Some(Ok(CoreEvent::Text(text)))) => self.waiting = pieces(text),
                Poll::Ready(Some(Ok(event))) => self.waiting.push_back(event),
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Some(Err(error))),
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

fn event_to_wire(event: CoreEvent) -> wire::CoreEvent {
    let event = match event {
        CoreEvent::Text(text) => Event::Text(text),
        CoreEvent::ToolCall(call) => Event::ToolCall(wire::ToolCall::from(call)),
        CoreEvent::Usage(usage) => Event::Usage(wire::Usage::from(usage)),
        CoreEvent::Quota(remaining) => Event::Quota(remaining),
        CoreEvent::Finish(finish) => Event::Finish(wire::Finish::from(finish) as i32),
        CoreEvent::Echo(echo) => Event::Echo(echo),
    };
    wire::CoreEvent { event: Some(event) }
}

pub(crate) fn event_from_wire(event: wire::CoreEvent) -> Result<CoreEvent, DriverError> {
    let permanent = |reason: String| DriverError::Permanent { reason };
    match event.event {
        None => Err(permanent("the driver sent an empty event".to_owned())),
        Some(Event::Text(text)) => Ok(CoreEvent::Text(text)),
        Some(Event::ToolCall(call)) => {
            within_arguments(json_cost(&call.arguments_json))?;
            ToolCall::try_from(call)
                .map(CoreEvent::ToolCall)
                .map_err(|error| permanent(error.to_string()))
        }
        Some(Event::Usage(usage)) => Ok(CoreEvent::Usage(Usage::from(usage))),
        Some(Event::Quota(remaining)) => Ok(CoreEvent::Quota(remaining)),
        Some(Event::Echo(echo)) => Ok(CoreEvent::Echo(echo)),
        Some(Event::Finish(finish)) => Ok(CoreEvent::Finish(
            wire::Finish::try_from(finish).map_or(Finish::Other, Finish::from),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_that_would_take_too_much_are_never_parsed() {
        let event = wire::CoreEvent {
            event: Some(Event::ToolCall(wire::ToolCall {
                id: "c".to_owned(),
                name: "fs.read".to_owned(),
                arguments_json: "{".repeat(10_000),
            })),
        };
        let Err(DriverError::Permanent { reason }) = event_from_wire(event) else {
            panic!("accepted");
        };
        assert!(reason.starts_with("EMSGSIZE: "), "{reason}");
    }
}
