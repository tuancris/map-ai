//! Small Markdown renderer for agent answers.
//!
//! Covers what CLI agents actually emit: headings, paragraphs, bullet and
//! numbered lists, quotes, rules, fenced code, tables, and
//! inline **bold**, *italic*, `code` and [links](url). Each block becomes its
//! own label, so while an answer streams only the last block is laid out again
//! and egui's text cache serves the rest.

use crate::design::{self, Palette};
use eframe::egui::{
    self, Align, Color32, FontId, Frame, Layout, Margin, Stroke, TextFormat, Ui, text::LayoutJob,
};

const BODY: f32 = 15.0;
const LINE: f32 = 1.57;

enum Block<'a> {
    Paragraph(String),
    Heading(usize, &'a str),
    Item {
        marker: String,
        indent: usize,
        text: String,
    },
    Quote(String),
    Rule,
    Code {
        lang: &'a str,
        body: String,
    },
    Table {
        header: Vec<&'a str>,
        rows: Vec<Vec<&'a str>>,
    },
}

fn blocks(source: &str) -> Vec<Block<'_>> {
    let mut out = Vec::new();
    let mut paragraph = String::new();
    let mut lines = source.lines().peekable();
    let flush = |paragraph: &mut String, out: &mut Vec<Block>| {
        if !paragraph.trim().is_empty() {
            out.push(Block::Paragraph(std::mem::take(paragraph)));
        }
        paragraph.clear();
    };
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if let Some(fence) = trimmed
            .strip_prefix("```")
            .or_else(|| trimmed.strip_prefix("~~~"))
        {
            flush(&mut paragraph, &mut out);
            let mut body = String::new();
            for code in lines.by_ref() {
                if code.trim_start().starts_with("```") || code.trim_start().starts_with("~~~") {
                    break;
                }
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(code);
            }
            out.push(Block::Code {
                lang: fence.trim(),
                body,
            });
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut paragraph, &mut out);
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            flush(&mut paragraph, &mut out);
            out.push(Block::Heading(hashes, trimmed[hashes..].trim()));
            continue;
        }
        if matches!(trimmed, "---" | "***" | "___")
            || (trimmed.len() >= 3 && trimmed.bytes().all(|b| b == b'-'))
        {
            flush(&mut paragraph, &mut out);
            out.push(Block::Rule);
            continue;
        }
        if trimmed.starts_with('|') && lines.peek().is_some_and(|line| table_separator(line)) {
            flush(&mut paragraph, &mut out);
            lines.next();
            let header = table_row(trimmed);
            let mut rows = Vec::new();
            while let Some(next) = lines.next_if(|line| line.trim_start().starts_with('|')) {
                rows.push(table_row(next));
            }
            out.push(Block::Table { header, rows });
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("> ")
            .or_else(|| (trimmed == ">").then_some(""))
        {
            flush(&mut paragraph, &mut out);
            let mut quote = rest.to_owned();
            while let Some(next) = lines.next_if(|line| line.trim_start().starts_with('>')) {
                quote.push('\n');
                quote.push_str(next.trim_start()[1..].trim_start());
            }
            out.push(Block::Quote(quote));
            continue;
        }
        if let Some(rest) = ["- ", "* ", "+ "]
            .iter()
            .find_map(|m| trimmed.strip_prefix(m))
        {
            flush(&mut paragraph, &mut out);
            let (marker, rest) = match rest
                .strip_prefix("[ ] ")
                .or_else(|| rest.strip_prefix("[x] "))
            {
                Some(task) if rest.starts_with("[x]") => ("☑".to_owned(), task),
                Some(task) => ("☐".to_owned(), task),
                None => ("•".to_owned(), rest),
            };
            out.push(Block::Item {
                marker,
                indent: indent / 2,
                text: rest.to_owned(),
            });
            continue;
        }
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && digits < 4 && trimmed[digits..].starts_with(". ") {
            flush(&mut paragraph, &mut out);
            out.push(Block::Item {
                marker: trimmed[..digits + 1].to_owned(),
                indent: indent / 2,
                text: trimmed[digits + 2..].to_owned(),
            });
            continue;
        }
        // A continuation line of a list item stays with that item.
        if paragraph.is_empty() && indent >= 2 {
            if let Some(Block::Item { text, .. }) = out.last_mut() {
                text.push(' ');
                text.push_str(trimmed);
                continue;
            }
        }
        if !paragraph.is_empty() {
            paragraph.push('\n');
        }
        paragraph.push_str(line.trim_end());
    }
    flush(&mut paragraph, &mut out);
    out
}

fn table_row(line: &str) -> Vec<&str> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect()
}

fn table_separator(line: &str) -> bool {
    line.contains('|')
        && table_row(line).iter().all(|cell| {
            let dashes = cell.trim_matches(':');
            dashes.len() >= 3 && dashes.bytes().all(|byte| byte == b'-')
        })
}

/// Split a Markdown link destination from the text that follows it.
fn link_destination(text: &str) -> Option<(&str, &str)> {
    if let Some(text) = text.strip_prefix('<') {
        let (target, after) = text.split_once('>')?;
        return Some((target, after.strip_prefix(')')?));
    }
    let mut depth = 0;
    for (index, ch) in text.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' if depth == 0 => return Some((text[..index].trim(), &text[index + 1..])),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn is_web_url(target: &str) -> bool {
    let Some((scheme, address)) = target.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        && !address
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .is_empty()
        && !target
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
}

/// Builds a layout job with inline styles.
fn inline(
    job: &mut LayoutJob,
    palette: &Palette,
    text: &str,
    size: f32,
    color: Color32,
    bold: bool,
    is_file: &impl Fn(&str) -> bool,
) -> Vec<(std::ops::Range<usize>, String)> {
    let mut links = Vec::new();
    let base = |font: FontId, color: Color32| TextFormat {
        font_id: font,
        color,
        line_height: Some(size * LINE),
        ..Default::default()
    };
    let regular = if bold {
        design::bold_font(size)
    } else {
        design::font(size)
    };
    let mut emphasis = false;
    let mut rest = text;
    let mut plain = String::new();
    let push = |job: &mut LayoutJob, text: &mut String, emphasis: bool| {
        if text.is_empty() {
            return;
        }
        let mut format = base(regular.clone(), color);
        format.italics = emphasis;
        job.append(text, 0.0, format);
        text.clear();
    };
    while let Some(c) = rest.chars().next() {
        if rest.starts_with("**") || rest.starts_with("__") {
            rest = &rest[2..];
            continue;
        }
        if c == '`' {
            if let Some(end) = rest[1..].find('`') {
                push(job, &mut plain, emphasis);
                let code = &rest[1..1 + end];
                let file = is_file(code);
                let format = base(regular.clone(), if file { palette.accent } else { color });
                if file {
                    let start = job.text.chars().count();
                    links.push((start..start + code.chars().count(), code.to_owned()));
                }
                job.append(code, 0.0, format);
                rest = &rest[end + 2..];
                continue;
            }
        }
        if c == '*' && !rest.starts_with("* ") {
            if let Some(end) = rest[1..].find('*').filter(|&end| end > 0) {
                push(job, &mut plain, emphasis);
                emphasis = true;
                plain.push_str(&rest[1..1 + end]);
                push(job, &mut plain, emphasis);
                emphasis = false;
                rest = &rest[end + 2..];
                continue;
            }
        }
        if rest.starts_with("![") && rest[2..].contains("](") {
            rest = &rest[1..];
            continue;
        }
        if c == '[' {
            if let Some(close) = rest.find("](") {
                if let Some((target, after)) = link_destination(&rest[close + 2..]) {
                    push(job, &mut plain, emphasis);
                    let label = rest[1..close].trim_matches('\x60');
                    let label = if label.is_empty() { target } else { label };
                    if is_web_url(target) || is_file(target) {
                        let start = job.text.chars().count();
                        links.push((start..start + label.chars().count(), target.to_owned()));
                    }
                    job.append(label, 0.0, base(regular.clone(), palette.accent));
                    rest = after;
                    continue;
                }
            }
        }
        plain.push(c);
        rest = &rest[c.len_utf8()..];
    }
    push(job, &mut plain, emphasis);
    links
}

// egui clears a multi-label selection if either endpoint skips a frame.
// Submit clipped labels too so Ctrl/Cmd+C includes the entire range.
fn selectable(
    ui: &mut Ui,
    label: egui::Label,
) -> (egui::Pos2, std::sync::Arc<egui::Galley>, egui::Response) {
    let (pos, galley, response) = label.selectable(true).layout_in_ui(ui);
    egui::text_selection::LabelSelectionState::label_text_selection(
        ui,
        &response,
        pos,
        galley.clone(),
        ui.visuals().text_color(),
        Stroke::NONE,
    );
    (pos, galley, response)
}

fn label(
    ui: &mut Ui,
    mut job: LayoutJob,
    links: Vec<(std::ops::Range<usize>, String)>,
    clicked: &mut Option<String>,
) {
    job.wrap.max_width = job.wrap.max_width.min(ui.available_width());
    let galley = ui.fonts(|fonts| fonts.layout_job(job));
    let (pos, galley, response) = selectable(ui, egui::Label::new(galley));
    if links.is_empty() {
        return;
    }
    let Some(pointer) = response
        .interact_pointer_pos()
        .or_else(|| response.hover_pos())
    else {
        return;
    };
    let offset = pointer - pos;
    let mut start = 0;
    for row in &galley.rows {
        if row.rect().contains(offset.to_pos2()) {
            let x = offset.x - row.pos.x;
            let glyph = row.glyphs.iter().position(|glyph| {
                let rect = glyph.logical_rect();
                rect.left() <= x && x < rect.right()
            });
            if let Some(index) = glyph.map(|index| start + index) {
                if let Some((_, target)) = links.iter().find(|(range, _)| range.contains(&index)) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    if response.clicked() {
                        if is_web_url(target) {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(target));
                        } else {
                            *clicked = Some(target.clone());
                        }
                    }
                    response.on_hover_text_at_pointer(target);
                }
            }
            return;
        }
        start += row.char_count_including_newline();
    }
}

/// Renders the answer and returns the selected file reference.
pub fn show(ui: &mut Ui, source: &str, is_file: impl Fn(&str) -> bool) -> Option<String> {
    let mut clicked = None;
    let width = ui.available_width();
    let palette = design::colors(ui.ctx());
    ui.spacing_mut().item_spacing.y = 8.0;
    let mut previous_item = false;
    for (index, block) in blocks(source).into_iter().enumerate() {
        let item = matches!(block, Block::Item { .. });
        if index > 0 && !(item && previous_item) {
            ui.add_space(3.0);
        }
        previous_item = item;
        ui.push_id(index, |ui| match block {
            Block::Paragraph(text) => {
                let mut job = LayoutJob::default();
                let links = inline(&mut job, palette, &text, BODY, palette.ink, false, &is_file);
                job.wrap.max_width = width;
                label(ui, job, links, &mut clicked);
            }
            Block::Heading(level, text) => {
                if index > 0 {
                    ui.add_space(if level <= 2 { 9.0 } else { 4.0 });
                }
                let size = match level {
                    1 => 22.0,
                    2 => 19.0,
                    3 => 16.5,
                    _ => BODY,
                };
                let mut job = LayoutJob::default();
                let links = inline(&mut job, palette, text, size, palette.ink, true, &is_file);
                label(ui, job, links, &mut clicked);
            }
            Block::Item {
                marker,
                indent,
                text,
            } => {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(5.0 + 16.0 * indent.min(4) as f32);
                    let numbered = marker.ends_with('.');
                    let marker_width: f32 = if numbered { 33.0 } else { 24.0 };
                    let (gutter, _) = ui.allocate_exact_size(
                        egui::vec2(marker_width, BODY * LINE),
                        egui::Sense::hover(),
                    );
                    if marker == "•" {
                        ui.painter()
                            .circle_filled(gutter.center(), 2.1, palette.muted);
                    } else {
                        ui.painter().text(
                            egui::pos2(gutter.right() - 9.0, gutter.center().y),
                            egui::Align2::RIGHT_CENTER,
                            &marker,
                            design::medium_font(13.5),
                            palette.muted,
                        );
                    }
                    let mut job = LayoutJob::default();
                    let links =
                        inline(&mut job, palette, &text, BODY, palette.ink, false, &is_file);
                    job.wrap.max_width = ui.available_width();
                    label(ui, job, links, &mut clicked);
                });
            }
            Block::Quote(text) => {
                let quote = Frame::new()
                    .fill(palette.side)
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(14, 9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let mut job = LayoutJob::default();
                        let links = inline(
                            &mut job,
                            palette,
                            &text,
                            BODY,
                            palette.muted,
                            false,
                            &is_file,
                        );
                        label(ui, job, links, &mut clicked);
                    });
                let rect = quote.response.rect;
                ui.painter().vline(
                    rect.left() + 2.0,
                    (rect.top() + 8.0)..=(rect.bottom() - 8.0),
                    Stroke::new(2.0_f32, palette.accent),
                );
            }
            Block::Rule => {
                ui.add_space(4.0);
                design::divider(ui);
                ui.add_space(4.0);
            }
            Block::Code { lang, body } => {
                code_block(ui, lang, &body);
            }
            Block::Table { header, rows } => {
                table(ui, &header, &rows, &is_file, &mut clicked);
            }
        });
    }
    clicked
}

fn table(
    ui: &mut Ui,
    header: &[&str],
    rows: &[Vec<&str>],
    is_file: &impl Fn(&str) -> bool,
    clicked: &mut Option<String>,
) {
    let palette = design::colors(ui.ctx());
    let columns = rows
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .max(header.len());
    if columns == 0 {
        return;
    }
    Frame::new()
        .fill(palette.card)
        .stroke(Stroke::new(1.0_f32, palette.border))
        .corner_radius(10)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let width = ((ui.available_width() - 12.0) / columns as f32).max(132.0);
            egui::ScrollArea::horizontal()
                .id_salt("table")
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                    for (index, row) in std::iter::once(header)
                        .chain(rows.iter().map(Vec::as_slice))
                        .enumerate()
                    {
                        Frame::new()
                            .fill(if index == 0 {
                                palette.side
                            } else {
                                palette.card
                            })
                            .inner_margin(Margin::symmetric(6, 9))
                            .show(ui, |ui| {
                                ui.horizontal_top(|ui| {
                                    for index_in_row in 0..columns {
                                        ui.allocate_ui_with_layout(
                                            egui::vec2(width, 0.0),
                                            Layout::top_down(Align::Min),
                                            |ui| {
                                                ui.set_width(width);
                                                Frame::new()
                                                    .inner_margin(Margin::symmetric(8, 0))
                                                    .show(ui, |ui| {
                                                        let mut job = LayoutJob::default();
                                                        let text =
                                                            row.get(index_in_row).unwrap_or(&"");
                                                        let links = inline(
                                                            &mut job,
                                                            palette,
                                                            text,
                                                            13.5,
                                                            palette.ink,
                                                            index == 0,
                                                            is_file,
                                                        );
                                                        label(ui, job, links, clicked);
                                                    });
                                            },
                                        );
                                    }
                                });
                            });
                        if index < rows.len() {
                            design::divider(ui);
                        }
                    }
                });
        });
}

fn code_block(ui: &mut Ui, lang: &str, body: &str) {
    let prose = matches!(
        lang.to_ascii_lowercase().as_str(),
        "text" | "plaintext" | "txt"
    );
    let mut copy = false;
    let palette = design::colors(ui.ctx());
    let key = ui.id().with("code-copied");
    let now = ui.input(|input| input.time);
    let copied = ui
        .data(|data| data.get_temp::<f64>(key))
        .is_some_and(|at| now - at < 1.6);
    Frame::new()
        .fill(palette.code_bg)
        .stroke(Stroke::new(1.0_f32, palette.border))
        .corner_radius(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            Frame::new()
                .inner_margin(Margin {
                    left: 12,
                    right: 4,
                    top: 2,
                    bottom: 0,
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(design::caption(if prose {
                            "Văn bản"
                        } else if lang.is_empty() {
                            "Mã"
                        } else {
                            lang
                        }));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            copy = design::icon_button(
                                ui,
                                if copied {
                                    design::Icon::Check
                                } else {
                                    design::Icon::Copy
                                },
                                if copied {
                                    "Đã sao chép"
                                } else {
                                    if prose {
                                        "Sao chép văn bản"
                                    } else {
                                        "Sao chép mã"
                                    }
                                },
                                true,
                            )
                            .clicked();
                        });
                    });
                });
            design::divider(ui);
            Frame::new()
                .inner_margin(Margin {
                    left: 12,
                    right: 12,
                    top: 9,
                    bottom: 12,
                })
                .show(ui, |ui| {
                    if prose {
                        selectable(
                            ui,
                            egui::Label::new(
                                egui::RichText::new(body).size(BODY).color(palette.ink),
                            )
                            .wrap()
                            .selectable(true),
                        );
                        return;
                    }
                    egui::ScrollArea::horizontal()
                        .id_salt("code")
                        .show(ui, |ui| {
                            selectable(
                                ui,
                                egui::Label::new(
                                    egui::RichText::new(body)
                                        .monospace()
                                        .size(13.0)
                                        .color(palette.ink),
                                )
                                .extend()
                                .selectable(true),
                            );
                        });
                });
        });
    if copy {
        ui.ctx().copy_text(body.to_owned());
        ui.data_mut(|data| data.insert_temp(key, now));
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(1650));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicking_copy_only_copies_the_complete_draft() {
        for (source, expected) in [
            ("Normal progress update\n\nAnother update", None),
            (
                "```text\nFirst\n\nSecond\n```\nNotes",
                Some("First\n\nSecond"),
            ),
            ("```rust\nlet n = 1;\n```", Some("let n = 1;")),
        ] {
            let ctx = egui::Context::default();
            design::configure(&ctx);
            let mut point = egui::Pos2::ZERO;
            let mut commands = Vec::new();
            let mut frame = |events| {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(400.0, 300.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            point = ui.max_rect().right_top() + egui::vec2(-19.0, 18.0);
                            show(ui, source, |_| false);
                        });
                    },
                );
                commands.extend(output.platform_output.commands);
                point
            };
            let pos = frame(Vec::new());
            for pressed in [true, false] {
                frame(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            let copies: Vec<_> = commands
                .iter()
                .filter_map(|cmd| match cmd {
                    egui::OutputCommand::CopyText(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(copies, expected.into_iter().collect::<Vec<_>>(), "{source}");
        }
    }

    #[test]
    fn only_complete_drafts_have_copy_headers() {
        let source = "# Title\nIntro\n\n- One\n- Two\n\n```text\nFirst\n\nSecond\n```\nNotes\n```text\nOther\n```";
        let drafts: Vec<_> = blocks(source)
            .into_iter()
            .filter_map(|block| match block {
                Block::Code { lang: "text", body } => Some(body),
                _ => None,
            })
            .collect();
        assert_eq!(drafts, ["First\n\nSecond", "Other"]);
    }

    #[test]
    fn inline_code_has_prose_metrics_and_file_links_keep_their_target() {
        let mut job = LayoutJob::default();
        let links = inline(
            &mut job,
            &design::LIGHT,
            "**Đổi** `noupdate=1` trong [menu.xml](views/menu.xml:12).",
            BODY,
            design::LIGHT.ink,
            false,
            &crate::file_diff::is_local_reference,
        );
        assert!(
            job.sections
                .iter()
                .all(|section| section.format.font_id == design::font(BODY))
        );
        assert_eq!(job.text, "Đổi noupdate=1 trong menu.xml.");
        assert!(
            job.sections
                .iter()
                .all(|section| section.format.background == Color32::TRANSPARENT)
        );
        let code_section = job
            .sections
            .iter()
            .find(|section| &job.text[section.byte_range.clone()] == "noupdate=1")
            .unwrap();
        assert_eq!(code_section.format.color, design::LIGHT.ink);
        let file_section = job
            .sections
            .iter()
            .find(|section| &job.text[section.byte_range.clone()] == "menu.xml")
            .unwrap();
        assert_eq!(file_section.format.color, design::LIGHT.accent);
        assert_eq!(file_section.format.underline, Stroke::NONE);
        assert_eq!(
            link_destination("</C:/A B/report.md:12>) after"),
            Some(("/C:/A B/report.md:12", " after"))
        );
        assert_eq!(links.len(), 1);
        let (range, target) = &links[0];
        assert_eq!(
            job.text
                .chars()
                .skip(range.start)
                .take(range.len())
                .collect::<String>(),
            "menu.xml"
        );
        assert_eq!(target, "views/menu.xml:12");
    }

    fn click_prose_link(source: &str) -> (Option<String>, Vec<egui::OutputCommand>) {
        let ctx = egui::Context::default();
        let mut point = egui::Pos2::ZERO;
        let mut clicked = None;
        let mut commands = Vec::new();
        let mut frame = |events| {
            let output = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let mut job = LayoutJob::default();
                        inline(
                            &mut job,
                            design::colors(ui.ctx()),
                            source,
                            BODY,
                            design::LIGHT.ink,
                            false,
                            &crate::file_diff::is_local_reference,
                        );
                        let galley = ui.fonts(|fonts| fonts.layout_job(job));
                        point = ui.cursor().min
                            + galley.rows[0].glyphs[6].logical_rect().center().to_vec2();
                        clicked = show(ui, source, crate::file_diff::is_local_reference);
                    });
                },
            );
            commands.extend(output.platform_output.commands);
            point
        };
        let pos = frame(Vec::new());
        for pressed in [true, false] {
            frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        (clicked, commands)
    }

    #[test]
    fn selection_survives_scrolling_past_start() {
        let ctx = egui::Context::default();
        let source = (0..30)
            .map(|i| format!("paragraph {i} end"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let frame = |offset, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(420., 180.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        egui::ScrollArea::vertical()
                            .vertical_scroll_offset(offset)
                            .show(ui, |ui| {
                                show(ui, &source, |_| false);
                            });
                    });
                },
            )
        };
        let start = egui::pos2(11., 18.);
        let end = egui::pos2(100., 140.);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        frame(0., vec![]);
        frame(
            0.,
            vec![egui::Event::PointerMoved(start), button(start, true)],
        );
        frame(0., vec![egui::Event::PointerMoved(end)]);
        for step in 1..=10 {
            frame(step as f32 * 40., vec![egui::Event::PointerMoved(end)]);
        }
        frame(400., vec![button(end, false)]);
        let output = frame(400., vec![egui::Event::Copy]);
        assert!(output.platform_output.commands.iter().any(|cmd| matches!(cmd,egui::OutputCommand::CopyText(text) if text.contains("0 end") && text.contains("paragraph 9 end"))), "{:?}",output.platform_output.commands);
    }

    #[test]
    fn media_links_with_empty_alt_are_clickable() {
        for src in ["![](output.png)", "![Video demo](output.mp4)"] {
            let (target, _) = click_prose_link(src);
            assert!(crate::file_preview::is_media(std::path::Path::new(
                &target.unwrap()
            )));
        }
    }

    #[test]
    fn clicking_bold_download_in_chat_returns_relative_path() {
        let (clicked, _) = click_prose_link("**[?? T?i file guide.txt](./guide.txt)**");
        assert_eq!(clicked.as_deref(), Some("./guide.txt"));
    }

    #[test]
    fn clicking_a_file_link_inside_prose_returns_its_path() {
        let (clicked, _) = click_prose_link("File [menu.xml](views/menu.xml).");
        assert_eq!(clicked.as_deref(), Some("views/menu.xml"));
    }

    #[test]
    fn clicking_a_web_citation_opens_its_full_url() {
        let url = "https://example.org/wiki/Article_(source)?ref=map#details";
        let (clicked, commands) = click_prose_link(&format!("Read [source]({url})."));
        assert!(clicked.is_none());
        assert!(commands.iter().any(
            |command| matches!(command, egui::OutputCommand::OpenUrl(open) if open.url == url)
        ));
    }

    #[test]
    fn splits_common_agent_markdown() {
        let parsed = blocks(
            "# Tiêu đề\nĐoạn **đậm**\n\n- một\n  tiếp\n2. hai\n```rust\nfn x() {}\n```\n| a | b |\n|---|---|\n| 1 | 2 |",
        );
        assert!(matches!(parsed[0], Block::Heading(1, "Tiêu đề")));
        assert!(matches!(&parsed[1], Block::Paragraph(text) if text == "Đoạn **đậm**"));
        assert!(
            matches!(&parsed[2], Block::Item { marker, text, .. } if marker == "•" && text == "một tiếp")
        );
        assert!(matches!(&parsed[3], Block::Item { marker, .. } if marker == "2."));
        assert!(matches!(&parsed[4], Block::Code { lang: "rust", body } if body == "fn x() {}"));
        assert!(
            matches!(&parsed[5], Block::Table { header, rows } if header == &["a", "b"] && rows == &[vec!["1", "2"]])
        );
    }

    #[test]
    fn unfinished_fence_while_streaming_stays_code() {
        let parsed = blocks("Ví dụ:\n```py\nprint(1)");
        assert!(matches!(&parsed[1], Block::Code { body, .. } if body == "print(1)"));
    }
}
