#![deny(clippy::print_stdout)]

pub mod assembler;
mod client;
pub mod completions;
pub mod echo;
mod program;
mod provider;
pub mod sse;
pub mod wire;

pub use client::RemoteModel;
pub use program::run;
pub use provider::{Answer, Outgoing, Provider, Settings, permanent, permanent_driver};
