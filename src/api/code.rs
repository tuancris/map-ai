//! Code box shared by the body editor, the response and the cURL panel: colors,
//! line numbers and wrapping. Very long text is drawn line by line instead.

use super::{json, model::Lang};
use crate::design;
use eframe::egui::{
    self,
    text::{CCursor, LayoutJob},
    vec2, Align2, FontId, Rect, Sense, Stroke, TextBuffer,
};
use std::hash::{Hash, Hasher};

/// Longer text is shown with `lines`, which only lays out what is visible.
pub const LARGE: usize = 160 * 1024;
const FONT: f32 = 12.5;

/// The job is cached, not the galley: a galley goes stale when the font atlas is rebuilt.
#[derive(Default)]
pub struct Cache(Option<(u64, LayoutJob)>);

/// Search results to paint: byte ranges, and the one to scroll to.
#[derive(Default, Clone, Copy)]
pub struct Marks<'a> {
    pub ranges: &'a [(usize, usize)],
    pub current: usize,
    pub jump: bool,
}

pub fn show(
    ui: &mut egui::Ui,
    id: egui::Id,
    text: &mut dyn TextBuffer,
    lang: Lang,
    cache: &mut Cache,
    hint: &str,
    marks: Marks,
) -> egui::Response {
    let palette = design::colors(ui.ctx());
    let dark = ui.visuals().dark_mode;
    let font = FontId::monospace(FONT);
    let row = ui.fonts(|f| f.row_height(&font));
    let digits = text.as_str().bytes().filter(|b| *b == b'\n').count().max(98).to_string().len();
    let gutter = 18.0 + digits as f32 * 7.2;
    let mut layouter = |ui: &egui::Ui, buffer: &dyn TextBuffer, wrap: f32| {
        let source = buffer.as_str();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (source, dark, lang).hash(&mut hasher);
        let key = hasher.finish();
        if cache.0.as_ref().is_none_or(|(cached, _)| *cached != key) {
            // Coloring a huge paste is not worth the delay while typing.
            let lang = if source.len() > LARGE { Lang::Text } else { lang };
            cache.0 = Some((key, json::highlight(source, lang, font.clone(), dark)));
        }
        let mut job = cache.0.as_ref().map(|(_, job)| job.clone()).unwrap_or_default();
        job.wrap.max_width = wrap;
        ui.fonts(|f| f.layout_job(job))
    };
    egui::ScrollArea::vertical()
        .id_salt(id.with("scroll"))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let size = ui.available_size();
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (left, _) = ui.allocate_exact_size(vec2(gutter, 1.0), Sense::hover());
                let shown = egui::TextEdit::multiline(text)
                    .id(id)
                    .font(FontId::monospace(FONT))
                    .code_editor()
                    .frame(false)
                    .hint_text(egui::RichText::new(hint).font(FontId::monospace(FONT)).color(palette.faint))
                    .desired_width((size.x - gutter - 8.0).max(60.0))
                    .min_size(vec2(0.0, size.y))
                    .margin(vec2(10.0, 8.0))
                    .layouter(&mut layouter)
                    .show(ui);
                let origin = shown.galley_pos;
                let clip = ui.clip_rect();
                let mut line = 1;
                let mut starts = true;
                for placed in &shown.galley.rows {
                    if starts {
                        let y = origin.y + placed.rect().center().y;
                        if clip.y_range().expand(row).contains(y) {
                            ui.painter().text(
                                egui::pos2(left.right() - 6.0, y),
                                Align2::RIGHT_CENTER,
                                line.to_string(),
                                FontId::monospace(FONT - 1.5),
                                palette.faint,
                            );
                        }
                        line += 1;
                    }
                    starts = placed.ends_with_newline;
                }
                if !marks.ranges.is_empty() {
                    let source = shown.galley.text();
                    let mut chars = 0;
                    let mut last = 0;
                    for (index, &(a, b)) in marks.ranges.iter().enumerate() {
                        let (Some(before), Some(inside)) = (source.get(last..a), source.get(a..b)) else { break };
                        let start = chars + before.chars().count();
                        chars = start + inside.chars().count();
                        last = b;
                        let from = shown.galley.pos_from_cursor(CCursor::new(start));
                        let to = shown.galley.pos_from_cursor(CCursor::new(chars));
                        let right = if to.min.y > from.min.y { from.min.x + 7.0 } else { to.max.x };
                        let rect = Rect::from_min_max(from.min, egui::pos2(right.max(from.min.x + 2.0), from.max.y))
                            .translate(origin.to_vec2());
                        let current = index == marks.current;
                        if clip.intersects(rect) {
                            mark(ui, rect, current);
                        }
                        if current && marks.jump {
                            ui.scroll_to_rect(rect, Some(egui::Align::Center));
                        }
                    }
                }
                shown.response
            })
            .inner
        })
        .inner
}

fn mark(ui: &egui::Ui, rect: Rect, current: bool) {
    let color = design::colors(ui.ctx()).warning;
    ui.painter().rect_filled(rect, 2, color.gamma_multiply(if current { 0.42 } else { 0.2 }));
    if current {
        ui.painter().rect_stroke(rect, 2, Stroke::new(1.0_f32, color), egui::StrokeKind::Outside);
    }
}

/// Start of every line.
pub fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0).chain(text.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1)).collect()
}

/// Read-only view for big responses.
pub fn lines(ui: &mut egui::Ui, id: egui::Id, text: &str, starts: &[usize], lang: Lang, marks: Marks) {
    const LONGEST: usize = 4000;
    let palette = design::colors(ui.ctx());
    let dark = ui.visuals().dark_mode;
    let font = FontId::monospace(FONT);
    let row = ui.fonts(|f| f.row_height(&font)).ceil();
    let gutter = 18.0 + starts.len().to_string().len() as f32 * 7.2;
    let mut area = egui::ScrollArea::both().id_salt(id).auto_shrink([false, false]);
    let line_of = |at: usize| starts.partition_point(|s| *s <= at) - 1;
    if marks.jump {
        if let Some((at, _)) = marks.ranges.get(marks.current) {
            let view = ui.available_height();
            area = area.scroll_offset(vec2(0.0, (line_of(*at) as f32 * row - view / 2.0).max(0.0)));
        }
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        // Rows must be exactly `row` high or scrolling drifts from the content.
        ui.spacing_mut().interact_size.y = row;
        area.show_rows(ui, row, starts.len(), |ui, range| {
            for index in range {
                let start = starts[index];
                let end = starts.get(index + 1).map_or(text.len(), |next| next - 1);
                let mut line = &text[start..end];
                if line.len() > LONGEST {
                    let mut cut = LONGEST;
                    while !line.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    line = &line[..cut];
                }
                ui.horizontal(|ui| {
                    ui.set_height(row);
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let (left, _) = ui.allocate_exact_size(vec2(gutter, row), Sense::hover());
                    ui.painter().text(left.right_center() - vec2(6.0, 0.0), Align2::RIGHT_CENTER, (index + 1).to_string(), FontId::monospace(FONT - 1.5), palette.faint);
                    let job = json::highlight(line.trim_end_matches('\r'), lang, font.clone(), dark);
                    let galley = ui.fonts(|f| f.layout_job(job));
                    let response = ui.add(egui::Label::new(std::sync::Arc::clone(&galley)).extend());
                    let first = marks.ranges.partition_point(|(a, _)| *a < start);
                    for (at, &(a, b)) in marks.ranges.iter().enumerate().skip(first).take_while(|(_, (a, _))| *a < start + line.len()) {
                        let chars = |to: usize| line.get(..to - start).map_or(0, |t| t.chars().count());
                        let x0 = galley.pos_from_cursor(CCursor::new(chars(a))).min.x;
                        let x1 = galley.pos_from_cursor(CCursor::new(chars(b.min(start + line.len())))).min.x;
                        let y = response.rect.y_range();
                        mark(ui, Rect::from_x_y_ranges(response.rect.left() + x0..=response.rect.left() + x1.max(x0 + 2.0), y), at == marks.current);
                    }
                    if end - start > LONGEST {
                        ui.label(design::caption(format!("… còn {} ký tự, bấm Copy hoặc Lưu để lấy đủ", end - start - LONGEST)));
                    }
                });
            }
        });
    });
}
