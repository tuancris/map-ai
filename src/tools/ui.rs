//! Desktop side of the approvals: the "allow this command?" dialog and the
//! chat-header switch for auto-running read-only SQL.

use super::{Decision, Hub, Kind, Question};
use crate::design;
use eframe::egui::{self, RichText};

/// Shows the oldest waiting question over whatever screen is open.
pub fn show(ctx: &egui::Context, hub: &Hub, chat_title: impl Fn(u64) -> Option<String>) {
    let questions = hub.questions();
    let Some(question) = questions.first() else {
        return;
    };
    let palette = design::colors(ctx);
    let mut decision = None;
    egui::Modal::new(egui::Id::new(("agent-tool-question", question.id)))
        .frame(design::dialog(ctx))
        .backdrop_color(design::backdrop())
        .show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(design::headline(heading(question), 20.0));
            ui.add_space(2.0);
            let chat = chat_title(question.chat).unwrap_or_else(|| "Cuộc trò chuyện".into());
            ui.label(design::note(format!("Từ chat: {chat}")));
            ui.label(RichText::new(format!(
                "{}: {}",
                if question.kind == Kind::Ssh { "Máy chủ" } else { "CSDL" },
                question.target
            ))
            .size(13.5)
            .color(palette.ink));
            if question.kind == Kind::Db {
                let (text, color) = if question.read_only {
                    ("Câu lệnh chỉ đọc (SELECT)", palette.success)
                } else {
                    ("Câu lệnh có thể thay đổi dữ liệu hoặc chưa xác định được là chỉ đọc", palette.warning)
                };
                ui.label(RichText::new(text).size(12.5).color(color));
            }
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(palette.code_bg)
                .corner_radius(8)
                .inner_margin(10)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        let mut text = question.command.as_str();
                        ui.add(
                            egui::TextEdit::multiline(&mut text)
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY)
                                .desired_rows(1)
                                .frame(false),
                        );
                    });
                });
            if questions.len() > 1 {
                ui.label(design::caption(format!("Còn {} lệnh khác đang chờ.", questions.len() - 1)));
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if ui.add(design::secondary("Từ chối")).clicked() {
                    decision = Some(Decision::Deny);
                }
                if question.kind == Kind::Db
                    && ui
                        .add(design::secondary("Cho phép + tự chạy lệnh chỉ đọc trong chat này"))
                        .on_hover_text(
                            "Các câu SELECT sau đó của chat này chạy luôn trên kết nối chỉ đọc. \
                             Lệnh ghi dữ liệu vẫn hỏi bạn. Tắt ở đầu cuộc trò chuyện.",
                        )
                        .clicked()
                {
                    decision = Some(Decision::AllowReads);
                }
                if ui.add(design::primary(ctx, "Cho phép chạy")).clicked() {
                    decision = Some(Decision::Allow);
                }
            });
        });
    // Escape and clicks outside do nothing: the user must choose.
    if let Some(decision) = decision {
        hub.answer(question.id, decision);
    }
}

pub fn heading(question: &Question) -> &'static str {
    match question.kind {
        Kind::Ssh => "Agent muốn chạy lệnh trên máy chủ",
        Kind::Db => "Agent muốn chạy SQL",
    }
}

/// Chat header chip while read-only SQL runs without asking; click to stop.
pub fn auto_reads_chip(ui: &mut egui::Ui, hub: &Hub, chat: u64) {
    if !hub.auto_reads(chat) {
        return;
    }
    let palette = design::colors(ui.ctx());
    let chip = design::chip(RichText::new("Tự chạy SQL chỉ đọc · Tắt").size(12.5).color(palette.success));
    if ui
        .add(chip)
        .on_hover_text("Agent của chat này đang được chạy SELECT mà không hỏi. Bấm để hỏi lại từng lệnh.")
        .clicked()
    {
        hub.set_auto_reads(chat, false);
    }
}
