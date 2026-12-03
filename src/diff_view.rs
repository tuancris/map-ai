//! GitHub-style unified diff viewer with per-hunk rollback.
//!
//! The patch text produced by `file_diff` (or `git diff`) is parsed into hunks
//! with old/new line numbers. Rendering paints a sticky two-column gutter,
//! green/red rows, word-level highlights and a "Hoàn tác" button on each hunk.
//! `revert` reverse-applies one hunk to the file on disk after locating its
//! current text, so a hunk is only rolled back when it still matches.

use crate::design;
use eframe::egui::{
    self, text::LayoutJob, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, TextFormat,
};
use similar::{ChangeTag, TextDiff};
use std::{cell::RefCell, fs, ops::Range, path::Path, rc::Rc};

// GitHub light palette.
struct ChangeColors {
    row: Color32,
    gutter: Color32,
    word: Color32,
    sign: Color32,
}

const fn change(row: u32, gutter: u32, word: u32, sign: u32) -> ChangeColors {
    ChangeColors {
        row: rgb(row),
        gutter: rgb(gutter),
        word: rgb(word),
        sign: rgb(sign),
    }
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn change_colors(ui: &egui::Ui) -> (ChangeColors, ChangeColors) {
    if ui.visuals().dark_mode {
        (
            change(0x23312A, 0x293B31, 0x365747, 0x9BDBB8),
            change(0x372728, 0x462D2D, 0x643C3C, 0xFFACA6),
        )
    } else {
        (
            change(0xEAF5ED, 0xD9EDDF, 0xBEE4C8, 0x236447),
            change(0xFAECE9, 0xF6DCD7, 0xF4C8C1, 0xA33932),
        )
    }
}
const ROW: f32 = 21.0;
const TAB: &str = "    ";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Context,
    Add,
    Del,
}

#[derive(Debug)]
pub struct Line {
    pub kind: Kind,
    pub old: Option<usize>,
    pub new: Option<usize>,
    /// Original text without the line ending, used for rollback.
    pub raw: String,
    /// Tab-expanded text for display.
    pub display: String,
    /// Byte ranges in `display` that changed inside a paired -/+ line.
    pub words: Vec<Range<usize>>,
    /// The line has no trailing newline on its side ("\ No newline").
    pub no_eol: bool,
}

#[derive(Debug)]
pub struct Hunk {
    pub header: String,
    pub old_start: usize,
    pub old_len: usize,
    pub new_start: usize,
    pub new_len: usize,
    pub lines: Vec<Line>,
    /// False when the patch was truncated inside this hunk.
    pub complete: bool,
    /// Byte range of this hunk inside the patch text.
    pub span: Range<usize>,
}

#[derive(Debug, Default)]
pub struct Parsed {
    pub hunks: Vec<Hunk>,
    pub added: usize,
    pub removed: usize,
    pub truncated: bool,
}

fn range(text: &str) -> Option<(usize, usize)> {
    let (start, len) = match text.split_once(',') {
        Some((start, len)) => (start, len),
        None => (text, "1"),
    };
    Some((start.parse().ok()?, len.parse().ok()?))
}

fn header(line: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = line.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let mut parts = rest[..end].split_whitespace();
    let old = range(parts.next()?.strip_prefix('-')?)?;
    let new = range(parts.next()?.strip_prefix('+')?)?;
    Some((old.0, old.1, new.0, new.1))
}

fn strip_eol(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

pub fn parse(patch: &str) -> Parsed {
    let mut parsed = Parsed::default();
    let mut offset = 0;
    let (mut old_no, mut new_no) = (0, 0);
    for piece in patch.split_inclusive('\n') {
        let start = offset;
        offset += piece.len();
        let text = strip_eol(piece);
        if let Some((old_start, old_len, new_start, new_len)) = header(text) {
            if let Some(last) = parsed.hunks.last_mut() {
                last.span.end = start;
            }
            old_no = old_start.max(1);
            new_no = new_start.max(1);
            parsed.hunks.push(Hunk {
                header: text.to_owned(),
                old_start,
                old_len,
                new_start,
                new_len,
                lines: Vec::new(),
                complete: true,
                span: start..offset,
            });
            continue;
        }
        let Some(hunk) = parsed.hunks.last_mut() else {
            continue;
        };
        hunk.span.end = offset;
        let (kind, body) = match text.as_bytes().first() {
            Some(b'+') => (Kind::Add, &text[1..]),
            Some(b'-') => (Kind::Del, &text[1..]),
            Some(b' ') => (Kind::Context, &text[1..]),
            None => (Kind::Context, ""),
            Some(b'\\') => {
                if let Some(line) = hunk.lines.last_mut() {
                    line.no_eol = true;
                }
                continue;
            }
            _ => {
                // "… Phần diff còn lại đã được rút gọn." and similar notes.
                hunk.complete = false;
                parsed.truncated = true;
                continue;
            }
        };
        let (old, new) = match kind {
            Kind::Add => {
                new_no += 1;
                parsed.added += 1;
                (None, Some(new_no - 1))
            }
            Kind::Del => {
                old_no += 1;
                parsed.removed += 1;
                (Some(old_no - 1), None)
            }
            Kind::Context => {
                old_no += 1;
                new_no += 1;
                (Some(old_no - 1), Some(new_no - 1))
            }
        };
        hunk.lines.push(Line {
            kind,
            old,
            new,
            raw: body.to_owned(),
            display: body.replace('\t', TAB),
            words: Vec::new(),
            no_eol: false,
        });
    }
    for hunk in &mut parsed.hunks {
        let old = hunk.lines.iter().filter(|l| l.kind != Kind::Add).count();
        let new = hunk.lines.iter().filter(|l| l.kind != Kind::Del).count();
        if old != hunk.old_len || new != hunk.new_len {
            hunk.complete = false;
        }
        highlight_words(&mut hunk.lines);
    }
    parsed
}

/// Pairs each run of deleted lines with the following run of added lines and
/// marks the words that differ, like GitHub's intra-line highlight.
fn highlight_words(lines: &mut [Line]) {
    let mut i = 0;
    while i < lines.len() {
        if lines[i].kind != Kind::Del {
            i += 1;
            continue;
        }
        let del_start = i;
        while i < lines.len() && lines[i].kind == Kind::Del {
            i += 1;
        }
        let add_start = i;
        while i < lines.len() && lines[i].kind == Kind::Add {
            i += 1;
        }
        let pairs = (add_start - del_start).min(i - add_start);
        for k in 0..pairs {
            let (a, b) = (del_start + k, add_start + k);
            if lines[a].display.len() > 600 || lines[b].display.len() > 600 {
                continue;
            }
            let diff = TextDiff::configure()
                .timeout(std::time::Duration::from_millis(5))
                .diff_words(&lines[a].display, &lines[b].display);
            if diff.ratio() < 0.45 {
                continue;
            }
            let (mut old_pos, mut new_pos) = (0, 0);
            let (mut old_words, mut new_words) = (Vec::new(), Vec::new());
            for change in diff.iter_all_changes() {
                let len = change.value().len();
                match change.tag() {
                    ChangeTag::Equal => {
                        old_pos += len;
                        new_pos += len;
                    }
                    ChangeTag::Delete => {
                        push_range(&mut old_words, old_pos..old_pos + len);
                        old_pos += len;
                    }
                    ChangeTag::Insert => {
                        push_range(&mut new_words, new_pos..new_pos + len);
                        new_pos += len;
                    }
                }
            }
            lines[a].words = old_words;
            lines[b].words = new_words;
        }
    }
}

fn push_range(ranges: &mut Vec<Range<usize>>, next: Range<usize>) {
    match ranges.last_mut() {
        Some(last) if last.end == next.start => last.end = next.end,
        _ => ranges.push(next),
    }
}

thread_local! {
    static CACHE: RefCell<Option<(u64, Rc<Parsed>)>> = const { RefCell::new(None) };
}

/// Parses `patch` once and reuses the result while it stays unchanged.
pub fn cached(patch: &str) -> Rc<Parsed> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    patch.hash(&mut hasher);
    let key = hasher.finish();
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((hash, parsed)) = cache.as_ref() {
            if *hash == key {
                return parsed.clone();
            }
        }
        let parsed = Rc::new(parse(patch));
        *cache = Some((key, parsed.clone()));
        parsed
    })
}

/// Removes hunk `index` from `patch` after it was rolled back, and shifts the
/// new-side line numbers of later hunks so they keep matching the file.
pub fn remove_hunk(patch: &mut String, index: usize) {
    let parsed = parse(patch);
    let Some(removed) = parsed.hunks.get(index) else {
        return;
    };
    let delta = removed.old_len as isize - removed.new_len as isize;
    let mut output = String::with_capacity(patch.len());
    output.push_str(&patch[..parsed.hunks[0].span.start]);
    for (i, hunk) in parsed.hunks.iter().enumerate() {
        if i == index {
            continue;
        }
        let body = &patch[hunk.span.clone()];
        if i > index && delta != 0 {
            let (first, rest) = body.split_once('\n').unwrap_or((body, ""));
            let context = first.splitn(2, " @@").nth(1).unwrap_or("");
            let start = (hunk.new_start as isize + delta).max(0);
            output.push_str(&format!(
                "@@ -{},{} +{},{} @@{}\n",
                hunk.old_start, hunk.old_len, start, hunk.new_len, context
            ));
            output.push_str(rest);
        } else {
            output.push_str(body);
        }
    }
    *patch = output;
    if parse(patch).hunks.is_empty() {
        patch.clear();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reverted {
    Written,
    Created,
    Deleted,
}

/// Reverse-applies `hunk` to the file at `path`.
pub fn revert(path: &Path, hunk: &Hunk) -> Result<Reverted, String> {
    if !hunk.complete {
        return Err("Đoạn diff này đã bị rút gọn nên không thể hoàn tác an toàn.".into());
    }
    let old_side: Vec<&Line> = hunk.lines.iter().filter(|l| l.kind != Kind::Add).collect();
    let new_side: Vec<&Line> = hunk.lines.iter().filter(|l| l.kind != Kind::Del).collect();
    if !path.exists() {
        if hunk.new_len == 0 && hunk.new_start == 0 {
            let content = join(&old_side, "\n");
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("Không tạo được thư mục. {e}"))?;
            }
            fs::write(path, content).map_err(|e| format!("Không ghi được tệp. {e}"))?;
            return Ok(Reverted::Created);
        }
        return Err("Tệp không còn tồn tại trên đĩa.".into());
    }
    let bytes = fs::read(path).map_err(|e| format!("Không đọc được tệp. {e}"))?;
    let current =
        String::from_utf8(bytes).map_err(|_| "Tệp không phải văn bản UTF-8.".to_owned())?;
    let eol = if current.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let lines: Vec<&str> = current.split_inclusive('\n').collect();
    let position = if new_side.is_empty() {
        // Pure deletion without context: git puts the hunk after line `new_start`.
        Some(hunk.new_start.min(lines.len()))
    } else {
        let expected = hunk.new_start.saturating_sub(1);
        (0..=lines.len().saturating_sub(new_side.len()))
            .filter(|&at| {
                at + new_side.len() <= lines.len()
                    && new_side
                        .iter()
                        .zip(&lines[at..])
                        .all(|(want, have)| strip_eol(have) == want.raw)
            })
            .min_by_key(|&at| at.abs_diff(expected))
    };
    let Some(at) = position else {
        return Err(
            "Nội dung tệp đã khác so với diff nên không thể hoàn tác an toàn đoạn này.".into(),
        );
    };
    let end = at + new_side.len();
    let mut output = String::with_capacity(current.len());
    for line in &lines[..at] {
        output.push_str(line);
    }
    // A line before the splice may have lacked a newline if it was the old EOF.
    if at > 0 && !output.ends_with('\n') && !old_side.is_empty() {
        output.push_str(eol);
    }
    output.push_str(&join(&old_side, eol));
    if end < lines.len() && !output.is_empty() && !output.ends_with('\n') {
        output.push_str(eol);
    }
    for line in &lines[end..] {
        output.push_str(line);
    }
    if output.is_empty() && hunk.old_len == 0 && hunk.old_start == 0 {
        fs::remove_file(path).map_err(|e| format!("Không xoá được tệp. {e}"))?;
        return Ok(Reverted::Deleted);
    }
    fs::write(path, output).map_err(|e| format!("Không ghi được tệp. {e}"))?;
    Ok(Reverted::Written)
}

fn join(lines: &[&Line], eol: &str) -> String {
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.raw);
        if !line.no_eol {
            text.push_str(eol);
        }
    }
    text
}

pub enum Action {
    Revert(usize),
}

/// Paints the undo arrow used by rollback buttons.
pub fn undo_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) / 16.0;
    let pen = Stroke::new(1.5 * s.max(0.85), color);
    let points: Vec<_> = (0..=14)
        .map(|i| {
            let a = std::f32::consts::PI * (1.05 - 1.25 * i as f32 / 14.0);
            c + egui::vec2(1.0 * s + 5.0 * s * a.cos(), 1.5 * s - 5.0 * s * a.sin())
        })
        .collect();
    let tip = points[0];
    painter.line(points, pen);
    painter.line(
        vec![
            tip + egui::vec2(-0.2 * s, -4.0 * s),
            tip,
            tip + egui::vec2(3.8 * s, -0.6 * s),
        ],
        pen,
    );
}

/// Small pill button with the undo arrow.
pub fn revert_button(
    ui: &mut egui::Ui,
    rect: Rect,
    id: egui::Id,
    label: &str,
    tooltip: &str,
) -> egui::Response {
    let p = design::colors(ui.ctx());
    let response = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip);
    let hovered = response.hovered();
    let (fill, stroke, ink) = if hovered {
        (p.accent_soft, p.accent.gamma_multiply(0.55), p.accent)
    } else {
        (p.card, p.border, p.ink)
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(6),
        fill,
        Stroke::new(1.0_f32, stroke),
        egui::StrokeKind::Inside,
    );
    undo_icon(
        painter,
        Rect::from_center_size(
            egui::pos2(rect.left() + 13.0, rect.center().y),
            egui::vec2(13.0, 13.0),
        ),
        ink,
    );
    painter.text(
        egui::pos2(rect.left() + 23.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        design::medium_font(12.0),
        ink,
    );
    response
}

pub fn revert_button_width(ui: &egui::Ui, label: &str) -> f32 {
    let p = design::colors(ui.ctx());
    ui.fonts(|fonts| {
        fonts
            .layout_no_wrap(label.to_owned(), design::medium_font(12.0), p.ink)
            .size()
            .x
    }) + 32.0
}

/// GitHub-like "+N −M ▪▪▪▪▪" summary, painted as one block so it reads the
/// same inside left-to-right and right-to-left rows.
pub fn stats(ui: &mut egui::Ui, added: usize, removed: usize) {
    let p = design::colors(ui.ctx());
    let (added_colors, removed_colors) = change_colors(ui);
    let font = design::medium_font(12.5);
    let plus = ui.fonts(|f| f.layout_no_wrap(format!("+{added}"), font.clone(), added_colors.sign));
    let minus =
        ui.fonts(|f| f.layout_no_wrap(format!("−{removed}"), font.clone(), removed_colors.sign));
    let gap = 7.0;
    let squares = 5.0 * 9.0 - 2.0;
    let width = plus.size().x + gap + minus.size().x + gap + squares;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 18.0), Sense::hover());
    let painter = ui.painter();
    let y = rect.center().y;
    let mut x = rect.left();
    painter.galley(
        egui::pos2(x, y - plus.size().y / 2.0),
        plus.clone(),
        added_colors.sign,
    );
    x += plus.size().x + gap;
    painter.galley(
        egui::pos2(x, y - minus.size().y / 2.0),
        minus.clone(),
        removed_colors.sign,
    );
    x += minus.size().x + gap;
    let total = added + removed;
    let green = if total == 0 {
        0
    } else {
        ((added as f32 / total as f32) * 5.0).round() as usize
    };
    for i in 0..5 {
        let fill = if total == 0 {
            p.border
        } else if i < green {
            added_colors.sign
        } else {
            removed_colors.sign
        };
        let square = Rect::from_min_size(
            egui::pos2(x + i as f32 * 9.0, y - 3.5),
            egui::vec2(7.0, 7.0),
        );
        painter.rect_filled(square, 1.5, fill);
    }
}

enum Row {
    Hunk(usize),
    Line(usize, usize),
    Note,
}

/// Draws the diff body. Returns a rollback request when a hunk button is clicked.
pub fn show(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    parsed: &Parsed,
    can_revert: bool,
) -> Option<Action> {
    let p = design::colors(ui.ctx());
    let (added_colors, removed_colors) = change_colors(ui);
    let id = ui.make_persistent_id(id);
    let font = FontId::monospace(12.5);
    let num_font = FontId::monospace(11.5);
    let char_width = ui.fonts(|fonts| fonts.glyph_width(&font, '0'));
    let num_width = ui.fonts(|fonts| fonts.glyph_width(&num_font, '0'));
    let mut rows = Vec::new();
    let mut widest = 0usize;
    let mut biggest = 1usize;
    for (h, hunk) in parsed.hunks.iter().enumerate() {
        rows.push(Row::Hunk(h));
        widest = widest.max(hunk.header.chars().count());
        for (l, line) in hunk.lines.iter().enumerate() {
            rows.push(Row::Line(h, l));
            widest = widest.max(line.display.chars().count());
            biggest = biggest
                .max(line.old.unwrap_or(0))
                .max(line.new.unwrap_or(0));
        }
    }
    if parsed.truncated {
        rows.push(Row::Note);
    }
    let digits = biggest.to_string().len().max(2) as f32;
    let column = digits * num_width + 18.0;
    let gutter = column * 2.0;
    let sign_x = 10.0;
    let text_x = 26.0;
    let content_width = gutter + text_x + widest as f32 * char_width * 1.08 + 40.0;
    let hovered_hunk: Option<usize> = ui
        .data(|data| data.get_temp(id.with("hover-hunk")))
        .flatten();
    let mut next_hover = None;
    let mut action = None;
    let label = "Hoàn tác";
    let button_width = revert_button_width(ui, label);
    // show_rows measures rows with the spacing set *before* the scroll area;
    // a non-zero gap here makes the row math drift (blank tail, jumpy scroll).
    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
    egui::ScrollArea::both()
        .id_salt(id)
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
        .show_rows(ui, ROW, rows.len(), |ui, visible| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            let width = ui.available_width().max(content_width);
            let clip = ui.clip_rect();
            for row in &rows[visible] {
                let (rect, response) =
                    ui.allocate_exact_size(egui::vec2(width, ROW), Sense::hover());
                let left = clip.left().max(rect.left());
                let gutter_rect =
                    Rect::from_min_size(egui::pos2(left, rect.top()), egui::vec2(gutter, ROW));
                let painter = ui.painter();
                match *row {
                    Row::Hunk(h) => {
                        let hunk = &parsed.hunks[h];
                        painter.rect_filled(rect, 0.0, p.side);
                        painter.text(
                            egui::pos2(left + gutter + 10.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            &hunk.header,
                            font.clone(),
                            p.muted,
                        );
                        painter.rect_filled(gutter_rect, 0.0, p.selected);
                        paint_expand(painter, gutter_rect, p.muted);
                        if can_revert && hunk.complete {
                            let button = Rect::from_min_size(
                                egui::pos2(
                                    clip.right() - button_width - 14.0,
                                    rect.center().y - 9.5,
                                ),
                                egui::vec2(button_width, 19.0),
                            );
                            let response = revert_button(
                                ui,
                                button,
                                id.with(("revert", h)),
                                label,
                                "Hoàn tác đoạn thay đổi này về như trước",
                            );
                            if response.hovered() {
                                next_hover = Some(h);
                            }
                            if response.clicked() {
                                action = Some(Action::Revert(h));
                            }
                        }
                    }
                    Row::Line(h, l) => {
                        let line = &parsed.hunks[h].lines[l];
                        let (bg, gutter_bg, word_bg, sign, sign_color, num_color) = match line.kind
                        {
                            Kind::Add => (
                                added_colors.row,
                                added_colors.gutter,
                                added_colors.word,
                                "+",
                                added_colors.sign,
                                p.muted,
                            ),
                            Kind::Del => (
                                removed_colors.row,
                                removed_colors.gutter,
                                removed_colors.word,
                                "-",
                                removed_colors.sign,
                                p.muted,
                            ),
                            Kind::Context => (p.card, p.card, p.card, " ", p.faint, p.faint),
                        };
                        let bg = if response.hovered() && line.kind == Kind::Context {
                            p.hover
                        } else {
                            bg
                        };
                        painter.rect_filled(rect, 0.0, bg);
                        let text_left = rect.left() + gutter;
                        painter.text(
                            egui::pos2(text_left + sign_x, rect.center().y),
                            Align2::LEFT_CENTER,
                            sign,
                            font.clone(),
                            sign_color,
                        );
                        let job = line_job(line, &font, word_bg, p.ink);
                        let galley = ui.fonts(|fonts| fonts.layout_job(job));
                        painter.galley(
                            egui::pos2(text_left + text_x, rect.center().y - galley.size().y / 2.0),
                            galley,
                            p.ink,
                        );
                        painter.rect_filled(gutter_rect, 0.0, gutter_bg);
                        for (offset, number) in [(0.0, line.old), (column, line.new)] {
                            if let Some(number) = number {
                                painter.text(
                                    egui::pos2(left + offset + column - 9.0, rect.center().y),
                                    Align2::RIGHT_CENTER,
                                    number.to_string(),
                                    num_font.clone(),
                                    num_color,
                                );
                            }
                        }
                        if hovered_hunk == Some(h) {
                            painter.rect_filled(
                                Rect::from_min_size(
                                    rect.left_top().max(gutter_rect.left_top()),
                                    egui::vec2(3.0, ROW),
                                ),
                                0.0,
                                p.accent,
                            );
                        }
                    }
                    Row::Note => {
                        painter.rect_filled(rect, 0.0, p.hover);
                        painter.rect_filled(gutter_rect, 0.0, p.hover);
                        painter.text(
                            egui::pos2(left + gutter + 10.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            "… Phần diff còn lại đã được rút gọn.",
                            design::font(12.5),
                            p.faint,
                        );
                    }
                }
                let painter = ui.painter();
                painter.line_segment(
                    [
                        egui::pos2(gutter_rect.right(), rect.top()),
                        egui::pos2(gutter_rect.right(), rect.bottom()),
                    ],
                    Stroke::new(1.0_f32, p.border),
                );
                painter.line_segment(
                    [
                        egui::pos2(gutter_rect.left() + column, rect.top()),
                        egui::pos2(gutter_rect.left() + column, rect.bottom()),
                    ],
                    Stroke::new(1.0_f32, p.border.gamma_multiply(0.45)),
                );
            }
        });
    if next_hover != hovered_hunk {
        ui.ctx().request_repaint();
    }
    ui.data_mut(|data| data.insert_temp(id.with("hover-hunk"), next_hover));
    action
}

fn paint_expand(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let pen = Stroke::new(1.2_f32, color.gamma_multiply(0.75));
    painter.line(
        vec![
            c + egui::vec2(-3.5, -1.0),
            c + egui::vec2(0.0, -4.0),
            c + egui::vec2(3.5, -1.0),
        ],
        pen,
    );
    painter.line(
        vec![
            c + egui::vec2(-3.5, 1.0),
            c + egui::vec2(0.0, 4.0),
            c + egui::vec2(3.5, 1.0),
        ],
        pen,
    );
}

fn line_job(line: &Line, font: &FontId, word_bg: Color32, ink: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal = TextFormat {
        font_id: font.clone(),
        color: ink,
        ..Default::default()
    };
    let mut at = 0;
    for word in &line.words {
        let (start, end) = (
            word.start.min(line.display.len()),
            word.end.min(line.display.len()),
        );
        if start > at && line.display.is_char_boundary(start) {
            job.append(&line.display[at..start], 0.0, normal.clone());
        }
        if line.display.is_char_boundary(start) && line.display.is_char_boundary(end) {
            let mut format = normal.clone();
            format.background = word_bg;
            job.append(&line.display[start..end], 0.0, format);
            at = end;
        }
    }
    if at < line.display.len() {
        job.append(&line.display[at..], 0.0, normal);
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "mapai-revert-{}-{stamp}-{name}",
            std::process::id()
        ))
    }

    #[test]
    fn parses_line_numbers_and_word_changes() {
        let parsed = parse("@@ -3,3 +3,3 @@ fn x\n a\n-let b = 1;\n+let b = 2;\n c\n");
        assert_eq!(parsed.hunks.len(), 1);
        let hunk = &parsed.hunks[0];
        assert!(hunk.complete);
        assert_eq!(hunk.lines[0].old, Some(3));
        assert_eq!(hunk.lines[1].old, Some(4));
        assert_eq!(hunk.lines[2].new, Some(4));
        assert_eq!(hunk.lines[3].new, Some(5));
        assert!(!hunk.lines[1].words.is_empty());
        assert_eq!((parsed.added, parsed.removed), (1, 1));
    }

    #[test]
    fn reverts_one_hunk_and_keeps_the_other() {
        let path = temp("menu.xml");
        let before: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        let after = before
            .replace("line 5\n", "line five\n")
            .replace("line 25\n", "line 25\nextra\n");
        fs::write(&path, &after).unwrap();
        let patch = {
            let diff = TextDiff::from_lines(&before, &after);
            let mut out = String::new();
            for group in diff.grouped_ops(3) {
                let old = group[0].old_range().start..group.last().unwrap().old_range().end;
                let new = group[0].new_range().start..group.last().unwrap().new_range().end;
                out.push_str(&format!(
                    "@@ -{},{} +{},{} @@\n",
                    old.start + 1,
                    old.len(),
                    new.start + 1,
                    new.len()
                ));
                for op in &group {
                    for change in diff.iter_changes(op) {
                        out.push(match change.tag() {
                            ChangeTag::Delete => '-',
                            ChangeTag::Insert => '+',
                            ChangeTag::Equal => ' ',
                        });
                        out.push_str(change.value());
                    }
                }
            }
            out
        };
        let parsed = parse(&patch);
        assert_eq!(parsed.hunks.len(), 2);
        assert_eq!(revert(&path, &parsed.hunks[1]).unwrap(), Reverted::Written);
        let now = fs::read_to_string(&path).unwrap();
        assert!(now.contains("line five\n") && !now.contains("extra"));
        assert_eq!(revert(&path, &parsed.hunks[0]).unwrap(), Reverted::Written);
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        // Applying again must fail instead of corrupting the file.
        assert!(revert(&path, &parsed.hunks[0]).is_err());
        let mut patch = patch;
        let second = parse(&patch).hunks[1].new_start;
        remove_hunk(&mut patch, 0);
        let rest = parse(&patch);
        assert_eq!(rest.hunks.len(), 1);
        // Hunk 0 replaced one line with one line, so later numbers stay put.
        assert_eq!(rest.hunks[0].new_start, second);
        let mut grow = "@@ -1,2 +1,1 @@\n-a\n b\n@@ -10,1 +9,2 @@\n x\n+y\n".to_owned();
        remove_hunk(&mut grow, 0);
        assert!(grow.starts_with("@@ -10,1 +10,2 @@\n"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn reverts_crlf_files_and_added_files() {
        let path = temp("crlf.txt");
        fs::write(&path, "a\r\nB\r\nc\r\n").unwrap();
        let parsed = parse("@@ -1,3 +1,3 @@\n a\r\n-b\r\n+B\r\n c\r\n");
        revert(&path, &parsed.hunks[0]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "a\r\nb\r\nc\r\n");
        fs::remove_file(&path).unwrap();

        let added = temp("added.rs");
        fs::write(&added, "new\n").unwrap();
        let parsed = parse("@@ -0,0 +1,1 @@\n+new\n");
        assert_eq!(revert(&added, &parsed.hunks[0]).unwrap(), Reverted::Deleted);
        assert!(!added.exists());

        let deleted = temp("deleted.rs");
        let parsed = parse("@@ -1,2 +0,0 @@\n-x\n-y\n");
        assert_eq!(
            revert(&deleted, &parsed.hunks[0]).unwrap(),
            Reverted::Created
        );
        assert_eq!(fs::read_to_string(&deleted).unwrap(), "x\ny\n");
        fs::remove_file(&deleted).unwrap();
    }

    #[test]
    fn handles_missing_trailing_newline() {
        let path = temp("eol.txt");
        fs::write(&path, "a\nb2").unwrap();
        let parsed = parse("@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+b2\n\\ No newline at end of file\n");
        revert(&path, &parsed.hunks[0]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "a\nb");
        fs::remove_file(&path).unwrap();
    }
}
