//! "Điện thoại" section of the settings dialog: switch, status and the QR
//! code the Android app scans to pair.

use super::{server::Status, Remote};
use crate::design;
use eframe::egui::{self, Color32, ColorImage, TextureOptions};

const QR_SIZE: f32 = 196.0;

impl Remote {
    pub fn content(&mut self, ui: &mut egui::Ui) {
        ui.label(design::headline("Điện thoại", 22.0));
        ui.label(design::note("Chat với Map AI từ app Android qua Tailscale."));
        ui.add_space(14.0);

        let mut enabled = self.enabled();
        if design::checkbox(ui, &mut enabled, "Cho phép điện thoại kết nối").changed() {
            self.error = self.set_enabled(enabled).err();
        }
        ui.add_space(10.0);

        match self.status() {
            None => {
                ui.label(design::note("Đang tắt. Bật lên để ghép nối điện thoại."));
            }
            Some(Status::Starting) => design::connection(ui, "Đang khởi động…", false),
            Some(Status::Failed(error)) => {
                design::feedback(ui, design::Feedback::Error, &error, false);
            }
            Some(Status::Listening(address)) => {
                let phones = self.connected();
                let text = match phones {
                    0 => format!("Đang chờ tại {address}"),
                    n => format!("{n} điện thoại đang kết nối · {address}"),
                };
                design::connection(ui, &text, phones > 0);
            }
        }
        if let Some(error) = &self.error {
            ui.add_space(6.0);
            design::feedback(ui, design::Feedback::Error, error, false);
        }

        if let Some(link) = self.pairing_link() {
            ui.add_space(14.0);
            ui.horizontal_top(|ui| {
                let texture = self.qr_texture(ui.ctx(), link);
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .corner_radius(10)
                    .inner_margin(8)
                    .show(ui, |ui| {
                        ui.add(egui::Image::new(&texture).fit_to_exact_size(egui::vec2(QR_SIZE, QR_SIZE)));
                    });
                ui.add_space(14.0);
                ui.vertical(|ui| {
                    ui.label(design::medium("Ghép nối", 14.0));
                    ui.add_space(4.0);
                    ui.label(design::note(
                        "Mở app Map AI trên điện thoại, chọn Quét mã và đưa camera vào mã này.",
                    ));
                    ui.add_space(8.0);
                    ui.label(design::caption(
                        "Ai có mã này đều điều khiển được các agent trên máy. Chỉ quét bằng điện thoại của bạn.",
                    ));
                    ui.add_space(8.0);
                    if ui
                        .add(design::quiet("Đổi mã ghép nối"))
                        .on_hover_text("Điện thoại đã ghép nối phải quét lại mã mới.")
                        .clicked()
                    {
                        self.error = self.rotate_token().err();
                    }
                });
            });
        }

        if self.enabled() {
            ui.add_space(14.0);
            ui.label(design::caption(
                "Khi bật, Map AI giữ máy không ngủ để điện thoại luôn kết nối được, kể cả khi khóa màn hình.",
            ));
        }
    }

    fn qr_texture(&mut self, ctx: &egui::Context, link: String) -> egui::TextureHandle {
        if let Some((cached, texture)) = &self.qr {
            if *cached == link {
                return texture.clone();
            }
        }
        let texture = ctx.load_texture("remote-pairing", qr_image(&link), TextureOptions::NEAREST);
        self.qr = Some((link, texture.clone()));
        texture
    }
}

/// One pixel per module with a 2-module quiet zone; scaled up when drawn.
fn qr_image(text: &str) -> ColorImage {
    const QUIET: usize = 2;
    let code = qrcode::QrCode::new(text.as_bytes()).expect("pairing link fits in a QR code");
    let width = code.width();
    let side = width + QUIET * 2;
    let mut pixels = vec![Color32::WHITE; side * side];
    for (index, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let (x, y) = (index % width + QUIET, index / width + QUIET);
            pixels[y * side + x] = Color32::BLACK;
        }
    }
    ColorImage { size: [side, side], source_size: egui::vec2(side as f32, side as f32), pixels }
}
