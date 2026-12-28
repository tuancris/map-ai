//! The open request: address bar, parameters / headers / body editors, the
//! response below and the cURL panel on the right.

use super::{
    checks::Outcome,
    code::{self, Marks},
    cookies,
    http::{Failure, Reply},
    json, keys, method_color,
    model::{self, AuthKind, BodyKind, Item, Lang, Pair, Request},
    snippet, status_color, table, Act, Exchange, Find, ReplyTab, Section, Target, Workspace,
};
use crate::design::{self, Feedback, Icon};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontId, Frame, Layout, Margin, RichText, Sense, Stroke, TextFormat,
};
use std::time::Duration;

pub fn duration(time: Duration) -> String {
    match time.as_millis() {
        ms @ 0..=999 => format!("{ms} ms"),
        ms @ 1000..=59_999 => format!("{:.2} s", ms as f64 / 1000.0),
        ms => format!("{} ph {} s", ms / 60_000, ms % 60_000 / 1000),
    }
}

pub fn size(bytes: usize) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// One-line input that fills `width`.
fn input(ui: &mut egui::Ui, id: egui::Id, text: &mut String, hint: &str, width: f32, enabled: bool) -> egui::Response {
    let palette = design::colors(ui.ctx());
    let color = if enabled { palette.ink } else { palette.faint };
    ui.add_sized(
        vec2(width, 30.0),
        egui::TextEdit::singleline(text)
            .id(id)
            .font(FontId::monospace(12.5))
            .text_color(color)
            .hint_text(RichText::new(hint).font(FontId::monospace(12.5)).color(palette.faint.gamma_multiply(0.75)))
            .margin(Margin::symmetric(9, 7)),
    )
}

/// Round choice with a label, as in Postman's body types.
fn radio(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    let palette = design::colors(ui.ctx());
    let color = if selected { palette.ink } else { palette.muted };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), design::font(13.0), color);
    let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 32.0, 28.0), Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, label));
    let center = pos2(rect.left() + 10.0, rect.center().y);
    let ring = if selected { palette.action } else if response.hovered() { palette.muted } else { palette.border_strong };
    ui.painter().circle_stroke(center, 6.5, Stroke::new(1.4_f32, ring));
    if selected {
        ui.painter().circle_filled(center, 6.5, palette.action);
        ui.painter().circle_filled(center, 2.5, Color32::WHITE);
    }
    ui.painter().galley(pos2(rect.left() + 22.0, rect.center().y - galley.size().y / 2.0), galley, color);
    response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !selected
}

/// Section tabs; the badge is a count, or `DOT` for "has content".
fn section_tabs<T: Copy + PartialEq>(ui: &mut egui::Ui, options: &[(T, &str, String)], selected: T) -> Option<T> {
    let palette = design::colors(ui.ctx());
    let mut clicked = None;
    ui.spacing_mut().item_spacing.x = 2.0;
    for (value, label, badge) in options {
        let active = *value == selected;
        let color = if active { palette.ink } else { palette.muted };
        let font = if active { design::medium_font(13.0) } else { design::font(13.0) };
        let galley = ui.painter().layout_no_wrap((*label).to_owned(), font, color);
        let dot = badge == DOT;
        let count = ui.painter().layout_no_wrap(if dot { String::new() } else { badge.clone() }, design::medium_font(11.5), palette.success);
        let extra = if badge.is_empty() { 0.0 } else if dot { 12.0 } else { 5.0 + count.size().x };
        let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + extra + 18.0, 28.0), Sense::click());
        response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, active, *label));
        if active || response.hovered() {
            ui.painter().rect_filled(rect, 6, if active { palette.selected } else { palette.hover });
        }
        let x = rect.left() + 9.0;
        let width = galley.size().x;
        ui.painter().galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, color);
        if dot {
            ui.painter().circle_filled(pos2(x + width + 8.0, rect.center().y + 0.5), 3.0, palette.success);
        } else {
            ui.painter().galley(pos2(x + width + 5.0, rect.center().y - count.size().y / 2.0), count, palette.success);
        }
        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            clicked = Some(*value);
        }
    }
    clicked
}

const DOT: &str = "•";

fn count(items: usize) -> String {
    if items == 0 { String::new() } else { items.to_string() }
}

/// Colors variables in the address: accent when defined, red when missing.
fn url_job(text: &str, vars: &[Pair], ctx: &egui::Context) -> egui::text::LayoutJob {
    let palette = design::colors(ctx);
    let font = FontId::monospace(13.5);
    let mut job = egui::text::LayoutJob::default();
    let mut last = 0;
    for (start, end, name) in model::placeholders(text) {
        job.append(&text[last..start], 0.0, TextFormat::simple(font.clone(), palette.ink));
        let known = model::is_known(vars, name);
        let color = method_color(ctx, if known { "PUT" } else { "DELETE" });
        let mut format = TextFormat::simple(font.clone(), color);
        if !known {
            format.underline = Stroke::new(1.0_f32, color);
        }
        job.append(&text[start..end], 0.0, format);
        last = end;
    }
    job.append(&text[last..], 0.0, TextFormat::simple(font, palette.ink));
    job.wrap.max_width = f32::INFINITY;
    job
}

impl Workspace {
    pub(super) fn request_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, id: u64, url_id: egui::Id) {
        let palette = design::colors(ctx);
        // Edited outside the list, then put back, so the rest of `self` stays usable.
        let Some(at) = self.library.requests.iter().position(|r| r.id == id) else { return };
        let mut request = std::mem::take(&mut self.library.requests[at]);
        let mut changed = false;
        let mut send = self.dialog.is_none() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
        let mut cancel = false;
        let mut acts = Vec::new();

        if self.library.show_curl {
            let room = ui.available_width();
            egui::SidePanel::right("api-curl")
                .resizable(true)
                .default_width((room * 0.34).clamp(220.0, 380.0))
                .width_range(200.0..=(room - 330.0).max(200.0))
                .frame(Frame::new().fill(palette.side).inner_margin(Margin { left: 12, right: 8, top: 12, bottom: 8 }))
                .show_inside(ui, |ui| self.code_panel(ui, &request));
        }
        egui::TopBottomPanel::top("api-address")
            .frame(Frame::new().fill(palette.canvas).inner_margin(Margin { left: 16, right: 16, top: 6, bottom: 8 }))
            .show_separator_line(false)
            .show_inside(ui, |ui| {
                self.breadcrumb(ui, &request, &mut acts);
                let waiting = self.exchanges.get(&id).is_some_and(|e| e.pending.is_some());
                let (edited, enter, clicked) = self.address(ui, &mut request, url_id, waiting);
                changed |= edited;
                send |= enter || clicked && !waiting;
                cancel = clicked && waiting;
            });
        // Split by hand: a resizable panel would grow with its content.
        let area = ui.available_rect_before_wrap();
        let height = (area.height() * (1.0 - self.split)).clamp(110.0, (area.height() - 130.0).max(110.0));
        let edge = area.bottom() - height;
        let grip = egui::Rect::from_x_y_ranges(area.x_range(), edge - 4.0..=edge + 4.0);
        egui::TopBottomPanel::bottom("api-response")
            .exact_height(height)
            .frame(Frame::new().fill(palette.canvas).inner_margin(Margin { left: 16, right: 16, top: 8, bottom: 10 }))
            .show_inside(ui, |ui| {
                let retry = self.response(ui, id);
                if retry {
                    request.insecure = true;
                    changed = true;
                    send = true;
                }
            });
        egui::CentralPanel::default()
            .frame(Frame::new().fill(palette.canvas).inner_margin(Margin { left: 16, right: 16, top: 0, bottom: 8 }))
            .show_inside(ui, |ui| changed |= self.editor(ui, &mut request, &mut acts));
        // Last, so it wins over the text boxes on both sides.
        let drag = ui.interact(grip, egui::Id::new("api-split"), Sense::drag()).on_hover_and_drag_cursor(egui::CursorIcon::ResizeVertical);
        if drag.hovered() || drag.dragged() {
            ui.painter().hline(area.x_range(), edge, Stroke::new(2.0_f32, palette.accent.gamma_multiply(0.7)));
        }
        if let Some(pointer) = drag.interact_pointer_pos().filter(|_| drag.dragged()) {
            self.split = ((pointer.y - area.top()) / area.height().max(1.0)).clamp(0.15, 0.85);
        }

        if let Some(slot) = self.library.requests.get_mut(at) {
            *slot = request;
        }
        if changed {
            self.touch();
        }
        for act in acts {
            self.act(act, ctx);
        }
        if cancel {
            if let Some(exchange) = self.exchanges.get_mut(&id) {
                // The worker finishes on its own; its answer is dropped.
                exchange.pending = None;
            }
        } else if send {
            self.send(id, ctx);
        }
    }

    fn breadcrumb(&self, ui: &mut egui::Ui, request: &Request, acts: &mut Vec<Act>) {
        let palette = design::colors(ui.ctx());
        ui.horizontal(|ui| {
            ui.set_height(28.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let shown = self.library.show_curl;
                let text = design::medium("</> Code", 12.5).color(if shown { palette.accent } else { palette.muted });
                let mut button = egui::Button::new(text).min_size(vec2(0.0, 26.0)).frame_when_inactive(shown);
                if shown {
                    button = button.fill(palette.accent_soft).stroke(Stroke::NONE);
                }
                if ui.add(button).on_hover_text("Request này dưới dạng cURL, Python hoặc JavaScript").clicked() {
                    acts.push(Act::ShowCode);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let trail = self.library.trail(request.folder);
                    let path = trail.iter().map(|name| format!("{name}  ›  ")).collect::<String>();
                    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
                    let mid = rect.left_center() + vec2(2.0, 0.0);
                    let mut x = 0.0;
                    if !path.is_empty() {
                        x = super::paint_text(ui, mid, &path, design::font(13.0), palette.faint, rect.width() * 0.6);
                    }
                    let used = super::paint_text(ui, mid + vec2(x, 0.0), &request.title(), design::medium_font(13.0), palette.ink, rect.width() - x - 26.0);
                    if response.hovered() {
                        let at = egui::Rect::from_center_size(mid + vec2(x + used + 14.0, 0.0), vec2(13.0, 13.0));
                        design::paint_icon(ui.painter(), at, Icon::Edit, palette.muted);
                    }
                    if response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Bấm để đổi tên").clicked() {
                        acts.push(Act::Rename(Item::Request(request.id)));
                    }
                });
            });
        });
    }

    /// (edited, enter pressed, button clicked)
    fn address(&mut self, ui: &mut egui::Ui, request: &mut Request, url_id: egui::Id, waiting: bool) -> (bool, bool, bool) {
        let palette = design::colors(ui.ctx());
        let mut edited = false;
        let mut enter = false;
        let mut clicked = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let width = ui.available_width() - 100.0;
            let focused = ui.memory(|m| m.has_focus(url_id));
            Frame::new()
                .fill(palette.card)
                .stroke(Stroke::new(1.0_f32, if focused { palette.accent } else { palette.border_strong }))
                .corner_radius(10)
                .show(ui, |ui| {
                    ui.set_width(width);
                    ui.set_height(38.0);
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.horizontal_centered(|ui| {
                        let color = method_color(ui.ctx(), &request.method);
                        let (rect, response) = ui.allocate_exact_size(vec2(98.0, 36.0), Sense::click());
                        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, &request.method));
                        super::paint_text(ui, rect.left_center() + vec2(14.0, 0.0), &request.method, design::bold_font(13.0), color, 62.0);
                        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                        let c = pos2(response.rect.right() - 13.0, response.rect.center().y);
                        ui.painter().line(vec![c + vec2(-3.5, -1.8), c + vec2(0.0, 1.8), c + vec2(3.5, -1.8)], Stroke::new(1.4_f32, palette.muted));
                        egui::Popup::menu(&response).width(130.0).show(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for method in model::METHODS {
                                let text = RichText::new(method).font(design::bold_font(12.5)).color(method_color(ui.ctx(), method));
                                let choice = egui::Button::new(text).selected(request.method == method).frame_when_inactive(false);
                                if ui.add_sized(vec2(ui.available_width(), 28.0), choice).clicked() {
                                    request.method = method.into();
                                    edited = true;
                                    ui.close();
                                }
                            }
                        });
                        let (line, _) = ui.allocate_exact_size(vec2(1.0, 20.0), Sense::hover());
                        ui.painter().vline(line.center().x, line.y_range(), Stroke::new(1.0_f32, palette.border));
                        let vars = &self.library.active_vars();
                        let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, _: f32| {
                            let job = url_job(text.as_str(), vars, ui.ctx());
                            ui.fonts(|f| f.layout_job(job))
                        };
                        let edit = ui.add(
                            egui::TextEdit::singleline(&mut request.url)
                                .id(url_id)
                                .frame(false)
                                .font(FontId::monospace(13.5))
                                .hint_text(RichText::new("Nhập URL hoặc dán lệnh cURL").font(design::font(13.5)).color(palette.faint))
                                .margin(Margin::symmetric(11, 9))
                                .desired_width(ui.available_width())
                                .layouter(&mut layouter),
                        );
                        if std::mem::take(&mut self.focus_url) {
                            edit.request_focus();
                        }
                        if edit.changed() {
                            request.params_from_url();
                            edited = true;
                        }
                        enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if enter {
                            // Stay in the address bar, ready for the next try.
                            edit.request_focus();
                        }
                    });
                });
            let button = if waiting {
                design::secondary(design::medium("Dừng", 13.5))
            } else {
                design::primary(ui.ctx(), "Send")
            };
            clicked = ui.add_sized(vec2(ui.available_width(), 40.0), button).on_hover_text(if waiting { "Ngừng chờ phản hồi".into() } else { keys("Ctrl+Enter") }).clicked();
        });
        (edited, enter, clicked)
    }

    fn editor(&mut self, ui: &mut egui::Ui, request: &mut Request, acts: &mut Vec<Act>) -> bool {
        let live = |list: &[Pair]| list.iter().filter(|p| !p.off && !p.is_blank()).count();
        let dot = |on: bool| if on { DOT.to_owned() } else { String::new() };
        let settings = request.insecure || request.no_redirect || request.no_cookies || request.timeout != 60;
        let tests = request.checks.iter().filter(|c| !c.off).count() + live(&request.captures);
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let tabs = [
                (Section::Docs, "Docs", dot(!request.docs.trim().is_empty())),
                (Section::Params, "Params", count(live(&request.params))),
                (Section::Auth, "Authorization", dot(request.auth.kind != AuthKind::None)),
                (Section::Headers, "Headers", count(live(&request.headers))),
                (Section::Body, "Body", dot(request.body.kind != BodyKind::None)),
                (Section::Tests, "Tests", count(tests)),
                (Section::Settings, "Settings", dot(settings)),
            ];
            if let Some(section) = section_tabs(ui, &tabs, self.section) {
                self.section = section;
            }
            let cookies = at_right(ui, 74.0, |ui| ui.add(design::quiet("Cookies")));
            if cookies.on_hover_text("Cookie đang lưu của mọi máy chủ").clicked() {
                acts.push(Act::Cookies);
            }
        });
        if self.section == Section::Body {
            return self.body(ui, request);
        }
        let id = request.id;
        egui::ScrollArea::vertical()
            .id_salt(("api-editor", id, self.section as u8))
            .auto_shrink([false, false])
            .show(ui, |ui| match self.section {
                Section::Params => {
                    let changed = table::pairs(ui, &format!("params-{id}"), &mut request.params, ["Key", "Value"], ["Key", "Value"], true);
                    if changed {
                        request.params_to_url();
                    }
                    changed
                }
                Section::Headers => {
                    let changed = table::pairs(ui, &format!("headers-{id}"), &mut request.headers, ["Key", "Value"], ["Key", "Value"], true);
                    self.automatic_headers(ui, request);
                    changed
                }
                Section::Auth => auth(ui, request),
                Section::Docs => ui
                    .add(
                        egui::TextEdit::multiline(&mut request.docs)
                            .id(egui::Id::new(("api-docs", id)))
                            .hint_text("Ghi chú về API này: dùng để làm gì, tham số nào bắt buộc…")
                            .margin(Margin::same(12))
                            .desired_rows(8)
                            .desired_width(f32::INFINITY),
                    )
                    .changed(),
                Section::Tests => tests_view(ui, request),
                _ => settings_view(ui, request),
            })
            .inner
    }

    /// What is added on top of the table when sending.
    fn automatic_headers(&self, ui: &mut egui::Ui, request: &Request) {
        let palette = design::colors(ui.ctx());
        let mut rows: Vec<(&str, String)> = Vec::new();
        if request.auth.kind != AuthKind::None && !request.auth.in_query {
            let name = if request.auth.kind == AuthKind::Header { request.auth.key.as_str() } else { "Authorization" };
            rows.push((name, "lấy từ mục Authorization".into()));
        }
        if let Some(mime) = model::automatic_type(&request.body) {
            rows.push(("Content-Type", mime.into()));
        }
        if !request.no_cookies {
            let url = url::Url::parse(&model::expand(request.url.trim(), &self.library.active_vars())).ok();
            let sent = url.map(|url| cookies::header(Vec::new(), &self.library.cookies, &url)).unwrap_or_default();
            if !sent.is_empty() {
                rows.push(("Cookie", String::from_utf8_lossy(&sent).into_owned()));
            }
        }
        rows.push(("User-Agent", concat!("MapAI/", env!("CARGO_PKG_VERSION")).into()));
        rows.push(("Accept", "*/*".into()));
        rows.push(("Accept-Encoding", "gzip, deflate".into()));
        rows.retain(|(name, _)| *name == "Cookie" || *name == "Accept-Encoding" || request.header(name).is_none());
        ui.add_space(4.0);
        ui.label(design::caption("Tự thêm khi gửi"));
        ui.spacing_mut().item_spacing.y = 0.0;
        for (name, value) in rows {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
            let font = FontId::monospace(12.0);
            super::paint_text(ui, rect.left_center() + vec2(43.0, 0.0), name, font.clone(), palette.faint, 150.0);
            super::paint_text(ui, rect.left_center() + vec2(200.0, 0.0), &value, font, palette.faint, rect.width() - 210.0);
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, request: &mut Request) -> bool {
        let ctx = ui.ctx().clone();
        let palette = design::colors(&ctx);
        let mut changed = false;
        let mut format = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 2.0);
            for (kind, label) in [
                (BodyKind::None, "none"),
                (BodyKind::Multipart, "form-data"),
                (BodyKind::Form, "x-www-form-urlencoded"),
                (BodyKind::Raw, "raw"),
                (BodyKind::File, "binary"),
                (BodyKind::Graphql, "GraphQL"),
            ] {
                if radio(ui, request.body.kind == kind, label) {
                    request.body.kind = kind;
                    // A body on GET is almost always a forgotten method.
                    if kind != BodyKind::None && request.method == "GET" {
                        request.method = "POST".into();
                    }
                    changed = true;
                }
            }
            if request.body.kind == BodyKind::Raw {
                let label = RichText::new(format!("{}  ▾", request.body.lang.label())).size(13.0).color(palette.accent);
                let button = ui.add(egui::Button::new(label).frame_when_inactive(false).min_size(vec2(0.0, 28.0)));
                egui::Popup::menu(&button).width(120.0).show(|ui| {
                    for lang in [Lang::Text, Lang::Javascript, Lang::Json, Lang::Html, Lang::Xml] {
                        if ui.add(design::quiet(lang.label()).selected(lang == request.body.lang)).clicked() {
                            request.body.lang = lang;
                            changed = true;
                            ui.close();
                        }
                    }
                });
            }
            if request.body.kind == BodyKind::Raw && request.body.lang == Lang::Json || request.body.kind == BodyKind::Graphql {
                let label = RichText::new("Beautify").size(13.0).color(palette.accent);
                let button = egui::Button::new(label).frame_when_inactive(false).min_size(vec2(0.0, 28.0));
                format = at_right(ui, 78.0, |ui| ui.add(button))
                    .on_hover_text("Căn lề lại JSON, giữ nguyên nội dung")
                    .clicked();
            }
        });
        let id = request.id;
        let sheet = || Frame::new().fill(palette.card).stroke(Stroke::new(1.0_f32, palette.border)).corner_radius(8).inner_margin(Margin::same(1));
        if format {
            let text = if request.body.kind == BodyKind::Graphql { &mut request.body.variables } else { &mut request.body.text };
            if !text.trim().is_empty() {
                match json::beautify(text) {
                    Ok(pretty) => {
                        *text = pretty;
                        changed = true;
                    }
                    Err(e) => self.tell(Feedback::Error, e),
                }
            }
        }
        match request.body.kind {
            BodyKind::None => {
                ui.vertical_centered(|ui| {
                    ui.add_space((ui.available_height() * 0.4 - 10.0).max(6.0));
                    ui.label(design::note("Request này không gửi body."));
                });
            }
            BodyKind::Raw => {
                let hint = if request.body.lang == Lang::Json { "{ \"ten\": \"giá trị\" }" } else { "Nội dung gửi đi" };
                let lang = request.body.lang;
                sheet().show(ui, |ui| {
                    let edit = egui::Id::new(("api-body", id));
                    changed |= code::show(ui, edit, &mut request.body.text, lang, &mut self.body_cache, hint, Marks::default()).changed();
                });
            }
            BodyKind::Graphql => {
                let size = ui.available_size();
                let left = ((size.x - 8.0) * 0.6).max(80.0);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (part, width) in [left, (size.x - left - 8.0).max(80.0)].into_iter().enumerate() {
                        ui.allocate_ui_with_layout(vec2(width, size.y), Layout::top_down(Align::Min), |ui| {
                            ui.set_width(width);
                            ui.label(design::caption(if part == 0 { "Query" } else { "Variables (JSON)" }));
                            sheet().show(ui, |ui| {
                                let edit = egui::Id::new(("api-graphql", id, part));
                                let (text, lang, cache, hint) = if part == 0 {
                                    (&mut request.body.query, Lang::Text, &mut self.body_cache, "query { … }")
                                } else {
                                    (&mut request.body.variables, Lang::Json, &mut self.variables_cache, "{ }")
                                };
                                changed |= code::show(ui, edit, text, lang, cache, hint, Marks::default()).changed();
                            });
                        });
                    }
                });
            }
            BodyKind::Form => {
                egui::ScrollArea::vertical().id_salt(("api-form", id)).auto_shrink([false, false]).show(ui, |ui| {
                    changed |= table::pairs(ui, &format!("form-{id}"), &mut request.body.form, ["Key", "Value"], ["Key", "Value"], true);
                });
            }
            BodyKind::Multipart => {
                let mut pick = None;
                egui::ScrollArea::vertical().id_salt(("api-multipart", id)).auto_shrink([false, false]).show(ui, |ui| {
                    changed |= table::fields(ui, id, &mut request.body.fields, &mut pick);
                });
                if let Some(index) = pick {
                    self.pick(Target::Field(id, index), &ctx);
                }
            }
            BodyKind::File => {
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 120.0).max(120.0);
                    changed |= input(ui, egui::Id::new(("api-file", id)), &mut request.body.file, "Đường dẫn tệp", width, true).changed();
                    if ui.add(design::secondary("Chọn tệp")).clicked() {
                        self.pick(Target::Body(id), &ctx);
                    }
                });
            }
        }
        changed
    }

    fn code_panel(&mut self, ui: &mut egui::Ui, request: &Request) {
        let palette = design::colors(ui.ctx());
        // Regenerated only after an edit.
        let fresh = matches!(&self.snippet, Some((id, revision, kind, _)) if (*id, *revision, *kind) == (request.id, self.revision, self.code));
        if !fresh {
            let text = model::prepare(request, &self.library.active_vars()).map(|p| snippet::write(&p, self.code));
            self.snippet = Some((request.id, self.revision, self.code, text));
        }
        ui.horizontal(|ui| {
            ui.set_min_height(36.0);
            let button = ui.add(egui::Button::new(design::medium(format!("{}  ▾", self.code.label()), 13.0)).min_size(vec2(0.0, 28.0)));
            egui::Popup::menu(&button).width(170.0).show(|ui| {
                for kind in snippet::Kind::ALL {
                    if ui.add(design::quiet(kind.label()).selected(kind == self.code)).clicked() {
                        self.code = kind;
                        ui.close();
                    }
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let text = self.snippet.as_ref().and_then(|c| c.3.as_ref().ok()).cloned();
                if design::icon_button(ui, Icon::Copy, "Copy code", text.is_some()).clicked() {
                    if let Some(text) = text {
                        ui.ctx().copy_text(text);
                        self.tell(Feedback::Success, "Đã copy code.");
                    }
                }
            });
        });
        ui.add_space(4.0);
        match self.snippet.as_ref().map(|c| &c.3) {
            Some(Ok(text)) => {
                code::show(ui, egui::Id::new("api-code-text"), &mut text.as_str(), Lang::Text, &mut self.code_cache, "", Marks::default());
            }
            Some(Err(e)) => {
                ui.add(egui::Label::new(RichText::new(e).size(13.0).color(palette.muted)).wrap());
            }
            None => {}
        }
    }

    /// True when the user chose to send again without checking the certificate.
    fn response(&mut self, ui: &mut egui::Ui, id: u64) -> bool {
        let palette = design::colors(ui.ctx());
        let exchange = self.exchanges.entry(id).or_default();
        if let Some(pending) = &exchange.pending {
            let elapsed = pending.started.elapsed();
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.5 - 30.0).max(8.0));
                design::typing(ui);
                ui.label(design::note(format!("Đang chờ phản hồi · {}", duration(elapsed))));
            });
            return false;
        }
        let mut save = None;
        let mut copied = false;
        let retry = match &exchange.result {
            None => {
                ui.label(design::medium("Response", 13.5));
                ui.vertical_centered(|ui| {
                    ui.add_space((ui.available_height() * 0.5 - 34.0).max(8.0));
                    let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                    design::paint_icon(ui.painter(), rect, Icon::Send, palette.border_strong);
                    ui.label(design::note(keys("Bấm Send hoặc Ctrl+Enter để xem phản hồi.")));
                });
                false
            }
            Some(Err(failure)) => failed(ui, failure),
            Some(Ok(_)) => {
                (save, copied) = replied(ui, id, exchange);
                false
            }
        };
        if let Some(name) = save {
            self.pick_save("Lưu phản hồi", &name, move || Target::Save(id), &ui.ctx().clone());
        }
        if copied {
            self.tell(Feedback::Success, "Đã copy phản hồi.");
        }
        retry
    }
}

/// Puts something at the right end of the current line of a wrapping row, or on
/// the next line when there is no room.
fn at_right<R>(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let layout = Layout::right_to_left(Align::Center);
    let area = ui.max_rect();
    // Sits exactly where the neighbours on this line do.
    let line = ui.allocate_exact_size(vec2(0.0, 28.0), Sense::hover()).0;
    if area.right() - ui.cursor().left() < width {
        return ui.allocate_ui_with_layout(vec2(width.min(area.width()), 28.0), layout, add).inner;
    }
    let rect = egui::Rect::from_x_y_ranges(area.right() - width..=area.right(), line.y_range());
    add(&mut ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout)))
}

fn auth(ui: &mut egui::Ui, request: &mut Request) -> bool {
    let id = request.id;
    let auth = &mut request.auth;
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        for (kind, label) in [
            (AuthKind::None, "No Auth"),
            (AuthKind::Bearer, "Bearer Token"),
            (AuthKind::Basic, "Basic Auth"),
            (AuthKind::Header, "API Key"),
        ] {
            if radio(ui, auth.kind == kind, label) {
                auth.kind = kind;
                changed = true;
            }
        }
    });
    ui.add_space(4.0);
    let width = ui.available_width().min(560.0);
    let mut field = |ui: &mut egui::Ui, name: &str, text: &mut String, hint: &str| {
        ui.label(design::caption(name));
        changed |= input(ui, egui::Id::new(("api-auth", id, name)), text, hint, width, true).changed();
    };
    match auth.kind {
        AuthKind::None => {
            ui.label(design::note("Request này không tự thêm thông tin xác thực."));
        }
        AuthKind::Bearer => field(ui, "Token", &mut auth.token, "eyJhbGciOi… hoặc {{token}}"),
        AuthKind::Basic => {
            field(ui, "Tài khoản", &mut auth.user, "");
            field(ui, "Mật khẩu", &mut auth.password, "");
        }
        AuthKind::Header => {
            field(ui, "Key", &mut auth.key, "X-API-Key");
            field(ui, "Value", &mut auth.value, "");
            ui.label(design::caption("Gửi trong"));
            ui.horizontal(|ui| {
                for (in_query, label) in [(false, "Header"), (true, "Query Params")] {
                    if radio(ui, auth.in_query == in_query, label) {
                        auth.in_query = in_query;
                        changed = true;
                    }
                }
            });
        }
    }
    changed
}

fn tests_view(ui: &mut egui::Ui, request: &mut Request) -> bool {
    ui.label(design::medium("Kiểm tra phản hồi", 13.0));
    let mut changed = table::checks(ui, request.id, &mut request.checks);
    ui.add_space(8.0);
    ui.label(design::medium("Lưu giá trị vào biến", 13.0));
    ui.label(design::caption("Sau mỗi lần gọi thành công, lấy giá trị trong JSON trả về để dùng cho request khác, ví dụ {{token}}."));
    let salt = format!("captures-{}", request.id);
    changed |= table::pairs(ui, &salt, &mut request.captures, ["Tên biến", "Vị trí trong JSON"], ["token", "data.access_token"], false);
    changed
}

fn settings_view(ui: &mut egui::Ui, request: &mut Request) -> bool {
    let mut changed = false;
    let mut follow = !request.no_redirect;
    if design::checkbox(ui, &mut follow, "Tự đi theo chuyển hướng (3xx)").changed() {
        request.no_redirect = !follow;
        changed = true;
    }
    changed |= design::checkbox(ui, &mut request.insecure, "Bỏ qua kiểm tra chứng chỉ SSL")
        .on_hover_text("Chỉ dùng cho máy chủ nội bộ có chứng chỉ tự ký")
        .changed();
    let mut cookies = !request.no_cookies;
    if design::checkbox(ui, &mut cookies, "Tự lưu và gửi cookie").changed() {
        request.no_cookies = !cookies;
        changed = true;
    }
    ui.horizontal(|ui| {
        ui.label("Chờ tối đa");
        changed |= ui.add(egui::DragValue::new(&mut request.timeout).range(1..=3600).suffix(" giây")).changed();
    });
    changed
}

fn failed(ui: &mut egui::Ui, failure: &Failure) -> bool {
    ui.horizontal(|ui| {
        pill(ui, "Không gửi được", status_color(ui.ctx(), 500));
        ui.label(design::note(duration(failure.elapsed)));
    });
    ui.add_space(4.0);
    ui.add(egui::Label::new(RichText::new(&failure.text).size(13.5)).wrap());
    failure.certificate && {
        ui.add_space(4.0);
        ui.add(design::secondary("Bỏ qua SSL và gửi lại")).on_hover_text("Chỉ dùng khi bạn tin máy chủ này").clicked()
    }
}

fn pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), design::medium_font(12.5), color);
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(16.0, 9.0), Sense::hover());
    ui.painter().rect_filled(rect, 7, color.gamma_multiply(0.14));
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
}

fn file_name(reply: &Reply) -> String {
    let header = |name: &str| reply.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
    let given = header("content-disposition")
        .and_then(|v| v.split("filename=").nth(1))
        .map(|v| v.split(';').next().unwrap_or(v).trim().trim_matches('"'))
        .map(|v| v.chars().filter(|c| !r#"\/:*?"<>|"#.contains(*c) && !c.is_control()).collect::<String>())
        .filter(|v| !v.is_empty());
    let kind = header("content-type").unwrap_or_default().to_ascii_lowercase();
    given.unwrap_or_else(|| {
        let extension = match () {
            _ if reply.pretty.is_some() => "json",
            _ if kind.contains("html") => "html",
            _ if kind.contains("xml") => "xml",
            _ if kind.contains("csv") => "csv",
            _ if kind.contains("pdf") => "pdf",
            _ if kind.contains("png") => "png",
            _ if kind.contains("jpeg") => "jpg",
            _ if kind.contains("zip") => "zip",
            _ if kind.contains("spreadsheetml") => "xlsx",
            _ if reply.text.is_some() => "txt",
            _ => "bin",
        };
        format!("phan-hoi.{extension}")
    })
}

/// (file name to save as, copied)
fn replied(ui: &mut egui::Ui, id: u64, exchange: &mut Exchange) -> (Option<String>, bool) {
    let palette = design::colors(ui.ctx());
    let Exchange { result: Some(Ok(reply)), raw, tab, outcomes, find, cache, lines, .. } = exchange else { return (None, false) };
    let mut save = None;
    let mut copied = false;
    let text = if *raw { reply.text.as_deref() } else { reply.pretty.as_deref().or(reply.text.as_deref()) };
    let searchable = text.is_some_and(|t| !t.is_empty()) && *tab == ReplyTab::Body;
    if searchable && ui.memory(|m| m.focused().is_none_or(|f| f == egui::Id::new(("api-reply", id))))
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
    {
        find.get_or_insert_default().focus = true;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let passed = outcomes.iter().filter(|o| o.ok).count();
        let tests = if outcomes.is_empty() { String::new() } else { format!("{passed}/{}", outcomes.len()) };
        let tabs = [
            (ReplyTab::Body, "Body", String::new()),
            (ReplyTab::Cookies, "Cookies", count(reply.cookies.len())),
            (ReplyTab::Headers, "Headers", count(reply.headers.len())),
            (ReplyTab::Tests, "Test Results", tests),
        ];
        if let Some(choice) = section_tabs(ui, &tabs, *tab) {
            *tab = choice;
        }
        ui.spacing_mut().item_spacing.x = 8.0;
        at_right(ui, 290.0, |ui| {
            if design::icon_button(ui, Icon::Download, "Lưu phản hồi ra tệp", !reply.body.is_empty()).clicked() {
                save = Some(file_name(reply));
            }
            let note = ui.label(design::note(size(reply.body.len())));
            if reply.wire != reply.body.len() {
                note.on_hover_text(format!("Đã nén khi truyền: {}", size(reply.wire)));
            }
            ui.label(design::note(duration(reply.total))).on_hover_text(format!("Byte đầu tiên sau {}", duration(reply.first_byte)));
            pill(ui, format!("{} {}", reply.status, reply.reason).trim(), status_color(ui.ctx(), reply.status));
        });
    });
    if matches!(tab, ReplyTab::Body | ReplyTab::Headers) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if *tab == ReplyTab::Body && reply.pretty.is_some() {
                if let Some(choice) = section_tabs(ui, &[(false, "Pretty", String::new()), (true, "Raw", String::new())], *raw) {
                    *raw = choice;
                }
            }
            if *tab == ReplyTab::Body {
                ui.label(design::caption(reply.lang.label()));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if *tab == ReplyTab::Headers {
                    if design::icon_button(ui, Icon::Copy, "Copy headers", true).clicked() {
                        ui.ctx().copy_text(reply.headers.iter().map(|(k, v)| format!("{k}: {v}\n")).collect());
                        copied = true;
                    }
                    return;
                }
                if design::icon_button(ui, Icon::Copy, "Copy nội dung", searchable).clicked() {
                    ui.ctx().copy_text(text.unwrap_or_default().to_owned());
                    copied = true;
                }
                if design::icon_button(ui, Icon::Search, &keys("Tìm trong phản hồi · Ctrl+F"), searchable).clicked() {
                    *find = if find.is_some() { None } else { Some(Find { focus: true, ..Default::default() }) };
                }
            });
        });
    }
    let text = if *raw { reply.text.as_deref() } else { reply.pretty.as_deref().or(reply.text.as_deref()) };
    if let Some(cut) = &reply.cut {
        ui.label(RichText::new(format!("Phản hồi chưa đầy đủ. {cut}")).size(12.5).color(palette.warning));
    }
    if let Some(url) = &reply.final_url {
        ui.add(egui::Label::new(design::caption(format!("Đã chuyển hướng tới {url}"))).truncate());
    }
    match tab {
        ReplyTab::Tests => {
            test_results(ui, id, outcomes);
            return (save, copied);
        }
        ReplyTab::Cookies => {
            cookie_list(ui, id, reply);
            return (save, copied);
        }
        _ => {}
    }
    if *tab == ReplyTab::Headers {
        egui::ScrollArea::vertical().id_salt(("api-reply-headers", id)).auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new(("api-reply-grid", id)).num_columns(2).spacing(vec2(18.0, 6.0)).show(ui, |ui| {
                for (key, value) in &reply.headers {
                    ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                        ui.label(RichText::new(key).font(FontId::monospace(12.5)).color(palette.muted));
                    });
                    ui.add(egui::Label::new(RichText::new(value).font(FontId::monospace(12.5))).wrap());
                    ui.end_row();
                }
            });
        });
        return (save, copied);
    }
    let Some(text) = text else {
        ui.add_space(6.0);
        ui.label(design::note(format!("Dữ liệu nhị phân, {}. Bấm nút tải xuống để lưu ra tệp.", size(reply.body.len()))));
        return (save, copied);
    };
    if text.is_empty() {
        ui.add_space(6.0);
        ui.label(design::note("Máy chủ không trả về nội dung."));
        return (save, copied);
    }
    if find.as_mut().is_some_and(|find| find_bar(ui, id, find, text, *raw)) {
        *find = None;
    }
    let marks = find.as_mut().map_or(Marks::default(), |find| Marks {
        jump: std::mem::take(&mut find.jump),
        current: find.at,
        ranges: &find.matches,
    });
    Frame::new().fill(palette.card).stroke(Stroke::new(1.0_f32, palette.border)).corner_radius(9).inner_margin(Margin::same(1)).show(ui, |ui| {
        if text.len() > code::LARGE {
            if lines.as_ref().is_none_or(|(kind, _)| kind != raw) {
                *lines = Some((*raw, code::line_starts(text)));
            }
            if let Some((_, starts)) = lines {
                code::lines(ui, egui::Id::new(("api-reply-lines", id)), text, starts, reply.lang, marks);
            }
        } else {
            code::show(ui, egui::Id::new(("api-reply", id)), &mut &*text, reply.lang, cache, "", marks);
        }
    });
    (save, copied)
}

fn test_results(ui: &mut egui::Ui, id: u64, outcomes: &[Outcome]) {
    let palette = design::colors(ui.ctx());
    if outcomes.is_empty() {
        ui.add_space(6.0);
        ui.label(design::note("Chưa có kiểm tra nào. Thêm trong mục Tests của request rồi gửi lại."));
        return;
    }
    egui::ScrollArea::vertical().id_salt(("api-outcomes", id)).auto_shrink([false, false]).show(ui, |ui| {
        for outcome in outcomes {
            ui.horizontal(|ui| {
                let (label, color) = if outcome.ok { ("PASS", palette.success) } else { ("FAIL", status_color(ui.ctx(), 500)) };
                pill(ui, label, color);
                ui.add(egui::Label::new(RichText::new(&outcome.text).size(13.0)).wrap());
            });
        }
    });
}

fn cookie_list(ui: &mut egui::Ui, id: u64, reply: &Reply) {
    let palette = design::colors(ui.ctx());
    if reply.cookies.is_empty() {
        ui.add_space(6.0);
        ui.label(design::note("Máy chủ không gửi cookie nào trong lần gọi này."));
        return;
    }
    egui::ScrollArea::both().id_salt(("api-reply-cookies", id)).auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new(("api-cookie-grid", id)).num_columns(4).spacing(vec2(20.0, 6.0)).show(ui, |ui| {
            for head in ["Name", "Value", "Domain", "Path"] {
                ui.label(design::medium(head, 12.0).color(palette.muted));
            }
            ui.end_row();
            for cookie in &reply.cookies {
                for text in [&cookie.name, &cookie.value, &cookie.domain, &cookie.path] {
                    ui.label(RichText::new(text).font(FontId::monospace(12.5)));
                }
                ui.end_row();
            }
        });
    });
}

/// True when the bar should close.
fn find_bar(ui: &mut egui::Ui, id: u64, find: &mut Find, text: &str, raw: bool) -> bool {
    let palette = design::colors(ui.ctx());
    let mut close = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let field = egui::Id::new(("api-find", id));
        if ui.memory(|m| m.has_focus(field)) && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            close = true;
        }
        let edit = input(ui, field, &mut find.query, "Tìm trong phản hồi", 230.0, true);
        if std::mem::take(&mut find.focus) {
            edit.request_focus();
        }
        if find.done.as_ref().is_none_or(|(query, kind)| *query != find.query || *kind != raw) {
            find.matches = crate::db::editor::find_all(text, &find.query, 5000);
            find.done = Some((find.query.clone(), raw));
            find.at = 0;
            find.jump = !find.matches.is_empty();
        }
        let total = find.matches.len();
        let mut step = 0;
        if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            step = if ui.input(|i| i.modifiers.shift) { total.max(1) - 1 } else { 1 };
            edit.request_focus();
        }
        if design::icon_button(ui, Icon::Back, "Kết quả trước · Shift+Enter", total > 0).clicked() {
            step = total - 1;
        }
        if design::icon_button(ui, Icon::Forward, "Kết quả sau · Enter", total > 0).clicked() {
            step = 1;
        }
        if step > 0 && total > 0 {
            find.at = (find.at + step) % total;
            find.jump = true;
        }
        let label = match total {
            _ if find.query.is_empty() => String::new(),
            0 => "Không thấy".into(),
            _ => format!("{}/{}{}", find.at + 1, total, if total == 5000 { "+" } else { "" }),
        };
        let (rect, _) = ui.allocate_exact_size(vec2(76.0, 28.0), Sense::hover());
        ui.painter().text(rect.left_center() + vec2(4.0, 0.0), Align2::LEFT_CENTER, label, design::font(12.5), palette.muted);
        close |= design::icon_button(ui, Icon::Close, "Đóng · Esc", true).clicked();
    });
    close
}
