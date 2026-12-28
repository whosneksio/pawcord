//! Puts code of ours into a running program: by its import table, by the start of a function, and, for
//! a program that was just started, by loading a DLL before its first instruction.

mod cache;
mod guard;
mod iat;
pub mod inject;
mod inline;
mod resolution;

pub use cache::{Cached, OffsetCache};
pub use guard::HookGuard;
pub use iat::{IatHook, make_writable};
pub use inline::InlineHook;
pub use resolution::{
    Detour, InstallReport, ResolutionPlan, Resolved, Strategy, Target, TargetId, TargetReport,
    TargetState,
};

#[derive(Debug, thiserror::Error)]
pub enum HookError {
    #[error("the program does not import {symbol} from {dll}")]
    NotImported { dll: String, symbol: String },
    #[error("could not change memory protection: {0}")]
    Protection(#[from] windows::core::Error),
    #[error("the function could not be hooked: {0:?}")]
    Inline(minhook::MH_STATUS),
    #[error("the import has no address yet")]
    Unbound,
}
