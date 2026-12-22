//! `offline-update` screen: model, view, Netlink watcher, and runtime.

pub mod model;
pub mod netlink;
pub mod runtime;
pub mod view;

pub use model::{
    update, FailureEntry, Model, Msg, ReportSummary, ServiceState, UpdateReport, UpdateRun,
};
pub use view::view;
