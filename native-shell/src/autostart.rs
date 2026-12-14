use std::os::windows::process::CommandExt;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED_KEY: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const VALUE_NAME: &str = "WinNativeShell";
const TASK_NAME: &str = "WinNativeShell_Logon";

/// Register the current executable in Windows native HKCU Run (plus StartupApproved active flag
/// and opportunistic immediate logon task) for zero-UAC, zero-delay native logon startup.
pub fn register_autostart() -> Result<(), String> {
    let exe_path = std::env::current_exe()
        .map_err(|e| format!("Failed to get current exe path: {e}"))?;
    let exe_str = exe_path.to_string_lossy();
    let quoted = format!("\"{exe_str}\"");

    let status = Command::new("reg")
        .args([
            "add",
            RUN_KEY,
            "/v",
            VALUE_NAME,
            "/t",
            "REG_SZ",
            "/d",
            &quoted,
            "/f",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("Failed to run reg add: {e}"))?;

    // Ensure Windows Startup Manager never marks WinNativeShell as disabled or startup-delayed
    let _ = Command::new("reg")
        .args([
            "add",
            APPROVED_KEY,
            "/v",
            VALUE_NAME,
            "/t",
            "REG_BINARY",
            "/d",
            "020000000000000000000000",
            "/f",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    // Opportunistic immediate logon scheduled task (silently ignored if non-elevated policy blocks ONLOGON)
    let _ = Command::new("schtasks")
        .args([
            "/Create",
            "/TN",
            TASK_NAME,
            "/TR",
            &quoted,
            "/SC",
            "ONLOGON",
            "/F",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    if status.success() {
        Ok(())
    } else {
        Err(format!("reg add exited with status: {status}"))
    }
}

/// Remove the Windows native Run auto-start entry and logon task.
pub fn unregister_autostart() -> Result<(), String> {
    let _ = Command::new("reg")
        .args(["delete", APPROVED_KEY, "/v", VALUE_NAME, "/f"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    let _ = Command::new("schtasks")
        .args(["/Delete", "/TN", TASK_NAME, "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    let status = Command::new("reg")
        .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("Failed to run reg delete: {e}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("reg delete exited with status: {status}"))
    }
}
