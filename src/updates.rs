use eframe::egui;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

const PERIOD: Duration = Duration::from_secs(10);
const VERSION: &str = env!("CARGO_PKG_VERSION");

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
}
