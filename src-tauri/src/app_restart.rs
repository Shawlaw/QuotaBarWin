//! Application restart through a detached shell.
//!
//! `AppHandle::restart` spawns the successor before this process exits, and
//! the successor immediately loses the single-instance race for the app's
//! mutex: it gets redirected into the still-running old instance and exits,
//! then the old instance exits too — nothing survives. Restarting through a
//! detached shell that outlives this process, waits for it to fully exit, and
//! only then starts the exe again avoids that.

use std::{ffi::OsString, path::Path};

use tauri::AppHandle;

/// The arguments this instance was started with, without the executable.
pub(crate) fn launch_arguments() -> Vec<OsString> {
    arguments_after_executable(std::env::args_os())
}

fn arguments_after_executable<I: IntoIterator<Item = OsString>>(args: I) -> Vec<OsString> {
    args.into_iter().skip(1).collect()
}

/// Exits this instance and starts the exe again with `arguments`.
///
/// An automatic restart passes [`launch_arguments`] so a hidden start stays
/// hidden; a restart the user asks for starts without arguments so the main
/// window shows that the app is back.
pub(crate) fn restart_app(app: &AppHandle, arguments: &[OsString]) {
    let exe_path = std::env::current_exe().ok();
    #[cfg(windows)]
    if let Some(exe_path) = exe_path {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        // Execute the exe directly instead of 'start': ShellExecute can be
        // policy-blocked, while CreateProcess via cmd works everywhere. The
        // detached shell then waits for the relaunched app, which is fine.
        let _ = Command::new("cmd")
            .raw_arg(detached_restart_script(&exe_path, arguments))
            .creation_flags(DETACHED_PROCESS)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = (exe_path, arguments);
    }
    app.exit(0);
}

/// The command line handed to `cmd`: wait for this process to exit, then
/// start the exe with its arguments.
#[cfg(windows)]
fn detached_restart_script(exe_path: &Path, arguments: &[OsString]) -> String {
    let mut script = format!("/C timeout /t 2 /nobreak >nul & \"{}\"", exe_path.display());
    for argument in arguments {
        // Quotes would end the argument early and turn the rest into a new
        // command; none of the app's arguments needs them.
        let argument = argument.to_string_lossy().replace('"', "");
        script.push_str(" \"");
        script.push_str(&argument);
        script.push('"');
    }
    script
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_arguments_skip_the_executable() {
        let args = ["QuotaBarWin.exe".into(), "--hidden".into()];

        assert_eq!(arguments_after_executable(args), ["--hidden"]);
    }

    #[cfg(windows)]
    #[test]
    fn restart_script_waits_then_runs_the_exe_with_arguments() {
        let arguments = ["--hidden".into(), "a b".into()];
        let script = detached_restart_script(Path::new(r"D:\Apps\QuotaBarWin.exe"), &arguments);

        assert_eq!(
            script,
            "/C timeout /t 2 /nobreak >nul & \"D:\\Apps\\QuotaBarWin.exe\" \"--hidden\" \"a b\""
        );
    }

    #[cfg(windows)]
    #[test]
    fn restart_script_quotes_the_executable_path_and_strips_embedded_quotes() {
        let arguments = ["--name=\"x".into()];
        let script = detached_restart_script(Path::new(r"C:\Apps\QuotaBarWin.exe"), &arguments);

        assert_eq!(
            script,
            "/C timeout /t 2 /nobreak >nul & \"C:\\Apps\\QuotaBarWin.exe\" \"--name=x\""
        );
    }
}
