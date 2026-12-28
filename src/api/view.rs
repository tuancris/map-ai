//! The open request: address bar, parameters / headers / body editors, the
//! response below and the cURL panel on the right.

use super::{
    code::{self, Marks},
    curl::Shell,
    http::{Failure, Reply},
    json, keys, method_color,
    model::{self, AuthKind, BodyKind, Field, Lang, Pair, Request},
    status_color, Exchange, Find, Section, Target, Workspace,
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

/// Small on/off box in front of a table row.
fn toggle(ui: &mut egui::Ui, off: &mut bool, visible: bool) -> bool {
    if !visible {
        ui.allocate_exact_size(vec2(22.0, 24.0), Sense::hover());
        return false;
    }
    let mut on = !*off;
    let changed = design::checkbox(ui, &mut on, "").on_hover_text("Bật hoặc tắt dòng này").changed();
    *off = !on;
    changed
}

/// Key / value table with an always-empty last row for adding. True when edited.
pub fn pairs(ui: &mut egui::Ui, salt: &str, list: &mut Vec<Pair>, key_hint: &str, value_hint: &str) -> bool {
    let mut changed = false;
    let mut remove = None;
    let base = ui.id().with(salt);
    let count = list.len();
    let mut extra = Pair::default();
    ui.spacing_mut().item_spacing.y = 5.0;
    for index in 0..=count {
        let last = index == count;
        let pair = if last { &mut extra } else { &mut list[index] };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            changed |= toggle(ui, &mut pair.off, !last);
            let room = (ui.available_width() - 28.0 - 12.0).max(160.0);
            let on = !pair.off;
            changed |= input(ui, base.with((index, 0)), &mut pair.key, key_hint, room * 0.36, on).changed();
            changed |= input(ui, base.with((index, 1)), &mut pair.value, value_hint, room * 0.64, on).changed();
            if !last && design::icon_button(ui, Icon::Close, "Xoá dòng", true).clicked() {
                remove = Some(index);
            }
        });
    }
    if !extra.is_blank() {
        list.push(extra);
    }
    if let Some(index) = remove {
        list.remove(index);
        changed = true;
    }
    changed
}

/// Underlined section tabs. Returns the one clicked.
fn section_tabs<T: Copy + PartialEq>(ui: &mut egui::Ui, options: &[(T, &str, String)], selected: T) -> Option<T> {
    let palette = design::colors(ui.ctx());
    let mut clicked = None;
    ui.spacing_mut().item_spacing.x = 2.0;
    for (value, label, badge) in options {
        let active = *value == selected;
        let color = if active { palette.ink } else { palette.muted };
        let font = if active { design::medium_font(13.0) } else { design::font(13.0) };
        let galley = ui.painter().layout_no_wrap((*label).to_owned(), font, color);
        let count = ui.painter().layout_no_wrap(badge.clone(), design::medium_font(11.0), palette.accent);
        let gap = if badge.is_empty() { 0.0 } else { 5.0 };
        let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + gap + count.size().x + 20.0, 30.0), Sense::click());
        response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, active, *label));
        if response.hovered() && !active {
            ui.painter().rect_filled(rect.shrink2(vec2(0.0, 2.0)), 7, palette.hover);
        }
        let x = rect.left() + 10.0;
        let width = galley.size().x;
        ui.painter().galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, color);
        ui.painter().galley(pos2(x + width + gap, rect.center().y - count.size().y / 2.0), count, palette.accent);
        if active {
            ui.painter().hline(x..=rect.right() - 10.0, rect.bottom() - 1.0, Stroke::new(2.0_f32, palette.accent));
        }
        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            clicked = Some(*value);
        }
    }
    clicked
}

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
        let known = model::variable(vars, name).is_some();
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

        if self.library.show_curl {
            let room = ui.available_width();
            egui::SidePanel::right("api-curl")
                .resizable(true)
                .default_width((room * 0.34).clamp(220.0, 380.0))
                .width_range(200.0..=(room - 330.0).max(200.0))
                .frame(Frame::new().fill(palette.side).inner_margin(Margin { left: 12, right: 8, top: 12, bottom: 8 }))
                .show_inside(ui, |ui| self.curl_panel(ui, &request));
        }
        egui::TopBottomPanel::top("api-address")
            .frame(Frame::new().fill(palette.canvas).inner_margin(Margin { left: 16, right: 16, top: 14, bottom: 8 }))
            .show_separator_line(false)
            .show_inside(ui, |ui| {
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
            .show_inside(ui, |ui| changed |= self.editor(ui, &mut request));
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
        if cancel {
            if let Some(exchange) = self.exchanges.get_mut(&id) {
                // The worker finishes on its own; its answer is dropped.
                exchange.pending = None;
            }
        } else if send {
            self.send(id, ctx);
        }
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
                        let vars = &self.library.vars;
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
                design::primary(ui.ctx(), "Gửi")
            };
            clicked = ui.add_sized(vec2(ui.available_width(), 40.0), button).on_hover_text(if waiting { "Ngừng chờ phản hồi".into() } else { keys("Ctrl+Enter") }).clicked();
        });
        (edited, enter, clicked)
    }

    fn editor(&mut self, ui: &mut egui::Ui, request: &mut Request) -> bool {
        let live = |list: &[Pair]| list.iter().filter(|p| !p.off && !p.is_blank()).count();
        let dot = |on: bool| if on { "•".to_owned() } else { String::new() };
        let options = request.insecure || request.no_redirect || request.timeout != 60;
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.horizontal(|ui| {
            let tabs = [
                (Section::Params, "Params", count(live(&request.params))),
                (Section::Auth, "Xác thực", dot(request.auth.kind != AuthKind::None)),
                (Section::Headers, "Headers", count(live(&request.headers))),
                (Section::Body, "Body", dot(request.body.kind != BodyKind::None)),
                (Section::Options, "Tuỳ chọn", dot(options)),
            ];
            if let Some(section) = section_tabs(ui, &tabs, self.section) {
                self.section = section;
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
                    let changed = pairs(ui, &format!("params-{id}"), &mut request.params, "tham số", "giá trị");
                    if changed {
                        request.params_to_url();
                    }
                    changed
                }
                Section::Headers => {
                    let changed = pairs(ui, &format!("headers-{id}"), &mut request.headers, "header", "giá trị");
                    if let Some(mime) = model::automatic_type(&request.body).filter(|_| request.header("content-type").is_none()) {
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            ui.add_space(28.0);
                            ui.label(design::caption(format!("Tự thêm khi gửi: Content-Type: {mime}")));
                        });
                    }
                    changed
                }
                Section::Auth => auth(ui, request),
                _ => options_view(ui, request),
            })
            .inner
    }

    fn body(&mut self, ui: &mut egui::Ui, request: &mut Request) -> bool {
        let ctx = ui.ctx().clone();
        let palette = design::colors(&ctx);
        let mut changed = false;
        let mut format = false;
        ui.horizontal_wrapped(|ui| {
            let kinds = [
                (BodyKind::None, "Không"),
                (BodyKind::Raw, "Raw"),
                (BodyKind::Form, "Form"),
                (BodyKind::Multipart, "Form + tệp"),
                (BodyKind::File, "Tệp"),
            ];
            if let Some(kind) = design::segmented(ui, &kinds, request.body.kind, true) {
                request.body.kind = kind;
                // A body on GET is almost always a forgotten method.
                if kind != BodyKind::None && request.method == "GET" {
                    request.method = "POST".into();
                }
                changed = true;
            }
            if request.body.kind == BodyKind::Raw {
                let mut lang = request.body.lang;
                let name = |lang: Lang| match lang {
                    Lang::Json => "JSON",
                    Lang::Xml => "XML",
                    Lang::Text => "Text",
                };
                egui::ComboBox::from_id_salt("api-lang").width(70.0).selected_text(name(lang)).show_ui(ui, |ui| {
                    for option in [Lang::Json, Lang::Xml, Lang::Text] {
                        ui.selectable_value(&mut lang, option, name(option));
                    }
                });
                if lang != request.body.lang {
                    request.body.lang = lang;
                    changed = true;
                }
                if lang == Lang::Json {
                    format = ui.add(design::quiet("Làm đẹp")).on_hover_text("Căn lề lại JSON, giữ nguyên nội dung").clicked();
                }
            }
        });
        let id = request.id;
        match request.body.kind {
            BodyKind::None => {
                ui.add_space(6.0);
                ui.label(design::note("Request này không gửi body."));
            }
            BodyKind::Raw => {
                if format {
                    match json::beautify(&request.body.text) {
                        Ok(text) => {
                            request.body.text = text;
                            changed = true;
                        }
                        Err(e) => self.tell(Feedback::Error, e),
                    }
                }
                let hint = if request.body.lang == Lang::Json { "{ \"ten\": \"giá trị\" }" } else { "Nội dung gửi đi" };
                let lang = request.body.lang;
                Frame::new().fill(palette.card).stroke(Stroke::new(1.0_f32, palette.border)).corner_radius(9).inner_margin(Margin::same(1)).show(ui, |ui| {
                    let edit = egui::Id::new(("api-body", id));
                    changed |= code::show(ui, edit, &mut request.body.text, lang, &mut self.body_cache, hint, Marks::default()).changed();
                });
            }
            BodyKind::Form => {
                egui::ScrollArea::vertical().id_salt(("api-form", id)).auto_shrink([false, false]).show(ui, |ui| {
                    changed |= pairs(ui, &format!("form-{id}"), &mut request.body.form, "tên", "giá trị");
                });
            }
            BodyKind::Multipart => {
                let mut pick = None;
                egui::ScrollArea::vertical().id_salt(("api-multipart", id)).auto_shrink([false, false]).show(ui, |ui| {
                    changed |= fields(ui, id, &mut request.body.fields, &mut pick);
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

    fn curl_panel(&mut self, ui: &mut egui::Ui, request: &Request) {
        let palette = design::colors(ui.ctx());
        // Regenerated only after an edit.
        let fresh = matches!(&self.curl, Some((id, revision, shell, _)) if (*id, *revision, *shell) == (request.id, self.revision, self.shell));
        if !fresh {
            let text = model::prepare(request, &self.library.vars).map(|p| super::curl::write(&p, self.shell));
            self.curl = Some((request.id, self.revision, self.shell, text));
        }
        ui.horizontal(|ui| {
            ui.set_min_height(42.0);
            ui.label(design::medium("cURL", 13.5));
            if let Some(shell) = design::segmented(ui, &[(Shell::Bash, "Bash"), (Shell::Cmd, "CMD")], self.shell, true) {
                self.shell = shell;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let text = self.curl.as_ref().and_then(|c| c.3.as_ref().ok()).cloned();
                if design::icon_button(ui, Icon::Copy, "Copy cURL", text.is_some()).clicked() {
                    if let Some(text) = text {
                        ui.ctx().copy_text(text);
                        self.tell(Feedback::Success, "Đã copy lệnh cURL.");
                    }
                }
            });
        });
        ui.add_space(4.0);
        match self.curl.as_ref().map(|c| &c.3) {
            Some(Ok(text)) => {
                code::show(ui, egui::Id::new("api-curl-text"), &mut text.as_str(), Lang::Text, &mut self.curl_cache, "", Marks::default());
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
                ui.vertical_centered(|ui| {
                    ui.add_space((ui.available_height() * 0.5 - 34.0).max(8.0));
                    let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                    design::paint_icon(ui.painter(), rect, Icon::Send, palette.border_strong);
                    ui.label(design::note(keys("Bấm Gửi hoặc Ctrl+Enter để xem phản hồi.")));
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
            self.pick_save(id, &name, &ui.ctx().clone());
        }
        if copied {
            self.tell(Feedback::Success, "Đã copy phản hồi.");
        }
        retry
    }
}

fn auth(ui: &mut egui::Ui, request: &mut Request) -> bool {
    let id = request.id;
    let auth = &mut request.auth;
    let mut changed = false;
    let kinds = [
        (AuthKind::None, "Không"),
        (AuthKind::Bearer, "Bearer token"),
        (AuthKind::Basic, "Tài khoản / mật khẩu"),
        (AuthKind::Header, "API key"),
    ];
    if let Some(kind) = design::segmented(ui, &kinds, auth.kind, true) {
        auth.kind = kind;
        changed = true;
    }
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
            field(ui, "Tên header", &mut auth.key, "X-API-Key");
            field(ui, "Giá trị", &mut auth.value, "");
        }
    }
    changed
}

fn options_view(ui: &mut egui::Ui, request: &mut Request) -> bool {
    let mut changed = false;
    let mut follow = !request.no_redirect;
    if design::checkbox(ui, &mut follow, "Tự đi theo chuyển hướng (3xx)").changed() {
        request.no_redirect = !follow;
        changed = true;
    }
    changed |= design::checkbox(ui, &mut request.insecure, "Bỏ qua kiểm tra chứng chỉ SSL")
        .on_hover_text("Chỉ dùng cho máy chủ nội bộ có chứng chỉ tự ký")
        .changed();
    ui.horizontal(|ui| {
        ui.label("Chờ tối đa");
        changed |= ui.add(egui::DragValue::new(&mut request.timeout).range(1..=3600).suffix(" giây")).changed();
    });
    changed
}

fn fields(ui: &mut egui::Ui, id: u64, list: &mut Vec<Field>, pick: &mut Option<usize>) -> bool {
    let mut changed = false;
    let mut remove = None;
    let base = egui::Id::new(("api-field", id));
    let count = list.len();
    let mut extra = Field::default();
    ui.spacing_mut().item_spacing.y = 5.0;
    for index in 0..=count {
        let last = index == count;
        let field = if last { &mut extra } else { &mut list[index] };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            changed |= toggle(ui, &mut field.off, !last);
            let room = (ui.available_width() - 28.0 - 64.0 - 34.0 - 24.0).max(160.0);
            let on = !field.off;
            changed |= input(ui, base.with((index, 0)), &mut field.key, "tên", room * 0.36, on).changed();
            let label = RichText::new(if field.file { "Tệp" } else { "Chữ" }).size(12.5);
            if ui.add_sized(vec2(64.0, 30.0), egui::Button::new(label)).on_hover_text("Đổi giữa chữ và tệp").clicked() {
                field.file = !field.file;
                changed = true;
            }
            let hint = if field.file { "đường dẫn tệp" } else { "giá trị" };
            let value = input(ui, base.with((index, 1)), &mut field.value, hint, room * 0.64, on);
            changed |= value.changed();
            if !field.mime.is_empty() {
                value.on_hover_text(format!("Content-Type: {}", field.mime));
            }
            if field.file && !last {
                if design::icon_button(ui, Icon::Folder, "Chọn tệp", true).clicked() {
                    *pick = Some(index);
                }
            } else {
                ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
            }
            if !last && design::icon_button(ui, Icon::Close, "Xoá dòng", true).clicked() {
                remove = Some(index);
            }
        });
    }
    if extra != Field::default() {
        list.push(extra);
    }
    if let Some(index) = remove {
        list.remove(index);
        changed = true;
    }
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
    let Exchange { result: Some(Ok(reply)), raw, headers, find, cache, lines, .. } = exchange else { return (None, false) };
    let mut save = None;
    let mut copied = false;
    let text = if *raw { reply.text.as_deref() } else { reply.pretty.as_deref().or(reply.text.as_deref()) };
    let searchable = text.is_some_and(|t| !t.is_empty()) && !*headers;
    if searchable && ui.memory(|m| m.focused().is_none_or(|f| f == egui::Id::new(("api-reply", id))))
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
    {
        find.get_or_insert_default().focus = true;
    }
    ui.horizontal(|ui| {
        let tabs = [(false, "Phản hồi", String::new()), (true, "Headers", count(reply.headers.len()))];
        if let Some(choice) = section_tabs(ui, &tabs, *headers) {
            *headers = choice;
        }
        ui.add_space(8.0);
        ui.spacing_mut().item_spacing.x = 8.0;
        pill(ui, format!("{} {}", reply.status, reply.reason).trim(), status_color(ui.ctx(), reply.status));
        ui.label(design::note(duration(reply.total))).on_hover_text(format!("Byte đầu tiên sau {}", duration(reply.first_byte)));
        let note = ui.label(design::note(size(reply.body.len())));
        if reply.wire != reply.body.len() {
            note.on_hover_text(format!("Đã nén khi truyền: {}", size(reply.wire)));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if design::icon_button(ui, Icon::Download, "Lưu ra tệp", !reply.body.is_empty()).clicked() {
                save = Some(file_name(reply));
            }
            if *headers {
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
            if design::icon_button(ui, Icon::Search, "Tìm trong phản hồi", searchable).clicked() {
                *find = if find.is_some() { None } else { Some(Find { focus: true, ..Default::default() }) };
            }
            if reply.pretty.is_some() && ui.available_width() > 70.0 {
                let label = if *raw { "Bản gốc" } else { "Đã căn lề" };
                if ui.add(design::quiet(label)).on_hover_text("Đổi giữa JSON căn lề và bản gốc").clicked() {
                    *raw = !*raw;
                }
            }
        });
    });
    let text = if *raw { reply.text.as_deref() } else { reply.pretty.as_deref().or(reply.text.as_deref()) };
    if let Some(cut) = &reply.cut {
        ui.label(RichText::new(format!("Phản hồi chưa đầy đủ. {cut}")).size(12.5).color(palette.warning));
    }
    if let Some(url) = &reply.final_url {
        ui.add(egui::Label::new(design::caption(format!("Đã chuyển hướng tới {url}"))).truncate());
    }
    if *headers {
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
