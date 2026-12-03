//! Everything that differs between macOS and Windows: spawning agents without
//! console windows, killing whole process trees, opening links and files,
//! where data and fonts live, and foreground window checks.

#[cfg(unix)]
use std::time::{Duration, Instant};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Runs an agent in its own process group (Unix) or job-less group without a
/// console window (Windows), so Stop and idle release can end its whole tree.
pub fn background(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
}

/// Short helper commands: never flash a console window on Windows.
pub fn hidden(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Ends `child` and everything it started (Cursor's worker-server, shells).
pub fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        let group = -(child.id() as libc::pid_t);
        unsafe { libc::kill(group, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            // A group can outlive its leader.
            if unsafe { libc::kill(group, 0) } != 0 {
                break;
            }
            let _ = child.try_wait();
            std::thread::sleep(Duration::from_millis(20));
        }
        unsafe { libc::kill(group, libc::SIGKILL) };
    }
    #[cfg(windows)]
    {
        // /T also ends children the CLI started (node workers, shells).
        let _ = hidden(&mut Command::new(system32("taskkill.exe")))
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
pub fn system32(program: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join(program)
}

#[cfg(windows)]
pub fn owns_foreground_window() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_null() {
        return false;
    }
    let mut process_id = 0;
    unsafe { GetWindowThreadProcessId(foreground, &mut process_id) };
    process_id == std::process::id()
}

/// Opens a URL, file or folder with the system handler.
#[cfg(not(windows))]
pub fn open(target: impl AsRef<std::ffi::OsStr>) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/open");
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut command = Command::new("xdg-open");
    let status = hidden(&mut command)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("Không mở được liên kết."))
    }
}

/// Delegate browser, folder and file launching to the Windows shell.
#[cfg(windows)]
pub fn open(target: impl AsRef<std::ffi::OsStr>) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let mut value: Vec<u16> = target.as_ref().encode_wide().collect();
    if value.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Đường dẫn không hợp lệ.",
        ));
    }
    value.push(0);
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            null(),
            value.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if result > 32 {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "Windows không mở được liên kết hoặc thư mục (mã {result})."
        )))
    }
}

/// The user's home folder.
pub fn home() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// Map AI's data folder (history, profiles, engines, update feed).
pub fn data_root() -> PathBuf {
    if let Some(path) = std::env::var_os("MACH_DATA_DIR") {
        return PathBuf::from(path);
    }
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("Mach")
    }
    #[cfg(not(windows))]
    {
        home()
            .unwrap_or_else(std::env::temp_dir)
            .join("Library/Application Support/Mach")
    }
}

/// Folders where agent CLIs are commonly installed, beyond PATH.
pub fn agent_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = home();
    if let Some(home) = &home {
        dirs.extend([
            home.join(".local/bin"),
            home.join("bin"),
            home.join(".antigravity/antigravity/bin"),
        ]);
    }
    #[cfg(windows)]
    {
        let env = |key: &str| std::env::var_os(key).map(PathBuf::from);
        if let Some(appdata) = env("APPDATA") {
            dirs.push(appdata.join("npm"));
        }
        if let Some(local) = env("LOCALAPPDATA") {
            dirs.extend([
                local.join("cursor-agent"),
                local.join("agy").join("bin"),
                local.join("Claude").join("bin"),
                local.join("Programs").join("cursor-agent"),
                local.join("Programs").join("Antigravity").join("bin"),
                local.join("Programs").join("Antigravity CLI"),
                local.join("Microsoft").join("WinGet").join("Links"),
                local.join("pnpm"),
            ]);
        }
        if let Some(home) = &home {
            dirs.extend([
                home.join(".bun").join("bin"),
                home.join("scoop").join("shims"),
            ]);
        }
        if let Some(files) = env("ProgramFiles") {
            dirs.push(files.join("nodejs"));
        }
    }
    #[cfg(not(windows))]
    {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    dirs
}

/// File names a CLI may have in a folder (`claude.exe`, `codex.cmd`, …).
pub fn executable_names(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        ["exe", "cmd", "bat"]
            .iter()
            .map(|ext| format!("{name}.{ext}"))
            .collect()
    }
    #[cfg(not(windows))]
    {
        vec![name.to_owned()]
    }
}

pub fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// UI fonts: (regular, medium, bold, monospace), each as (path, face index).
pub fn ui_fonts() -> [(&'static str, u32); 4] {
    #[cfg(windows)]
    {
        [
            (r"C:\Windows\Fonts\segoeui.ttf", 0),
            (r"C:\Windows\Fonts\seguisb.ttf", 0),
            (r"C:\Windows\Fonts\segoeuib.ttf", 0),
            (r"C:\Windows\Fonts\CascadiaMono.ttf", 0),
        ]
    }
    #[cfg(not(windows))]
    {
        [
            ("/System/Library/Fonts/HelveticaNeue.ttc", 0),
            ("/System/Library/Fonts/HelveticaNeue.ttc", 10),
            ("/System/Library/Fonts/HelveticaNeue.ttc", 1),
            ("/System/Library/Fonts/SFNSMono.ttf", 0),
        ]
    }
}

/// Fallback monospace font when the preferred one is missing.
pub fn mono_fallback() -> Option<&'static str> {
    if cfg!(windows) {
        Some(r"C:\Windows\Fonts\consola.ttf")
    } else {
        None
    }
}

/// Command that starts a CLI. Cursor's Windows launcher is a `.cmd` wrapper
/// around its bundled `node.exe`; starting node directly skips cmd.exe and its
/// argument-quoting limits.
pub fn cli(binary: &Path) -> Command {
    if cfg!(windows)
        && binary
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd"))
    {
        if let Some(dir) = binary.parent() {
            let (node, script) = (dir.join("node.exe"), dir.join("index.js"));
            if node.is_file() && script.is_file() {
                let mut command = Command::new(node);
                command.arg(script);
                return command;
            }
        }
    }
    Command::new(binary)
}

/// Keeps the computer from sleeping while the phone remote is on, so the
/// agents stay reachable after the screen locks. Applies to the calling
/// thread, which is the UI thread for the whole life of the app.
pub fn keep_awake(on: bool) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{
            SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
        };
        let flags = if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS };
        unsafe { SetThreadExecutionState(flags) };
    }
    #[cfg(not(windows))]
    let _ = on;
}
