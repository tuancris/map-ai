//! SQL editor: syntax colors, line numbers, completion of tables / columns /
//! keywords, run shortcuts and a lightweight formatter.

use super::driver::{split, Family};
use super::keys::{self, Action};
use crate::design;
use eframe::egui::{
    self,
    text::{CCursor, CCursorRange, LayoutJob},
    vec2, Align2, Color32, FontId, Rect, Sense, Stroke, TextFormat,
};
use std::collections::HashMap;

const KEYWORDS: &[&str] = &[
    "ADD", "ALL", "ALTER", "ANALYZE", "AND", "ANY", "AS", "ASC", "BEGIN", "BETWEEN", "BY", "CASCADE", "CASE",
    "CAST", "CHECK", "COLUMN", "COMMENT", "COMMIT", "CONFLICT", "CONSTRAINT", "CREATE", "CROSS", "CURRENT_DATE",
    "CURRENT_TIMESTAMP", "DATABASE", "DECLARE", "DEFAULT", "DELETE", "DESC", "DISTINCT", "DO", "DOMAIN", "DROP",
    "EACH", "ELSE", "ELSIF", "END", "ENUM", "EXCEPT", "EXECUTE", "EXISTS", "EXPLAIN", "EXTENSION", "FALSE",
    "FETCH", "FILTER", "FIRST", "FOR", "FOREIGN", "FROM", "FULL", "FUNCTION", "GRANT", "GROUP", "HAVING", "IF",
    "ILIKE", "IN", "INDEX", "INNER", "INSERT", "INTERSECT", "INTERVAL", "INTO", "IS", "JOIN", "KEY", "LANGUAGE",
    "LATERAL", "LEFT", "LIKE", "LIMIT", "LOOP", "MATERIALIZED", "NEXT", "NOT", "NOTHING", "NULL", "NULLS",
    "OFFSET", "ON", "ONLY", "OR", "ORDER", "OUTER", "OVER", "PARTITION", "PERFORM", "PRIMARY", "PROCEDURE",
    "RAISE", "RECURSIVE", "REFERENCES", "REFRESH", "RENAME", "REPLACE", "RETURN", "RETURNING", "RETURNS",
    "REVOKE", "RIGHT", "ROLLBACK", "ROW", "ROWS", "SCHEMA", "SELECT", "SEQUENCE", "SET", "SHOW", "TABLE",
    "TEMP", "TEMPORARY", "THEN", "TO", "TOP", "TRANSACTION", "TRIGGER", "TRUE", "TRUNCATE", "TYPE", "UNION",
    "UNIQUE", "UPDATE", "USE", "USING", "VACUUM", "VALUES", "VIEW", "WHEN", "WHERE", "WHILE", "WINDOW", "WITH",
];

const TYPES_AND_FUNCTIONS: &[&str] = &[
    "BIGINT", "BIGSERIAL", "BOOLEAN", "BYTEA", "CHAR", "DATE", "DECIMAL", "DOUBLE", "FLOAT", "INT", "INTEGER",
    "JSON", "JSONB", "NUMERIC", "REAL", "SERIAL", "SMALLINT", "TEXT", "TIME", "TIMESTAMP", "TIMESTAMPTZ", "UUID",
    "VARCHAR", "COUNT", "SUM", "AVG", "MIN", "MAX", "COALESCE", "NULLIF", "NOW", "LOWER", "UPPER", "LENGTH",
    "SUBSTRING", "TRIM", "CONCAT", "STRING_AGG", "ARRAY_AGG", "JSON_AGG", "TO_CHAR", "DATE_TRUNC", "EXTRACT",
    "ROW_NUMBER", "RANK", "LAG", "LEAD", "GREATEST", "LEAST", "ROUND", "ABS",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    Plain,
    Keyword,
    Type,
    Str,
    Ident,
    Number,
    Comment,
}

/// Byte ranges of tokens (whitespace is `Plain`).
fn tokenize(text: &str) -> Vec<(usize, usize, Token)> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let c = bytes[i];
        let kind = if c == b'-' && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            Token::Comment
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            Token::Comment
        } else if c == b'\'' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            Token::Str
        } else if c == b'"' || c == b'`' {
            i += 1;
            while i < bytes.len() && bytes[i] != c {
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            Token::Ident
        } else if c == b'$' && bytes.get(i + 1).is_some_and(|b| *b == b'$' || b.is_ascii_alphabetic()) {
            // Dollar-quote marker ($$ or $tag$): colored, body stays SQL.
            i += 1;
            while i < bytes.len() && bytes[i] != b'$' && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'$' {
                i += 1;
            }
            Token::Str
        } else if c.is_ascii_digit() {
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            Token::Number
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] >= 0x80) {
                i += 1;
            }
            let word = text[start..i].to_ascii_uppercase();
            if KEYWORDS.binary_search(&word.as_str()).is_ok() {
                Token::Keyword
            } else if TYPES_AND_FUNCTIONS.contains(&word.as_str()) {
                Token::Type
            } else {
                Token::Plain
            }
        } else {
            i += 1;
            while i < text.len() && !text.is_char_boundary(i) {
                i += 1;
            }
            Token::Plain
        };
        tokens.push((start, i, kind));
    }
    tokens
}

pub struct Palette {
    keyword: Color32,
    kind: Color32,
    string: Color32,
    ident: Color32,
    number: Color32,
    comment: Color32,
    plain: Color32,
}

fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            keyword: Color32::from_rgb(199, 146, 234),
            kind: Color32::from_rgb(130, 170, 255),
            string: Color32::from_rgb(163, 214, 128),
            ident: Color32::from_rgb(240, 196, 120),
            number: Color32::from_rgb(247, 140, 108),
            comment: Color32::from_rgb(110, 114, 122),
            plain: Color32::from_rgb(220, 221, 222),
        }
    } else {
        Palette {
            keyword: Color32::from_rgb(140, 50, 175),
            kind: Color32::from_rgb(35, 90, 200),
            string: Color32::from_rgb(40, 120, 50),
            ident: Color32::from_rgb(160, 95, 0),
            number: Color32::from_rgb(190, 75, 30),
            comment: Color32::from_rgb(135, 138, 145),
            plain: Color32::from_rgb(40, 42, 46),
        }
    }
}

pub fn highlight(text: &str, font: FontId, dark: bool) -> LayoutJob {
    let colors = palette(dark);
    let mut job = LayoutJob::default();
    for (start, end, kind) in tokenize(text) {
        let color = match kind {
            Token::Plain => colors.plain,
            Token::Keyword => colors.keyword,
            Token::Type => colors.kind,
            Token::Str => colors.string,
            Token::Ident => colors.ident,
            Token::Number => colors.number,
            Token::Comment => colors.comment,
        };
        job.append(&text[start..end], 0.0, TextFormat::simple(font.clone(), color));
    }
    job.wrap.max_width = f32::INFINITY;
    job
}

/// What the workspace knows for completion.
#[derive(Default)]
pub struct Completions {
    pub tables: Vec<String>,
    pub columns: HashMap<String, Vec<String>>,
}

pub enum Run {
    /// Selection, or the statement under the cursor.
    Current,
    All,
    Statement(String),
}

pub struct Output {
    pub run: Option<Run>,
    pub format: bool,
    /// Byte offset of the cursor.
    pub cursor: usize,
    /// Selected byte range, if any.
    pub selection: Option<(usize, usize)>,
    pub changed: bool,
    /// Columns of this table are wanted for completion.
    pub wants_columns: Option<String>,
}

struct Popup {
    items: Vec<(String, &'static str)>,
    selected: usize,
    /// Byte range of the word being completed.
    start: usize,
    end: usize,
}

#[derive(Default)]
pub struct Editor {
    popup: Option<Popup>,
    /// Highlighted layout of the last text. The job is cached, not the
    /// galley: a galley keeps font-atlas coordinates that go stale when the
    /// atlas is rebuilt (fonts or DPI settle after the first frames), which
    /// drew a restored query as garbled glyphs.
    highlighted: Option<(u64, LayoutJob)>,
    pending_cursor: Option<usize>,
    /// Other end of the selection placed with `pending_cursor`.
    pending_anchor: Option<usize>,
    last_cursor: usize,
    last_selection: Option<(usize, usize)>,
    find: Option<Find>,
}

#[derive(Default)]
struct Find {
    query: String,
    focus: bool,
    /// Byte range of the match the find bar points at.
    current: Option<(usize, usize)>,
    scroll: bool,
}

fn char_to_byte(text: &str, chars: usize) -> usize {
    text.char_indices().nth(chars).map(|(i, _)| i).unwrap_or(text.len())
}

fn byte_to_char(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

impl Editor {
    /// Moves the cursor after the next frame (after inserting a template).
    pub fn place_cursor(&mut self, byte: usize) {
        self.pending_cursor = Some(byte);
    }

    /// Moves to the next (or previous) match and selects it in the editor.
    fn find_step(&mut self, text: &str, forward: bool, keep_focus: bool) {
        let Some(find) = &mut self.find else { return };
        let matches = find_all(text, &find.query, usize::MAX);
        if matches.is_empty() {
            find.current = None;
            return;
        }
        let from = find.current.map(|(a, b)| if forward { b } else { a }).unwrap_or(self.last_cursor);
        let next = if forward {
            matches.iter().find(|(a, _)| *a >= from).or(matches.first())
        } else {
            matches.iter().rev().find(|(a, _)| *a < from).or(matches.last())
        };
        let Some(&(a, b)) = next else { return };
        find.current = Some((a, b));
        find.scroll = true;
        self.pending_anchor = Some(a);
        self.pending_cursor = Some(b);
        self.last_cursor = b;
        if keep_focus {
            find.focus = true;
        }
    }

    fn find_bar(&mut self, ui: &mut egui::Ui, find_id: egui::Id, editor_id: egui::Id, text: &str, palette: &design::Palette) {
        let Some(find) = &mut self.find else { return };
        let mut step: Option<bool> = None;
        let mut close = false;
        let total = find_all(text, &find.query, usize::MAX);
        let index = find.current.and_then(|c| total.iter().position(|m| *m == c));
        egui::Frame::new().inner_margin(egui::Margin::symmetric(10, 4)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let response = ui.add(
                    egui::TextEdit::singleline(&mut find.query)
                        .id(find_id)
                        .hint_text("Tìm")
                        .desired_width(220.0)
                        .font(FontId::monospace(12.5)),
                );
                if find.focus {
                    response.request_focus();
                    find.focus = false;
                }
                if response.changed() {
                    find.current = None;
                    if !find.query.is_empty() {
                        step = Some(true);
                    }
                }
                if response.has_focus() {
                    let (enter, shift, escape) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.modifiers.shift, i.key_pressed(egui::Key::Escape)));
                    if enter {
                        step = Some(!shift);
                    }
                    if escape {
                        close = true;
                    }
                }
                let count = match (index, total.len()) {
                    (_, 0) if !find.query.is_empty() => "Không thấy".to_owned(),
                    (_, 0) => String::new(),
                    (Some(i), n) => format!("{}/{}", i + 1, n),
                    (None, n) => format!("{n} kết quả"),
                };
                ui.label(egui::RichText::new(count).size(12.0).color(palette.faint));
                if design::icon_button(ui, design::Icon::Back, &keys::tip("Kết quả trước", Action::FindPrevious), !total.is_empty()).clicked() {
                    step = Some(false);
                }
                if design::icon_button(ui, design::Icon::Forward, &keys::tip("Kết quả sau", Action::FindNext), !total.is_empty()).clicked() {
                    step = Some(true);
                }
                if design::icon_button(ui, design::Icon::Close, "Đóng (Esc)", true).clicked() {
                    close = true;
                }
            });
        });
        if let Some(forward) = step {
            let refocus = ui.memory(|m| m.has_focus(find_id));
            self.find_step(text, forward, refocus);
        }
        if close {
            self.find = None;
            ui.memory_mut(|m| m.request_focus(editor_id));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        id: egui::Id,
        text: &mut String,
        dark: bool,
        completions: &Completions,
        font_size: f32,
        family: Family,
        can_run: bool,
    ) -> Output {
        let palette_ui = design::colors(ui.ctx());
        let mut output = Output {
            run: None,
            format: false,
            cursor: 0,
            selection: None,
            changed: false,
            wants_columns: None,
        };
        let focused = ui.memory(|m| m.has_focus(id));

        // Shortcuts and popup keys are taken before the TextEdit sees them.
        let mut accept = false;
        let ctx = ui.ctx().clone();
        let find_id = id.with("find");
        let find_focused = ui.memory(|m| m.has_focus(find_id));
        if focused || find_focused {
            if keys::pressed(&ctx, Action::Find) {
                let selected = self.last_selection.map(|(a, b)| text[a.min(text.len())..b.min(text.len())].to_owned()).filter(|s| !s.contains('\n'));
                let find = self.find.get_or_insert_with(Find::default);
                if let Some(selected) = selected {
                    find.query = selected;
                }
                find.focus = true;
            }
            if self.find.as_ref().is_some_and(|f| !f.query.is_empty()) {
                let backward = keys::pressed(&ctx, Action::FindPrevious);
                if backward || keys::pressed(&ctx, Action::FindNext) {
                    self.find_step(text, !backward, find_focused);
                }
            }
        }
        if focused {
            if keys::pressed(&ctx, Action::RunAll) {
                output.run = Some(Run::All);
            } else if keys::pressed(&ctx, Action::Run) {
                output.run = Some(Run::Current);
            }
            if keys::pressed(&ctx, Action::Format) {
                output.format = true;
            }
            let cursor = self.last_cursor.min(text.len());
            let (start, end) = self.last_selection.unwrap_or((cursor, cursor));
            let mut placed: Option<(usize, usize)> = None;
            if keys::pressed(&ctx, Action::Comment) {
                placed = Some(comment_lines(text, start, end));
            } else if keys::pressed(&ctx, Action::DuplicateLine) {
                placed = Some(duplicate_lines(text, start, end));
            } else if keys::pressed(&ctx, Action::DeleteLine) {
                let at = delete_lines(text, start, end);
                placed = Some((at, at));
            } else if keys::pressed(&ctx, Action::MoveLineUp) {
                placed = move_lines(text, start, end, true);
            } else if keys::pressed(&ctx, Action::MoveLineDown) {
                placed = move_lines(text, start, end, false);
            }
            if let Some((a, b)) = placed {
                // Keep the cursor where it was relative to the selection.
                let (anchor, cursor) = if cursor == start && start != end { (b, a) } else { (a, b) };
                self.pending_anchor = Some(anchor);
                self.pending_cursor = Some(cursor);
                self.popup = None;
                output.changed = true;
            }
        }
        if focused {
            ui.input_mut(|input| {
                if let Some(popup) = &mut self.popup {
                    let count = popup.items.len().max(1);
                    if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                        popup.selected = (popup.selected + 1) % count;
                    }
                    if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                        popup.selected = (popup.selected + count - 1) % count;
                    }
                    if input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                        || input.consume_key(egui::Modifiers::NONE, egui::Key::Tab)
                    {
                        accept = true;
                    }
                    if input.consume_key(egui::Modifiers::NONE, egui::Key::Escape) {
                        self.popup = None;
                    }
                }
            });
        }
        if accept {
            if let Some(popup) = self.popup.take() {
                if let Some((item, _)) = popup.items.get(popup.selected) {
                    let end = popup.end.min(text.len());
                    let start = popup.start.min(end);
                    text.replace_range(start..end, item);
                    self.pending_cursor = Some(start + item.len());
                    output.changed = true;
                }
            }
        }

        self.find_bar(ui, find_id, id, text, &palette_ui);

        let font = FontId::monospace(font_size);
        let row_height = ui.fonts(|f| f.row_height(&font));
        let line_count = text.split('\n').count().max(1);
        let digits = line_count.to_string().len().max(2) as f32;
        let mut by_line = std::collections::BTreeMap::<usize, Vec<_>>::new();
        let (mut line, mut prev) = (0, 0);
        for statement in split::split(text, family) {
            line += text[prev..statement.start].bytes().filter(|&byte| byte == b'\n').count();
            prev = statement.start;
            by_line.entry(line).or_default().push(statement);
        }
        let max_buttons = by_line.values().map(Vec::len).max().unwrap_or(1);
        let gutter = digits * font_size * 0.62 + 22.0 + 17.0 * max_buttons as f32;
        let cache = &mut self.highlighted;
        let mut layouter = |ui: &egui::Ui, buffer: &dyn egui::TextBuffer, _wrap: f32| {
            use std::hash::{Hash, Hasher};
            let source = buffer.as_str();
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            source.hash(&mut hasher);
            dark.hash(&mut hasher);
            font_size.to_bits().hash(&mut hasher);
            let key = hasher.finish();
            if cache.as_ref().is_none_or(|(cached, _)| *cached != key) {
                *cache = Some((key, highlight(source, font.clone(), dark)));
            }
            let job = cache.as_ref().map(|(_, job)| job.clone()).unwrap_or_default();
            // egui's own galley cache is cleared with the atlas, so this stays valid.
            ui.fonts(|f| f.layout_job(job))
        };

        let scroll = egui::ScrollArea::both()
            .id_salt(id.with("scroll"))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let available = ui.available_size();
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let (gutter_rect, _) = ui.allocate_exact_size(vec2(gutter, (line_count as f32 * row_height + 16.0).max(available.y)), Sense::hover());
                    let edit = egui::TextEdit::multiline(text)
                        .id(id)
                        .font(font.clone())
                        .code_editor()
                        .frame(false)
                        .lock_focus(true)
                        .desired_width(f32::INFINITY)
                        .desired_rows(((available.y - 16.0) / row_height).max(4.0) as usize)
                        .margin(vec2(10.0, 8.0))
                        .layouter(&mut layouter);
                    let shown = edit.show(ui);
                    // Line numbers aligned with the laid-out rows.
                    let painter = ui.painter_at(gutter_rect);
                    let cursor_line = shown
                        .cursor_range
                        .map(|range| shown.galley.pos_from_cursor(range.primary).center().y);
                    let mut line = 1;
                    let mut starts_line = true;
                    for row in &shown.galley.rows {
                        if starts_line {
                            let y = shown.galley_pos.y + row.rect().center().y;
                            let current = cursor_line.is_some_and(|cy| (shown.galley_pos.y + cy - y).abs() < row_height / 2.0);
                            painter.text(
                                egui::pos2(gutter_rect.right() - 10.0, y),
                                Align2::RIGHT_CENTER,
                                line.to_string(),
                                FontId::monospace(font_size - 1.5),
                                if current { palette_ui.ink } else { palette_ui.faint },
                            );
                            if !shown.response.changed() && ui.clip_rect().y_range().contains(y) {
                                if let Some(statements) = by_line.get(&(line - 1)) {
                                    for (slot, statement) in statements.iter().enumerate() {
                                        let center = egui::pos2(gutter_rect.left() + 9.0 + slot as f32 * 17.0, y);
                                        let rect = Rect::from_center_size(center, vec2(16.0, row_height));
                                        let response = ui.interact(rect, id.with(("run", statement.start)), if can_run { Sense::click() } else { Sense::hover() });
                                        if response.hovered() && can_run {
                                            painter.rect_filled(rect, 3, palette_ui.selected);
                                        }
                                        painter.add(egui::Shape::convex_polygon(
                                            vec![center + vec2(-3.0, -4.0), center + vec2(4.0, 0.0), center + vec2(-3.0, 4.0)],
                                            if can_run { palette_ui.accent } else { palette_ui.faint },
                                            Stroke::NONE,
                                        ));
                                        if can_run && response.on_hover_text("Chạy câu SQL này").clicked() {
                                            output.run = Some(Run::Statement(statement.text.clone()));
                                        }
                                    }
                                }
                            }
                            line += 1;
                        }
                        starts_line = row.ends_with_newline;
                    }
                    painter.vline(gutter_rect.right() - 0.5, gutter_rect.y_range(), Stroke::new(1.0_f32, palette_ui.border.gamma_multiply(0.7)));
                    // Find matches.
                    if let Some(find) = &mut self.find {
                        let matches = find_all(text, &find.query, 2000);
                        let painter = ui.painter_at(shown.response.rect);
                        let mut chars = 0;
                        let mut last = 0;
                        for (a, b) in matches {
                            chars += text[last..a].chars().count();
                            let start = chars;
                            let end = start + text[a..b].chars().count();
                            chars = end;
                            last = b;
                            let left = shown.galley.pos_from_cursor(CCursor::new(start));
                            let right = shown.galley.pos_from_cursor(CCursor::new(end));
                            let rect = Rect::from_min_max(left.min, egui::pos2(right.max.x.max(left.min.x + 2.0), left.max.y)).translate(shown.galley_pos.to_vec2());
                            let current = find.current == Some((a, b));
                            painter.rect_filled(rect.expand2(vec2(1.0, 0.0)), 3, if current { palette_ui.accent.gamma_multiply(0.45) } else { palette_ui.accent.gamma_multiply(0.18) });
                            if current && find.scroll {
                                ui.scroll_to_rect(rect.expand(24.0), Some(egui::Align::Center));
                                find.scroll = false;
                            }
                        }
                    }
                    shown
                })
                .inner
            });
        let shown = scroll.inner;

        if let Some(byte) = self.pending_cursor.take() {
            let mut state = shown.state.clone();
            let index = CCursor::new(byte_to_char(text, byte));
            let range = match self.pending_anchor.take() {
                Some(anchor) => CCursorRange::two(CCursor::new(byte_to_char(text, anchor)), index),
                None => CCursorRange::one(index),
            };
            state.cursor.set_char_range(Some(range));
            state.store(ui.ctx(), id);
            if !ui.memory(|m| m.has_focus(find_id)) {
                ui.memory_mut(|m| m.request_focus(id));
            }
        }

        output.changed |= shown.response.changed();
        // Clicking the toolbar can remove focus before TextEdit returns its range.
        output.cursor = self.last_cursor.min(text.len());
        if !output.changed {
            output.selection = self.last_selection.filter(|&(a, b)| text.get(a..b).is_some());
        } else {
            self.last_selection = None;
        }
        if let Some(range) = shown.cursor_range {
            let primary = char_to_byte(text, range.primary.index);
            let secondary = char_to_byte(text, range.secondary.index);
            output.cursor = primary;
            self.last_cursor = primary;
            output.selection = None;
            if primary != secondary {
                output.selection = Some((primary.min(secondary), primary.max(secondary)));
            }
            if shown.response.has_focus() {
                self.last_selection = output.selection;
            }
            // Completion: the identifier before the cursor.
            if shown.response.changed() {
                self.popup = None;
                let before = &text[..primary];
                let start = before
                    .char_indices()
                    .rev()
                    .find(|(_, c)| !(c.is_alphanumeric() || *c == '_' || *c == '.'))
                    .map(|(i, c)| i + c.len_utf8())
                    .unwrap_or(0);
                let word = &before[start..];
                let (qualifier, prefix, prefix_start) = match word.rfind('.') {
                    Some(dot) => (Some(&word[..dot]), &word[dot + 1..], start + dot + 1),
                    None => (None, word, start),
                };
                let mut items: Vec<(String, &'static str)> = Vec::new();
                let lower = prefix.to_lowercase();
                match qualifier {
                    Some(table) => {
                        let table = table.rsplit('.').next().unwrap_or(table).trim_matches('"');
                        let resolved = resolve_alias(text, table);
                        match completions.columns.get(&resolved.to_lowercase()) {
                            Some(columns) => items.extend(
                                columns
                                    .iter()
                                    .filter(|c| c.to_lowercase().starts_with(&lower))
                                    .map(|c| (c.clone(), "cột")),
                            ),
                            None => output.wants_columns = Some(resolved),
                        }
                    }
                    None if prefix.chars().count() >= 2 => {
                        items.extend(
                            completions
                                .tables
                                .iter()
                                .filter(|t| t.to_lowercase().starts_with(&lower))
                                .take(30)
                                .map(|t| (t.clone(), "bảng")),
                        );
                        for keyword in KEYWORDS.iter().chain(TYPES_AND_FUNCTIONS) {
                            if keyword.to_lowercase().starts_with(&lower) && !keyword.eq_ignore_ascii_case(prefix) {
                                let upper = prefix.chars().next().is_some_and(|c| c.is_uppercase());
                                items.push((if upper { keyword.to_string() } else { keyword.to_lowercase() }, "từ khoá"));
                            }
                        }
                    }
                    None => {}
                }
                items.truncate(12);
                if !items.is_empty() && !(items.len() == 1 && items[0].0 == prefix) {
                    self.popup = Some(Popup {
                        items,
                        selected: 0,
                        start: prefix_start,
                        end: primary,
                    });
                }
            }
        }
        if !shown.response.has_focus() {
            self.popup = None;
        }

        if let Some(popup) = &self.popup {
            let caret = shown
                .cursor_range
                .map(|r| shown.galley.pos_from_cursor(r.primary))
                .unwrap_or(Rect::NOTHING);
            let at = shown.galley_pos + vec2(caret.left(), caret.bottom() + 4.0);
            let mut clicked = None;
            egui::Area::new(id.with("completion"))
                .order(egui::Order::Foreground)
                .fixed_pos(at)
                .show(ui.ctx(), |ui| {
                    egui::Frame::new()
                        .fill(palette_ui.card)
                        .stroke(Stroke::new(1.0_f32, palette_ui.border))
                        .corner_radius(9)
                        .shadow(design::soft_shadow())
                        .inner_margin(egui::Margin::same(4))
                        .show(ui, |ui| {
                            ui.set_min_width(220.0);
                            ui.spacing_mut().item_spacing.y = 0.0;
                            for (index, (item, kind)) in popup.items.iter().enumerate() {
                                let (rect, response) = ui.allocate_exact_size(vec2(260.0, 24.0), Sense::click());
                                if index == popup.selected || response.hovered() {
                                    ui.painter().rect_filled(rect, 6, palette_ui.selected);
                                }
                                ui.painter().text(rect.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, item, FontId::monospace(12.5), palette_ui.ink);
                                ui.painter().text(rect.right_center() - vec2(8.0, 0.0), Align2::RIGHT_CENTER, *kind, design::font(11.0), palette_ui.faint);
                                if response.clicked() {
                                    clicked = Some(index);
                                }
                            }
                        });
                });
            if let Some(index) = clicked {
                if let Some(popup) = self.popup.take() {
                    let item = &popup.items[index].0;
                    text.replace_range(popup.start..popup.end.min(text.len()), item);
                    self.pending_cursor = Some(popup.start + item.len());
                    output.changed = true;
                }
            }
        }
        output
    }
}

/// `FROM res_partner p` → completing `p.` looks up `res_partner`.
fn resolve_alias(text: &str, alias: &str) -> String {
    let tokens: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')' || c == ';')
        .filter(|t| !t.is_empty())
        .collect();
    for window in tokens.windows(3) {
        let (table, maybe_as, name) = (window[0], window[1], window[2]);
        if maybe_as.eq_ignore_ascii_case("as") && name.eq_ignore_ascii_case(alias) {
            return table.rsplit('.').next().unwrap_or(table).trim_matches('"').to_owned();
        }
    }
    for window in tokens.windows(2) {
        if window[1].eq_ignore_ascii_case(alias) && !KEYWORDS.contains(&window[0].to_uppercase().as_str()) {
            let table = window[0].rsplit('.').next().unwrap_or(window[0]).trim_matches('"');
            if !table.eq_ignore_ascii_case(alias) {
                return table.to_owned();
            }
        }
    }
    alias.to_owned()
}

/// Upper-cases keywords and puts each clause on its own line. Strings,
/// quoted identifiers and comments are kept byte-for-byte.
pub fn format_sql(sql: &str, _family: Family) -> String {
    const BREAK: &[&str] = &[
        "SELECT", "FROM", "WHERE", "GROUP", "ORDER", "HAVING", "LIMIT", "OFFSET", "UNION", "EXCEPT", "INTERSECT",
        "VALUES", "SET", "RETURNING", "WINDOW", "UPDATE", "INSERT", "DELETE", "WITH",
    ];
    const JOINS: &[&str] = &["JOIN", "LEFT", "RIGHT", "INNER", "FULL", "CROSS"];
    let tokens = tokenize(sql);
    let mut out = String::with_capacity(sql.len() + 64);
    let mut depth: i32 = 0;
    let mut previous_word = String::new();
    let mut pending_space = false;
    let mut in_select = false;
    let mut clause = String::new();
    for (start, end, kind) in tokens {
        let piece = &sql[start..end];
        if piece.trim().is_empty() {
            pending_space = !out.is_empty() && !out.ends_with('\n') && !out.ends_with('(');
            continue;
        }
        let upper = piece.to_ascii_uppercase();
        let is_keyword = kind == Token::Keyword || kind == Token::Type && TYPES_AND_FUNCTIONS.contains(&upper.as_str());
        let word = if kind == Token::Keyword { upper.clone() } else { piece.to_owned() };
        let mut newline_before = false;
        let mut indent = "";
        if depth == 0 && kind == Token::Keyword {
            let joined_ok = !(upper == "JOIN" && JOINS.contains(&previous_word.as_str()));
            if BREAK.contains(&upper.as_str())
                && !(upper == "SELECT" && previous_word == "UNION")
                && !(upper == "SET" && previous_word == "DO")
                && !(upper == "UPDATE" && previous_word == "DO")
            {
                newline_before = !out.is_empty();
                clause = upper.clone();
                in_select = upper == "SELECT";
            } else if JOINS.contains(&upper.as_str()) && joined_ok && previous_word != "OUTER" && !JOINS.contains(&previous_word.as_str()) {
                newline_before = true;
            } else if (upper == "AND" || upper == "OR") && (clause == "WHERE" || clause == "HAVING") {
                newline_before = true;
                indent = "  ";
            }
            if upper != "SELECT" && newline_before && in_select && BREAK.contains(&upper.as_str()) {
                in_select = false;
            }
        }
        if newline_before {
            while out.ends_with(' ') {
                out.pop();
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(indent);
        } else if pending_space
            && !matches!(piece, ")" | "," | ";" | "." | ":" | "::")
            && !out.ends_with(['(', ' ', '\n', '.', ':'])
        {
            out.push(' ');
        }
        pending_space = false;
        match piece {
            "(" => depth += 1,
            ")" => depth = (depth - 1).max(0),
            _ => {}
        }
        if piece == "," && depth == 0 && in_select {
            out.push_str(",\n    ");
            continue;
        }
        if piece == ";" {
            while out.ends_with(' ') {
                out.pop();
            }
            out.push_str(";\n\n");
            depth = 0;
            clause.clear();
            in_select = false;
            previous_word.clear();
            continue;
        }
        let _ = is_keyword;
        out.push_str(&word);
        if in_select && upper == "SELECT" && depth == 0 {
            out.push_str("\n    ");
            pending_space = false;
            previous_word = upper;
            continue;
        }
        if kind == Token::Comment && piece.starts_with("--") {
            out.push('\n');
        } else if piece != "(" && piece != "." {
            pending_space = piece != "." && piece != "::";
            if piece == "," {
                pending_space = true;
            }
        }
        if piece == "." || piece == ":" {
            pending_space = false;
        }
        if kind != Token::Plain || piece.chars().all(|c| c.is_alphanumeric() || c == '_') {
            previous_word = upper;
        }
    }
    out.trim().to_owned()
}

/// Byte span of the whole lines covered by `start..end` (without the final newline).
fn line_span(text: &str, start: usize, end: usize) -> (usize, usize) {
    let start = start.min(text.len());
    let mut end = end.min(text.len()).max(start);
    // A selection ending just after a newline does not take the next line.
    if end > start && text.as_bytes()[end - 1] == b'\n' {
        end -= 1;
    }
    let line_start = text[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[end..].find('\n').map(|i| end + i).unwrap_or(text.len());
    (line_start, line_end)
}

/// Comments (or uncomments, when all are commented) the lines of the selection.
pub fn comment_lines(text: &mut String, start: usize, end: usize) -> (usize, usize) {
    let (line_start, line_end) = line_span(text, start, end);
    let block = text[line_start..line_end].to_owned();
    let lines: Vec<&str> = block.split('\n').collect();
    let uncomment = lines.iter().filter(|l| !l.trim().is_empty()).all(|l| l.trim_start().starts_with("--"));
    let indent = lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    let changed: Vec<String> = lines
        .iter()
        .map(|line| {
            if line.trim().is_empty() && lines.len() > 1 {
                line.to_string()
            } else if uncomment {
                let lead = line.len() - line.trim_start().len();
                let rest = line.trim_start();
                let rest = rest.strip_prefix("-- ").or_else(|| rest.strip_prefix("--")).unwrap_or(rest);
                format!("{}{}", &line[..lead], rest)
            } else {
                let at = indent.min(line.len());
                format!("{}-- {}", &line[..at], &line[at..])
            }
        })
        .collect();
    let replaced = changed.join("\n");
    let delta = replaced.len() as isize - block.len() as isize;
    text.replace_range(line_start..line_end, &replaced);
    if start == end {
        let moved = (start as isize + if lines.len() == 1 { delta } else { 0 }).max(line_start as isize) as usize;
        let moved = moved.min(line_start + replaced.len());
        (moved, moved)
    } else {
        (line_start, line_start + replaced.len())
    }
}

/// Copies the lines of the selection below themselves; returns the moved selection.
pub fn duplicate_lines(text: &mut String, start: usize, end: usize) -> (usize, usize) {
    let (line_start, line_end) = line_span(text, start, end);
    let block = text[line_start..line_end].to_owned();
    text.insert_str(line_end, &format!("\n{block}"));
    let shift = block.len() + 1;
    (start + shift, end.max(start) + shift)
}

/// Removes the lines of the selection; returns the new cursor.
pub fn delete_lines(text: &mut String, start: usize, end: usize) -> usize {
    let (line_start, line_end) = line_span(text, start, end);
    if line_end < text.len() {
        text.replace_range(line_start..line_end + 1, "");
        line_start
    } else if line_start > 0 {
        text.replace_range(line_start - 1..line_end, "");
        text[..line_start - 1].rfind('\n').map(|i| i + 1).unwrap_or(0)
    } else {
        text.clear();
        0
    }
}

/// Swaps the lines of the selection with the line above / below.
pub fn move_lines(text: &mut String, start: usize, end: usize, up: bool) -> Option<(usize, usize)> {
    let (line_start, line_end) = line_span(text, start, end);
    let block = text[line_start..line_end].to_owned();
    if up {
        if line_start == 0 {
            return None;
        }
        let previous_start = text[..line_start - 1].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let previous = text[previous_start..line_start - 1].to_owned();
        text.replace_range(previous_start..line_end, &format!("{block}\n{previous}"));
        let shift = line_start - previous_start;
        Some((start - shift, end.max(start) - shift))
    } else {
        if line_end >= text.len() {
            return None;
        }
        let next_end = text[line_end + 1..].find('\n').map(|i| line_end + 1 + i).unwrap_or(text.len());
        let next = text[line_end + 1..next_end].to_owned();
        text.replace_range(line_start..next_end, &format!("{next}\n{block}"));
        let shift = next.len() + 1;
        Some((start + shift, end.max(start) + shift))
    }
}

/// Case-insensitive (ASCII) matches of `query`, at most `limit`.
pub fn find_all(text: &str, query: &str, limit: usize) -> Vec<(usize, usize)> {
    if query.is_empty() {
        return Vec::new();
    }
    let haystack = text.to_ascii_lowercase();
    let needle = query.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = haystack[from..].find(&needle) {
        let at = from + i;
        out.push((at, at + needle.len()));
        if out.len() >= limit {
            break;
        }
        from = at + needle.len().max(1);
        while from < haystack.len() && !haystack.is_char_boundary(from) {
            from += 1;
        }
        if from >= haystack.len() {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_operations_follow_the_selection() {
        let mut text = String::from("a\nbb\nccc");
        assert_eq!(duplicate_lines(&mut text, 3, 3), (6, 6));
        assert_eq!(text, "a\nbb\nbb\nccc");
        assert_eq!(delete_lines(&mut text, 6, 6), 5);
        assert_eq!(text, "a\nbb\nccc");
        assert_eq!(move_lines(&mut text, 2, 2, true), Some((0, 0)));
        assert_eq!(text, "bb\na\nccc");
        assert_eq!(move_lines(&mut text, 0, 4, false), Some((4, 8)));
        assert_eq!(text, "ccc\nbb\na");
        assert_eq!(move_lines(&mut text, 8, 8, false), None);
        assert_eq!(delete_lines(&mut text, 8, 8), 4);
        assert_eq!(text, "ccc\nbb");
        let mut text = String::from("select 1\n  from t");
        let n = text.len();
        comment_lines(&mut text, 0, n);
        assert_eq!(text, "-- select 1\n--   from t");
        let n = text.len();
        comment_lines(&mut text, 0, n);
        assert_eq!(text, "select 1\n  from t");
        assert_eq!(find_all("Select x FROM sElect", "select", 10), vec![(0, 6), (14, 20)]);
    }

    #[test]
    fn keyword_table_is_sorted_for_binary_search() {
        let mut sorted = KEYWORDS.to_vec();
        sorted.sort_unstable();
        assert_eq!(sorted, KEYWORDS);
    }

    #[test]
    fn tokenizer_colors_strings_and_comments() {
        let tokens = tokenize("SELECT 'a;b' -- c\nFROM t");
        let kinds: Vec<Token> = tokens.iter().filter(|(s, e, _)| !"SELECT 'a;b' -- c\nFROM t"[*s..*e].trim().is_empty()).map(|t| t.2).collect();
        assert!(kinds.contains(&Token::Str) && kinds.contains(&Token::Comment) && kinds[0] == Token::Keyword);
    }

    #[test]
    fn formats_a_query_into_clauses() {
        let formatted = format_sql("select id, name from res_partner p left join res_users u on u.partner_id = p.id where p.active and u.id > 2 order by name;", Family::Postgres);
        assert_eq!(
            formatted,
            "SELECT\n    id,\n    name\nFROM res_partner p\nLEFT JOIN res_users u ON u.partner_id = p.id\nWHERE p.active\n  AND u.id > 2\nORDER BY name;"
        );
    }

    #[test]
    fn resolves_aliases_for_completion() {
        assert_eq!(resolve_alias("select * from res_partner p where p.", "p"), "res_partner");
        assert_eq!(resolve_alias("select * from public.res_users AS u", "u"), "res_users");
    }

    #[test]
    fn toggles_line_comments() {
        let mut text = "select 1\n  select 2".to_owned();
        comment_lines(&mut text, 12, 12);
        assert_eq!(text, "select 1\n  -- select 2");
        comment_lines(&mut text, 12, 12);
        assert_eq!(text, "select 1\n  select 2");
    }
}
