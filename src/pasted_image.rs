use std::{
    fs::{self, OpenOptions},
    io::{self, BufWriter, Cursor, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_DRAFT_IMAGES: usize = 4;

#[cfg(any(target_os = "macos", windows))]
pub struct Clipboard;

#[cfg(target_os = "macos")]
impl Clipboard {
    pub fn read_files() -> Vec<PathBuf> {
        files_from_pasteboard(&objc2_app_kit::NSPasteboard::generalPasteboard())
    }

    pub fn read_image() -> io::Result<Option<Vec<u8>>> {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeTIFF};
        let pasteboard = NSPasteboard::generalPasteboard();
        // Named pasteboard constants are supplied by AppKit.
        let data = unsafe {
            pasteboard
                .dataForType(NSPasteboardTypePNG)
                .or_else(|| pasteboard.dataForType(NSPasteboardTypeTIFF))
        };
        match data {
            Some(data) if data.len() > 32 * 1024 * 1024 => {
                Err(io::Error::other("Ảnh clipboard vượt quá 32 MB."))
            }
            Some(data) if !data.is_empty() => Ok(Some(data.to_vec())),
            _ => Ok(None),
        }
    }
}

#[cfg(target_os = "macos")]
fn files_from_pasteboard(pasteboard: &objc2_app_kit::NSPasteboard) -> Vec<PathBuf> {
    use objc2_app_kit::NSPasteboardTypeFileURL;
    use objc2_foundation::NSURL;
    use std::{ffi::CStr, os::unix::ffi::OsStrExt};
    let Some(items) = pasteboard.pasteboardItems() else {
        return Vec::new();
    };
    items
        .to_vec()
        .into_iter()
        .filter_map(|item| {
            let text = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
            let url = NSURL::URLWithString(&text)?;
            if !url.isFileURL() {
                return None;
            }
            let mut buffer = [0; libc::PATH_MAX as usize];
            let path_buffer = std::ptr::NonNull::from(&mut buffer[0]);
            // Foundation writes a null-terminated path on success.
            if !unsafe { url.getFileSystemRepresentation_maxLength(path_buffer, buffer.len()) } {
                return None;
            }
            let bytes = unsafe { CStr::from_ptr(buffer.as_ptr()) };
            let path = PathBuf::from(std::ffi::OsStr::from_bytes(bytes.to_bytes()));
            path.is_absolute().then_some(path)
        })
        .collect()
}

#[cfg(windows)]
impl Clipboard {
    pub fn read_image() -> io::Result<Option<Vec<u8>>> {
        let mut clipboard = arboard::Clipboard::new().map_err(io::Error::other)?;
        let image = match clipboard.get_image() {
            Ok(image) => image,
            Err(arboard::Error::ContentNotAvailable) => return Ok(None),
            Err(error) => return Err(io::Error::other(error)),
        };
        if image.bytes.len() > 128 * 1024 * 1024 {
            return Err(io::Error::other("Ảnh clipboard quá lớn."));
        }
        let rgba = image::RgbaImage::from_raw(
            image.width as u32,
            image.height as u32,
            image.bytes.into_owned(),
        )
        .ok_or_else(|| io::Error::other("Ảnh clipboard không hợp lệ."))?;
        // `save` takes encoded bytes; PNG keeps the pixels exact.
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(io::Error::other)?;
        Ok(Some(png))
    }
}

pub struct Captured {
    pub path: PathBuf,
    pub preview: eframe::egui::ColorImage,
}

pub fn save(root: &Path, id: u64, bytes: Vec<u8>) -> io::Result<Captured> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(96 * 1024 * 1024);
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(limits);
    let mut picture = reader.decode().map_err(io::Error::other)?;
    if picture.width() > 2048 || picture.height() > 2048 {
        picture = picture.resize(2048, 2048, image::imageops::FilterType::Triangle);
    }
    let preview = picture.thumbnail(96, 64).into_rgba8();
    let preview = eframe::egui::ColorImage::from_rgba_unmultiplied(
        [preview.width() as usize, preview.height() as usize],
        preview.as_raw(),
    );
    let folder = root.join("pasted-images").join(id.to_string());
    fs::create_dir_all(&folder)?;
    crate::provider::private(&folder, 0o700)?;
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let path = folder.join(format!("{time}-{sequence}.jpg"));
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)?;
    let result = (|| {
        crate::provider::private(&path, 0o600)?;
        let mut writer = BufWriter::new(file);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, 88)
            .encode_image(&picture.into_rgb8())
            .map_err(io::Error::other)?;
        writer.flush()
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    Ok(Captured { path, preview })
}

use eframe::egui;
use std::sync::mpsc;

enum PreviewState {
    Loading(mpsc::Receiver<io::Result<egui::ColorImage>>),
    Ready {
        image: egui::ColorImage,
        texture: egui::TextureHandle,
    },
    Failed,
}

pub enum PreviewAction {
    Close,
    Remove,
}

pub struct Preview {
    pub path: PathBuf,
    state: PreviewState,
    copied: bool,
}

impl Preview {
    pub fn open(ctx: &egui::Context, path: PathBuf) -> Self {
        let (sender, receiver) = mpsc::channel();
        let source = path.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(load_preview(&source));
            ctx.request_repaint();
        });
        Self {
            path,
            state: PreviewState::Loading(receiver),
            copied: false,
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        remove_label: Option<&str>,
    ) -> Option<PreviewAction> {
        use crate::design;
        if let PreviewState::Loading(receiver) = &self.state {
            match receiver.try_recv() {
                Ok(Ok(image)) => {
                    let texture = ctx.load_texture(
                        "attachment-full-preview",
                        image.clone(),
                        egui::TextureOptions::LINEAR,
                    );
                    self.state = PreviewState::Ready { image, texture };
                }
                Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                    self.state = PreviewState::Failed;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let mut action = None;
        let viewport = ctx.screen_rect().size();
        let width = (viewport.x - 96.0).clamp(300.0, 820.0);
        let dialog = egui::Modal::new(egui::Id::new("attachment-image-preview"))
            .frame(design::dialog(ctx))
            .backdrop_color(design::backdrop())
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.label(design::headline("Xem ảnh", 20.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if design::icon_button(ui, design::Icon::Close, "Đóng ảnh", true).clicked()
                        {
                            action = Some(PreviewAction::Close);
                        }
                    });
                });
                ui.vertical_centered(|ui| match &self.state {
                    PreviewState::Loading(_) => {
                        ui.spinner();
                        ui.label(design::note("Đang mở ảnh…"));
                    }
                    PreviewState::Ready { texture, .. } => {
                        let size = texture.size_vec2();
                        let scale = (width / size.x)
                            .min((viewport.y - 190.0).max(100.0) / size.y)
                            .min(1.0);
                        ui.add(egui::Image::new((texture.id(), size * scale)).corner_radius(8));
                    }
                    PreviewState::Failed => {
                        ui.label(design::note(
                            "Không mở được ảnh. Tệp có thể đã bị di chuyển hoặc xóa.",
                        ));
                    }
                });
                design::divider(ui);
                ui.allocate_ui_with_layout(
                    egui::vec2(width, design::CONTROL),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if let PreviewState::Ready { image, .. } = &self.state {
                            let label = if self.copied {
                                "Đã sao chép"
                            } else {
                                "Sao chép ảnh"
                            };
                            if ui.add(design::primary(ctx, label)).clicked() {
                                ctx.copy_image(image.clone());
                                self.copied = true;
                            }
                        }
                        if let Some(label) = remove_label {
                            if ui.add(design::secondary(label)).clicked() {
                                action = Some(PreviewAction::Remove);
                            }
                        }
                    },
                );
            });
        action.or_else(|| dialog.should_close().then_some(PreviewAction::Close))
    }
}

fn load_preview(path: &Path) -> io::Result<egui::ColorImage> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    reader.limits(limits);
    let image = reader.decode().map_err(io::Error::other)?.into_rgba8();
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    ))
}

#[cfg(all(test, target_os = "macos"))]
mod mac_tests {
    use super::*;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{
        NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeString,
        NSPasteboardWriting,
    };
    use objc2_foundation::{NSArray, NSString};

    #[test]
    fn reads_finder_file_urls_with_spaces_unicode_and_multiple_items() {
        let sample = NSPasteboard::pasteboardWithUniqueName();
        let folder = NSPasteboardItem::new();
        let second = NSPasteboardItem::new();
        let text = NSPasteboardItem::new();
        unsafe {
            assert!(folder.setString_forType(
                &NSString::from_str("file:///tmp/D%E1%BB%B1%20%C3%A1n/"),
                NSPasteboardTypeFileURL
            ));
            assert!(second.setString_forType(
                &NSString::from_str("file:///tmp/Read%20me.txt"),
                NSPasteboardTypeFileURL
            ));
            assert!(text.setString_forType(
                &NSString::from_str("Ghi chú bình thường"),
                NSPasteboardTypeString
            ));
        }
        let items = NSArray::<ProtocolObject<dyn NSPasteboardWriting>>::from_slice(&[
            ProtocolObject::from_ref(&*folder),
            ProtocolObject::from_ref(&*second),
            ProtocolObject::from_ref(&*text),
        ]);
        assert!(sample.writeObjects(&items));
        let paths = files_from_pasteboard(&sample);
        sample.clearContents();
        assert_eq!(
            paths,
            [
                PathBuf::from("/tmp/Du\u{031b}\u{0323} a\u{0301}n"),
                PathBuf::from("/tmp/Read me.txt")
            ]
        );
    }
}
