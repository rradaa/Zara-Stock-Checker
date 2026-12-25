use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

#[cfg(windows)]
use windows_sys::Win32::Foundation::HWND;
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::{Beep, MessageBeep};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, SetForegroundWindow,
    SetWindowPos, ShowWindow, HWND_TOPMOST, MB_ICONASTERISK, MB_ICONEXCLAMATION, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE,
};

const POWERSHELL_TOAST_AUMID: &str =
    r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe";

/// Builds valid Windows ToastGeneric XML with escaped content and optional silent audio.
pub fn build_toast_xml(title: &str, body: &str, urgent: bool, silent: bool) -> String {
    let title = escape_xml(title);
    let body = escape_xml(body);
    let duration_attr = if urgent { "long" } else { "short" };
    let audio_node = if silent {
        r#"<audio silent="true"/>"#
    } else {
        ""
    };
    format!(
        r#"<toast duration="{duration_attr}"><visual><binding template="ToastGeneric"><text>{title}</text><text>{body}</text></binding></visual>{audio_node}</toast>"#
    )
}

/// Encodes a PowerShell script as UTF-16LE Base64 for `-EncodedCommand`,
/// completely avoiding Windows command-line quote stripping and codepage corruption.
pub fn encode_powershell_command(script: &str) -> String {
    let mut utf16le_bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16le_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64_encode(&utf16le_bytes)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Fires a native Windows toast notification (non-blocking, hidden console).
/// Uses `-EncodedCommand` (UTF-16LE Base64) so XML quotes and Turkish UTF-8 characters
/// are preserved intact without shell parsing issues.
pub fn send_windows_toast(title: &str, body: &str, urgent: bool, silent: bool) {
    let xml = build_toast_xml(title, body, urgent, silent);
    let ps_xml = xml.replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference='Stop';\n\
         [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null;\n\
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null;\n\
         $xml = New-Object Windows.Data.Xml.Dom.XmlDocument;\n\
         $xml.LoadXml('{ps_xml}');\n\
         $toast = [Windows.UI.Notifications.ToastNotification]::new($xml);\n\
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{POWERSHELL_TOAST_AUMID}').Show($toast);"
    );
    let encoded = encode_powershell_command(&script);

    std::thread::spawn(move || {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use std::process::Command;

            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let _ = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-EncodedCommand",
                    &encoded,
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        #[cfg(not(windows))]
        {
            let _ = encoded;
        }
    });
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control() {
            out.push(' ');
        } else {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&apos;"),
                _ => out.push(c),
            }
        }
    }
    out
}

/// Coordinates continuous or one-shot Size M audible alarms so they can be
/// silenced instantaneously from the UI, ESC key, or red-alert dock.
#[derive(Clone, Default)]
pub struct AlarmController {
    active: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

impl AlarmController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_ringing(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        self.active.store(false, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn trigger_m_alarm(&self, continuous: bool, muted: bool) {
        if muted {
            self.stop();
            return;
        }

        if !continuous {
            self.stop();
            play_sound_cue(true);
            return;
        }

        let my_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.active.store(true, Ordering::Release);

        let active = Arc::clone(&self.active);
        let generation = Arc::clone(&self.generation);

        std::thread::spawn(move || {
            while active.load(Ordering::Acquire) && generation.load(Ordering::Acquire) == my_gen {
                play_urgent_m_pulse_sync();

                // Repeat roughly every 3.2 seconds, waking quickly when stopped
                for _ in 0..32 {
                    if !active.load(Ordering::Acquire)
                        || generation.load(Ordering::Acquire) != my_gen
                    {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        });
    }
}

fn play_urgent_m_pulse_sync() {
    #[cfg(windows)]
    unsafe {
        let _ = Beep(880, 140);
        std::thread::sleep(std::time::Duration::from_millis(60));
        let _ = Beep(1175, 140);
        std::thread::sleep(std::time::Duration::from_millis(60));
        let _ = Beep(1397, 220);
        let _ = MessageBeep(MB_ICONEXCLAMATION);
    }
}

/// Plays a crisp audible Windows cue on a background thread so UI never blocks.
pub fn play_sound_cue(urgent_m: bool) {
    std::thread::spawn(move || {
        #[cfg(windows)]
        unsafe {
            if urgent_m {
                play_urgent_m_pulse_sync();
            } else {
                // Subtle single chime for other sizes
                let _ = Beep(660, 120);
                let _ = MessageBeep(MB_ICONASTERISK);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = urgent_m;
        }
    });
}

/// Restores a minimized window BEFORE transitioning to borderless fullscreen,
/// avoiding calling SW_RESTORE after fullscreen has already been applied.
#[cfg(windows)]
pub fn restore_if_minimized(hwnd: isize) {
    unsafe {
        let handle = hwnd as HWND;
        if IsIconic(handle) != 0 {
            let _ = ShowWindow(handle, SW_RESTORE);
        }
    }
}

/// Forces the given HWND to the foreground on Windows (best-effort) when Size M arrives,
/// using AttachThreadInput to bypass Windows foreground-lock restrictions when possible.
#[cfg(windows)]
pub fn force_window_foreground(hwnd: isize) {
    unsafe {
        let handle = hwnd as HWND;
        let fg_hwnd = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg_hwnd.is_null() {
            GetWindowThreadProcessId(fg_hwnd, std::ptr::null_mut())
        } else {
            0
        };

        let attached =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(fg_tid, cur_tid, 1) != 0;

        let _ = SetWindowPos(
            handle,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = BringWindowToTop(handle);
        let _ = SetForegroundWindow(handle);

        if attached {
            let _ = AttachThreadInput(fg_tid, cur_tid, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_xml_and_strips_control_chars() {
        assert_eq!(
            escape_xml("M & L <Stokta> \"Test\" 'ok'\r\nnext"),
            "M &amp; L &lt;Stokta&gt; &quot;Test&quot; &apos;ok&apos;  next"
        );
    }

    #[test]
    fn builds_valid_toast_xml_with_optional_silence() {
        let normal = build_toast_xml(
            "Zara Stok Uyarısı",
            "L bedeni stokta · ÇİFT TARAFLI",
            false,
            false,
        );
        assert!(normal.contains(r#"duration="short""#));
        assert!(normal.contains(r#"template="ToastGeneric""#));
        assert!(normal.contains("Zara Stok Uyarısı"));
        assert!(!normal.contains("silent=\"true\""));

        let muted = build_toast_xml("M BEDENİ", "Test", true, true);
        assert!(muted.contains(r#"duration="long""#));
        assert!(muted.contains(r#"<audio silent="true"/>"#));
    }

    #[test]
    fn encodes_powershell_utf16le_base64_correctly() {
        // "hi" -> UTF-16LE bytes: [0x68, 0x00, 0x69, 0x00] -> Base64: "aABpAA=="
        assert_eq!(encode_powershell_command("hi"), "aABpAA==");
    }

    #[cfg(windows)]
    #[test]
    fn powershell_encoded_toast_xml_parses_and_creates_winrt_notification() {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let xml = build_toast_xml(
            "Zara Stok Uyarısı",
            "L bedeni stokta · ÇİFT TARAFLI SUNİ KÜRK CEKET & 'Test'",
            false,
            true,
        );
        let ps_xml = xml.replace('\'', "''");
        let script = format!(
            "$ErrorActionPreference='Stop';\n\
             [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null;\n\
             [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null;\n\
             $xml = New-Object Windows.Data.Xml.Dom.XmlDocument;\n\
             $xml.LoadXml('{ps_xml}');\n\
             $toast = [Windows.UI.Notifications.ToastNotification]::new($xml);\n\
             if (-not $toast) {{ throw 'Toast object null' }}"
        );
        let encoded = encode_powershell_command(&script);
        let output = Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-EncodedCommand",
                &encoded,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .expect("powershell should execute");

        assert!(
            output.status.success(),
            "EncodedCommand toast XML test failed: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
