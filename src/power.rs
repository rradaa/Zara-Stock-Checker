#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
#[cfg(windows)]
use windows_sys::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
};
#[cfg(windows)]
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};

#[cfg(windows)]
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const STARTUP_VALUE_NAME: &str = "ZaraStockChecker";

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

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

/// Checks whether the current user's Windows Run registry entry exists for this app.
pub fn is_launch_on_startup_enabled() -> bool {
    #[cfg(windows)]
    unsafe {
        let subkey = to_wide_null(RUN_SUBKEY);
        let value_name = to_wide_null(STARTUP_VALUE_NAME);
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let res = RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let _ = RegCloseKey(hkey);
        res == ERROR_SUCCESS
    }

    #[cfg(not(windows))]
    {
        false
    }
}

/// Adds or removes the app executable from `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn set_launch_on_startup(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    unsafe {
        let subkey = to_wide_null(RUN_SUBKEY);
        let value_name = to_wide_null(STARTUP_VALUE_NAME);
        let mut hkey: HKEY = std::ptr::null_mut();
        let open_rc = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if open_rc != ERROR_SUCCESS {
            return Err(format!("Windows Registry open failed (code {open_rc})"));
        }

        let result = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("Executable path unavailable: {e}"))?;
            let command = format!("\"{}\"", exe.display());
            let wide_cmd = to_wide_null(&command);
            let byte_len = (wide_cmd.len() * std::mem::size_of::<u16>()) as u32;
            let set_rc = RegSetValueExW(
                hkey,
                value_name.as_ptr(),
                0,
                REG_SZ,
                wide_cmd.as_ptr() as *const u8,
                byte_len,
            );
            if set_rc == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("Windows Registry write failed (code {set_rc})"))
            }
        } else {
            let del_rc = RegDeleteValueW(hkey, value_name.as_ptr());
            if del_rc == ERROR_SUCCESS || del_rc == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("Windows Registry delete failed (code {del_rc})"))
            }
        };

        let _ = RegCloseKey(hkey);
        result
    }

    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("Launch on startup is only supported on Windows".to_string())
    }
}
