use eframe::egui;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

const PERIOD: Duration = Duration::from_secs(10);
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// How often Map AI asks GitHub for a newer release.
const REMOTE_PERIOD: Duration = Duration::from_secs(30 * 60);
const RELEASES: &str = "https://api.github.com/repos/tuancris/map-ai/releases/latest";
const INSTALLER_LIMIT: u64 = 600_000_000;

/// Asks GitHub for the latest release and, when it is newer than this build,
/// downloads this platform's installer into the local update feed
/// (`<root>/updates`). The regular feed check then announces it.
fn fetch_latest(root: &Path) -> io::Result<()> {
    fetch_newer_than(root, VERSION)
}

fn fetch_newer_than(root: &Path, current: &str) -> io::Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    let other = |message: String| io::Error::other(message);
    let mut response = crate::free::http()
        .get(RELEASES)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .config()
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .call()
        .map_err(|error| other(error.to_string()))?;
    if !response.status().is_success() {
        return Err(other(format!("GitHub trả về mã {}", response.status())));
    }
    let release: serde_json::Value = response
        .body_mut()
        .read_json()
        .map_err(|error| other(error.to_string()))?;
    let tag = release["tag_name"].as_str().unwrap_or_default();
    let version = tag.trim_start_matches('v');
    let Some(remote) = version_numbers(version) else {
        return Ok(());
    };
    if version_numbers(current).is_none_or(|current| remote <= current)
        || release["draft"] == true
        || release["prerelease"] == true
    {
        return Ok(());
    }
    let folder = root.join("updates");
    let name = installer_name(version)?;
    let target = folder.join(&name);
    let known = fs::read_to_string(folder.join("latest-version"))
        .ok()
        .and_then(|text| version_numbers(text.trim()));
    if known.is_some_and(|known| known >= remote) && target.is_file() {
        return Ok(());
    }
    // The macOS disk images are attached by CI a few minutes after publishing.
    let Some(asset) = release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|asset| asset["name"] == name.as_str())
    else {
        return Ok(());
    };
    let url = asset["browser_download_url"].as_str().unwrap_or_default();
    if !url.starts_with("https://github.com/tuancris/map-ai/releases/download/") {
        return Err(other("Địa chỉ tải bản cập nhật không hợp lệ".into()));
    }
    let size = asset["size"].as_u64().unwrap_or(0);
    if size == 0 || size > INSTALLER_LIMIT {
        return Err(other("Kích thước bộ cài không hợp lệ".into()));
    }
    let expected = asset["digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase);
    fs::create_dir_all(&folder)?;
    let partial = folder.join(format!(".{name}.download"));
    let download = (|| -> io::Result<()> {
        let response = crate::free::http()
            .get(url)
            .config()
            .timeout_global(Some(Duration::from_secs(30 * 60)))
            .build()
            .call()
            .map_err(|error| other(error.to_string()))?;
        if !response.status().is_success() {
            return Err(other(format!("Tải bộ cài lỗi {}", response.status())));
        }
        let mut reader = response
            .into_body()
            .into_with_config()
            .limit(INSTALLER_LIMIT)
            .reader();
        let mut file = fs::File::create(&partial)?;
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            file.write_all(&buffer[..n])?;
            written += n as u64;
        }
        file.sync_all()?;
        if written != size {
            return Err(other("Bộ cài tải về không đủ dung lượng".into()));
        }
        let actual: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if expected.as_ref().is_some_and(|expected| *expected != actual) {
            return Err(other("Bộ cài tải về không khớp mã kiểm tra".into()));
        }
        Ok(())
    })();
    if let Err(error) = download {
        let _ = fs::remove_file(&partial);
        return Err(error);
    }
    fs::rename(&partial, &target)?;
    let pending = folder.join(".latest-version.download");
    fs::write(&pending, format!("{version}\n"))?;
    fs::rename(&pending, folder.join("latest-version"))?;
    // Older installers are no longer needed.
    if let Ok(entries) = fs::read_dir(&folder) {
        for entry in entries.flatten() {
            let file = entry.file_name();
            let file = file.to_string_lossy();
            if file.starts_with("MapAI-") && file != name.as_str() {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Status {
    Current,
    Available { version: String, installer: PathBuf },
    Unavailable,
}

fn version_numbers(text: &str) -> Option<(u32, u32, u32)> {
    let mut components = text.split('.');
    let mut next = || {
        let part = components.next()?;
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        part.parse::<u32>().ok()
    };
    let version = (next()?, next()?, next()?);
    components.next().is_none().then_some(version)
}

fn check(root: &Path) -> io::Result<Status> {
    let folder = root.join("updates");
    let latest = match fs::read_to_string(folder.join("latest-version")) {
        Ok(latest) => latest,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Status::Unavailable),
        Err(error) => return Err(error),
    };
    let version = latest.trim();
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Số phiên bản không hợp lệ");
    let latest = version_numbers(version).ok_or_else(invalid)?;
    if latest <= version_numbers(VERSION).ok_or_else(invalid)? {
        return Ok(Status::Current);
    }
    let installer = folder.join(installer_name(version)?);
    if !fs::metadata(&installer)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Thiếu bộ cài hợp lệ",
        ));
    }
    Ok(Status::Available {
        version: version.into(),
        installer,
    })
}

/// Release file the packaging scripts publish for this platform.
fn installer_name(version: &str) -> io::Result<String> {
    if cfg!(windows) {
        return Ok(format!("MapAI-Setup-{version}-x64.exe"));
    }
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => return Err(io::Error::new(io::ErrorKind::Unsupported, other)),
    };
    Ok(format!("MapAI-{version}-{arch}.dmg"))
}

pub struct Updater {
    last_checked: Option<Instant>,
    last_remote: Option<Instant>,
    remote: Option<mpsc::Receiver<io::Result<()>>>,
    announced: Option<String>,
    destination: Option<PathBuf>,
    preparing: Option<mpsc::Receiver<Result<crate::install_update::Prepared, String>>>,
    install_error: Option<String>,
    status: Option<Status>,
    error: Option<String>,
    pub visible: bool,
}

impl Default for Updater {
    fn default() -> Self {
        Self {
            last_checked: None,
            last_remote: None,
            remote: None,
            announced: None,
            destination: crate::install_update::installed_bundle(),
            preparing: None,
            install_error: None,
            status: None,
            error: None,
            visible: false,
        }
    }
}

impl Updater {
    pub fn poll(
        &mut self,
        root: &Path,
        ctx: &egui::Context,
        may_announce: bool,
        can_install: bool,
    ) {
        let first_check = self.last_checked.is_none();
        if self.remote.is_none()
            && self.last_remote.is_none_or(|last| last.elapsed() >= REMOTE_PERIOD)
        {
            self.last_remote = Some(Instant::now());
            let (send, receive) = mpsc::channel();
            let folder = root.to_path_buf();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = send.send(fetch_latest(&folder));
                ctx.request_repaint();
            });
            self.remote = Some(receive);
        }
        if let Some(receiver) = &self.remote {
            match receiver.try_recv() {
                Ok(result) => {
                    self.remote = None;
                    // Offline or rate limited: try again on the next period, quietly.
                    if result.is_ok() {
                        self.refresh(root);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.remote = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let elapsed = self.last_checked.map_or(PERIOD, |last| last.elapsed());
        if elapsed >= PERIOD {
            self.refresh(root);
            ctx.request_repaint_after(PERIOD);
        } else {
            ctx.request_repaint_after(PERIOD - elapsed);
        }
        if first_check {
            let marker = root.join("update-error");
            if let Ok(message) = fs::read_to_string(&marker) {
                self.install_error = Some(message);
                self.visible = true;
                let _ = fs::remove_file(marker);
            }
        }
        if may_announce {
            if let Some(Status::Available { version, .. }) = &self.status {
                if self.announced.as_ref() != Some(version) {
                    self.announced = Some(version.clone());
                    self.visible = true;
                }
            }
        }
        if let Some(receiver) = &self.preparing {
            match receiver.try_recv() {
                Ok(Ok(prepared)) if can_install => {
                    self.preparing = None;
                    match prepared.launch(root) {
                        Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                        Err(error) => {
                            self.install_error =
                                Some(format!("Không khởi động được trình cập nhật. {error}"))
                        }
                    }
                }
                Ok(Ok(_)) => {
                    self.preparing = None;
                    self.install_error = Some(
                        "Map AI đang có thao tác chưa xong. Hãy cập nhật lại sau khi hoàn tất."
                            .into(),
                    );
                }
                Ok(Err(error)) => {
                    self.preparing = None;
                    self.install_error = Some(format!("Không chuẩn bị được bản cập nhật. {error}"));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.preparing = None;
                    self.install_error = Some("Trình cập nhật đã dừng trước khi hoàn tất.".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    pub fn refresh(&mut self, root: &Path) {
        self.last_checked = Some(Instant::now());
        match check(root) {
            Ok(status) => {
                self.status = Some(status);
                self.error = None;
            }
            Err(error) => {
                self.status = None;
                self.error = Some(format!("Không kiểm tra được bản cập nhật. {error}"));
            }
        }
    }

    pub fn available(&self) -> bool {
        matches!(self.status, Some(Status::Available { .. }))
    }

    pub fn show(
        &mut self,
        root: &Path,
        ctx: &egui::Context,
        icon: &egui::TextureHandle,
        busy: bool,
    ) {
        if !self.visible {
            return;
        }
        use crate::design;
        let mut close = false;
        let dialog = egui::Modal::new(egui::Id::new("updates"))
            .frame(design::dialog(ctx))
            .backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width(412.0);
                ui.horizontal(|ui| {
                    design::mark(ui, icon, 38.0);
                    ui.label(design::headline("Cập nhật Map AI", 21.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close =
                            design::icon_button(ui, design::Icon::Close, "Đóng", true).clicked();
                    });
                });
                ui.add_space(10.0);
                self.content(ui, root, busy);
            });
        if close || dialog.should_close() {
            self.visible = false;
        }
    }

    pub fn content(&mut self, ui: &mut egui::Ui, root: &Path, busy: bool) {
        use crate::design;
        let ctx = ui.ctx().clone();
        if let Some(Status::Available { version, .. }) = &self.status {
            if self.announced.as_ref() != Some(version) {
                self.announced = Some(version.clone());
            }
        }
        let palette = design::colors(&ctx);
        let mut install = None;
        let mut open = None;
        let preparing = self.preparing.is_some();
        egui::Frame::new()
            .fill(palette.side)
            .corner_radius(12)
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let heading = match &self.status {
                    Some(Status::Available { .. }) => "Có bản cập nhật",
                    Some(Status::Current) => "Bạn đang dùng bản mới nhất",
                    Some(Status::Unavailable) => "Chưa có bản phát hành trên máy này",
                    None => "Phiên bản Map AI",
                };
                ui.label(design::headline(heading, 16.0));
                ui.horizontal_wrapped(|ui| {
                    ui.label(design::note(format!("Đang dùng {VERSION}")));
                    if let Some(Status::Available { version, .. }) = &self.status {
                        egui::Frame::new()
                            .fill(palette.accent_soft)
                            .inner_margin(egui::Margin::symmetric(8, 3))
                            .corner_radius(6)
                            .show(ui, |ui| {
                                ui.label(
                                    design::medium(format!("Bản mới {version}"), 13.0)
                                        .color(palette.accent),
                                );
                            });
                    }
                });
                if preparing {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(design::note("Đang kiểm tra bộ cài…"));
                    });
                } else if self.available() && self.destination.is_some() {
                    ui.label(design::note(if busy {
                        "Chờ thao tác đang chạy kết thúc để cập nhật."
                    } else {
                        "Map AI sẽ mở lại sau khi cài đặt."
                    }));
                }
            });
        if let Some(error) = self.install_error.as_ref().or(self.error.as_ref()) {
            design::feedback(ui, design::Feedback::Error, error, false);
        }
        ui.add_space(10.0);
        design::divider(ui);
        ui.add_space(3.0);
        let mut refresh = false;
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), design::CONTROL),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if let Some(Status::Available { version, installer }) = &self.status {
                    if let Some(destination) = &self.destination {
                        if ui
                            .add_enabled(
                                !busy && !preparing,
                                design::primary(&ctx, "Cập nhật và mở lại"),
                            )
                            .clicked()
                        {
                            install =
                                Some((installer.clone(), destination.clone(), version.clone()));
                        }
                    }
                    if ui
                        .add_enabled(!preparing, design::secondary("Mở bộ cài"))
                        .clicked()
                    {
                        open = Some(installer.clone());
                    }
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    refresh = design::refresh_button(ui, "Kiểm tra lại", preparing).clicked();
                });
            },
        );
        if let Some(installer) = open {
            if let Err(error) = crate::platform::open(&installer) {
                self.install_error = Some(format!("Không mở được bộ cài. {error}"));
            }
        }
        if let Some((installer, destination, version)) = install {
            self.install_error = None;
            let (send, receiver) = mpsc::channel();
            self.preparing = Some(receiver);
            std::thread::spawn(move || {
                let result = crate::install_update::prepare(&installer, destination, version)
                    .map_err(|error| error.to_string());
                let _ = send.send(result);
                ctx.request_repaint();
            });
        }
        if refresh {
            self.install_error = None;
            self.refresh(root);
            // Ask GitHub again on the next frame unless a check is already running.
            if self.remote.is_none() {
                self.last_remote = None;
            }
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_numerically_and_rejects_path_segments() {
        assert!(version_numbers("0.2.10") > version_numbers("0.2.9"));
        for invalid in ["0.2", "0.2.1.1", "0.2.1/../foo", "0.+2.1", "0..1"] {
            assert_eq!(version_numbers(invalid), None);
        }
    }

    #[test]
    #[ignore = "downloads the latest release from GitHub"]
    fn live_github_release_reaches_the_feed() {
        let root = std::env::temp_dir().join(format!("mapai-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fetch_newer_than(&root, "0.0.1").unwrap();
        let version = fs::read_to_string(root.join("updates/latest-version")).unwrap();
        let installer = root.join("updates").join(installer_name(version.trim()).unwrap());
        assert!(fs::metadata(&installer).unwrap().len() > 1_000_000);
        // Already present: no second download.
        fetch_newer_than(&root, "0.0.1").unwrap();
        // Same version as the release: nothing to do.
        fetch_newer_than(&root, version.trim()).unwrap();
        let _ = fs::remove_dir_all(&root);
    }
}
