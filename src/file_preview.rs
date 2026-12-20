use eframe::egui;
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::mpsc,
};

fn video(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "mov" | "mp4" | "webm" | "mkv" | "avi" | "m4v"
    )
}
fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}
pub fn is_media(path: &Path) -> bool {
    video(path)
        || matches!(
            extension(path).as_str(),
            "jpg" | "jpeg" | "png" | "tiff" | "tif" | "gif" | "webp" | "bmp"
        )
}

struct Media {
    frames: mpsc::Receiver<Result<egui::ColorImage, String>>,
    texture: Option<egui::TextureHandle>,
    paused: bool,
    done: bool,
    next: std::time::Instant,
    error: Option<String>,
}
impl Media {
    fn start(path: PathBuf, ctx: egui::Context) -> Self {
        let (tx, frames) = mpsc::sync_channel(2);
        std::thread::spawn(move || {
            if !video(&path) {
                if let Ok(image) = crate::pasted_image::load_preview(&path) {
                    let _ = tx.send(Ok(image));
                    ctx.request_repaint();
                    return;
                }
            }
            if let Err(e) = decode(&path, &tx, &ctx) {
                let _ = tx.send(Err(e.to_string()));
            }
            ctx.request_repaint();
        });
        Self {
            frames,
            texture: None,
            paused: false,
            done: false,
            next: std::time::Instant::now(),
            error: None,
        }
    }
    fn show(&mut self, ui: &mut egui::Ui, path: &Path) {
        let now = std::time::Instant::now();
        if !self.paused && !self.done {
            if now >= self.next {
                match self.frames.try_recv() {
                    Ok(Ok(frame)) => {
                        if let Some(texture) = &mut self.texture {
                            texture.set(frame, Default::default())
                        } else {
                            self.texture =
                                Some(ui.ctx().load_texture("preview", frame, Default::default()));
                        }
                        self.next = now + std::time::Duration::from_millis(83);
                    }
                    Ok(Err(e)) => {
                        self.error = Some(e);
                        self.done = true;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => self.done = true,
                    _ => {}
                }
            }
            ui.ctx().request_repaint_after(
                self.next
                    .saturating_duration_since(now)
                    .max(std::time::Duration::from_millis(16)),
            );
        }
        if let Some(t) = &self.texture {
            let size = t.size_vec2();
            let scale = (ui.available_width() / size.x)
                .min((ui.available_height() - 70.).max(48.) / size.y)
                .min(1.);
            ui.image((t.id(), size * scale));
        } else if !self.done {
            ui.spinner();
        }
        if let Some(e) = &self.error {
            ui.label(e);
        }
        if video(path) && self.error.is_none() {
            ui.label("Xem trước không âm thanh");
            if self.done {
                if ui.button("Phát lại").clicked() {
                    *self = Self::start(path.to_owned(), ui.ctx().clone());
                }
            } else if ui
                .button(if self.paused {
                    "Tiếp tục"
                } else {
                    "Tạm dừng"
                })
                .clicked()
            {
                self.paused = !self.paused;
            }
        }
    }
}

fn decode(
    path: &Path,
    tx: &mpsc::SyncSender<Result<egui::ColorImage, String>>,
    ctx: &egui::Context,
) -> io::Result<()> {
    use std::process::{Command, Stdio};
    let name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let exe = crate::platform::agent_dirs()
        .into_iter()
        .chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
        .ok_or_else(|| io::Error::other("Cần FFmpeg để xem trước định dạng này."))?;
    let mut cmd = Command::new(exe);
    crate::platform::hidden(&mut cmd);
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-protocol_whitelist",
        "file,pipe",
        "-format_whitelist",
        "mov,matroska,webm,avi,gif,image2,webp_pipe,bmp_pipe,png_pipe,jpeg_pipe,tiff_pipe",
        "-threads",
        "2",
        "-i",
    ])
    .arg(path)
    .args([
        "-an",
        "-vf",
        "fps=12,scale=640:360:force_original_aspect_ratio=decrease,pad=640:360:(ow-iw)/2:(oh-ih)/2",
        "-pix_fmt",
        "rgb24",
        "-f",
        "rawvideo",
        "pipe:1",
    ]);
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut stdout = child.stdout.take().unwrap();
    let mut bytes = vec![0; 640 * 360 * 3];
    let mut sent = false;
    while stdout.read_exact(&mut bytes).is_ok() {
        if tx
            .send(Ok(egui::ColorImage::from_rgb([640, 360], &bytes)))
            .is_err()
        {
            let _ = child.kill();
            break;
        }
        sent = true;
        ctx.request_repaint();
    }
    drop(stdout);
    child.wait()?;
    if !sent {
        return Err(io::Error::other("Không đọc được khung hình."));
    }
    Ok(())
}

pub struct Preview {
    media: Option<Media>,
    path: PathBuf,
    body: Option<Result<String, String>>,
    reading: mpsc::Receiver<Result<String, String>>,
    saving: Option<mpsc::Receiver<String>>,
    status: String,
}

fn read(path: &Path) -> io::Result<String> {
    const LIMIT: usize = 128 * 1024;
    if !path.is_file() {
        return Err(io::Error::other(
            "Không tìm thấy tệp hoặc không có quyền đọc.",
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() > LIMIT;
    bytes.truncate(LIMIT);
    let text = if bytes.contains(&0)
        || std::str::from_utf8(&bytes).is_err_and(|e| !truncated || e.error_len().is_some())
    {
        format!(
            "Tệp nhị phân · {} byte\nBấm Tải xuống để lưu và mở bằng ứng dụng phù hợp.",
            path.metadata()?.len()
        )
    } else {
        let mut s = String::from_utf8_lossy(&bytes).into_owned();
        if truncated {
            s.push_str("\n… Chỉ hiển thị 128 KiB đầu. Tải xuống để xem toàn bộ.")
        }
        s
    };
    Ok(text)
}

fn save(src: &Path, dst: &Path) -> io::Result<()> {
    if dst.exists() && src.canonicalize()? == dst.canonicalize()? {
        return Err(io::Error::other("Hãy chọn vị trí khác với tệp gốc."));
    }
    let mut input = fs::File::open(src)?;
    let tmp = dst.with_file_name(format!(
        ".mapai-{:032x}.tmp",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let mut output = fs::File::create_new(&tmp)?;
    let result = (|| {
        io::copy(&mut input, &mut output)?;
        output.sync_all()?;
        drop(output);
        fs::rename(&tmp, dst)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

impl Preview {
    pub fn new(ctx: &egui::Context, path: PathBuf) -> Self {
        let (tx, reading) = mpsc::channel();
        let media = is_media(&path).then(|| Media::start(path.clone(), ctx.clone()));
        let src = path.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read(&src).map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
        Self {
            media,
            path,
            body: None,
            reading,
            saving: None,
            status: String::new(),
        }
    }
    pub fn show(&mut self, ui: &mut egui::Ui) -> bool {
        if self.body.is_none() {
            self.body = self.reading.try_recv().ok();
        }
        if let Some(msg) = self.saving.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.status = msg;
            self.saving = None;
        }
        let mut close = false;
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        ui.horizontal(|ui| {
            close = crate::design::icon_button(ui, crate::design::Icon::Close, "Đóng (Esc)", true)
                .clicked();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        matches!(self.body, Some(Ok(_))) && self.saving.is_none(),
                        egui::Button::new("Tải xuống"),
                    )
                    .clicked()
                {
                    let (tx, rx) = mpsc::channel();
                    self.saving = Some(rx);
                    self.status.clear();
                    let ctx = ui.ctx().clone();
                    let src = self.path.clone();
                    crate::run::save_path("Lưu tệp", &name, move |choice| {
                        let (src, tx, ctx) = (src.clone(), tx.clone(), ctx.clone());
                        std::thread::spawn(move || {
                            let msg = match choice {
                                Ok(Some(dst)) => match save(&src, &dst) {
                                    Ok(()) => format!("Đã lưu {}", dst.display()),
                                    Err(e) => format!("Không lưu được tệp: {e}"),
                                },
                                Ok(None) => String::new(),
                                Err(e) => e.to_string(),
                            };
                            let _ = tx.send(msg);
                            ctx.request_repaint();
                        });
                    });
                }
                ui.add(egui::Label::new(crate::design::headline(name.as_ref(), 14.5)).truncate())
                    .on_hover_text(self.path.display().to_string());
            });
        });
        ui.separator();
        if self.saving.is_some() {
            ui.spinner();
        }
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
        if let Some(media) = &mut self.media {
            media.show(ui, &self.path);
            return close;
        }
        egui::ScrollArea::vertical()
            .id_salt(&self.path)
            .show(ui, |ui| match &self.body {
                None => {
                    ui.spinner();
                }
                Some(Err(e)) => {
                    ui.label(e);
                }
                Some(Ok(s)) => {
                    ui.add(
                        egui::Label::new(egui::RichText::new(s).monospace())
                            .wrap()
                            .selectable(true),
                    );
                }
            });
        close
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_and_save_chat_artifacts() {
        let dir = std::env::temp_dir().join(format!("mapai-preview-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Hướng dẫn SSL.txt");
        let dst = dir.join("copy.txt");
        let text = "Bước 1\r\n".repeat(25000);
        fs::write(&file, &text).unwrap();
        assert!(read(&file).unwrap().contains("128 KiB"));
        assert!(save(&file, &file).is_err());
        save(&file, &dst).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), text);
        fs::write(&file, [0, 255, 2]).unwrap();
        assert!(read(&file).unwrap().contains("nhị phân"));
        save(&file, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), [0, 255, 2]);
        fs::remove_file(&file).unwrap();
        assert!(read(&file).is_err());
        assert!(save(&file, &dst).is_err());
        assert_eq!(fs::read(&dst).unwrap(), [0, 255, 2]);
        fs::remove_file(dst).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
