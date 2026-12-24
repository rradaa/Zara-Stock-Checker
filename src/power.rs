#[cfg(windows)]
use windows_sys::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
};

/// Prevents or re-enables Windows system sleep for the calling thread.
///
/// Must always be called from the main `tao` event-loop thread so execution
/// state remains tied to the application's UI lifetime and resets cleanly on exit.
pub fn apply_sleep_prevention(prevent_sleep: bool) {
    #[cfg(windows)]
    unsafe {
        let flags = if prevent_sleep {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        let _ = SetThreadExecutionState(flags);
    }

    #[cfg(not(windows))]
    {
        let _ = prevent_sleep;
    }
}
