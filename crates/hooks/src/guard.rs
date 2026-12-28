use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};

/// Switches a hook off for good after its first panic.
///
/// Only code of ours belongs inside. Phoenix is a Rust program too, and catching a panic that started in
/// another copy of the standard library aborts the process, so call the original function outside.
pub struct HookGuard {
    name: &'static str,
    tripped: AtomicBool,
}

impl HookGuard {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            tripped: AtomicBool::new(false),
        }
    }

    /// `None` once the hook is off: do what the original would have done.
    pub fn run<R>(&self, work: impl FnOnce() -> R) -> Option<R> {
        if self.tripped.load(Ordering::Relaxed) {
            return None;
        }
        let result = catch_unwind(AssertUnwindSafe(work));
        if result.is_err() {
            self.tripped.store(true, Ordering::Relaxed);
            tracing::error!(hook = self.name, "hook panicked and is off now");
        }
        result.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_panic_is_the_last() {
        let guard = HookGuard::new("test");
        assert_eq!(guard.run(|| 1), Some(1));
        assert_eq!(guard.run(|| -> i32 { panic!("on purpose") }), None);
        assert_eq!(guard.run(|| 1), None);
    }
}
