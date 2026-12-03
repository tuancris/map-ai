use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{self, Command, Output, Stdio},
    time::{Duration, Instant},
};

const APP_ID: &str = "local.mach.desktop";
const BUNDLE_NAME: &str = "Map AI.app";
const WAIT_FOR_EXIT: Duration = Duration::from_secs(20);

fn output(command: &mut Command) -> io::Result<Output> {
    let output = command.output()?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(if detail.trim().is_empty() {
            format!(
                "{}: {}",
                command.get_program().to_string_lossy(),
                output.status
            )
        } else {
            detail.trim().chars().take(320).collect()
        }));
    }
    Ok(output)
}

fn plist(bundle: &Path, key: &str) -> io::Result<String> {
    let output = output(
        Command::new("/usr/bin/plutil")
            .args(["-extract", key, "raw", "-o", "-"])
            .arg(bundle.join("Contents/Info.plist")),
    )?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn verify_bundle(bundle: &Path, version: &str) -> io::Result<()> {
    if plist(bundle, "CFBundleIdentifier")? != APP_ID
        || plist(bundle, "CFBundleShortVersionString")? != version
        || plist(bundle, "CFBundleExecutable")? != "mach"
    {
        return Err(io::Error::other("Bộ cài có tên hoặc phiên bản không khớp."));
    }
    output(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(bundle),
    )?;
    Ok(())
}

pub fn installed_bundle() -> Option<PathBuf> {
    let executable = env::current_exe().ok()?.canonicalize().ok()?;
    let bundle = executable.ancestors().nth(3)?;
    let folder = bundle.parent()?;
    let personal = env::var_os("HOME").map(PathBuf::from)?.join("Applications");
    if bundle.extension()?.to_str()? == "app"
        && (folder == Path::new("/Applications") || folder == personal)
        && plist(bundle, "CFBundleIdentifier").ok().as_deref() == Some(APP_ID)
    {
        Some(bundle.to_path_buf())
    } else {
        None
    }
}

struct Scratch(Option<PathBuf>);

impl Scratch {
    fn new(parent: &Path) -> io::Result<Self> {
        let result = output(
            Command::new("/usr/bin/mktemp")
                .arg("-d")
                .arg(parent.join(".mapai-update.XXXXXX")),
        )?;
        let path = String::from_utf8(result.stdout).map_err(io::Error::other)?;
        Ok(Self(Some(PathBuf::from(path.trim_end_matches('\n')))))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().expect("active update staging directory")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_dir_all(path);
        }
    }
}

pub struct Prepared {
    scratch: Scratch,
    destination: PathBuf,
    version: String,
}

pub fn prepare(installer: &Path, destination: PathBuf, version: String) -> io::Result<Prepared> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("Thiếu thư mục Applications."))?;
    let scratch = Scratch::new(parent)?;
    let mount = scratch.path().join("disk");
    fs::create_dir(&mount)?;
    output(
        Command::new("/usr/bin/hdiutil")
            .arg("attach")
            .arg(installer)
            .args(["-readonly", "-nobrowse", "-noautoopen", "-mountpoint"])
            .arg(&mount),
    )?;

    let staged = scratch.path().join(BUNDLE_NAME);
    let copy = output(
        Command::new("/usr/bin/ditto")
            .arg(mount.join(BUNDLE_NAME))
            .arg(&staged),
    );
    if let Err(error) = output(Command::new("/usr/bin/hdiutil").arg("detach").arg(&mount)) {
        // Keep the directory if it still contains a mounted filesystem.
        let mut scratch = scratch;
        scratch.0.take();
        return Err(error);
    }
    copy?;
    verify_bundle(&staged, &version)?;
    Ok(Prepared {
        scratch,
        destination,
        version,
    })
}

impl Prepared {
    pub fn launch(mut self, root: &Path) -> io::Result<()> {
        Command::new(env::current_exe()?)
            .arg("--apply-local-update")
            .arg(process::id().to_string())
            .arg(&self.destination)
            .arg(self.scratch.path())
            .arg(&self.version)
            .arg(root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        self.scratch.0.take();
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn swap(first: &Path, second: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let first = CString::new(first.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let second = CString::new(second.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // Both paths are complete bundles on the same volume. The swap leaves the old bundle staged for rollback.
    let status = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            first.as_ptr(),
            libc::AT_FDCWD,
            second.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn swap(_first: &Path, _second: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Tính năng này cần macOS.",
    ))
}

fn register(bundle: &Path) {
    let _ = Command::new("/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister")
        .arg("-f").arg(bundle).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn reopen(bundle: &Path, root: &Path) -> io::Result<()> {
    let mut environment = std::ffi::OsString::from("MACH_DATA_DIR=");
    environment.push(root);
    output(
        Command::new("/usr/bin/open")
            .args(["-n", "--env"])
            .arg(environment)
            .arg(bundle),
    )?;
    Ok(())
}

fn apply(
    parent: u32,
    bundle: &Path,
    directory: &Path,
    version: &str,
    root: &Path,
) -> io::Result<()> {
    if installed_bundle().as_deref() != Some(bundle)
        || directory.parent() != bundle.parent()
        || !directory
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(".mapai-update."))
        || !fs::symlink_metadata(directory)?.file_type().is_dir()
    {
        return Err(io::Error::other("Đường dẫn cài đặt không hợp lệ."));
    }
    let mut scratch = Scratch(Some(directory.to_path_buf()));
    let deadline = Instant::now() + WAIT_FOR_EXIT;
    while unsafe { libc::kill(parent as libc::pid_t, 0) } == 0 {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Map AI chưa thoát để cập nhật.",
            ));
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    let staged = directory.join(BUNDLE_NAME);
    let result = (|| {
        verify_bundle(&staged, version)?;
        swap(bundle, &staged)?;
        register(bundle);
        if let Err(error) = reopen(bundle, root) {
            if let Err(rollback) = swap(bundle, &staged) {
                scratch.0.take();
                return Err(io::Error::other(format!(
                    "{error}. Bản cũ còn ở {} ({rollback}).",
                    staged.display()
                )));
            }
            return Err(error);
        }
        Ok(())
    })();
    if let Err(error) = &result {
        let _ = fs::write(
            root.join("update-error"),
            format!("Cập nhật chưa hoàn tất. {error}"),
        );
        register(bundle);
        let _ = reopen(bundle, root);
    }
    result
}

pub fn handle_helper() -> Option<io::Result<()>> {
    let mut args = env::args_os().skip(1);
    if args.next()?.to_str()? != "--apply-local-update" {
        return None;
    }
    let parameters: Vec<_> = args.collect();
    let [parent, bundle, staging, version, root] = parameters.as_slice() else {
        return Some(Err(io::Error::other("Thiếu tham số cập nhật.")));
    };
    let parent = parent
        .to_str()
        .and_then(|pid| pid.parse::<u32>().ok())
        .filter(|pid| *pid > 1 && *pid <= i32::MAX as u32);
    match (parent, version.to_str()) {
        (Some(parent), Some(version)) => Some(apply(
            parent,
            Path::new(bundle),
            Path::new(staging),
            version,
            Path::new(root),
        )),
        _ => Some(Err(io::Error::other("Tham số cập nhật không hợp lệ."))),
    }
}
