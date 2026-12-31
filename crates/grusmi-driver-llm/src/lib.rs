#![deny(clippy::print_stdout)]

pub mod assembler;
mod client;
pub mod completions;
pub mod echo;
pub mod names;
mod program;
mod provider;
pub mod sse;
pub mod wire;

pub use client::RemoteModel;
pub use program::run;
pub use provider::{Answer, Outgoing, Provider, Refused, Settings, permanent, permanent_driver};
