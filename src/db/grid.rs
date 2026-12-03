//! Virtualized result grid: only visible cells are laid out, so a page of
//! 50 000 rows scrolls as smoothly as ten. Sticky header and row numbers,
//! resizable columns, range selection, copy as TSV/CSV/JSON/INSERT and
//! in-place editing for the table data view.

use super::driver::{Cell, Family, ResultSet};
use crate::design;
use eframe::egui::{self, pos2, vec2, Align2, Color32, Rect, Sense, Stroke};
use std::collections::{BTreeSet, HashMap};

pub const ROW: f32 = 26.0;
const HEADER: f32 = 30.0;
const GUTTER: f32 = 52.0;
const MAX_CELL_CHARS: usize = 400;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pos {
    pub row: usize,
    pub col: usize,
}

#[derive(Default)]
pub struct Grid {
    widths: Vec<f32>,
    signature: u64,
    anchor: Option<Pos>,
    cursor: Option<Pos>,
    editing: Option<(Pos, String, bool)>,
    menu_at: Option<Pos>,
    menu_column: Option<usize>,
    resizing: Option<(usize, f32, f32)>,
}

/// Pending edits of the table data view, drawn as highlights.
pub struct Edits<'a> {
    pub changed: &'a HashMap<(usize, usize), Cell>,
    pub deleted: &'a BTreeSet<usize>,
    /// Rows at or after this index are new (not saved yet).
    pub first_new: usize,
}

pub enum Action {
    Edit { row: usize, col: usize, value: Cell },
    Delete(Vec<usize>),
    Duplicate(usize),
    FilterBy { col: usize, value: Cell },
    Sort(usize),
    OpenValue { row: usize, col: usize },
}

/// How a column's values are drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    Number,
    Date,
    Bool,
    Json,
    Text,
}

fn shape(column: &super::driver::Column) -> Shape {
    let t = column.type_name.to_ascii_lowercase();
    if t == "bool" || t == "boolean" || t == "bit" {
        Shape::Bool
    } else if column.numeric {
        Shape::Number
    } else if t.contains("json") {
        Shape::Json
    } else if t.contains("date") || t.contains("time") || t == "interval" {
        Shape::Date
    } else {
        Shape::Text
    }
}

/// Soft, type-aware value colors (like a code editor) for both themes.
struct CellColors {
    text: Color32,
    number: Color32,
    date: Color32,
    json: Color32,
    yes: Color32,
    no: Color32,
}

impl CellColors {
    fn new(dark: bool) -> Self {
        let rgb = |hex: u32| Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
        if dark {
            Self {
                text: rgb(0xD5D6D8),
                number: rgb(0x82B6EE),
                date: rgb(0xB8A4E6),
                json: rgb(0xE2BE7C),
                yes: rgb(0x72CB98),
                no: rgb(0x8E9196),
            }
        } else {
            Self {
                text: rgb(0x2A2C30),
                number: rgb(0x1F5FBF),
                date: rgb(0x6E48B5),
                json: rgb(0x93620A),
                yes: rgb(0x1D7F4C),
                no: rgb(0x8A8D93),
            }
        }
    }
}

fn signature(set: &ResultSet) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for column in &set.columns {
        column.name.hash(&mut hasher);
    }
    set.columns.len().hash(&mut hasher);
    hasher.finish()
}

/// Text shown in a cell: one line, bounded length.
fn display(value: &str) -> String {
    let mut text: String = value.chars().take(MAX_CELL_CHARS).collect();
    if text.contains(['\n', '\r', '\t']) {
        text = text.replace("\r\n", " ").replace(['\n', '\r', '\t'], " ");
    }
    text
}

impl Grid {
    pub fn reset_selection(&mut self) {
        self.anchor = None;
        self.cursor = None;
        self.editing = None;
    }

    fn widths_for(&mut self, set: &ResultSet, rows: &[Vec<Cell>]) {
        let signature = signature(set);
        if signature == self.signature && self.widths.len() == set.columns.len() {
            return;
        }
        self.signature = signature;
        self.reset_selection();
        // Character-count estimate: measuring every sample cell would cost a
        // layout per cell, and the user can drag to adjust.
        self.widths = set
            .columns
            .iter()
            .enumerate()
            .map(|(col, column)| {
                let header = column.name.chars().count().max(column.type_name.chars().count()) as f32 * 7.4 + 30.0;
                let sample = rows
                    .iter()
                    .take(200)
                    .filter_map(|row| row.get(col).and_then(|v| v.as_ref()))
                    .map(|v| v.chars().take(60).count())
                    .max()
                    .unwrap_or(4) as f32
                    * 7.2
                    + 22.0;
                header.max(sample).clamp(64.0, 380.0)
            })
            .collect();
    }

    fn selection(&self) -> Option<(Pos, Pos)> {
        let (a, b) = (self.anchor?, self.cursor?);
        Some((
            Pos {
                row: a.row.min(b.row),
                col: a.col.min(b.col),
            },
            Pos {
                row: a.row.max(b.row),
                col: a.col.max(b.col),
            },
        ))
    }

    fn selected(&self, pos: Pos) -> bool {
        self.selection()
            .is_some_and(|(a, b)| pos.row >= a.row && pos.row <= b.row && pos.col >= a.col && pos.col <= b.col)
    }

    pub fn selected_rows(&self) -> Vec<usize> {
        self.selection().map(|(a, b)| (a.row..=b.row).collect()).unwrap_or_default()
    }

    /// Selected block as tab-separated text (with header when whole rows are copied).
    fn copy_text(&self, set: &ResultSet, rows: &[Vec<Cell>]) -> Option<String> {
        let (a, b) = self.selection()?;
        let mut out = String::new();
        if a.row != b.row || a.col != b.col {
            let names: Vec<&str> = (a.col..=b.col).filter_map(|c| set.columns.get(c).map(|c| c.name.as_str())).collect();
            out.push_str(&names.join("\t"));
            out.push('\n');
        }
        for row in a.row..=b.row.min(rows.len().saturating_sub(1)) {
            let cells: Vec<String> = (a.col..=b.col)
                .map(|col| rows[row].get(col).cloned().flatten().unwrap_or_else(|| "NULL".into()))
                .collect();
            out.push_str(&cells.join("\t"));
            out.push('\n');
        }
        Some(out.trim_end_matches('\n').to_owned())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        id: egui::Id,
        set: &ResultSet,
        rows: &[Vec<Cell>],
        edits: Option<Edits<'_>>,
        sort: Option<(usize, bool)>,
        table: Option<(&str, Family)>,
    ) -> Vec<Action> {
        let palette = design::colors(ui.ctx());
        let mut actions = Vec::new();
        self.widths_for(set, rows);
        if set.columns.is_empty() {
            return actions;
        }
        let editable = edits.is_some();
        let colors = CellColors::new(ui.ctx().theme() == egui::Theme::Dark);
        let kinds: Vec<Shape> = set.columns.iter().map(shape).collect();
        let font = design::font(12.5);
        let mono = egui::FontId::monospace(12.0);
        let total_w = GUTTER + self.widths.iter().sum::<f32>();
        let total_h = HEADER + rows.len() as f32 * ROW;
        let mut offsets = Vec::with_capacity(self.widths.len() + 1);
        let mut x = GUTTER;
        for width in &self.widths {
            offsets.push(x);
            x += width;
        }
        offsets.push(x);

        let output = egui::ScrollArea::both()
            .id_salt(id.with("scroll"))
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                let (content, response) = ui.allocate_exact_size(vec2(total_w, total_h), Sense::click_and_drag());
                let origin = content.min;
                let painter = ui.painter().clone();
                let view = Rect::from_min_size(origin + viewport.min.to_vec2(), viewport.size());
                let first = ((viewport.min.y - HEADER) / ROW).floor().max(0.0) as usize;
                let last = (((viewport.max.y - HEADER) / ROW).ceil().max(0.0) as usize + 1).min(rows.len());
                let first_col = offsets.partition_point(|x| *x < viewport.min.x).saturating_sub(1);
                let last_col = offsets.partition_point(|x| *x <= viewport.max.x).min(set.columns.len());

                let cell_at = |pos: egui::Pos2| -> Option<Pos> {
                    let local = pos - origin;
                    if local.y < viewport.min.y + HEADER || local.x < viewport.min.x + GUTTER {
                        return None;
                    }
                    let row = ((local.y - HEADER) / ROW).floor() as usize;
                    let col = offsets.partition_point(|x| *x <= local.x).checked_sub(1)?;
                    (row < rows.len() && col < set.columns.len()).then_some(Pos { row, col })
                };

                // Body.
                for row in first..last {
                    let y = origin.y + HEADER + row as f32 * ROW;
                    let deleted = edits.as_ref().is_some_and(|e| e.deleted.contains(&row));
                    let new = edits.as_ref().is_some_and(|e| row >= e.first_new);
                    let band = if deleted {
                        palette.accent_soft
                    } else if new {
                        palette.success_soft
                    } else if row % 2 == 1 {
                        palette.side.gamma_multiply(0.6)
                    } else {
                        Color32::TRANSPARENT
                    };
                    if band != Color32::TRANSPARENT {
                        painter.rect_filled(
                            Rect::from_min_size(pos2(view.left(), y), vec2(view.width(), ROW)),
                            0.0,
                            band,
                        );
                    }
                    for col in first_col..last_col {
                        let cell = Rect::from_min_max(pos2(origin.x + offsets[col], y), pos2(origin.x + offsets[col + 1], y + ROW));
                        let pos = Pos { row, col };
                        let changed = edits.as_ref().and_then(|e| e.changed.get(&(row, col)));
                        let value = match changed {
                            Some(value) => value.as_deref(),
                            None => rows[row].get(col).and_then(|v| v.as_deref()),
                        };
                        if changed.is_some() {
                            painter.rect_filled(cell.shrink(1.0), 3.0, palette.warning.gamma_multiply(0.18));
                        }
                        if self.selected(pos) {
                            painter.rect_filled(cell, 0.0, palette.selection);
                        }
                        let clip = painter.with_clip_rect(cell.shrink2(vec2(8.0, 0.0)).intersect(view));
                        match value {
                            Some(text) => {
                                let kind = kinds[col];
                                let (text, color) = match kind {
                                    Shape::Bool => {
                                        let on = matches!(text, "t" | "true" | "1" | "TRUE" | "True");
                                        (if on { "true".to_owned() } else if matches!(text, "f" | "false" | "0" | "FALSE" | "False") { "false".to_owned() } else { display(text) }, if on { colors.yes } else { colors.no })
                                    }
                                    Shape::Number => (display(text), colors.number),
                                    Shape::Date => (display(text), colors.date),
                                    Shape::Json => (display(text), colors.json),
                                    Shape::Text => (display(text), colors.text),
                                };
                                match kind {
                                    Shape::Number => {
                                        clip.text(pos2(cell.right() - 8.0, cell.center().y), Align2::RIGHT_CENTER, text, mono.clone(), color);
                                    }
                                    Shape::Date | Shape::Bool => {
                                        clip.text(pos2(cell.left() + 8.0, cell.center().y), Align2::LEFT_CENTER, text, mono.clone(), color);
                                    }
                                    _ => {
                                        clip.text(pos2(cell.left() + 8.0, cell.center().y), Align2::LEFT_CENTER, text, font.clone(), color);
                                    }
                                }
                            }
                            None => {
                                clip.text(pos2(cell.left() + 8.0, cell.center().y), Align2::LEFT_CENTER, "NULL", design::font(11.5), palette.faint);
                            }
                        }
                        if deleted {
                            painter.hline(cell.x_range().shrink(4.0), cell.center().y, Stroke::new(1.0_f32, palette.accent.gamma_multiply(0.6)));
                        }
                        painter.vline(cell.right() - 0.5, cell.y_range(), Stroke::new(1.0_f32, palette.border.gamma_multiply(0.55)));
                    }
                }
                if let Some(pos) = self.cursor {
                    if pos.row >= first && pos.row < last && pos.col < set.columns.len() {
                        let y = origin.y + HEADER + pos.row as f32 * ROW;
                        let cell = Rect::from_min_max(pos2(origin.x + offsets[pos.col], y), pos2(origin.x + offsets[pos.col + 1], y + ROW));
                        painter.with_clip_rect(view).rect_stroke(cell.shrink(0.5), 2.0, Stroke::new(1.5_f32, palette.accent), egui::StrokeKind::Inside);
                    }
                }

                // Sticky row numbers.
                let gutter = Rect::from_min_size(view.min, vec2(GUTTER, view.height()));
                painter.rect_filled(gutter, 0.0, palette.side);
                painter.vline(gutter.right() - 0.5, gutter.y_range(), Stroke::new(1.0_f32, palette.border));
                for row in first..last {
                    let y = origin.y + HEADER + row as f32 * ROW;
                    let selected = self.selection().is_some_and(|(a, b)| row >= a.row && row <= b.row);
                    painter.with_clip_rect(gutter).text(
                        pos2(gutter.right() - 8.0, y + ROW / 2.0),
                        Align2::RIGHT_CENTER,
                        (row + 1).to_string(),
                        egui::FontId::monospace(11.0),
                        if selected { palette.accent } else { palette.faint },
                    );
                }

                // Sticky header.
                let header = Rect::from_min_size(view.min, vec2(view.width(), HEADER));
                painter.rect_filled(header, 0.0, palette.side);
                painter.hline(header.x_range(), header.bottom() - 0.5, Stroke::new(1.0_f32, palette.border));
                let header_clip = painter.with_clip_rect(Rect::from_min_max(pos2(view.left() + GUTTER, header.top()), header.max));
                let pointer = ui.input(|i| i.pointer.hover_pos());
                for col in first_col..last_col {
                    let cell = Rect::from_min_max(
                        pos2(origin.x + offsets[col], header.top()),
                        pos2(origin.x + offsets[col + 1], header.bottom()),
                    );
                    let column = &set.columns[col];
                    let label = column.name.clone();
                    // Sort direction: a small painted triangle at the right edge.
                    if let Some((sorted, ascending)) = sort {
                        if sorted == col {
                            let c = pos2(cell.right() - 12.0, cell.center().y);
                            let points = if ascending {
                                vec![c + vec2(-4.0, 2.5), c + vec2(4.0, 2.5), c + vec2(0.0, -3.0)]
                            } else {
                                vec![c + vec2(-4.0, -2.5), c + vec2(4.0, -2.5), c + vec2(0.0, 3.0)]
                            };
                            header_clip.add(egui::Shape::convex_polygon(points, palette.accent, Stroke::NONE));
                        }
                    }
                    header_clip.text(
                        pos2(cell.left() + 8.0, cell.center().y - if column.type_name.is_empty() { 0.0 } else { 6.0 }),
                        Align2::LEFT_CENTER,
                        label,
                        design::medium_font(12.0),
                        palette.ink,
                    );
                    if !column.type_name.is_empty() {
                        header_clip.text(
                            pos2(cell.left() + 8.0, cell.center().y + 7.0),
                            Align2::LEFT_CENTER,
                            &column.type_name,
                            design::font(10.5),
                            palette.faint,
                        );
                    }
                    let edge = cell.right();
                    let near_edge = pointer.is_some_and(|p| header.contains(p) && (p.x - edge).abs() < 4.0);
                    header_clip.vline(
                        edge - 0.5,
                        cell.y_range().shrink(if near_edge { 2.0 } else { 7.0 }),
                        Stroke::new(if near_edge { 2.0_f32 } else { 1.0_f32 }, if near_edge { palette.accent } else { palette.border }),
                    );
                }
                painter.rect_filled(Rect::from_min_size(view.min, vec2(GUTTER, HEADER)), 0.0, palette.side);

                // Interaction.
                let header_hit = |p: egui::Pos2| header.contains(p) && p.x > view.left() + GUTTER;
                let edge_at = |p: egui::Pos2| -> Option<usize> {
                    (first_col..last_col).find(|&col| (p.x - (origin.x + offsets[col + 1])).abs() < 4.0)
                };
                if let Some(p) = pointer {
                    if header_hit(p) && edge_at(p).is_some() || self.resizing.is_some() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
                    }
                }
                if response.drag_started() {
                    if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
                        if header_hit(p) {
                            if let Some(col) = edge_at(p) {
                                self.resizing = Some((col, self.widths[col], p.x));
                            }
                        } else if let Some(pos) = cell_at(p) {
                            self.anchor = Some(pos);
                            self.cursor = Some(pos);
                        }
                    }
                }
                if response.dragged() {
                    if let Some(p) = response.interact_pointer_pos() {
                        if let Some((col, start, x0)) = self.resizing {
                            self.widths[col] = (start + p.x - x0).clamp(44.0, 1200.0);
                        } else if let Some(pos) = cell_at(p) {
                            self.cursor = Some(pos);
                        }
                    }
                }
                if response.drag_stopped() {
                    self.resizing = None;
                }
                if response.clicked() {
                    response.request_focus();
                    if let Some(p) = response.interact_pointer_pos() {
                        if header_hit(p) && edge_at(p).is_none() {
                            if let Some(col) = offsets.partition_point(|x| *x <= p.x - origin.x).checked_sub(1) {
                                if col < set.columns.len() {
                                    actions.push(Action::Sort(col));
                                }
                            }
                        } else if let Some(pos) = cell_at(p) {
                            if ui.input(|i| i.modifiers.shift) && self.anchor.is_some() {
                                self.cursor = Some(pos);
                            } else {
                                self.anchor = Some(pos);
                                self.cursor = Some(pos);
                            }
                        } else if p.x < view.left() + GUTTER {
                            // Row number: select the whole row.
                            let row = ((p.y - origin.y - HEADER) / ROW).floor();
                            if row >= 0.0 && (row as usize) < rows.len() {
                                let row = row as usize;
                                self.anchor = Some(Pos { row, col: 0 });
                                self.cursor = Some(Pos { row, col: set.columns.len() - 1 });
                            }
                        }
                    }
                }
                if response.double_clicked() {
                    if let Some(pos) = response.interact_pointer_pos().and_then(cell_at) {
                        if editable {
                            let current = edits
                                .as_ref()
                                .and_then(|e| e.changed.get(&(pos.row, pos.col)).cloned())
                                .unwrap_or_else(|| rows[pos.row].get(pos.col).cloned().flatten());
                            self.editing = Some((pos, current.unwrap_or_default(), true));
                        } else {
                            actions.push(Action::OpenValue { row: pos.row, col: pos.col });
                        }
                    }
                }
                if response.secondary_clicked() {
                    self.menu_at = None;
                    self.menu_column = response.interact_pointer_pos().filter(|&p| header_hit(p))
                        .and_then(|p| offsets.partition_point(|x| *x <= p.x - origin.x).checked_sub(1))
                        .filter(|&col| col < set.columns.len());
                    if let Some(pos) = response.interact_pointer_pos().and_then(cell_at) {
                        if !self.selected(pos) {
                            self.anchor = Some(pos);
                            self.cursor = Some(pos);
                        }
                        self.menu_at = Some(pos);
                    }
                }

                // Keyboard navigation and copy while focused.
                if response.has_focus() && self.editing.is_none() {
                    let (rows_n, cols_n) = (rows.len(), set.columns.len());
                    let events = ui.input(|i| i.events.clone());
                    for event in events {
                        match event {
                            egui::Event::Copy => {
                                if let Some(text) = self.copy_text(set, rows) {
                                    ui.ctx().copy_text(text);
                                }
                            }
                            egui::Event::Key { key, pressed: true, modifiers, .. } => {
                                let Some(mut pos) = self.cursor else { continue };
                                use super::keys::{is, Action as Key_};
                                if is(Key_::EditCell, key, modifiers) && pos.row < rows_n {
                                    if editable {
                                        let current = edits
                                            .as_ref()
                                            .and_then(|e| e.changed.get(&(pos.row, pos.col)).cloned())
                                            .unwrap_or_else(|| rows[pos.row].get(pos.col).cloned().flatten());
                                        self.editing = Some((pos, current.unwrap_or_default(), true));
                                    } else {
                                        actions.push(Action::OpenValue { row: pos.row, col: pos.col });
                                    }
                                    continue;
                                }
                                if editable && is(Key_::DeleteRows, key, modifiers) {
                                    actions.push(Action::Delete(self.selected_rows()));
                                    continue;
                                }
                                if editable && is(Key_::DuplicateRow, key, modifiers) && pos.row < rows_n {
                                    actions.push(Action::Duplicate(pos.row));
                                    continue;
                                }
                                match key {
                                    egui::Key::ArrowDown => pos.row = (pos.row + 1).min(rows_n.saturating_sub(1)),
                                    egui::Key::ArrowUp => pos.row = pos.row.saturating_sub(1),
                                    egui::Key::ArrowRight | egui::Key::Tab => pos.col = (pos.col + 1).min(cols_n - 1),
                                    egui::Key::ArrowLeft => pos.col = pos.col.saturating_sub(1),
                                    egui::Key::Enter if editable => {
                                        let current = rows[pos.row].get(pos.col).cloned().flatten();
                                        self.editing = Some((pos, current.unwrap_or_default(), true));
                                        continue;
                                    }
                                    egui::Key::Escape => {
                                        self.reset_selection();
                                        continue;
                                    }
                                    _ => continue,
                                }
                                if !modifiers.shift {
                                    self.anchor = Some(pos);
                                }
                                self.cursor = Some(pos);
                                // Keep the cursor visible.
                                let y = HEADER + pos.row as f32 * ROW;
                                ui.scroll_to_rect(
                                    Rect::from_min_size(origin + vec2(offsets[pos.col], y), vec2(self.widths[pos.col], ROW)),
                                    None,
                                );
                            }
                            _ => {}
                        }
                    }
                    ui.memory_mut(|m| {
                        m.set_focus_lock_filter(
                            response.id,
                            egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                        )
                    });
                }

                // In-place editor.
                if let Some((pos, mut text, first_frame)) = self.editing.take() {
                    if pos.row < rows.len() && pos.col < set.columns.len() {
                        let y = origin.y + HEADER + pos.row as f32 * ROW;
                        let cell = Rect::from_min_max(pos2(origin.x + offsets[pos.col], y), pos2(origin.x + offsets[pos.col + 1].max(offsets[pos.col] + 160.0), y + ROW));
                        let edit = ui.put(
                            cell,
                            egui::TextEdit::singleline(&mut text)
                                .font(font.clone())
                                .margin(vec2(7.0, 4.0))
                                .desired_width(cell.width()),
                        );
                        if first_frame {
                            edit.request_focus();
                        }
                        let (enter, escape) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
                        if escape {
                            response.request_focus();
                        } else if enter || (edit.lost_focus() && !first_frame) {
                            let old = rows[pos.row].get(pos.col).cloned().flatten();
                            let new = Some(text.clone());
                            if new != old || edits.as_ref().is_some_and(|e| e.changed.contains_key(&(pos.row, pos.col))) {
                                actions.push(Action::Edit { row: pos.row, col: pos.col, value: new });
                            }
                            response.request_focus();
                        } else {
                            self.editing = Some((pos, text, false));
                        }
                    }
                }
                response
            });

        let response = output.inner;
        let menu_at = self.menu_at;
        let selected_rows = self.selected_rows();
        let copy_block = self.copy_text(set, rows);
        response.context_menu(|ui| {
            ui.set_min_width(210.0);
            if let Some(column) = self.menu_column.and_then(|col| set.columns.get(col)) {
                if ui.add(design::quiet("Sao chép tên cột")).clicked() {
                    ui.ctx().copy_text(column.name.clone());
                    ui.close();
                }
                return;
            }
            let Some(pos) = menu_at else {
                ui.close();
                return;
            };
            let value = rows.get(pos.row).and_then(|r| r.get(pos.col)).cloned().flatten();
            if ui.add(design::quiet("Sao chép")).clicked() {
                if let Some(text) = &copy_block {
                    ui.ctx().copy_text(text.clone());
                }
                ui.close();
            }
            if ui.add(design::quiet("Sao chép giá trị ô")).clicked() {
                ui.ctx().copy_text(value.clone().unwrap_or_else(|| "NULL".into()));
                ui.close();
            }
            let picked: Vec<&Vec<Cell>> = selected_rows.iter().filter_map(|r| rows.get(*r)).collect();
            if ui.add(design::quiet("Sao chép dòng dạng JSON")).clicked() {
                ui.ctx().copy_text(super::transfer::rows_json(&set.columns, &picked));
                ui.close();
            }
            if ui.add(design::quiet("Sao chép dòng dạng CSV")).clicked() {
                ui.ctx().copy_text(super::transfer::rows_csv(&set.columns, &picked, ','));
                ui.close();
            }
            if let Some((name, family)) = table {
                if ui.add(design::quiet("Sao chép dòng dạng INSERT")).clicked() {
                    ui.ctx().copy_text(super::transfer::rows_insert(name, family, &set.columns, &picked));
                    ui.close();
                }
            }
            if ui.add(design::quiet("Xem toàn bộ giá trị")).clicked() {
                actions.push(Action::OpenValue { row: pos.row, col: pos.col });
                ui.close();
            }
            if editable {
                ui.separator();
                if ui.add(design::quiet("Sửa ô")).clicked() {
                    self.editing = Some((pos, value.clone().unwrap_or_default(), true));
                    ui.close();
                }
                if ui.add(design::quiet("Đặt NULL")).clicked() {
                    actions.push(Action::Edit { row: pos.row, col: pos.col, value: None });
                    ui.close();
                }
                if ui.add(design::quiet("Lọc theo giá trị này")).clicked() {
                    actions.push(Action::FilterBy { col: pos.col, value: value.clone() });
                    ui.close();
                }
                if ui.add(design::quiet("Nhân bản dòng")).clicked() {
                    actions.push(Action::Duplicate(pos.row));
                    ui.close();
                }
                let palette = design::colors(ui.ctx());
                let label = if selected_rows.len() > 1 {
                    format!("Xoá {} dòng", selected_rows.len())
                } else {
                    "Xoá dòng".to_owned()
                };
                if ui
                    .add(egui::Button::new(egui::RichText::new(label).size(13.0).color(palette.accent)).frame_when_inactive(false).min_size(vec2(0.0, 28.0)))
                    .clicked()
                {
                    actions.push(Action::Delete(if selected_rows.is_empty() { vec![pos.row] } else { selected_rows.clone() }));
                    ui.close();
                }
            } else if ui.add(design::quiet("Lọc theo giá trị này")).clicked() {
                actions.push(Action::FilterBy { col: pos.col, value: value.clone() });
                ui.close();
            }
        });
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_get_a_shape_from_their_type() {
        let column = |t: &str, numeric: bool| super::super::driver::Column { name: "c".into(), type_name: t.into(), numeric };
        assert_eq!(shape(&column("int4", true)), Shape::Number);
        assert_eq!(shape(&column("bool", false)), Shape::Bool);
        assert_eq!(shape(&column("timestamp", false)), Shape::Date);
        assert_eq!(shape(&column("jsonb", false)), Shape::Json);
        assert_eq!(shape(&column("varchar", false)), Shape::Text);
    }

    #[test]
    fn cells_render_on_one_line() {
        assert_eq!(display("a\nb\tc"), "a b c");
        assert_eq!(display(&"x".repeat(1000)).len(), MAX_CELL_CHARS);
    }
}
