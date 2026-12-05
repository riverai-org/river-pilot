#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]
pub mod auth;
pub mod backoff;
pub mod build;
pub mod chat;
pub mod compaction;
pub mod context;
pub mod coordinator;
pub mod dialect;
pub mod disk;
pub mod environment;
pub mod fixture;
pub mod hosted_search;
pub mod import;
pub mod interactions;
#[cfg(test)]
mod interactions_tests;
#[cfg(unix)]
pub mod isolation;
#[cfg(windows)]
#[path = "isolation_windows.rs"]
pub mod isolation;
pub mod item;
pub mod messages;
pub mod ops;
pub mod piped;
pub mod policy;
pub mod responses;
pub mod search;
pub mod skills;
#[cfg(unix)]
pub mod stop_signal;
#[cfg(windows)]
#[path = "stop_signal_windows.rs"]
pub mod stop_signal;
pub mod tmpdir;
#[cfg(unix)]
pub mod tool_parent;
#[cfg(windows)]
#[path = "tool_parent_windows.rs"]
pub mod tool_parent;
pub mod tools;

pub use auth::{AuthScheme, Credential, Endpoint, SessionAuth, SessionCredentials};
pub use backoff::{BusyScope, SharedBackoff};
pub use chat::ChatClient;
pub use coordinator::{
    Attachment, Breakdown, Event, Handle, HeldItem, History, Input, Prefix, SamplingSteer,
    Settings, Status, spawn,
};
pub use dialect::Dialect;
pub use hosted_search::HostedSearch;
pub use interactions::InteractionsClient;
pub use item::Item;
pub use messages::MessagesClient;
pub use policy::{Auto, Class, Policy};
pub use responses::{
    HeaderPolicy, HttpClient, ModelEntry, Preflight, ResponsesClient, RetryPolicy, RouteKind,
    Routing, Usage,
};
pub use skills::Skill;
pub use tools::{Approval, Effect, Host, Spec};
