//! Windows updates: the new `MapAI-Setup-<version>-x64.exe` runs silently into
//! the current install folder, waits for this process to exit, replaces the
//! files and starts Map AI again (see `installer/windows/MapAI.nsi`).

use std::{
    env,
    ffi::OsString,
    fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

/// The folder Map AI was installed into by its setup program, if any.
pub fn installed_bundle() -> Option<PathBuf> {
    let executable = env::current_exe().ok()?;
    let folder = executable.parent()?;
    folder
        .join("Uninstall Map AI.exe")
        .is_file()
        .then(|| folder.to_path_buf())
}

pub struct Prepared {
    installer: PathBuf,
    destination: PathBuf,
}

pub fn prepare(installer: &Path, destination: PathBuf, version: String) -> io::Result<Prepared> {
    let name = installer
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if name != format!("MapAI-Setup-{version}-x64.exe") {
        return Err(io::Error::other("Bộ cài có tên hoặc phiên bản không khớp."));
    }
    let size = fs::metadata(installer)?.len();
    if size < 64 * 1024 {
        return Err(io::Error::other("Bộ cài không hợp lệ."));
    }
    // Use a unique staging folder so simultaneous updates cannot overwrite each other.
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let folder = env::temp_dir().join(format!("MapAI-update-{}-{stamp}", std::process::id()));
    fs::create_dir(&folder)?;
    let staged = folder.join(name);
    if let Err(error) = fs::copy(installer, &staged) {
        let _ = fs::remove_dir_all(folder);
        return Err(error);
    }
    Ok(Prepared {
        installer: staged,
        destination,
    })
}

impl Prepared {
    pub fn launch(self, _root: &Path) -> io::Result<()> {
        let mut target = OsString::from("/D=");
        target.push(&self.destination);
        // NSIS requires /D= to be the last argument and unquoted.
        let launched = Command::new(&self.installer)
            .arg("/S")
            .arg("/UPDATE")
            .raw_arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Err(error) = launched {
            if let Some(parent) = self.installer.parent() {
                let _ = fs::remove_dir_all(parent);
            }
            return Err(error);
        }
        Ok(())
    }
}

pub fn handle_helper() -> Option<io::Result<()>> {
    remove_old_staging();
    None
}

/// The installer runs from its staging folder, so it cannot delete it; each
/// update would leave one installer copy in %TEMP%. Remove those of earlier
/// updates (an hour old, so an install in progress is never touched).
fn remove_old_staging() {
    let Ok(entries) = fs::read_dir(env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .ok()
            .filter(|meta| meta.is_dir())
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 3600);
        if old
            && entry
                .file_name()
                .to_string_lossy()
                .starts_with("MapAI-update-")
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}
