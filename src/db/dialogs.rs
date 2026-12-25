//! Dialogs of the database workspace.

use super::backup::{self, DumpFormat, DumpOptions, RestoreOptions, Sections};
use super::driver::{Client, Endpoint, Family, Kind, Object, ResultSet, SslMode};
use super::model::{self, Connection, Engine};
use super::transfer::{self, Format};
use super::{view, Msg, Pick, Workspace};
use crate::design::{self, Feedback, Icon};
use crate::ssh;
use eframe::egui::{self, pos2, vec2, Align, Align2, Layout, Margin, Rect, RichText, Sense, Stroke, TextEdit};
use std::{path::PathBuf, sync::Arc, time::Duration};
use zeroize::{Zeroize, Zeroizing};

// ───────────────────────────── Types ─────────────────────────────

pub struct ConnEditor {
    pub connection: Connection,
    pub port: String,
    pub password: String,
    pub has_password: bool,
    pub clear_password: bool,
    pub reveal: bool,
    pub section: usize,
    pub testing: bool,
    pub test: Option<Result<String, String>>,
    pub error: Option<String>,
}

impl Drop for ConnEditor {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

impl ConnEditor {
    pub fn new(connection: Connection, has_password: bool) -> Self {
        Self {
            port: if connection.port == 0 { String::new() } else { connection.port.to_string() },
            connection,
            password: String::new(),
            has_password,
            clear_password: false,
            reveal: false,
            section: 0,
            testing: false,
            test: None,
            error: None,
        }
    }
}

#[derive(Clone)]
pub struct ExportPlan {
    pub setup: Option<String>,
    pub conn: u64,
    pub db: String,
    pub sql: String,
    pub table: String,
    pub name: String,
    pub format: Format,
}

pub struct ImportPlan {
    pub conn: u64,
    pub db: String,
    pub schema: String,
    pub table: String,
    pub file: Option<PathBuf>,
    pub rows: Vec<Vec<String>>,
    pub delimiter: char,
    pub header: bool,
    pub empty_is_null: bool,
    pub truncate: bool,
    pub error: Option<String>,
    pub requested: bool,
}

impl ImportPlan {
    pub fn new(conn: u64, db: &str, schema: &str, table: &str) -> Self {
        Self {
            conn,
            db: db.to_owned(),
            schema: schema.to_owned(),
            table: table.to_owned(),
            file: None,
            rows: Vec::new(),
            delimiter: ',',
            header: true,
            empty_is_null: true,
            truncate: false,
            error: None,
            requested: false,
        }
    }
}

pub struct BackupDialog {
    pub conn: u64,
    pub db: String,
    pub family: Family,
    pub to_local: bool,
    pub target: Option<u64>,
    pub new_name: String,
    pub replace: bool,
    pub keep_file: bool,
    pub file: PathBuf,
    pub server_path: String,
    pub options: DumpOptions,
    pub restore: RestoreOptions,
    pub advanced: bool,
}

pub struct RestoreDialog {
    pub conn: u64,
    pub file: Option<PathBuf>,
    pub create: bool,
    pub database: String,
    pub replace: bool,
    pub options: RestoreOptions,
    pub advanced: bool,
}

pub enum ConfirmAction {
    RemoveConn(u64),
    Run { conn: u64, db: String, sql: String, refresh: Option<(u64, Option<String>)>, done: String },
}

pub enum Dialog {
    Connection(Box<ConnEditor>),
    Confirm { title: String, body: String, button: String, typed: Option<(String, String)>, action: ConfirmAction },
    CreateDb { conn: u64, name: String },
    Export(ExportPlan),
    ExportRows { plan: Option<ExportPlan>, all: bool, set: ResultSet, format: Format, name: String },
    Import(Box<ImportPlan>),
    Backup(Box<BackupDialog>),
    Restore(Box<RestoreDialog>),
    RunWrite { tab: u64, sql: String },
    Commit { tab: u64, sql: String },
    Value { title: String, value: String },
    Terminate { conn: u64, db: String, tab: u64, pid: String },
    /// Save a query tab into the Queries folder, or rename a saved query.
    SaveQuery { tab: Option<u64>, id: Option<u64>, name: String },
    /// Jump to a table / view / routine by name.
    GoTo { query: String, selected: usize },
    /// Keyboard shortcut sheet.
    Shortcuts,
}

fn stamp() -> String {
    let secs = super::now() as i64;
    let days = secs.div_euclid(86_400);
    // Civil date (UTC is fine for a file name).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    let secs_of_day = secs.rem_euclid(86_400);
    format!("{y:04}{m:02}{d:02}_{:02}{:02}", secs_of_day / 3600, (secs_of_day % 3600) / 60)
}

fn downloads() -> PathBuf {
    crate::platform::home().map(|h| h.join("Downloads")).filter(|p| p.is_dir()).or_else(crate::platform::home).unwrap_or_else(std::env::temp_dir)
}

impl Dialog {
    pub fn confirm_remove(ws: &Workspace, id: u64) -> Dialog {
        let title = ws.conn(id).map(|c| c.title()).unwrap_or_default();
        Dialog::Confirm {
            title: "Xoá kết nối?".into(),
            body: format!("“{title}” và mật khẩu đã lưu sẽ bị xoá khỏi Map AI. Database trên máy chủ không bị ảnh hưởng."),
            button: "Xoá".into(),
            typed: None,
            action: ConfirmAction::RemoveConn(id),
        }
    }

    pub fn drop_db(conn: u64, db: &str) -> Dialog {
        Dialog::Confirm {
            title: "Xoá database?".into(),
            body: format!("Database “{db}” và toàn bộ dữ liệu sẽ bị xoá vĩnh viễn. Gõ tên database để xác nhận."),
            button: "Xoá database".into(),
            typed: Some((db.to_owned(), String::new())),
            action: ConfirmAction::Run {
                conn,
                db: String::new(),
                sql: String::new(),
                refresh: Some((conn, None)),
                done: format!("Đã xoá database {db}"),
            },
        }
    }

    pub fn drop_object(ws: &Workspace, conn: u64, db: &str, schema: &str, object: Object) -> Dialog {
        let family = ws.family(conn);
        let name = family.qualified(schema, &object.name);
        let sql = match object.kind {
            Kind::Table => format!("DROP TABLE {name}"),
            Kind::View => format!("DROP VIEW {name}"),
            Kind::MatView => format!("DROP MATERIALIZED VIEW {name}"),
            Kind::Sequence => format!("DROP SEQUENCE {name}"),
            Kind::Type => format!("DROP TYPE {name}"),
            Kind::Function if family == Family::Postgres => format!("DROP FUNCTION {name}({})", object.detail),
            Kind::Procedure if family == Family::Postgres => format!("DROP PROCEDURE {name}({})", object.detail),
            Kind::Function => format!("DROP FUNCTION {name}"),
            Kind::Procedure => format!("DROP PROCEDURE {name}"),
            Kind::Trigger if family == Family::Postgres => format!("DROP TRIGGER {} ON {}", family.quote_ident(&object.name), family.qualified(schema, &object.detail)),
            Kind::Trigger => format!("DROP TRIGGER {name}"),
        };
        Dialog::Confirm {
            title: format!("Xoá {}?", object.kind.noun()),
            body: format!("Chạy lệnh sau? Không thể hoàn tác.\n\n{sql};"),
            button: "Xoá".into(),
            typed: None,
            action: ConfirmAction::Run { conn, db: db.to_owned(), sql, refresh: Some((conn, Some(db.to_owned()))), done: format!("Đã xoá {}", object.name) },
        }
    }

    pub fn truncate(ws: &Workspace, conn: u64, db: &str, schema: &str, object: Object) -> Dialog {
        let family = ws.family(conn);
        let name = family.qualified(schema, &object.name);
        let sql = match family {
            Family::Sqlite => format!("DELETE FROM {name}"),
            _ => format!("TRUNCATE TABLE {name}"),
        };
        Dialog::Confirm {
            title: "Làm rỗng bảng?".into(),
            body: format!("Mọi dòng trong “{}” sẽ bị xoá. Không thể hoàn tác.", object.name),
            button: "Làm rỗng".into(),
            typed: None,
            action: ConfirmAction::Run { conn, db: db.to_owned(), sql, refresh: None, done: format!("Đã làm rỗng {}", object.name) },
        }
    }

    pub fn backup(ws: &Workspace, conn: u64, db: &str) -> Dialog {
        let family = ws.family(conn);
        let local = ws
            .conns
            .list
            .iter()
            .filter(|c| is_local_backup_target(c, family))
            .map(|c| c.id)
            .find(|id| *id != conn)
            .or_else(|| ws.conns.list.iter().find(|c| is_local_backup_target(c, family)).map(|c| c.id));
        let extension = match family {
            Family::Postgres => "dump",
            Family::Sqlite => "sqlite",
            _ => "sql",
        };
        Dialog::Backup(Box::new(BackupDialog {
            conn,
            db: db.to_owned(),
            family,
            to_local: matches!(family, Family::Postgres | Family::MySql) && local.is_some(),
            target: local,
            new_name: format!("{db}_{}", &stamp()[..8]),
            replace: false,
            keep_file: false,
            file: downloads().join(format!("{db}_{}.{extension}", stamp())),
            server_path: format!("/var/opt/mssql/backup/{db}_{}.bak", stamp()),
            options: DumpOptions::default(),
            restore: RestoreOptions::default(),
            advanced: false,
        }))
    }

    pub fn restore(ws: &Workspace, conn: u64, db: Option<String>) -> Dialog {
        let _ = ws;
        Dialog::Restore(Box::new(RestoreDialog {
            conn,
            file: None,
            create: db.is_none(),
            database: db.unwrap_or_default(),
            replace: false,
            options: RestoreOptions::default(),
            advanced: false,
        }))
    }
}

// ───────────────────────────── Rendering ─────────────────────────────

fn modal(ctx: &egui::Context, id: &str, width: f32, add: impl FnOnce(&mut egui::Ui)) -> bool {
    egui::Modal::new(egui::Id::new(id))
        .frame(design::dialog(ctx))
        .backdrop_color(design::backdrop())
        .show(ctx, |ui| {
            ui.set_width(width);
            add(ui);
        })
        .should_close()
}

fn buttons(ui: &mut egui::Ui, primary: &str, enabled: bool) -> (bool, bool) {
    let mut ok = false;
    let mut cancel = false;
    ui.add_space(16.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add_enabled(enabled, design::primary(ui.ctx(), primary)).clicked() {
                ok = true;
            }
            if ui.add(design::secondary("Huỷ")).clicked() {
                cancel = true;
            }
        });
    });
    (ok, cancel)
}

fn field(ui: &mut egui::Ui, label: &str, width: f32, add: impl FnOnce(&mut egui::Ui, f32)) {
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.label(design::caption(label));
        add(ui, width);
    });
}

fn input<'a>(text: &'a mut String, hint: &str, width: f32) -> TextEdit<'a> {
    TextEdit::singleline(text).hint_text(hint).desired_width(width).margin(vec2(10.0, 7.0))
}

pub fn show(ws: &mut Workspace, ctx: &egui::Context, ssh: &mut ssh::Workspace) {
    let Some(mut dialog) = ws.dialog.take() else { return };
    let keep = match &mut dialog {
        Dialog::Connection(editor) => connection_dialog(ws, ctx, editor, ssh),
        Dialog::Confirm { title, body, button, typed, action } => {
            let mut ok = false;
            let mut cancel = false;
            let close = modal(ctx, "db-confirm", 420.0, |ui| {
                ui.label(design::headline(title.as_str(), 18.0));
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(body.as_str()).size(13.0).color(design::colors(ctx).muted)).wrap());
                let enter_confirmed = if let Some((expected, text)) = typed {
                    ui.add_space(10.0);
                    let edit = ui.add(input(text, "Tên database", f32::INFINITY));
                    expected == text && edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                } else {
                    false
                };
                let enabled = typed.as_ref().is_none_or(|(expected, text)| expected == text);
                (ok, cancel) = buttons(ui, button, enabled);
                ok |= enter_confirmed;
            });
            if ok && !cancel && !close {
                match action {
                    ConfirmAction::RemoveConn(id) => {
                        let id = *id;
                        ws.disconnect(id);
                        let _ = ws.vault.remove(id);
                        ws.conns.remove(id);
                        let _ = ws.conns.save();
                        ws.tabs.retain(|t| t.conn != id);
                        ws.active = ws.tabs.last().map(|t| t.id);
                    }
                    ConfirmAction::Run { conn, db, sql, refresh, done } => {
                        let (conn, refresh, done) = (*conn, refresh.clone(), done.clone());
                        let mut db = db.clone();
                        let mut sql = sql.clone();
                        if sql.is_empty() {
                            // DROP DATABASE runs from the maintenance database.
                            let target = typed.as_ref().map(|(name, _)| name.clone()).unwrap_or_default();
                            let family = ws.family(conn);
                            db = ws.conn(conn).map(|c| c.initial_database()).unwrap_or_default();
                            if db == target {
                                db = match family {
                                    Family::Postgres => "postgres".into(),
                                    Family::SqlServer => "master".into(),
                                    _ => String::new(),
                                };
                            }
                            sql = match family {
                                Family::Postgres => format!("DROP DATABASE {} WITH (FORCE)", family.quote_ident(&target)),
                                _ => format!("DROP DATABASE {}", family.quote_ident(&target)),
                            };
                            ws.clients.retain(|key, _| !(key.0 == conn && key.1 == target));
                        }
                        ws.with_client(conn, &db, ssh, move |client, tx| async move {
                            let result = client.run(&sql, 1).await.map(|_| done);
                            let _ = tx.send(Msg::Done { refresh, result });
                        });
                    }
                }
            }
            !(ok || cancel || close)
        }
        Dialog::CreateDb { conn, name } => {
            let mut ok = false;
            let mut cancel = false;
            let close = modal(ctx, "db-create", 380.0, |ui| {
                ui.label(design::headline("Tạo database", 18.0));
                ui.add_space(10.0);
                let edit = ui.add(input(name, "Tên database", f32::INFINITY));
                if !edit.has_focus() && !edit.lost_focus() {
                    edit.request_focus();
                }
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !name.trim().is_empty() {
                    ok = true;
                }
                let (o, c) = buttons(ui, "Tạo", !name.trim().is_empty());
                ok |= o;
                cancel = c;
            });
            if ok {
                let conn = *conn;
                let family = ws.family(conn);
                let target = name.trim().to_owned();
                let sql = match family {
                    Family::Postgres => format!("CREATE DATABASE {} ENCODING 'UTF8'", family.quote_ident(&target)),
                    Family::MySql => format!("CREATE DATABASE {} CHARACTER SET utf8mb4", family.quote_ident(&target)),
                    _ => format!("CREATE DATABASE {}", family.quote_ident(&target)),
                };
                let db = ws.conn(conn).map(|c| c.initial_database()).unwrap_or_default();
                ws.with_client(conn, &db, ssh, move |client, tx| async move {
                    let result = client.run(&sql, 1).await.map(|_| format!("Đã tạo database {target}"));
                    let _ = tx.send(Msg::Done { refresh: Some((conn, None)), result });
                });
            }
            !(ok || cancel || close)
        }
        Dialog::Value { title, value } => {
            let mut done = false;
            let close = modal(ctx, "db-value", 620.0, |ui| {
                ui.horizontal(|ui| {
                    ui.label(design::headline(title.as_str(), 17.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if design::icon_button(ui, Icon::Close, "Đóng", true).clicked() {
                            done = true;
                        }
                        if ui.add(design::secondary("Sao chép")).clicked() {
                            ui.ctx().copy_text(value.clone());
                        }
                        if value.trim_start().starts_with(['{', '[']) && ui.add(design::secondary("Định dạng JSON")).clicked() {
                            if let Ok(json) = serde_json::from_str::<serde_json::Value>(value) {
                                *value = serde_json::to_string_pretty(&json).unwrap_or_default();
                            }
                        }
                    });
                });
                ui.add_space(8.0);
                egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                    ui.add(TextEdit::multiline(value).font(egui::FontId::monospace(12.5)).desired_width(f32::INFINITY).desired_rows(12));
                });
            });
            !(done || close)
        }
        Dialog::RunWrite { tab, sql } => {
            let mut ok = false;
            let mut cancel = false;
            let close = modal(ctx, "db-production", 480.0, |ui| {
                let palette = design::colors(ui.ctx());
                ui.label(design::headline("Chạy trên database production?", 18.0));
                ui.add_space(6.0);
                ui.label(RichText::new("Câu lệnh sau sẽ thay đổi dữ liệu hoặc cấu trúc.").size(13.0).color(palette.accent));
                ui.add_space(8.0);
                egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                    ui.add(egui::Label::new(egui::WidgetText::LayoutJob(super::editor::highlight(sql, egui::FontId::monospace(12.0), ui.ctx().theme() == egui::Theme::Dark).into())).wrap());
                });
                (ok, cancel) = buttons(ui, "Vẫn chạy", true);
            });
            if ok {
                view::execute(ws, *tab, sql.clone(), ssh);
            }
            !(ok || cancel || close)
        }
        Dialog::Commit { tab, sql } => {
            let mut ok = false;
            let mut cancel = false;
            let close = modal(ctx, "db-commit", 560.0, |ui| {
                ui.label(design::headline("Lưu thay đổi", 18.0));
                ui.add_space(8.0);
                egui::Frame::new().fill(design::colors(ui.ctx()).code_bg).corner_radius(9).inner_margin(Margin::same(10)).show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                        ui.add(egui::Label::new(egui::WidgetText::LayoutJob(super::editor::highlight(sql, egui::FontId::monospace(12.0), ui.ctx().theme() == egui::Theme::Dark).into())).selectable(true));
                    });
                });
                (ok, cancel) = buttons(ui, "Lưu", true);
            });
            if ok {
                view::save_changes(ws, *tab, sql.clone(), ssh);
            }
            !(ok || cancel || close)
        }
        Dialog::Terminate { conn, db, tab, pid } => {
            let mut ok = false;
            let mut cancel = false;
            let close = modal(ctx, "db-terminate", 380.0, |ui| {
                ui.label(design::headline("Kết thúc phiên?", 18.0));
                ui.add_space(6.0);
                ui.label(design::note(format!("Phiên {pid} sẽ bị ngắt; giao dịch đang dở sẽ bị huỷ.")));
                (ok, cancel) = buttons(ui, "Kết thúc phiên", true);
            });
            if ok {
                let (conn, tab_id, pid) = (*conn, *tab, pid.clone());
                ws.with_client(conn, &db.clone(), ssh, move |client, tx| async move {
                    let result = client.terminate(&pid).await.map(|_| format!("Đã kết thúc phiên {pid}"));
                    let _ = tx.send(Msg::Done { refresh: None, result });
                    let activity = client.activity().await;
                    let _ = tx.send(Msg::Activity { tab: tab_id, result: activity });
                });
            }
            !(ok || cancel || close)
        }
        Dialog::Export(plan) => {
            let mut ok = false;
            let mut cancel = false;
            let close = modal(ctx, "db-export", 500.0, |ui| {
                ui.label(design::headline(format!("Xuất {}", plan.name), 18.0));
                ui.add_space(10.0);
                format_picker(ui, &mut plan.format);
                (ok, cancel) = buttons(ui, "Chọn nơi lưu…", true);
            });
            if ok {
                let name = format!("{}.{}", plan.name, plan.format.extension());
                ws.pick(Pick::ExportTo(plan.clone()), Some(name), crate::run::Picker::File);
            }
            !(ok || cancel || close)
        }
        Dialog::ExportRows { plan, all, set, format, name } => {
            let mut ok = false;
            let mut cancel = false;
            let close = modal(ctx, "db-export-rows", 500.0, |ui| {
                ui.label(design::headline("Xuất kết quả", 18.0));
                ui.add_space(8.0);
                if plan.is_some() {
                    ui.radio_value(all, true, "Toàn bộ kết quả SELECT");
                }
                ui.radio_value(all, false, format!("Đã tải · {} dòng", set.rows.len()));
                if plan.is_none() {
                    ui.label("Để xuất toàn bộ, hãy chạy riêng một câu SELECT chỉ đọc.");
                }
                ui.add_space(10.0);
                format_picker(ui, format);
                (ok, cancel) = buttons(ui, "Chọn nơi lưu…", true);
            });
            if ok {
                let file = format!("{name}.{}", format.extension());
                let pick = if let Some(mut source) = plan.take().filter(|_| *all) {
                    source.format = *format;
                    Pick::ExportTo(source)
                } else {
                    Pick::ExportRows(set.clone(), *format)
                };
                ws.pick(pick, Some(file), crate::run::Picker::File);
            }
            !(ok || cancel || close)
        }
        Dialog::SaveQuery { tab, id, name } => {
            let mut ok = false;
            let mut cancel = false;
            let close = modal(ctx, "db-save-query", 380.0, |ui| {
                ui.label(design::headline(if id.is_some() { "Đổi tên query" } else { "Lưu vào Queries" }, 18.0));
                ui.add_space(10.0);
                let edit = ui.add(input(name, "Tên query", f32::INFINITY));
                if !edit.has_focus() && !edit.lost_focus() {
                    edit.request_focus();
                }
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !name.trim().is_empty() {
                    ok = true;
                }
                let (o, c) = buttons(ui, "Lưu", !name.trim().is_empty());
                ok |= o;
                cancel = c;
            });
            if ok {
                let name = name.trim().to_owned();
                match (id, tab) {
                    (Some(id), _) => {
                        if let Some(saved) = ws.saved.iter_mut().find(|q| q.id == *id) {
                            saved.name = name.clone();
                        }
                        for t in &mut ws.tabs {
                            if let super::TabKind::Query(q) = &mut t.kind {
                                if q.saved_id == Some(*id) {
                                    q.title = name.clone();
                                }
                            }
                        }
                    }
                    (None, Some(tab)) => {
                        let new_id = ws.saved.iter().map(|q| q.id).max().unwrap_or(0) + 1;
                        if let Some(t) = ws.tabs.iter_mut().find(|t| t.id == *tab) {
                            if let super::TabKind::Query(q) = &mut t.kind {
                                q.saved_id = Some(new_id);
                                q.title = name.clone();
                                ws.saved.push(super::SavedQuery { id: new_id, conn: t.conn, db: t.db.clone(), name: name.clone(), sql: q.sql.clone() });
                            }
                        }
                    }
                    _ => {}
                }
                ws.save_queries();
                ws.notice = Some((Feedback::Success, format!("Đã lưu “{name}”")));
            }
            !(ok || cancel || close)
        }
        Dialog::GoTo { query, selected } => goto_dialog(ws, ctx, query, selected, ssh),
        Dialog::Shortcuts => {
            let mut done = false;
            let close = modal(ctx, "db-shortcuts", 720.0, |ui| {
                ui.horizontal(|ui| {
                    ui.label(design::headline("Phím tắt", 18.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if design::icon_button(ui, design::Icon::Close, "Đóng (Esc)", true).clicked() {
                            done = true;
                        }
                    });
                });
                ui.add_space(8.0);
                shortcut_sheet(ui);
            });
            !(done || close)
        }
        Dialog::Import(plan) => import_dialog(ws, ctx, plan, ssh),
        Dialog::Backup(backup) => backup_dialog(ws, ctx, backup, ssh),
        Dialog::Restore(restore) => restore_dialog(ws, ctx, restore, ssh),
    };
    if keep && ws.dialog.is_none() {
        ws.dialog = Some(dialog);
    }
}

fn key_chip(ui: &mut egui::Ui, text: &str) {
    let palette = design::colors(ui.ctx());
    let galley = ui.fonts(|f| f.layout_no_wrap(text.to_owned(), design::font(11.5), palette.ink));
    let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x + 12.0, 20.0), Sense::hover());
    ui.painter().rect(rect, 5, palette.hover, Stroke::new(1.0_f32, palette.border), egui::StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, palette.ink);
}

fn shortcut_sheet(ui: &mut egui::Ui) {
    let palette = design::colors(ui.ctx());
    let groups = super::keys::sheet();
    // Query + editing on the left, tabs + grid on the right.
    let half = 2.min(groups.len());
    let column_width = (ui.available_width() - 24.0) / 2.0;
    {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            for column in [&groups[..half], &groups[half..]] {
                ui.allocate_ui_with_layout(vec2(column_width, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(column_width);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (title, actions) in column {
                        ui.add_space(8.0);
                        ui.label(RichText::new(*title).font(design::medium_font(12.0)).color(palette.faint));
                        ui.add_space(2.0);
                        for (action, text) in actions {
                            let (rect, _) = ui.allocate_exact_size(vec2(column_width, 25.0), Sense::hover());
                            ui.painter().text(pos2(rect.left(), rect.center().y), Align2::LEFT_CENTER, *text, design::font(13.0), palette.ink);
                            let mut right = rect.right();
                            for (mods, key) in super::keys::bindings(*action).iter().take(2).rev() {
                                let galley = ui.fonts(|f| f.layout_no_wrap(super::keys::describe(*mods, *key), design::font(11.5), palette.ink));
                                let chip = Rect::from_min_max(pos2(right - galley.size().x - 12.0, rect.center().y - 10.0), pos2(right, rect.center().y + 10.0));
                                ui.painter().rect(chip, 5, palette.hover, Stroke::new(1.0_f32, palette.border), egui::StrokeKind::Inside);
                                ui.painter().galley(chip.center() - galley.size() / 2.0, galley, palette.ink);
                                right = chip.left() - 4.0;
                            }
                        }
                    }
                });
            }
        });
    }
}

fn goto_dialog(ws: &mut Workspace, ctx: &egui::Context, query: &mut String, selected: &mut usize, ssh: &mut ssh::Workspace) -> bool {
    let palette = design::colors(ctx);
    let hits = ws.find_objects(query, 40);
    let mut open: Option<usize> = None;
    let mut ddl = false;
    let close = modal(ctx, "db-goto", 560.0, |ui| {
        let edit = ui.add(input(query, "Đi tới bảng, view, function…", f32::INFINITY));
        if !edit.has_focus() {
            edit.request_focus();
        }
        if edit.changed() {
            *selected = 0;
        }
        let count = hits.len().max(1);
        ui.input_mut(|i| {
            if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                *selected = (*selected + 1) % count;
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                *selected = (*selected + count - 1) % count;
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
                open = Some(*selected);
            }
            if i.consume_key(egui::Modifiers::COMMAND, egui::Key::B) || i.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter) {
                open = Some(*selected);
                ddl = true;
            }
        });
        ui.add_space(8.0);
        if hits.is_empty() {
            ui.add_space(6.0);
            ui.label(design::note(if ws.tree.values().any(|n| n.open) { "Không tìm thấy đối tượng nào" } else { "Mở một kết nối để tìm đối tượng" }));
            ui.add_space(6.0);
            return;
        }
        egui::ScrollArea::vertical().max_height(360.0).auto_shrink([false, true]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (index, (conn, db, schema, object)) in hits.iter().enumerate() {
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
                let active = index == *selected;
                if active || response.hovered() {
                    ui.painter().rect_filled(rect, 7, if active { palette.selected } else { palette.hover });
                }
                if active && response.rect.is_positive() {
                    response.scroll_to_me(None);
                }
                super::paint_kind(ui.painter(), Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(14.0, 14.0)), object.kind);
                ui.painter().text(pos2(rect.left() + 32.0, rect.center().y), Align2::LEFT_CENTER, &object.name, design::font(13.0), palette.ink);
                let place = format!("{}{}{} · {}", schema, if schema.is_empty() { "" } else { " · " }, db, ws.conn(*conn).map(|c| c.title()).unwrap_or_default());
                ui.painter().text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, place, design::font(12.0), palette.faint);
                if response.clicked() {
                    open = Some(index);
                }
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            key_chip(ui, "Enter");
            ui.label(RichText::new("mở dữ liệu").size(12.0).color(palette.faint));
            ui.add_space(8.0);
            key_chip(ui, &super::keys::label(super::keys::Action::OpenDdl));
            ui.label(RichText::new("mở DDL").size(12.0).color(palette.faint));
        });
    });
    if let Some((conn, db, schema, object)) = open.and_then(|i| hits.get(i).cloned()) {
        ws.selected = Some((conn, db.clone(), schema.clone(), object.name.clone()));
        let act = if ddl || !object.kind.has_rows() { super::TreeAct::Ddl(conn, db, schema, object) } else { super::TreeAct::Data(conn, db, schema, object) };
        ws.tree_act(act, ssh);
        return false;
    }
    !close
}

fn format_picker(ui: &mut egui::Ui, format: &mut Format) {
    let options: Vec<(Format, &str)> = Format::ALL.iter().map(|f| (*f, f.label())).collect();
    if let Some(choice) = design::segmented(ui, &options, *format, true) {
        *format = choice;
    }
}

// ───────────────────────────── Connection editor ─────────────────────────────

fn editor_endpoint(editor: &ConnEditor, password: String) -> Endpoint {
    let c = &editor.connection;
    Endpoint {
        family: c.family(),
        host: c.host.trim().to_owned(),
        port: editor.port.trim().parse().unwrap_or(c.engine.default_port()),
        user: c.user.trim().to_owned(),
        password: Zeroizing::new(password),
        database: c.initial_database(),
        ssl: c.ssl,
        connect_timeout: Duration::from_secs(c.timeout_secs.max(3) as u64),
        init_sql: c.init_sql.clone(),
        read_only: c.read_only,
        application_name: "Map AI".into(),
    }
}

fn connection_dialog(ws: &mut Workspace, ctx: &egui::Context, editor: &mut ConnEditor, ssh: &mut ssh::Workspace) -> bool {
    let palette = design::colors(ctx);
    let mut save = false;
    let mut connect = false;
    let mut cancel = false;
    let mut test = false;
    let mut pick_file = false;
    let hosts = ssh.host_choices();
    let close = egui::Modal::new(egui::Id::new("db-connection"))
        .frame(design::dialog(ctx).inner_margin(Margin::same(0)))
        .backdrop_color(design::backdrop())
        .show(ctx, |ui| {
            ui.set_width(600.0);
            egui::Frame::new().inner_margin(Margin { left: 24, right: 24, top: 20, bottom: 12 }).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (icon, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                    super::engine_badge(ui.painter(), icon, editor.connection.engine);
                    ui.add_space(4.0);
                    ui.label(design::headline(if editor.connection.id == 0 { "Kết nối mới" } else { "Sửa kết nối" }, 18.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if design::icon_button(ui, Icon::Close, "Đóng", true).clicked() {
                            cancel = true;
                        }
                    });
                });
                ui.add_space(12.0);
                // Engine picker.
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for engine in Engine::ALL {
                        let selected = editor.connection.engine == engine;
                        let galley = ui.fonts(|f| f.layout_no_wrap(engine.label().to_owned(), design::font(12.0), palette.ink));
                        let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 36.0, 26.0), Sense::click());
                        let fill = if selected { palette.accent_soft } else if response.hovered() { palette.hover } else { palette.side };
                        ui.painter().rect(rect, 7, fill, Stroke::new(1.0_f32, if selected { palette.accent } else { palette.border }), egui::StrokeKind::Inside);
                        super::engine_badge(ui.painter(), Rect::from_center_size(egui::pos2(rect.left() + 14.0, rect.center().y), vec2(17.0, 17.0)), engine);
                        ui.painter().galley(egui::pos2(rect.left() + 27.0, rect.center().y - galley.size().y / 2.0), galley, if selected { palette.accent } else { palette.ink });
                        if response.clicked() && !selected {
                            let previous = editor.connection.engine;
                            editor.connection.engine = engine;
                            if editor.port.is_empty() || editor.port == previous.default_port().to_string() {
                                editor.port = engine.default_port().to_string();
                            }
                            if editor.connection.ssl == previous.default_ssl() {
                                editor.connection.ssl = engine.default_ssl();
                            }
                        }
                    }
                });
            });
            design::divider(ui);
            egui::Frame::new().inner_margin(Margin::symmetric(24, 14)).show(ui, |ui| {
                let sqlite = editor.connection.family() == Family::Sqlite;
                if !sqlite {
                    let options = [(0usize, "Chung"), (1, "SSH"), (2, "SSL"), (3, "Nâng cao")];
                    if let Some(section) = design::segmented(ui, &options, editor.section, true) {
                        editor.section = section;
                    }
                    ui.add_space(12.0);
                }
                let full = ui.available_width();
                let c = &mut editor.connection;
                match if sqlite { 0 } else { editor.section } {
                    0 if sqlite => {
                        field(ui, "Tên hiển thị", full, |ui, w| {
                            ui.add(input(&mut c.name, "Ví dụ: Dữ liệu app", w));
                        });
                        ui.add_space(6.0);
                        field(ui, "Tệp SQLite", full, |ui, w| {
                            ui.horizontal(|ui| {
                                ui.add(input(&mut c.database, "/đường/dẫn/tới/file.db", w - 96.0));
                                if ui.add(design::secondary("Chọn…")).clicked() {
                                    pick_file = true;
                                }
                            });
                        });
                    }
                    0 => {
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 12.0;
                            let half = (full - 12.0) / 2.0;
                            field(ui, "Tên hiển thị", half, |ui, w| {
                                ui.add(input(&mut c.name, "Ví dụ: Odoo production", w));
                            });
                            field(ui, "Nhóm", half, |ui, w| {
                                ui.add(input(&mut c.group, "Không bắt buộc", w));
                            });
                        });
                        ui.add_space(6.0);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 12.0;
                            field(ui, if c.ssh_host.is_some() { "Host (nhìn từ máy chủ SSH)" } else { "Host" }, full - 104.0, |ui, w| {
                                ui.add(input(&mut c.host, "127.0.0.1", w));
                            });
                            field(ui, "Cổng", 92.0, |ui, w| {
                                ui.add(input(&mut editor.port, &c.engine.default_port().to_string(), w));
                            });
                        });
                        ui.add_space(6.0);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 12.0;
                            let half = (full - 12.0) / 2.0;
                            field(ui, "Tên đăng nhập", half, |ui, w| {
                                ui.add(input(&mut c.user, c.engine.default_user(), w));
                            });
                            field(ui, "Mật khẩu", half, |ui, w| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    let hint = if editor.has_password && !editor.clear_password { "Đã lưu · để trống nếu giữ" } else { "Mật khẩu" };
                                    ui.add(input(&mut editor.password, hint, w - 32.0).password(!editor.reveal));
                                    if design::icon_button(ui, Icon::Eye, "Hiện", true).clicked() {
                                        editor.reveal = !editor.reveal;
                                    }
                                });
                            });
                        });
                        ui.add_space(6.0);
                        field(ui, "Database mặc định", full, |ui, w| {
                            let hint = match c.family() {
                                Family::Postgres => "postgres",
                                Family::SqlServer => "master",
                                Family::ClickHouse => "default",
                                _ => "Không bắt buộc",
                            };
                            ui.add(input(&mut c.database, hint, w));
                        });
                    }
                    1 => {
                        let row_height = design::CONTROL;
                        let list_height = (ctx.screen_rect().height() - 420.0).clamp(110.0, 320.0);
                        egui::ScrollArea::vertical()
                            .id_salt("db-ssh-host")
                            .max_height(list_height)
                            .show(ui, |ui| {
                                let width = ui.available_width();
                                for (id, label) in std::iter::once((None, "Không dùng SSH".into()))
                                    .chain(hosts.iter().map(|(id, title, target)| {
                                        (Some(*id), format!("{title} · {target}"))
                                    }))
                                {
                                    let selected = c.ssh_host == id;
                                    if ui.add_sized(
                                        vec2(width, row_height),
                                        egui::Button::selectable(selected, &label).truncate(),
                                    ).on_hover_text(&label).clicked() {
                                        c.ssh_host = id;
                                        if id.is_some() && c.host.trim().is_empty() {
                                            c.host = "127.0.0.1".into();
                                        }
                                    }
                                }
                            });
                        if hosts.is_empty() {
                            ui.add_space(6.0);
                            ui.label(RichText::new("Chưa có máy chủ SSH nào.").size(12.5).color(palette.faint));
                        }
                    }
                    2 => {
                        let options = [
                            (SslMode::Disable, "Tắt"),
                            (SslMode::Prefer, "Ưu tiên"),
                            (SslMode::Require, "Bắt buộc"),
                            (SslMode::VerifyFull, "Xác minh chứng chỉ"),
                        ];
                        if let Some(mode) = design::segmented(ui, &options, c.ssl, true) {
                            c.ssl = mode;
                        }
                    }
                    _ => {
                        design::checkbox(ui, &mut c.read_only, "Chỉ đọc (chặn mọi câu lệnh ghi)");
                        design::checkbox(ui, &mut c.production, "Production: hỏi lại trước khi chạy câu lệnh ghi");
                        design::checkbox(ui, &mut c.show_system, "Hiện database hệ thống");
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.label(design::caption("Màu nhãn"));
                            ui.add_space(8.0);
                            let (rect, response) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                            ui.painter().circle_stroke(rect.center(), 8.0, Stroke::new(1.0_f32, palette.border_strong));
                            if c.color.is_none() {
                                ui.painter().circle_filled(rect.center(), 3.0, palette.muted);
                            }
                            if response.clicked() {
                                c.color = None;
                            }
                            for (id, color, name) in model::TAGS {
                                let (rect, response) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                                ui.painter().circle_filled(rect.center(), 8.0, color);
                                if c.color == Some(id) {
                                    ui.painter().circle_stroke(rect.center(), 10.5, Stroke::new(1.5_f32, color));
                                }
                                if response.on_hover_text(name).clicked() {
                                    c.color = Some(id);
                                }
                            }
                        });
                        ui.add_space(8.0);
                        field(ui, "Thời gian chờ kết nối (giây)", 200.0, |ui, w| {
                            let mut text = c.timeout_secs.to_string();
                            if ui.add(input(&mut text, "10", w)).changed() {
                                c.timeout_secs = text.trim().parse().unwrap_or(10).clamp(3, 120);
                            }
                        });
                        ui.add_space(6.0);
                        field(ui, "SQL chạy khi kết nối", full, |ui, _| {
                            ui.add(TextEdit::multiline(&mut c.init_sql).hint_text("SET search_path TO …").font(egui::FontId::monospace(12.0)).desired_rows(2).desired_width(f32::INFINITY));
                        });
                    }
                }
                if let Some(result) = &editor.test {
                    ui.add_space(10.0);
                    match result {
                        Ok(version) => design::feedback(ui, Feedback::Success, &format!("Kết nối thành công · {version}"), false),
                        Err(error) => design::feedback(ui, Feedback::Error, error, false),
                    };
                }
                if let Some(error) = &editor.error {
                    ui.add_space(8.0);
                    design::feedback(ui, Feedback::Error, error, false);
                }
            });
            design::divider(ui);
            egui::Frame::new().inner_margin(Margin::symmetric(24, 12)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    if editor.testing {
                        ui.add(egui::Spinner::new().size(14.0).color(palette.accent));
                        ui.label(design::note("Đang kiểm tra…"));
                    } else if ui.add(design::secondary("Kiểm tra kết nối")).clicked() {
                        test = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add(design::primary(ui.ctx(), "Lưu và kết nối")).clicked() {
                            save = true;
                            connect = true;
                        }
                        if ui.add(design::secondary("Lưu")).clicked() {
                            save = true;
                        }
                    });
                });
            });
        })
        .should_close();
    if pick_file {
        ws.pick(Pick::SqliteFile, None, crate::run::Picker::File);
    }
    if test {
        editor.testing = true;
        editor.test = None;
        let password = if !editor.password.is_empty() {
            editor.password.clone()
        } else if editor.has_password && editor.connection.id != 0 {
            ws.vault.get(editor.connection.id).ok().flatten().map(|s| s.password.clone()).unwrap_or_default()
        } else {
            String::new()
        };
        let endpoint = editor_endpoint(editor, password);
        let ssh_target = match editor.connection.ssh_host {
            Some(host) => match ssh.tunnel_target(host) {
                Ok(target) => Some((host, Arc::new(std::sync::Mutex::new(Some(target))))),
                Err(error) => {
                    editor.testing = false;
                    editor.test = Some(Err(error));
                    return true;
                }
            },
            None => None,
        };
        let spec = super::Spec { endpoint, ssh: ssh_target, tunnels: ws.tunnels.clone(), tx: ws.tx.clone(), ctx: ws.ctx.clone() };
        let (tx, ctx) = ws.send();
        ws.spawn(async move {
            let result = spec.open().await.map(|client| client.version());
            let _ = tx.send(Msg::Tested { result });
            ctx.request_repaint();
        });
    }
    if cancel || close && !save {
        return false;
    }
    if save {
        let c = &mut editor.connection;
        c.port = editor.port.trim().parse().unwrap_or(c.engine.default_port());
        if c.family() == Family::Sqlite {
            if c.database.trim().is_empty() {
                editor.error = Some("Chọn tệp SQLite.".into());
                return true;
            }
        } else if c.host.trim().is_empty() {
            editor.error = Some("Nhập host.".into());
            return true;
        }
        if c.user.trim().is_empty() && c.family() != Family::Sqlite {
            c.user = c.engine.default_user().to_owned();
        }
        let mut secret = if c.id != 0 && ws.vault.has(c.id) { ws.vault.get(c.id).ok().flatten().unwrap_or_default() } else { ssh::vault::Secret::default() };
        if !editor.password.is_empty() {
            secret.password.zeroize();
            secret.password = editor.password.clone();
        } else if editor.clear_password {
            secret.password.clear();
        }
        c.saved_password = !secret.password.is_empty();
        let connection = c.clone();
        let id = ws.conns.upsert(connection);
        if let Err(error) = ws.vault.set(id, &secret).and_then(|_| ws.conns.save()) {
            editor.error = Some(error);
            return true;
        }
        // Settings may have changed: drop cached clients of this connection.
        ws.disconnect(id);
        if connect {
            ws.open_connection(id, ssh);
        }
        return false;
    }
    true
}

// ───────────────────────────── Import ─────────────────────────────

fn import_dialog(ws: &mut Workspace, ctx: &egui::Context, plan: &mut ImportPlan, ssh: &mut ssh::Workspace) -> bool {
    let palette = design::colors(ctx);
    let key = (plan.conn, plan.db.clone());
    let columns = ws.completions.get(&key).and_then(|c| c.columns.get(&plan.table.to_lowercase())).cloned();
    if columns.is_none() && !plan.requested {
        plan.requested = true;
        let (schema, table) = (plan.schema.clone(), plan.table.clone());
        let key = key.clone();
        ws.with_client(plan.conn, &plan.db, ssh, move |client, tx| async move {
            let result = client.structure(&schema, &table).await.map(|s| s.columns.into_iter().map(|c| c.name).collect());
            let _ = tx.send(Msg::Columns { key, table, result });
        });
    }
    let header: Vec<String> = if plan.header { plan.rows.first().cloned().unwrap_or_default() } else { (1..=plan.rows.first().map(|r| r.len()).unwrap_or(0)).map(|i| format!("cột {i}")).collect() };
    // Map CSV columns to table columns by name (case-insensitive), else by position.
    let targets: Vec<String> = match &columns {
        Some(table_columns) => {
            if plan.header {
                header.iter().filter_map(|h| table_columns.iter().find(|c| c.eq_ignore_ascii_case(h.trim())).cloned()).collect()
            } else {
                table_columns.iter().take(header.len()).cloned().collect()
            }
        }
        None => Vec::new(),
    };
    let mut ok = false;
    let mut cancel = false;
    let mut choose = false;
    let close = modal(ctx, "db-import", 560.0, |ui| {
        ui.label(design::headline(format!("Nhập CSV vào {}", plan.table), 18.0));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let name = plan.file.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "Chưa chọn tệp".into());
            ui.label(RichText::new(name).size(12.5).color(palette.muted));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(design::secondary("Chọn tệp…")).clicked() {
                    choose = true;
                }
            });
        });
        if let Some(error) = &plan.error {
            design::feedback(ui, Feedback::Error, error, false);
        }
        if !plan.rows.is_empty() {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                design::checkbox(ui, &mut plan.header, "Dòng đầu là tên cột");
                design::checkbox(ui, &mut plan.empty_is_null, "Ô trống = NULL");
                design::checkbox(ui, &mut plan.truncate, "Làm rỗng bảng trước");
            });
            ui.add_space(6.0);
            let data_rows = plan.rows.len() - if plan.header { 1 } else { 0 };
            ui.label(design::note(format!(
                "{data_rows} dòng · phân cách “{}” · khớp {} / {} cột: {}",
                if plan.delimiter == '\t' { "tab".to_owned() } else { plan.delimiter.to_string() },
                targets.len(),
                header.len(),
                targets.join(", ")
            )));
            ui.add_space(6.0);
            egui::Frame::new().fill(palette.code_bg).corner_radius(8).inner_margin(Margin::same(8)).show(ui, |ui| {
                egui::ScrollArea::horizontal().show(ui, |ui| {
                    egui::Grid::new("import-preview").striped(true).show(ui, |ui| {
                        for row in plan.rows.iter().take(6) {
                            for cell in row.iter().take(12) {
                                ui.label(RichText::new(cell.chars().take(40).collect::<String>()).size(12.0));
                            }
                            ui.end_row();
                        }
                    });
                });
            });
        }
        let enabled = !plan.rows.is_empty() && !targets.is_empty();
        (ok, cancel) = buttons(ui, "Nhập", enabled);
    });
    if choose {
        ws.pick(Pick::ImportFile, None, crate::run::Picker::File);
    }
    if ok {
        let family = ws.family(plan.conn);
        let table = family.qualified(&plan.schema, &plan.table);
        let mut rows = std::mem::take(&mut plan.rows);
        if plan.header && !rows.is_empty() {
            rows.remove(0);
        }
        // Keep only mapped columns, in target order.
        let indexes: Vec<usize> = if plan.header {
            targets.iter().filter_map(|t| header.iter().position(|h| h.trim().eq_ignore_ascii_case(t))).collect()
        } else {
            (0..targets.len()).collect()
        };
        let rows: Vec<Vec<String>> = rows.into_iter().map(|row| indexes.iter().map(|&i| row.get(i).cloned().unwrap_or_default()).collect()).collect();
        let id = ws.next();
        let job = backup::Job::new(id, format!("Nhập vào {}", plan.table), ws.ctx.clone());
        ws.open_job(plan.conn, &plan.db, job.clone());
        let (empty_is_null, truncate) = (plan.empty_is_null, plan.truncate);
        match ws.spec(plan.conn, &plan.db, ssh) {
            Ok(spec) => {
                ws.spawn(async move {
                    job.set(backup::Stage::Working("Đang nhập"));
                    let result = async {
                        let client = spec.open().await?;
                        let progress = transfer::Progress::default();
                        let count = rows.len();
                        job.note(format!("{count} dòng vào {table}"));
                        let watcher = progress.clone();
                        let job_ref = job.clone();
                        let ticker = tokio::spawn(async move {
                            loop {
                                tokio::time::sleep(Duration::from_millis(300)).await;
                                let done = watcher.rows.load(std::sync::atomic::Ordering::Relaxed);
                                job_ref.permille.store(done * 1000 / count.max(1) as u64, std::sync::atomic::Ordering::Relaxed);
                                job_ref.ctx.request_repaint();
                            }
                        });
                        let result = transfer::import_csv(&client, family, &table, &targets, rows, empty_is_null, truncate, &progress).await;
                        ticker.abort();
                        result.map(|n| format!("Đã nhập {n} dòng vào {table}"))
                    }
                    .await;
                    job.finish(result);
                });
            }
            Err(error) => job.finish(Err(error)),
        }
    }
    !(ok || cancel || close)
}

// ───────────────────────────── Backup / restore ─────────────────────────────

fn check(ui: &mut egui::Ui, value: &mut bool, label: &str) {
    design::checkbox(ui, value, label);
}

fn is_local_backup_target(connection: &Connection, family: Family) -> bool {
    connection.family() == family
        && connection.ssh_host.is_none()
        && matches!(connection.host.trim(), "127.0.0.1" | "localhost" | "::1")
}

fn backup_dialog(ws: &mut Workspace, ctx: &egui::Context, b: &mut BackupDialog, ssh: &mut ssh::Workspace) -> bool {
    let palette = design::colors(ctx);
    let mut start = false;
    let mut cancel = false;
    let mut choose = false;
    let source = ws.conn(b.conn).map(|c| c.title()).unwrap_or_default();
    let over_ssh = ws.conn(b.conn).is_some_and(|c| c.ssh_host.is_some());
    let locals: Vec<(u64, String)> = ws.conns.list.iter().filter(|c| is_local_backup_target(c, b.family)).map(|c| (c.id, c.title())).collect();
    let close = egui::Modal::new(egui::Id::new("db-backup"))
        .frame(design::dialog(ctx).inner_margin(Margin::same(0)))
        .backdrop_color(design::backdrop())
        .show(ctx, |ui| {
            ui.set_width(620.0);
            egui::Frame::new().inner_margin(Margin { left: 24, right: 24, top: 20, bottom: 12 }).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (icon, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                    ui.painter().rect_filled(icon, 10, palette.accent_soft);
                    design::paint_icon(ui.painter(), icon.shrink(9.0), Icon::Download, palette.accent);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(design::headline(format!("Sao lưu {}", b.db), 18.0));
                        ui.label(design::note(format!("{source}{}", if over_ssh { " · qua SSH" } else { "" })));
                    });
                });
            });
            design::divider(ui);
            egui::ScrollArea::vertical().max_height((ctx.screen_rect().height() - 220.0).max(260.0)).show(ui, |ui| {
                egui::Frame::new().inner_margin(Margin::symmetric(24, 14)).show(ui, |ui| {
                    let full = ui.available_width();
                    match b.family {
                        Family::Postgres | Family::MySql => {
                            let options = [(true, "Về database local"), (false, "Chỉ lưu file")];
                            if let Some(choice) = design::segmented(ui, &options, b.to_local, true) {
                                b.to_local = choice;
                            }
                            ui.add_space(12.0);
                            if b.to_local {
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 12.0;
                                    let half = (full - 12.0) / 2.0;
                                    field(ui, "Khôi phục vào máy chủ", half, |ui, w| {
                                        let selected = b.target.and_then(|id| locals.iter().find(|(c, _)| *c == id)).map(|(_, t)| t.clone()).unwrap_or_else(|| "Chọn kết nối local".into());
                                        egui::ComboBox::from_id_salt("backup-target").selected_text(selected).width(w).show_ui(ui, |ui| {
                                            for (id, title) in &locals {
                                                if ui.selectable_label(b.target == Some(*id), title).clicked() {
                                                    b.target = Some(*id);
                                                }
                                            }
                                        });
                                    });
                                    field(ui, "Tên database mới", half, |ui, w| {
                                        ui.add(input(&mut b.new_name, "odoo_copy", w));
                                    });
                                });
                                ui.add_space(4.0);
                                if b.family == Family::Postgres {
                                    ui.label(design::note("Chỉ tạo database mới. Nếu trùng tên, hãy chọn tên khác."));
                                } else {
                                    check(ui, &mut b.replace, "Ghi đè nếu database này đã có ở local");
                                }
                                check(ui, &mut b.keep_file, "Giữ lại file sao lưu");
                            }
                            if !b.to_local || b.keep_file {
                                ui.add_space(6.0);
                                field(ui, "File sao lưu", full, |ui, w| {
                                    ui.horizontal(|ui| {
                                        let mut text = b.file.display().to_string();
                                        if ui.add(input(&mut text, "", w - 96.0)).changed() {
                                            b.file = PathBuf::from(text);
                                        }
                                        if ui.add(design::secondary("Chọn…")).clicked() {
                                            choose = true;
                                        }
                                    });
                                });
                            }
                        }
                        Family::Sqlite => {
                            field(ui, "Lưu vào", full, |ui, w| {
                                ui.horizontal(|ui| {
                                    let mut text = b.file.display().to_string();
                                    if ui.add(input(&mut text, "", w - 96.0)).changed() {
                                        b.file = PathBuf::from(text);
                                    }
                                    if ui.add(design::secondary("Chọn…")).clicked() {
                                        choose = true;
                                    }
                                });
                            });
                        }
                        Family::SqlServer => {
                            field(ui, "Đường dẫn trên máy chủ", full, |ui, w| {
                                ui.add(input(&mut b.server_path, "", w));
                            });
                        }
                        Family::ClickHouse => {
                            ui.label(design::note("ClickHouse sao lưu bằng lệnh BACKUP trên máy chủ. Mở query và chạy:\nBACKUP DATABASE tên TO Disk('backups', 'file.zip')"));
                        }
                    }
                    if b.family == Family::Postgres {
                        ui.add_space(8.0);
                        if ui.add(design::quiet(if b.advanced { "Ẩn tuỳ chọn nâng cao" } else { "Tuỳ chọn nâng cao" })).clicked() {
                            b.advanced = !b.advanced;
                        }
                        if b.advanced {
                            advanced_dump(ui, &mut b.options, b.to_local);
                            if b.to_local {
                                ui.add_space(8.0);
                                ui.label(design::caption("KHÔI PHỤC"));
                                advanced_restore(ui, &mut b.restore, false);
                            }
                        }
                    }
                });
            });
            design::divider(ui);
            egui::Frame::new().inner_margin(Margin::symmetric(24, 12)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let enabled = match b.family {
                            Family::ClickHouse => false,
                            Family::Postgres | Family::MySql if b.to_local => b.target.is_some() && !b.new_name.trim().is_empty(),
                            _ => true,
                        };
                        if ui.add_enabled(enabled, design::primary(ui.ctx(), "Bắt đầu sao lưu")).clicked() {
                            start = true;
                        }
                        if ui.add(design::secondary("Huỷ")).clicked() {
                            cancel = true;
                        }
                    });
                });
            });
        })
        .should_close();
    if choose {
        let name = b.file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        ws.pick(Pick::BackupFile, Some(name), crate::run::Picker::File);
    }
    if start {
        start_backup(ws, b, ssh);
        return false;
    }
    !(cancel || close)
}

fn advanced_dump(ui: &mut egui::Ui, o: &mut DumpOptions, to_local: bool) {
    let palette = design::colors(ui.ctx());
    ui.add_space(6.0);
    if !to_local {
        ui.label(design::caption("ĐỊNH DẠNG"));
        let options: Vec<(DumpFormat, &str)> = DumpFormat::ALL.iter().map(|f| (*f, f.label())).collect();
        if let Some(format) = design::segmented(ui, &options, o.format, true) {
            o.format = format;
        }
        ui.add_space(6.0);
    }
    ui.horizontal(|ui| {
        ui.label(RichText::new("Mức nén (0 = tự động)").size(12.5));
        ui.add(egui::DragValue::new(&mut o.compress_level).range(0..=9));
        ui.add_space(12.0);
        ui.label(RichText::new("Số luồng").size(12.5));
        ui.add(egui::DragValue::new(&mut o.jobs).range(1..=16));
    });
    ui.add_space(6.0);
    ui.label(design::caption("PHẦN"));
    let sections = [(Sections::All, "Tất cả"), (Sections::SchemaOnly, "Chỉ cấu trúc"), (Sections::DataOnly, "Chỉ dữ liệu")];
    if let Some(s) = design::segmented(ui, &sections, o.sections, true) {
        o.sections = s;
    }
    ui.add_space(6.0);
    ui.label(design::caption("KHÔNG LƯU"));
    ui.columns(2, |cols| {
        check(&mut cols[0], &mut o.no_owner, "Owner (--no-owner)");
        check(&mut cols[0], &mut o.no_privileges, "Quyền (--no-privileges)");
        check(&mut cols[0], &mut o.no_tablespaces, "Tablespace");
        check(&mut cols[0], &mut o.no_comments, "Comment");
        check(&mut cols[0], &mut o.no_blobs, "Large objects");
        check(&mut cols[1], &mut o.no_publications, "Publication");
        check(&mut cols[1], &mut o.no_subscriptions, "Subscription");
        check(&mut cols[1], &mut o.no_security_labels, "Security label");
        check(&mut cols[1], &mut o.no_unlogged_data, "Dữ liệu bảng unlogged");
    });
    ui.add_space(6.0);
    ui.label(design::caption("CÂU LỆNH"));
    ui.columns(2, |cols| {
        check(&mut cols[0], &mut o.inserts, "INSERT thay cho COPY");
        check(&mut cols[0], &mut o.column_inserts, "INSERT kèm tên cột");
        check(&mut cols[0], &mut o.on_conflict_do_nothing, "ON CONFLICT DO NOTHING");
        check(&mut cols[1], &mut o.clean, "DROP trước khi tạo (SQL thuần)");
        check(&mut cols[1], &mut o.if_exists, "IF EXISTS");
        check(&mut cols[1], &mut o.create, "Kèm CREATE DATABASE");
        check(&mut cols[1], &mut o.quote_all, "Bọc mọi tên trong dấu nháy");
    });
    ui.add_space(6.0);
    ui.label(design::caption("ĐỐI TƯỢNG (phân tách bằng dấu phẩy, hỗ trợ *)"));
    let full = ui.available_width();
    for (label, value) in [
        ("Chỉ schema", &mut o.schemas),
        ("Bỏ schema", &mut o.exclude_schemas),
        ("Chỉ bảng", &mut o.tables),
        ("Bỏ bảng", &mut o.exclude_tables),
        ("Bỏ dữ liệu bảng (giữ cấu trúc)", &mut o.exclude_table_data),
    ] {
        ui.horizontal(|ui| {
            ui.add_sized(vec2(190.0, 26.0), egui::Label::new(RichText::new(label).size(12.5).color(palette.muted)));
            ui.add(input(value, "", full - 200.0));
        });
    }
    ui.horizontal(|ui| {
        ui.add_sized(vec2(190.0, 26.0), egui::Label::new(RichText::new("Encoding / role").size(12.5).color(palette.muted)));
        ui.add(input(&mut o.encoding, "UTF8", 120.0));
        ui.add(input(&mut o.role, "role", 140.0));
    });
}

fn advanced_restore(ui: &mut egui::Ui, o: &mut RestoreOptions, show_jobs: bool) {
    ui.columns(2, |cols| {
        check(&mut cols[0], &mut o.no_owner, "Bỏ owner (--no-owner)");
        check(&mut cols[0], &mut o.no_privileges, "Bỏ quyền (--no-privileges)");
        check(&mut cols[0], &mut o.no_tablespaces, "Bỏ tablespace");
        check(&mut cols[0], &mut o.no_comments, "Bỏ comment");
        check(&mut cols[1], &mut o.clean, "DROP đối tượng trước (--clean)");
        check(&mut cols[1], &mut o.if_exists, "IF EXISTS");
        check(&mut cols[1], &mut o.single_transaction, "Một transaction");
        check(&mut cols[1], &mut o.disable_triggers, "Tắt trigger khi nạp");
        check(&mut cols[1], &mut o.exit_on_error, "Dừng khi gặp lỗi");
    });
    ui.horizontal(|ui| {
        if show_jobs {
            ui.label(RichText::new("Số luồng khôi phục").size(12.5));
            ui.add(egui::DragValue::new(&mut o.jobs).range(1..=32));
            ui.add_space(12.0);
        }
        ui.label(RichText::new("Role").size(12.5));
        ui.add(input(&mut o.role, "", 140.0));
    });
    let sections = [(Sections::All, "Tất cả"), (Sections::SchemaOnly, "Chỉ cấu trúc"), (Sections::DataOnly, "Chỉ dữ liệu")];
    if let Some(s) = design::segmented(ui, &sections, o.sections, true) {
        o.sections = s;
    }
}

pub fn start_backup(ws: &mut Workspace, b: &BackupDialog, ssh: &mut ssh::Workspace) {
    let id = ws.next();
    let title = if b.to_local { format!("Sao lưu {} về {}", b.db, b.new_name.trim()) } else { format!("Sao lưu {}", b.db) };
    let job = backup::Job::new(id, title, ws.ctx.clone());
    ws.open_job(b.conn, &b.db, job.clone());
    let spec = match ws.spec(b.conn, &b.db, ssh) {
        Ok(spec) => spec,
        Err(error) => return job.finish(Err(error)),
    };
    let mut target_conn = None;
    let target_spec = if b.to_local && matches!(b.family, Family::Postgres | Family::MySql) {
        let Some(target) = b.target.filter(|id| ws.conn(*id).is_some_and(|c| is_local_backup_target(c, b.family))) else {
            return job.finish(Err("Chọn kết nối database local trực tiếp, không qua SSH.".into()));
        };
        if target == b.conn && b.new_name.trim() == b.db {
            return job.finish(Err("Tên database đích phải khác database nguồn.".into()));
        }
        target_conn = Some(target);
        let maintenance = if b.family == Family::Postgres { "postgres" } else { "" };
        match ws.spec(target, maintenance, ssh) {
            Ok(spec) => Some(spec),
            Err(error) => return job.finish(Err(error)),
        }
    } else {
        None
    };
    let tx = ws.tx.clone();
    let file = b.file.clone();
    let keep = !b.to_local || b.keep_file;
    let database = b.db.clone();
    let new_name = b.new_name.trim().to_owned();
    let replace = b.family != Family::Postgres && b.replace;
    let options = b.options.clone();
    let restore = b.restore.clone();
    let server_path = b.server_path.clone();
    match b.family {
        Family::Postgres => ws.spawn(async move {
            let prepared = async {
                job.note("Kết nối tới máy chủ…");
                let tunnel = spec.tunnel().await?;
                let mut endpoint = spec.endpoint.clone();
                endpoint.init_sql.clear();
                endpoint.read_only = true;
                if let Some(t) = &tunnel {
                    endpoint.host = "127.0.0.1".into();
                    endpoint.port = t.port;
                }
                let client = Client::connect(&endpoint).await?;
                let major = match &client {
                    Client::Postgres(pg) => pg.major(),
                    _ => 0,
                };
                if let Ok(outcome) = client.run(&format!("SELECT pg_size_pretty(pg_database_size({}))", Family::Postgres.quote_literal(&database)), 1).await {
                    if let Some(size) = outcome.sets.first().and_then(|s| s.rows.first()).and_then(|r| r.first().cloned().flatten()) {
                        job.note(format!("Kích thước database trên máy chủ: {size}"));
                    }
                }
                drop(client);
                let target = match target_spec {
                    Some(target) => {
                        let tunnel = target.tunnel().await?;
                        let mut endpoint = target.endpoint.clone();
                        if let Some(t) = &tunnel {
                            endpoint.host = "127.0.0.1".into();
                            endpoint.port = t.port;
                        }
                        Some(backup::LocalTarget { endpoint, database: new_name, replace })
                    }
                    None => None,
                };
                let remote = tunnel.map(|t| (t.session.clone(), spec.endpoint.host.clone(), spec.endpoint.port));
                Ok::<_, String>((backup::Source { endpoint, database: database.clone(), server_major: major, remote }, target))
            }
            .await;
            match prepared {
                Ok((source, target)) => {
                    let plan = backup::BackupPlan { options, file: keep.then_some(file), target, restore };
                    backup::backup_postgres(job.clone(), source, plan).await;
                    if let Some(conn) = target_conn.filter(|_| matches!(job.stage(), backup::Stage::Done)) {
                        let _ = tx.send(Msg::RefreshTree { conn, db: None });
                        job.ctx.request_repaint();
                    }
                }
                Err(error) => job.finish(Err(error)),
            }
        }),
        Family::MySql => ws.spawn(async move {
            let prepared = async {
                let tunnel = spec.tunnel().await?;
                let mut endpoint = spec.endpoint.clone();
                if let Some(t) = &tunnel {
                    endpoint.host = "127.0.0.1".into();
                    endpoint.port = t.port;
                }
                let target = match target_spec {
                    Some(target) => {
                        let tunnel = target.tunnel().await?;
                        let mut endpoint = target.endpoint.clone();
                        if let Some(t) = &tunnel {
                            endpoint.host = "127.0.0.1".into();
                            endpoint.port = t.port;
                        }
                        Some(backup::LocalTarget { endpoint, database: new_name, replace })
                    }
                    None => None,
                };
                Ok::<_, String>((endpoint, target, tunnel))
            }
            .await;
            match prepared {
                Ok((endpoint, target, _tunnel)) => {
                    let file = if keep { file } else { std::env::temp_dir().join(format!("mapai-mysql-{}.sql", job.id)) };
                    backup::backup_mysql(job.clone(), endpoint, database, file, target).await;
                    if let Some(conn) = target_conn.filter(|_| matches!(job.stage(), backup::Stage::Done)) {
                        let _ = tx.send(Msg::RefreshTree { conn, db: None });
                        job.ctx.request_repaint();
                    }
                }
                Err(error) => job.finish(Err(error)),
            }
        }),
        Family::Sqlite => ws.spawn(async move {
            match spec.open().await {
                Ok(client) => backup::backup_sqlite(job, Arc::new(client), file).await,
                Err(error) => job.finish(Err(error)),
            }
        }),
        Family::SqlServer => ws.spawn(async move {
            match spec.open().await {
                Ok(client) => backup::backup_sqlserver(job, Arc::new(client), database, server_path).await,
                Err(error) => job.finish(Err(error)),
            }
        }),
        Family::ClickHouse => job.finish(Err("ClickHouse: dùng lệnh BACKUP trong query.".into())),
    }
}

fn restore_dialog(ws: &mut Workspace, ctx: &egui::Context, r: &mut RestoreDialog, ssh: &mut ssh::Workspace) -> bool {
    let palette = design::colors(ctx);
    let mut start = false;
    let mut cancel = false;
    let mut choose = false;
    let target = ws.conn(r.conn).map(|c| c.title()).unwrap_or_default();
    let databases: Vec<String> = ws.tree.get(&r.conn).map(|n| n.dbs.iter().map(|d| d.name.clone()).collect()).unwrap_or_default();
    let close = modal(ctx, "db-restore", 560.0, |ui| {
        ui.label(design::headline("Khôi phục database", 18.0));
        ui.label(design::note(target.clone()));
        ui.add_space(12.0);
        let full = ui.available_width();
        field(ui, "File sao lưu", full, |ui, w| {
            ui.horizontal(|ui| {
                let name = r.file.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "Chưa chọn".into());
                ui.add_sized(vec2(w - 96.0, 28.0), egui::Label::new(RichText::new(name).size(12.5).color(palette.muted)).truncate());
                if ui.add(design::secondary("Chọn…")).clicked() {
                    choose = true;
                }
            });
        });
        ui.add_space(8.0);
        let options = [(true, "Database mới"), (false, "Database có sẵn")];
        if let Some(choice) = design::segmented(ui, &options, r.create, true) {
            r.create = choice;
        }
        ui.add_space(8.0);
        if r.create {
            field(ui, "Tên database mới", full, |ui, w| {
                ui.add(input(&mut r.database, "odoo_restore", w));
            });
            check(ui, &mut r.replace, "Ghi đè nếu đã tồn tại");
        } else {
            egui::ComboBox::from_id_salt("restore-db").selected_text(if r.database.is_empty() { "Chọn database" } else { &r.database }).width(full).show_ui(ui, |ui| {
                for db in &databases {
                    if ui.selectable_label(*db == r.database, db).clicked() {
                        r.database = db.clone();
                    }
                }
            });
        }
        ui.add_space(8.0);
        if ui.add(design::quiet(if r.advanced { "Ẩn tuỳ chọn nâng cao" } else { "Tuỳ chọn nâng cao" })).clicked() {
            r.advanced = !r.advanced;
        }
        if r.advanced {
            advanced_restore(ui, &mut r.options, true);
        }
        (start, cancel) = buttons(ui, "Khôi phục", r.file.is_some() && !r.database.trim().is_empty());
    });
    if choose {
        ws.pick(Pick::RestoreFile, None, crate::run::Picker::File);
    }
    if start {
        let id = ws.next();
        let file = r.file.clone().expect("file");
        let database = r.database.trim().to_owned();
        let job = backup::Job::new(id, format!("Khôi phục vào {database}"), ws.ctx.clone());
        ws.open_job(r.conn, &database, job.clone());
        match ws.spec(r.conn, "postgres", ssh) {
            Ok(spec) => {
                let (create, replace, options) = (r.create, r.replace, r.options.clone());
                let conn = r.conn;
                let refresh_db = (!create).then(|| database.clone());
                let tx = ws.tx.clone();
                ws.spawn(async move {
                    let prepared = async {
                        let tunnel = spec.tunnel().await?;
                        let mut endpoint = spec.endpoint.clone();
                        if let Some(t) = &tunnel {
                            endpoint.host = "127.0.0.1".into();
                            endpoint.port = t.port;
                        }
                        let client = Client::connect(&endpoint).await?;
                        let major = match &client {
                            Client::Postgres(pg) => pg.major(),
                            _ => 0,
                        };
                        Ok::<_, String>((endpoint, major, tunnel))
                    }
                    .await;
                    match prepared {
                        Ok((endpoint, major, _tunnel)) => {
                            backup::restore_postgres(job.clone(), backup::RestorePlan { file, endpoint, database, create, replace, options, server_major: major }).await;
                            if matches!(job.stage(), backup::Stage::Done) {
                                let _ = tx.send(Msg::RefreshTree { conn, db: refresh_db });
                                job.ctx.request_repaint();
                            }
                        }
                        Err(error) => job.finish(Err(error)),
                    }
                });
            }
            Err(error) => job.finish(Err(error)),
        }
        return false;
    }
    !(cancel || close)
}

// ───────────────────────────── File panel results ─────────────────────────────

pub fn picked(ws: &mut Workspace, pick: Pick, path: PathBuf, ssh: &mut ssh::Workspace) {
    match pick {
        Pick::SqliteFile => {
            if let Some(Dialog::Connection(editor)) = &mut ws.dialog {
                editor.connection.database = path.display().to_string();
            }
        }
        Pick::BackupFile => {
            if let Some(Dialog::Backup(b)) = &mut ws.dialog {
                b.file = path;
            }
        }
        Pick::RestoreFile => {
            if let Some(Dialog::Restore(r)) = &mut ws.dialog {
                if r.database.is_empty() && r.create {
                    r.database = path.file_stem().map(|s| s.to_string_lossy().replace(['.', ' ', '-'], "_")).unwrap_or_default();
                }
                r.file = Some(path);
            }
        }
        Pick::ImportFile => {
            if let Some(Dialog::Import(plan)) = &mut ws.dialog {
                match std::fs::metadata(&path) {
                    Ok(meta) if meta.len() > 512 * 1024 * 1024 => plan.error = Some("Tệp lớn hơn 512 MB.".into()),
                    _ => match std::fs::read(&path) {
                        Ok(bytes) => {
                            let text = String::from_utf8_lossy(&bytes);
                            let text = text.trim_start_matches('\u{feff}');
                            plan.delimiter = transfer::sniff_delimiter(text);
                            plan.rows = transfer::parse_csv(text, plan.delimiter);
                            plan.file = Some(path);
                            plan.error = None;
                        }
                        Err(error) => plan.error = Some(error.to_string()),
                    },
                }
            }
        }
        Pick::OpenSql(tab) => match std::fs::read_to_string(&path) {
            Ok(text) => {
                if let Some(t) = ws.tab_mut(tab) {
                    if let super::TabKind::Query(query) = &mut t.kind {
                        query.sql = text;
                        query.path = Some(path);
                    }
                }
            }
            Err(error) => ws.notice = Some((Feedback::Error, error.to_string())),
        },
        Pick::SaveSql(tab) => {
            if let Some(t) = ws.tab_mut(tab) {
                if let super::TabKind::Query(query) = &mut t.kind {
                    match std::fs::write(&path, &query.sql) {
                        Ok(()) => {
                            query.path = Some(path.clone());
                            ws.notice = Some((Feedback::Success, format!("Đã lưu {}", path.display())));
                        }
                        Err(error) => ws.notice = Some((Feedback::Error, error.to_string())),
                    }
                }
            }
        }
        Pick::ExportRows(set, format) => {
            let path = ensure_extension(path, format.extension());
            let result = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(std::path::Path::new(".")))
                .map_err(|e| e.to_string()).and_then(|mut tmp| {
                    let mut writer = transfer::Writer::new(std::io::BufWriter::new(tmp.as_file_mut()), format, "result", Family::Postgres);
                    writer.write(&set.columns, &set.rows).map_err(|e| e.to_string())?;
                    let count = writer.finish(&set.columns).map_err(|e| e.to_string())?;
                    tmp.persist(&path).map_err(|e| e.to_string())?;
                    Ok(count)
                });
            ws.notice = Some(match result {
                Ok(rows) => (Feedback::Success, format!("Đã xuất {rows} dòng ra {}", path.display())),
                Err(error) => (Feedback::Error, error),
            });
        }
        Pick::ExportTo(plan) => {
            let path = ensure_extension(path, plan.format.extension());
            let id = ws.next();
            let job = backup::Job::export(id, format!("Xuất {}", plan.name), ws.ctx.clone());
            ws.open_job(plan.conn, &plan.db, job.clone());
            *job.output.lock().unwrap() = Some(path.clone());
            match ws.spec(plan.conn, &plan.db, ssh) {
                Ok(spec) => ws.spawn(async move {
                    job.set(backup::Stage::Working("Đang xuất"));
                    let result = async {
                        let client = spec.open().await?;
                        if let Some(setup) = &plan.setup {
                            client.run(setup, 1).await?;
                        }
                        let canceller = client.canceller();
                        let progress = transfer::Progress {
                            rows: job.export_rows.clone(),
                            cancel: job.cancel.clone(),
                            ..Default::default()
                        };
                        let watcher = progress.clone();
                        let job_ref = job.clone();
                        let ticker = tokio::spawn(async move {
                            loop {
                                tokio::time::sleep(Duration::from_millis(300)).await;
                                if watcher.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                                    let _ = canceller.cancel().await;
                                    break;
                                }
                                job_ref.bytes.store(watcher.bytes.load(std::sync::atomic::Ordering::Relaxed), std::sync::atomic::Ordering::Relaxed);
                                job_ref.ctx.request_repaint();
                            }
                        });
                        let result = transfer::export(&client, &plan.sql, &path, plan.format, &plan.table, &progress).await;
                        ticker.abort();
                        let size = result.as_ref().ok().and_then(|_| std::fs::metadata(&path).ok()).map_or(0, |m| m.len());
                        job.bytes.store(size, std::sync::atomic::Ordering::Relaxed);
                        result.map(|rows| format!("Đã xuất {rows} dòng ra {}", path.display()))
                    }
                    .await;
                    job.finish(result);
                }),
                Err(error) => job.finish(Err(error)),
            }
        }
    }
}

pub(crate) fn ensure_extension(path: PathBuf, ext: &str) -> PathBuf {
    let ext = ext.trim_start_matches('.');
    if ext.is_empty() {
        return path;
    }
    let matches = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(ext));
    if matches {
        path
    } else {
        let mut os = path.into_os_string();
        os.push(".");
        os.push(ext);
        PathBuf::from(os)
    }
}

#[cfg(test)]
mod tests {
    use super::ensure_extension;
    use std::path::PathBuf;

    #[test]
    fn ensure_extension_appends_format_suffix_when_missing() {
        assert_eq!(
            ensure_extension(PathBuf::from(r"C:\Users\nguye\Downloads\bom_NAN"), "xlsx"),
            PathBuf::from(r"C:\Users\nguye\Downloads\bom_NAN.xlsx")
        );
        assert_eq!(
            ensure_extension(PathBuf::from("bom_NAN.xlsx"), "xlsx"),
            PathBuf::from("bom_NAN.xlsx")
        );
        assert_eq!(
            ensure_extension(PathBuf::from("bom_NAN.XLSX"), "xlsx"),
            PathBuf::from("bom_NAN.XLSX")
        );
        assert_eq!(
            ensure_extension(PathBuf::from("report.2026"), "csv"),
            PathBuf::from("report.2026.csv")
        );
    }
}
