//! pawcord's window, the console that Windows opens with it. Closing it closes Phoenix too.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::System::Console::GetConsoleProcessList;

static WAITS: AtomicBool = AtomicBool::new(false);

/// Lets the user read what is in the window, if it would close with pawcord. A terminal stays anyway.
pub fn wait() {
    // SAFETY: the list is ours, and only as much is written as fits.
    let sharers = unsafe { GetConsoleProcessList(&mut [0; 2]) };
    if sharers == 1 {
        WAITS.store(true, Ordering::Release);
        println!("Press Enter to close this window.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

/// Whether pawcord has nothing left to do but [`wait`].
pub fn waits() -> bool {
    WAITS.load(Ordering::Acquire)
}
