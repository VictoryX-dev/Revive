//! Shared plumbing for every ReVIve crate and tool.
//!
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`env`]: environment lookup with backward-compatible `VICTORYX_*` fallback.
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.
//! * [`own_threads`]: this process's threads, without a list of the whole PC's.
//! * [`stdio`]: hooks into the app's standard output relay (child
//!   processes, deliberate exits).

pub mod config;
pub mod env;
pub mod i18n;
pub mod logging;
pub mod own_threads;
pub mod pad;
pub mod policy;
pub mod stdio;
pub mod switch;

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};

/// Native ultrawide output selected and verified by the runner before GPU startup.
pub static NATIVE_OUTPUT: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
