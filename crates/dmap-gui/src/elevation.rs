//! Optional Administrator elevation (UAC relaunch on Windows).
//!
//! `dmap-gui` launches cleanly as a Standard User without requiring a UAC manifest.
//! When the user selects an NTFS drive and clicks "Restart as Administrator", we invoke
//! `ShellExecuteW(..., "runas", ...)` passing `--select <TARGET>` so the elevated instance
//! pre-selects that target and waits for the user to start scanning whenever they are ready.

use std::path::Path;

/// Properly quotes a single command-line argument according to Windows `CommandLineToArgvW` rules.
///
/// In particular, trailing backslashes (such as `C:\`) must be doubled before the closing quote
/// so they do not escape the closing `"`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .bytes()
            .any(|b| b == b' ' || b == b'\t' || b == b'"' || b == b'\n' || b == b'\r')
    {
        return arg.to_string();
    }

    let mut out = String::with_capacity(arg.len() + 4);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            // Double all pending backslashes and escape the quote.
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    // Double any trailing backslashes so they do not escape the closing quote.
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Launches an elevated copy of the current executable targeting `target_path` (if provided).
///
/// Returns `Ok(())` when the OS accepted the elevation launch (caller should close the current
/// window), or `Err(message)` if the user cancelled UAC or launch failed.
#[cfg(windows)]
pub fn relaunch_elevated(target_path: Option<&Path>) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = std::env::current_exe()
        .map_err(|e| format!("Çalıştırılabilir dosya yolu alınamadı: {e}"))?;

    let verb_w: Vec<u16> = "runas\0".encode_utf16().collect();
    let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();

    let params_str = match target_path {
        Some(p) => {
            let p_str = p.to_string_lossy();
            format!("--select {}", quote_windows_arg(&p_str))
        }
        None => String::new(),
    };
    let params_w: Vec<u16> = params_str.encode_utf16().chain(Some(0)).collect();
    let params_ptr = if params_str.is_empty() {
        std::ptr::null()
    } else {
        params_w.as_ptr()
    };

    // SAFETY: All pointers are NUL-terminated UTF-16 buffers valid for the duration of the call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb_w.as_ptr(),
            exe_w.as_ptr(),
            params_ptr,
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };

    // Per Win32 documentation, ShellExecuteW returns a value > 32 on success.
    let code = result as isize;
    if code > 32 {
        Ok(())
    } else if code == 5 {
        Err("Yönetici yetkisi erişimi reddedildi.".to_string())
    } else {
        Err(format!(
            "Yönetici olarak yeniden başlatma iptal edildi veya başarısız oldu (kod: {code})."
        ))
    }
}

#[cfg(not(windows))]
pub fn relaunch_elevated(_target_path: Option<&Path>) -> Result<(), String> {
    Err("UAC yetki yükseltme yalnızca Windows üzerinde desteklenir.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_windows_arguments_safely() {
        assert_eq!(quote_windows_arg(r"C:\"), r"C:\");
        assert_eq!(quote_windows_arg(r"C:\Program Files"), r#""C:\Program Files""#);
        assert_eq!(
            quote_windows_arg(r"C:\Program Files\"),
            r#""C:\Program Files\\""#
        );
        assert_eq!(quote_windows_arg(r#"a "b" c"#), r#""a \"b\" c""#);
    }
}
