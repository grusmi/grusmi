#[cfg(test)]
extern crate self as grusmi_core;

mod config;
pub mod context;
pub mod ending;
mod frame;
mod images;
pub mod interpreter;
pub mod ipc;
mod kernel;
mod listing;
pub mod memory;
mod pager;
mod parts;
mod pcb;
mod places;
mod policy;
pub mod process;
mod refusal;
mod registry;
pub mod resources;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

pub use config::{
    AUTO_REPLY, Budget, DEFAULT_CONTEXT_HIGH, DEFAULT_CONTEXT_TARGET, DEFAULT_MAX_PROCESSES,
    DEFAULT_MAX_WAITING, DomainSetup, KernelConfig, Policies, RetrySettings, ToolInfo,
};
pub use frame::{data_frame, framed_result};
pub use kernel::{Clearance, CoreInfo, JobEnd, KERNEL_SEMANTICS, Kernel, Step, call_digest};
pub use memory::{PageKind, PageState, stub_text};
pub use pager::LruPager;
pub use parts::parts;
pub use policy::{
    Admission, AdmissionView, BlockedView, CoreCandidate, Dispatch, DispatchView, DomainCandidate,
    DomainSelect, DomainView, PageView, Pager, PagerView, Placement, PlacementView, QueuedJob,
    ReadyProcess, Swapper,
};
pub use refusal::{clean_target, refused_target};
pub use registry::{Params, Registry};
