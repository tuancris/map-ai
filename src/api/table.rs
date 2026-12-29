//! Editable tables in the style of a spreadsheet: parameters, headers, form
//! fields, variables and response checks. The last row is always empty.

use super::model::{Check, CheckKind, Field, Pair};
use crate::design::{self, Icon};
use eframe::egui::{self, pos2, vec2, Align2, FontId, Margin, Rect, RichText, Sense, Stroke};

const ROW: f32 = 32.0;
const BOX: f32 = 34.0;
const END: f32 = 30.0;

/// Text input filling `rect`, without a border of its own.
fn cell(ui: &mut egui::Ui, rect: Rect, id: egui::Id, text: &mut String, hint: &str, on: bool) -> egui::Response {
    let palette = design::colors(ui.ctx());
    let font = FontId::monospace(12.5);
    let response = ui.put(
        rect,
        egui::TextEdit::singleline(text)
            .id(id)
            .frame(false)
            .font(font.clone())
            .text_color(if on { palette.ink } else { palette.faint.gamma_multiply(0.7) })
            .hint_text(RichText::new(hint).font(font).color(palette.faint.gamma_multiply(0.7)))
            .margin(Margin::symmetric(9, 8)),
    );
    if response.has_focus() {
        ui.painter().rect_stroke(rect.shrink(0.5), 3, Stroke::new(1.0_f32, palette.accent), egui::StrokeKind::Inside);
    }
    response
}

struct Row {
    ui: egui::Ui,
    cells: Vec<Rect>,
    /// Pointer is over this row.
    hot: bool,
}

/// One bordered row: check box, `shares` of the free width, delete button.
fn row(ui: &mut egui::Ui, shares: &[f32], first: bool, last: bool) -> Row {
    let palette = design::colors(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
    let pen = Stroke::new(1.0_f32, palette.border);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    child.spacing_mut().item_spacing = vec2(4.0, 0.0);
    let hot = ui.rect_contains_pointer(rect);
    if first {
        ui.painter().rect_filled(rect, egui::CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 }, palette.side);
    }
    let room = (rect.width() - BOX - END).max(120.0);
    let total: f32 = shares.iter().sum();
    let mut x = rect.left() + BOX;
    let mut cells = vec![Rect::from_min_max(rect.min, pos2(x, rect.bottom()))];
    for share in shares {
        let right = x + room * share / total;
        ui.painter().vline(x, rect.y_range(), pen);
        cells.push(Rect::from_x_y_ranges(x..=right, rect.y_range()));
        x = right;
    }
    cells.push(Rect::from_x_y_ranges(x..=rect.right(), rect.y_range()));
    if !last {
        ui.painter().hline(rect.x_range(), rect.bottom(), pen);
    }
    Row { ui: child, cells, hot }
}

fn heads(ui: &mut egui::Ui, shares: &[f32], names: &[&str]) -> Rect {
    let palette = design::colors(ui.ctx());
    let row = row(ui, shares, true, false);
    for (rect, name) in row.cells[1..].iter().zip(names) {
        ui.painter().text(rect.left_center() + vec2(9.0, 0.0), Align2::LEFT_CENTER, *name, design::medium_font(12.0), palette.muted);
    }
    row.cells[0].union(row.cells[row.cells.len() - 1])
}

/// Text button at the right end of `line`.
fn mode_button(ui: &mut egui::Ui, line: Rect, label: &str) -> bool {
    let layout = egui::Layout::right_to_left(egui::Align::Center);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(line.shrink2(vec2(4.0, 2.0))).layout(layout));
    let button = design::quiet(label).min_size(vec2(0.0, 24.0));
    child.add(button).on_hover_text("Sửa dạng chữ, mỗi dòng một cặp key:value").clicked()
}

/// Cell that opens a choice when clicked.
fn choice(row: &mut Row, at: usize, id: egui::Id, label: &str) -> egui::Response {
    let palette = design::colors(row.ui.ctx());
    let rect = row.cells[at];
    let response = row.ui.interact(rect, id, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, label));
    if response.hovered() || response.has_focus() {
        row.ui.painter().rect_filled(rect.shrink(2.0), 5, palette.hover);
    }
    row.ui.painter().text(rect.left_center() + vec2(9.0, 0.0), Align2::LEFT_CENTER, label, design::font(12.5), palette.ink);
    let c = rect.right_center() - vec2(13.0, 0.0);
    row.ui.painter().line(vec![c + vec2(-3.0, -1.5), c + vec2(0.0, 1.5), c + vec2(3.0, -1.5)], Stroke::new(1.3_f32, palette.faint));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Border around everything `add` draws.
fn sheet<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let palette = design::colors(ui.ctx());
    let width = ui.available_width() - 2.0;
    let shown = ui.vertical(|ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui)
    });
    ui.painter().rect_stroke(shown.response.rect, 8, Stroke::new(1.0_f32, palette.border), egui::StrokeKind::Inside);
    shown.inner
}

/// What the copy buttons of a `listing` were asked for.
pub enum Copy {
    All,
    Row(usize),
}

/// Read-only table with selectable, wrapping text. Columns fit their content
/// up to `limits` of the width; the last one takes what is left.
pub fn listing(ui: &mut egui::Ui, names: &[&str], limits: &[f32], rows: &[Vec<&str>]) -> Option<Copy> {
    const PAD: egui::Vec2 = vec2(12.0, 8.0);
    let palette = design::colors(ui.ctx());
    let font = FontId::monospace(12.5);
    let mut copy = None;
    sheet(ui, |ui| {
        let width = ui.available_width();
        let mut edges = vec![0.0];
        for (at, limit) in limits.iter().enumerate() {
            let widest = rows
                .iter()
                .map(|row| ui.painter().layout_no_wrap(row[at].to_owned(), font.clone(), palette.ink).size().x)
                .fold(60.0_f32, f32::max);
            edges.push(edges[at] + (widest + 2.0 * PAD.x + 8.0).min(width * limit).round());
        }
        edges.push((width - END).max(edges[limits.len()] + 60.0));
        let pen = Stroke::new(1.0_f32, palette.border);
        let button = |ui: &mut egui::Ui, line: Rect, tip: &str| {
            let center = pos2(line.right() - END / 2.0 - 2.0, line.top() + ROW / 2.0);
            let area = Rect::from_center_size(center, vec2(28.0, 28.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
            design::icon_button(&mut child, Icon::Copy, tip, true).clicked()
        };

        let (head, _) = ui.allocate_exact_size(vec2(width, ROW), Sense::hover());
        ui.painter().rect_filled(head, egui::CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 }, palette.side);
        for (name, left) in names.iter().zip(&edges) {
            let at = pos2(head.left() + left + PAD.x, head.center().y);
            ui.painter().text(at, Align2::LEFT_CENTER, *name, design::medium_font(12.0), palette.muted);
        }
        if button(ui, head, "Copy tất cả") {
            copy = Some(Copy::All);
        }
        for (index, row) in rows.iter().enumerate() {
            let cells: Vec<_> = row
                .iter()
                .enumerate()
                .map(|(at, text)| {
                    let color = if at == 0 { palette.muted } else { palette.ink };
                    let room = edges[at + 1] - edges[at] - 2.0 * PAD.x;
                    ui.painter().layout((*text).to_owned(), font.clone(), color, room)
                })
                .collect();
            let tall = cells.iter().map(|galley| galley.size().y).fold(0.0, f32::max);
            let (line, _) = ui.allocate_exact_size(vec2(width, (tall + 2.0 * PAD.y).max(ROW).round()), Sense::hover());
            let hot = ui.rect_contains_pointer(line);
            if hot {
                let round = if index + 1 == rows.len() { 8 } else { 0 };
                ui.painter().rect_filled(line, egui::CornerRadius { nw: 0, ne: 0, sw: round, se: round }, palette.hover.gamma_multiply(0.5));
            }
            ui.painter().hline(line.x_range(), line.top(), pen);
            // Every cell starts on the first line, also next to a wrapped one.
            let first = cells.iter().filter_map(|galley| galley.rows.first()).map(|row| row.height()).fold(0.0, f32::max);
            let top = line.top() + ((ROW - first) / 2.0).round();
            for (at, galley) in cells.into_iter().enumerate() {
                let area = Rect::from_min_size(pos2(line.left() + edges[at] + PAD.x, top), galley.size());
                let mut child = ui.new_child(egui::UiBuilder::new().id_salt((index, at)).max_rect(area));
                child.add(egui::Label::new(galley).selectable(true));
            }
            if hot && button(ui, line, "Copy giá trị") {
                copy = Some(Copy::Row(index));
            }
        }
    });
    copy
}

impl Row {
    /// On/off box. True when changed.
    fn switch(&mut self, off: &mut bool) -> bool {
        let mut on = !*off;
        let rect = Rect::from_center_size(self.cells[0].center() + vec2(3.0, 0.0), vec2(22.0, 24.0));
        let mut child = self.ui.new_child(egui::UiBuilder::new().max_rect(rect));
        let changed = design::checkbox(&mut child, &mut on, "").on_hover_text("Bật hoặc tắt dòng này").changed();
        *off = !on;
        changed
    }

    /// True when clicked. Drawn only under the pointer to keep the table calm.
    fn delete(&mut self) -> bool {
        let rect = *self.cells.last().unwrap_or(&Rect::NOTHING);
        self.hot && self.button(rect, Icon::Close, "Xoá dòng")
    }

    fn button(&mut self, rect: Rect, icon: Icon, tip: &str) -> bool {
        let rect = Rect::from_center_size(rect.center(), vec2(28.0, 28.0));
        let mut child = self.ui.new_child(egui::UiBuilder::new().max_rect(rect));
        design::icon_button(&mut child, icon, tip, true).clicked()
    }
}

fn to_text(list: &[Pair]) -> String {
    let line = |p: &Pair| format!("{}{}:{}\n", if p.off { "//" } else { "" }, p.key, p.value);
    list.iter().filter(|p| !p.is_blank()).map(line).collect()
}

fn from_text(text: &str, old: &[Pair]) -> Vec<Pair> {
    let mut list: Vec<Pair> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (off, line) = line.strip_prefix("//").map_or((false, line), |rest| (true, rest));
        // A leading colon belongs to the name (":authority").
        let split = line.char_indices().skip(1).find(|(_, c)| *c == ':').map(|(at, _)| at);
        let (key, value) = split.map_or((line, ""), |at| (&line[..at], &line[at + 1..]));
        let note = old.iter().find(|p| p.key == key.trim()).map(|p| p.note.clone()).unwrap_or_default();
        list.push(Pair { off, key: key.trim().into(), value: value.trim().into(), note });
    }
    list
}

/// Key / value table. `full` adds the description column and bulk editing.
pub fn pairs(ui: &mut egui::Ui, salt: &str, list: &mut Vec<Pair>, names: [&str; 2], hints: [&str; 2], full: bool) -> bool {
    let base = egui::Id::new(("api-table", salt));
    let mut changed = false;
    if full {
        let mut bulk: Option<String> = ui.data(|d| d.get_temp(base));
        if bulk.is_some() {
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
            if mode_button(ui, line, "Key-Value Edit") {
                ui.data_mut(|d| d.remove::<String>(base));
                bulk = None;
            }
        }
        if let Some(mut text) = bulk {
            // Follow edits made elsewhere, such as in the address bar.
            let same = |a: &[Pair], b: &[Pair]| {
                let live = |l: &[Pair]| l.iter().filter(|p| !p.is_blank()).map(|p| (p.off, p.key.trim().to_owned(), p.value.trim().to_owned())).collect::<Vec<_>>();
                live(a) == live(b)
            };
            if !same(&from_text(&text, list), list) {
                text = to_text(list);
            }
            let edit = ui.add(
                egui::TextEdit::multiline(&mut text)
                    .id(base.with("bulk"))
                    .font(FontId::monospace(12.5))
                    .hint_text("key:value\n//key đang tắt:value")
                    .margin(Margin::same(10))
                    .desired_rows(6)
                    .desired_width(f32::INFINITY),
            );
            if edit.changed() {
                *list = from_text(&text, list);
                changed = true;
            }
            ui.data_mut(|d| d.insert_temp(base, text));
            return changed;
        }
    }
    let shares: &[f32] = if full { &[0.3, 0.42, 0.28] } else { &[0.36, 0.64] };
    let count = list.len();
    let mut extra = Pair::default();
    let mut remove = None;
    sheet(ui, |ui| {
        let line = heads(ui, shares, &[names[0], names[1], "Description"][..shares.len()]);
        if full && mode_button(ui, line, "Bulk Edit") {
            let text = to_text(list);
            ui.data_mut(|d| d.insert_temp(base, text));
        }
        for index in 0..=count {
            let last = index == count;
            let pair = if last { &mut extra } else { &mut list[index] };
            let mut row = row(ui, shares, false, last);
            if !last {
                changed |= row.switch(&mut pair.off);
            }
            let on = !pair.off;
            let hint = |at: usize| if last { hints[at] } else { "" };
            changed |= cell(&mut row.ui, row.cells[1], base.with((index, 0)), &mut pair.key, hint(0), on).changed();
            changed |= cell(&mut row.ui, row.cells[2], base.with((index, 1)), &mut pair.value, hint(1), on).changed();
            if full {
                changed |= cell(&mut row.ui, row.cells[3], base.with((index, 2)), &mut pair.note, "", on).changed();
            }
            if !last && row.delete() {
                remove = Some(index);
            }
        }
    });
    if !extra.is_blank() {
        list.push(extra);
    }
    if let Some(index) = remove {
        list.remove(index);
        changed = true;
    }
    changed
}

/// form-data rows. `pick` is the row whose file should be chosen.
pub fn fields(ui: &mut egui::Ui, id: u64, list: &mut Vec<Field>, pick: &mut Option<usize>) -> bool {
    let base = egui::Id::new(("api-field", id));
    let shares = [0.32, 0.13, 0.55];
    let count = list.len();
    let mut changed = false;
    let mut remove = None;
    let mut extra = Field::default();
    sheet(ui, |ui| {
        heads(ui, &shares, &["Key", "Loại", "Value"]);
        for index in 0..=count {
            let last = index == count;
            let field = if last { &mut extra } else { &mut list[index] };
            let mut row = row(ui, &shares, false, last);
            if !last {
                changed |= row.switch(&mut field.off);
            }
            let on = !field.off;
            changed |= cell(&mut row.ui, row.cells[1], base.with((index, 0)), &mut field.key, if last { "Key" } else { "" }, on).changed();
            let kind = choice(&mut row, 2, base.with((index, "kind")), if field.file { "File" } else { "Text" });
            if kind.on_hover_text("Đổi giữa Text và File").clicked() {
                field.file = !field.file;
                changed = true;
            }
            let mut rect = row.cells[3];
            if field.file && !last {
                let button = Rect::from_x_y_ranges(rect.right() - 32.0..=rect.right(), rect.y_range());
                rect.max.x -= 32.0;
                if row.button(button, Icon::Folder, "Chọn tệp") {
                    *pick = Some(index);
                }
            }
            let hint = if field.file { "Đường dẫn tệp" } else if last { "Value" } else { "" };
            let value = cell(&mut row.ui, rect, base.with((index, 1)), &mut field.value, hint, on);
            changed |= value.changed();
            if !field.mime.is_empty() {
                value.on_hover_text(format!("Content-Type: {}", field.mime));
            }
            if !last && row.delete() {
                remove = Some(index);
            }
        }
    });
    if extra != Field::default() {
        list.push(extra);
    }
    if let Some(index) = remove {
        list.remove(index);
        changed = true;
    }
    changed
}

pub fn checks(ui: &mut egui::Ui, id: u64, list: &mut Vec<Check>) -> bool {
    const KINDS: [(CheckKind, &str, &str, &str); 5] = [
        (CheckKind::Status, "Status", "", "200 hoặc 2xx"),
        (CheckKind::Json, "JSON", "data.items[0].id", "giá trị, để trống = chỉ cần có"),
        (CheckKind::Contains, "Body chứa", "", "chuỗi cần có"),
        (CheckKind::Header, "Header", "Content-Type", "chuỗi cần có"),
        (CheckKind::Time, "Nhanh hơn", "", "500 (ms)"),
    ];
    let base = egui::Id::new(("api-check", id));
    let shares = [0.2, 0.36, 0.44];
    let count = list.len();
    let mut changed = false;
    let mut remove = None;
    let mut extra = Check::default();
    sheet(ui, |ui| {
        heads(ui, &shares, &["Kiểm tra", "Vị trí", "Mong đợi"]);
        for index in 0..=count {
            let last = index == count;
            let check = if last { &mut extra } else { &mut list[index] };
            let mut row = row(ui, &shares, false, last);
            if !last {
                changed |= row.switch(&mut check.off);
            }
            let on = !check.off;
            let (_, name, target, value) = KINDS.into_iter().find(|k| k.0 == check.kind).unwrap_or(KINDS[0]);
            let button = choice(&mut row, 1, base.with((index, "kind")), name);
            egui::Popup::menu(&button).width(130.0).show(|ui| {
                for (kind, label, ..) in KINDS {
                    if ui.add(design::quiet(label).selected(kind == check.kind)).clicked() {
                        check.kind = kind;
                        changed = true;
                        ui.close();
                    }
                }
            });
            if matches!(check.kind, CheckKind::Json | CheckKind::Header) {
                changed |= cell(&mut row.ui, row.cells[2], base.with((index, 0)), &mut check.target, target, on).changed();
            }
            changed |= cell(&mut row.ui, row.cells[3], base.with((index, 1)), &mut check.value, value, on).changed();
            if !last && row.delete() {
                remove = Some(index);
            }
        }
    });
    if extra != Check::default() {
        list.push(extra);
    }
    if let Some(index) = remove {
        list.remove(index);
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_text_keeps_switches_and_notes() {
        let mut list = vec![Pair::new("a", "http://x:1"), Pair { off: true, note: "n".into(), ..Pair::new("b", "") }, Pair::new(":path", "/")];
        assert_eq!(from_text(&to_text(&list), &list), list);
        list = from_text("é: 1\r\nchỉ-tên\n\n", &list);
        assert_eq!(list, [Pair::new("é", "1"), Pair::new("chỉ-tên", "")]);
    }
}
