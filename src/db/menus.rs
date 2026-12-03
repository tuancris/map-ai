//! Right-click menus of the connection tree, grouped the way developers
//! work: open → edit → copy / generate SQL → maintenance → dangerous.

use super::driver::{Family, Kind, Object, Structure};
use super::{paint_kind, TreeAct};
use crate::design::{self, Icon};
use eframe::egui::{self, pos2, vec2, Align2, Color32, Rect, Response, Sense, Stroke};

#[derive(Clone, Copy)]
pub enum Glyph {
    I(Icon),
    K(Kind),
    Refresh,
    Warning,
    Code,
    None,
}

fn paint_glyph(ui: &egui::Ui, rect: Rect, glyph: Glyph, color: Color32) {
    let painter = ui.painter();
    match glyph {
        Glyph::I(icon) => design::paint_icon(painter, rect, icon, color),
        Glyph::K(kind) => paint_kind(painter, rect, kind),
        Glyph::Refresh => design::paint_refresh(painter, rect, color, 0.0),
        Glyph::Code => {
            painter.text(rect.center(), Align2::CENTER_CENTER, "</>", design::bold_font(rect.height() * 0.62), color);
        }
        Glyph::Warning => {
            let c = rect.center();
            let s = rect.width() / 14.0;
            let p = |x: f32, y: f32| c + vec2(x * s, y * s);
            painter.add(egui::Shape::closed_line(vec![p(0.0, -6.0), p(6.5, 5.5), p(-6.5, 5.5)], Stroke::new(1.4_f32, color)));
            painter.line_segment([p(0.0, -2.0), p(0.0, 1.8)], Stroke::new(1.4_f32, color));
            painter.circle_filled(p(0.0, 3.8), 0.9 * s, color);
        }
        Glyph::None => {}
    }
}

fn row(ui: &mut egui::Ui, glyph: Glyph, label: &str, hint: &str, danger: bool, chevron: bool) -> Response {
    let palette = design::colors(ui.ctx());
    let width = 252.0;
    let (rect, response) = ui.allocate_exact_size(vec2(width, 28.0), Sense::click());
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 6, if danger { palette.accent_soft } else { palette.hover });
    }
    let color = if danger { palette.accent } else { palette.ink };
    paint_glyph(ui, Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(15.0, 15.0)), glyph, if danger { palette.accent } else { palette.muted });
    ui.painter().text(pos2(rect.left() + 34.0, rect.center().y), Align2::LEFT_CENTER, label, design::font(13.0), color);
    if chevron {
        let c = pos2(rect.right() - 12.0, rect.center().y);
        ui.painter().line(vec![c + vec2(-2.0, -4.0), c + vec2(2.0, 0.0), c + vec2(-2.0, 4.0)], Stroke::new(1.3_f32, palette.faint));
    } else if !hint.is_empty() {
        let galley = ui.painter().layout_no_wrap(hint.to_owned(), design::font(11.0), palette.faint);
        let key = Rect::from_min_size(pos2(rect.right() - galley.size().x - 18.0, rect.center().y - 9.0), vec2(galley.size().x + 10.0, 18.0));
        ui.painter().rect(key, 4, Color32::TRANSPARENT, Stroke::new(1.0_f32, palette.border_strong), egui::StrokeKind::Inside);
        ui.painter().galley(key.center() - galley.size() / 2.0, galley, palette.faint);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A menu entry; closes the menu when clicked.
pub fn item(ui: &mut egui::Ui, glyph: Glyph, label: &str) -> bool {
    let clicked = row(ui, glyph, label, "", false, false).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

pub fn item_hint(ui: &mut egui::Ui, glyph: Glyph, label: &str, hint: &str) -> bool {
    let clicked = row(ui, glyph, label, hint, false, false).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

pub fn danger_item(ui: &mut egui::Ui, glyph: Glyph, label: &str) -> bool {
    let clicked = row(ui, glyph, label, "", true, false).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

/// An entry that opens a nested menu on hover.
pub fn sub(ui: &mut egui::Ui, glyph: Glyph, label: &str, danger: bool, add: impl FnOnce(&mut egui::Ui)) {
    let response = row(ui, glyph, label, "", danger, true);
    egui::containers::menu::SubMenu::new().show(ui, &response, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui);
    });
}

pub fn separator(ui: &mut egui::Ui) {
    let palette = design::colors(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(252.0, 9.0), Sense::hover());
    ui.painter().hline(rect.x_range().shrink(6.0), rect.center().y, Stroke::new(1.0_f32, palette.border));
}

/// What to generate from an object.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gen {
    Select,
    Insert,
    Update,
    Delete,
    Create,
    Call,
    Columns,
}

/// Open → edit → copy / SQL → maintenance → dangerous.
pub fn object_menu(ui: &mut egui::Ui, family: Family, conn: u64, db: &str, schema: &str, object: &Object, acts: &mut Vec<TreeAct>) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let (d, s, o) = (db.to_owned(), schema.to_owned(), object.clone());
    let qualified = family.qualified(schema, &object.name);
    let ctx = ui.ctx().clone();
    let open_sql = |title: &str, sql: String| TreeAct::OpenSql(conn, d.clone(), s.clone(), title.to_owned(), sql);
    match object.kind {
        Kind::Table | Kind::View | Kind::MatView => {
            if item_hint(ui, Glyph::K(Kind::Table), "View Data", &super::keys::label(super::keys::Action::OpenData)) {
                acts.push(TreeAct::Data(conn, d.clone(), s.clone(), o.clone()));
            }
            if item(ui, Glyph::I(Icon::Plus), "View in New Tab") {
                acts.push(TreeAct::DataNewTab(conn, d.clone(), s.clone(), o.clone()));
            }
            let edit = match object.kind {
                Kind::Table => "Structure",
                Kind::View => "Edit View",
                _ => "Edit Materialized View",
            };
            if item(ui, Glyph::I(Icon::Edit), edit) {
                if object.kind == Kind::Table {
                    acts.push(TreeAct::Structure(conn, d.clone(), s.clone(), o.clone()));
                } else {
                    acts.push(TreeAct::Ddl(conn, d.clone(), s.clone(), o.clone()));
                }
            }
            if item_hint(ui, Glyph::I(Icon::Terminal), "New Query", &super::keys::label(super::keys::Action::NewQuery)) {
                acts.push(TreeAct::Generate(conn, d.clone(), s.clone(), o.clone(), Gen::Select, false));
            }
            if item_hint(ui, Glyph::Refresh, "Refresh", &super::keys::label(super::keys::Action::Refresh)) {
                acts.push(TreeAct::Refresh(conn, Some(d.clone())));
            }
            if item(ui, Glyph::I(Icon::Upload), "Export Data…") {
                acts.push(TreeAct::Export(conn, d.clone(), s.clone(), o.clone()));
            }
            separator(ui);
            sub(ui, Glyph::I(Icon::Grid), "Structure tools", false, |ui| {
                for (label, section) in [("Columns", 0usize), ("Indexes", 1), ("Constraints", 2), ("Triggers", 3)] {
                    if item(ui, Glyph::None, label) {
                        acts.push(TreeAct::StructureAt(conn, d.clone(), s.clone(), o.clone(), section));
                    }
                }
                if item(ui, Glyph::Code, "View DDL") {
                    acts.push(TreeAct::Ddl(conn, d.clone(), s.clone(), o.clone()));
                }
                if object.kind == Kind::Table {
                    separator(ui);
                    if item(ui, Glyph::I(Icon::Plus), "Add Column…") {
                        acts.push(open_sql("Add column", add_column(family, &qualified)));
                    }
                    if item(ui, Glyph::I(Icon::Plus), "Create Index…") {
                        acts.push(open_sql("Create index", create_index(family, &qualified, &object.name)));
                    }
                }
                if item(ui, Glyph::I(Icon::Edit), "Rename…") {
                    acts.push(open_sql("Rename", rename(family, object, &qualified)));
                }
            });
            sub(ui, Glyph::I(Icon::Copy), "Copy", false, |ui| {
                if item(ui, Glyph::None, "Name") {
                    ctx.copy_text(object.name.clone());
                }
                if item(ui, Glyph::None, "Qualified Name") {
                    ctx.copy_text(qualified.clone());
                }
                if item(ui, Glyph::None, "Column Names") {
                    acts.push(TreeAct::Generate(conn, d.clone(), s.clone(), o.clone(), Gen::Columns, true));
                }
                if item(ui, Glyph::None, "SELECT Statement") {
                    acts.push(TreeAct::Generate(conn, d.clone(), s.clone(), o.clone(), Gen::Select, true));
                }
                if object.kind == Kind::Table && item(ui, Glyph::None, "INSERT Statement") {
                    acts.push(TreeAct::Generate(conn, d.clone(), s.clone(), o.clone(), Gen::Insert, true));
                }
                if item(ui, Glyph::None, "DDL") {
                    acts.push(TreeAct::Generate(conn, d.clone(), s.clone(), o.clone(), Gen::Create, true));
                }
            });
            sub(ui, Glyph::I(Icon::Download), "Data tools", false, |ui| {
                if item(ui, Glyph::I(Icon::Upload), "Export Data…") {
                    acts.push(TreeAct::Export(conn, d.clone(), s.clone(), o.clone()));
                }
                if object.kind == Kind::Table && item(ui, Glyph::I(Icon::Download), "Import CSV…") {
                    acts.push(TreeAct::Import(conn, d.clone(), s.clone(), o.clone()));
                }
                if item(ui, Glyph::None, "Count Rows") {
                    acts.push(TreeAct::Scalar(conn, d.clone(), format!("SELECT count(*) FROM {qualified}"), format!("{} dòng trong {}", "{}", object.name)));
                }
                if let Some(sql) = size_sql(family, schema, &object.name, &qualified) {
                    if item(ui, Glyph::None, "Table Size") {
                        acts.push(TreeAct::Scalar(conn, d.clone(), sql, format!("{}: {}", object.name, "{}")));
                    }
                }
            });
            sub(ui, Glyph::Code, "SQL and code", false, |ui| {
                let gens: &[(Gen, &str)] = if object.kind == Kind::Table {
                    &[(Gen::Select, "SELECT"), (Gen::Insert, "INSERT"), (Gen::Update, "UPDATE"), (Gen::Delete, "DELETE"), (Gen::Create, "CREATE (DDL)")]
                } else {
                    &[(Gen::Select, "SELECT"), (Gen::Create, "CREATE (DDL)")]
                };
                for (gen, label) in gens {
                    if item(ui, Glyph::None, label) {
                        acts.push(TreeAct::Generate(conn, d.clone(), s.clone(), o.clone(), *gen, false));
                    }
                }
            });
            let maintenance = maintenance(family, object.kind, &qualified);
            if !maintenance.is_empty() {
                let label = if object.kind == Kind::Table { "Table management" } else { "View management" };
                sub(ui, Glyph::I(Icon::Settings), label, false, |ui| {
                    for (label, sql) in &maintenance {
                        if item(ui, Glyph::None, label) {
                            acts.push(TreeAct::RunSql(conn, d.clone(), sql.clone(), format!("Đã chạy {label} trên {}", object.name)));
                        }
                    }
                });
            }
            separator(ui);
            sub(ui, Glyph::Warning, "Dangerous operations", true, |ui| {
                if object.kind == Kind::Table && danger_item(ui, Glyph::None, "Truncate…") {
                    acts.push(TreeAct::Truncate(conn, d.clone(), s.clone(), o.clone()));
                }
                if danger_item(ui, Glyph::I(Icon::Close), &format!("Drop {}", object.kind.noun())) {
                    acts.push(TreeAct::DropObject(conn, d.clone(), s.clone(), o.clone()));
                }
                if family == Family::Postgres && danger_item(ui, Glyph::I(Icon::Close), &format!("Drop {} CASCADE", object.kind.noun())) {
                    acts.push(TreeAct::DropCascade(conn, d.clone(), s.clone(), o.clone()));
                }
            });
        }
        Kind::Function | Kind::Procedure => {
            let noun = if object.kind == Kind::Function { "Function" } else { "Procedure" };
            if item(ui, Glyph::I(Icon::Edit), &format!("Edit {noun}")) {
                acts.push(TreeAct::Ddl(conn, d.clone(), s.clone(), o.clone()));
            }
            if item(ui, Glyph::Code, "View Source") {
                acts.push(TreeAct::Ddl(conn, d.clone(), s.clone(), o.clone()));
            }
            if item(ui, Glyph::I(Icon::Send), if object.kind == Kind::Function { "Execute (SELECT)" } else { "Execute (CALL)" }) {
                acts.push(TreeAct::Generate(conn, d.clone(), s.clone(), o.clone(), Gen::Call, false));
            }
            if item_hint(ui, Glyph::I(Icon::Terminal), "New Query", &super::keys::label(super::keys::Action::NewQuery)) {
                acts.push(open_sql("Query", String::new()));
            }
            if item_hint(ui, Glyph::Refresh, "Refresh", &super::keys::label(super::keys::Action::Refresh)) {
                acts.push(TreeAct::Refresh(conn, Some(d.clone())));
            }
            separator(ui);
            sub(ui, Glyph::I(Icon::Copy), "Copy Name", false, |ui| {
                if item(ui, Glyph::None, "Name") {
                    ctx.copy_text(object.name.clone());
                }
                if item(ui, Glyph::None, "Qualified Name") {
                    ctx.copy_text(qualified.clone());
                }
                if !object.detail.is_empty() && item(ui, Glyph::None, "Signature") {
                    ctx.copy_text(format!("{qualified}({})", object.detail));
                }
                if item(ui, Glyph::None, "Call Statement") {
                    ctx.copy_text(call_statement(family, object, &qualified));
                }
                if item(ui, Glyph::None, "Source (DDL)") {
                    acts.push(TreeAct::Generate(conn, d.clone(), s.clone(), o.clone(), Gen::Create, true));
                }
            });
            if item(ui, Glyph::I(Icon::Edit), "Rename…") {
                acts.push(open_sql("Rename", rename(family, object, &qualified)));
            }
            separator(ui);
            if danger_item(ui, Glyph::I(Icon::Close), &format!("Drop {noun}")) {
                acts.push(TreeAct::DropObject(conn, d.clone(), s.clone(), o.clone()));
            }
            if family == Family::Postgres && danger_item(ui, Glyph::I(Icon::Close), &format!("Drop {noun} CASCADE")) {
                acts.push(TreeAct::DropCascade(conn, d.clone(), s.clone(), o.clone()));
            }
        }
        Kind::Sequence => {
            if item(ui, Glyph::Code, "View Source") {
                acts.push(TreeAct::Ddl(conn, d.clone(), s.clone(), o.clone()));
            }
            if family == Family::Postgres {
                if item(ui, Glyph::None, "Current Value") {
                    acts.push(TreeAct::Scalar(conn, d.clone(), format!("SELECT COALESCE(last_value::text, 'chưa dùng') FROM {qualified}"), format!("{}: {}", object.name, "{}")));
                }
                if item(ui, Glyph::I(Icon::Edit), "Reset / Set Value…") {
                    acts.push(open_sql("Sequence", format!("ALTER SEQUENCE {qualified} RESTART WITH 1;\n-- SELECT setval('{qualified}', (SELECT max(id) FROM some_table));\n")));
                }
            }
            if item(ui, Glyph::I(Icon::Copy), "Copy Name") {
                ctx.copy_text(object.name.clone());
            }
            if item_hint(ui, Glyph::Refresh, "Refresh", &super::keys::label(super::keys::Action::Refresh)) {
                acts.push(TreeAct::Refresh(conn, Some(d.clone())));
            }
            separator(ui);
            if danger_item(ui, Glyph::I(Icon::Close), "Drop Sequence") {
                acts.push(TreeAct::DropObject(conn, d.clone(), s.clone(), o.clone()));
            }
        }
        Kind::Type | Kind::Trigger => {
            if item(ui, Glyph::Code, "View Source") {
                acts.push(TreeAct::Ddl(conn, d.clone(), s.clone(), o.clone()));
            }
            if object.kind == Kind::Trigger && family == Family::Postgres {
                let table = family.qualified(schema, &object.detail);
                let name = family.quote_ident(&object.name);
                if item(ui, Glyph::I(Icon::Check), "Enable Trigger") {
                    acts.push(TreeAct::RunSql(conn, d.clone(), format!("ALTER TABLE {table} ENABLE TRIGGER {name}"), format!("Đã bật trigger {}", object.name)));
                }
                if item(ui, Glyph::I(Icon::Stop), "Disable Trigger") {
                    acts.push(TreeAct::RunSql(conn, d.clone(), format!("ALTER TABLE {table} DISABLE TRIGGER {name}"), format!("Đã tắt trigger {}", object.name)));
                }
            }
            if item(ui, Glyph::I(Icon::Copy), "Copy Name") {
                ctx.copy_text(object.name.clone());
            }
            if item_hint(ui, Glyph::Refresh, "Refresh", &super::keys::label(super::keys::Action::Refresh)) {
                acts.push(TreeAct::Refresh(conn, Some(d.clone())));
            }
            separator(ui);
            if danger_item(ui, Glyph::I(Icon::Close), &format!("Drop {}", object.kind.noun())) {
                acts.push(TreeAct::DropObject(conn, d.clone(), s.clone(), o.clone()));
            }
        }
    }
}

pub fn schema_menu(ui: &mut egui::Ui, family: Family, conn: u64, db: &str, schema: &str, acts: &mut Vec<TreeAct>) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let (d, s) = (db.to_owned(), schema.to_owned());
    if item_hint(ui, Glyph::I(Icon::Terminal), "New Query", &super::keys::label(super::keys::Action::NewQuery)) {
        acts.push(TreeAct::Query(conn, d.clone(), s.clone()));
    }
    if item_hint(ui, Glyph::Refresh, "Refresh", &super::keys::label(super::keys::Action::Refresh)) {
        acts.push(TreeAct::Refresh(conn, Some(d.clone())));
    }
    sub(ui, Glyph::I(Icon::Plus), "Create", false, |ui| {
        let kinds: &[Kind] = match family {
            Family::Postgres => &[Kind::Table, Kind::View, Kind::Function, Kind::Procedure, Kind::Sequence, Kind::Type],
            _ => &[Kind::Table, Kind::View, Kind::Function, Kind::Procedure],
        };
        for kind in kinds {
            if item(ui, Glyph::K(*kind), &format!("New {}", kind.noun())) {
                acts.push(TreeAct::Template(conn, d.clone(), s.clone(), *kind));
            }
        }
    });
    let ctx = ui.ctx().clone();
    if item(ui, Glyph::I(Icon::Copy), "Copy Name") {
        ctx.copy_text(schema.to_owned());
    }
    if family == Family::Postgres {
        separator(ui);
        if item(ui, Glyph::I(Icon::Edit), "Rename Schema…") {
            acts.push(TreeAct::OpenSql(conn, d.clone(), s.clone(), "Rename schema".into(), format!("ALTER SCHEMA {} RENAME TO new_name;\n", family.quote_ident(schema))));
        }
        if item(ui, Glyph::I(Icon::User), "Grant Usage…") {
            let q = family.quote_ident(schema);
            acts.push(TreeAct::OpenSql(conn, d.clone(), s.clone(), "Grant".into(), format!("GRANT USAGE ON SCHEMA {q} TO some_role;\nGRANT SELECT ON ALL TABLES IN SCHEMA {q} TO some_role;\n")));
        }
        separator(ui);
        sub(ui, Glyph::Warning, "Dangerous operations", true, |ui| {
            if danger_item(ui, Glyph::I(Icon::Close), "Drop Schema") {
                acts.push(TreeAct::DropSchema(conn, d.clone(), s.clone(), false));
            }
            if danger_item(ui, Glyph::I(Icon::Close), "Drop Schema CASCADE") {
                acts.push(TreeAct::DropSchema(conn, d.clone(), s.clone(), true));
            }
        });
    }
}

/// SQL text for "SQL and code" / "Copy". `structure` is the table's columns.
pub fn generate(family: Family, schema: &str, object: &Object, structure: Option<&Structure>, gen: Gen, ddl: Option<String>) -> String {
    let qualified = family.qualified(schema, &object.name);
    let columns: Vec<&str> = structure.map(|s| s.columns.iter().map(|c| c.name.as_str()).collect()).unwrap_or_default();
    let quoted: Vec<String> = columns.iter().map(|c| family.quote_ident(c)).collect();
    let keys: Vec<String> = structure
        .map(|s| s.columns.iter().filter(|c| c.primary_key).map(|c| family.quote_ident(&c.name)).collect())
        .unwrap_or_default();
    let keys = if keys.is_empty() { quoted.iter().take(1).cloned().collect() } else { keys };
    match gen {
        Gen::Select => {
            let list = if quoted.is_empty() { "*".to_owned() } else { quoted.join(",\n    ") };
            match family {
                Family::SqlServer => format!("SELECT TOP 100\n    {list}\nFROM {qualified};\n"),
                _ => format!("SELECT\n    {list}\nFROM {qualified}\nLIMIT 100;\n"),
            }
        }
        Gen::Insert => format!(
            "INSERT INTO {qualified} (\n    {}\n) VALUES (\n    {}\n);\n",
            quoted.join(",\n    "),
            columns.iter().map(|c| format!("NULL /* {c} */")).collect::<Vec<_>>().join(",\n    ")
        ),
        Gen::Update => {
            let sets: Vec<String> = structure
                .map(|s| s.columns.iter().filter(|c| !c.primary_key).map(|c| format!("{} = NULL", family.quote_ident(&c.name))).collect())
                .unwrap_or_default();
            let wheres: Vec<String> = keys.iter().map(|k| format!("{k} = NULL")).collect();
            format!("UPDATE {qualified}\nSET {}\nWHERE {};\n", sets.join(",\n    "), wheres.join(" AND "))
        }
        Gen::Delete => {
            let wheres: Vec<String> = keys.iter().map(|k| format!("{k} = NULL")).collect();
            format!("DELETE FROM {qualified}\nWHERE {};\n", wheres.join(" AND "))
        }
        Gen::Columns => columns.join(", "),
        Gen::Create => ddl.unwrap_or_default(),
        Gen::Call => format!("{};\n", call_statement(family, object, &qualified)),
    }
}

/// `SELECT fn(NULL /* a integer */)` / `CALL proc(…)` from the identity arguments.
pub fn call_statement(family: Family, object: &Object, qualified: &str) -> String {
    let args: Vec<String> = object
        .detail
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(|a| format!("NULL /* {a} */"))
        .collect();
    match (family, object.kind) {
        (Family::SqlServer, Kind::Procedure) => format!("EXEC {qualified} {}", args.join(", ")),
        (_, Kind::Procedure) => format!("CALL {qualified}({})", args.join(", ")),
        (Family::Postgres, _) => format!("SELECT * FROM {qualified}({})", args.join(", ")),
        _ => format!("SELECT {qualified}({})", args.join(", ")),
    }
}

fn add_column(family: Family, qualified: &str) -> String {
    match family {
        Family::SqlServer => format!("ALTER TABLE {qualified} ADD new_column NVARCHAR(255) NULL;\n"),
        Family::MySql => format!("ALTER TABLE {qualified} ADD COLUMN new_column VARCHAR(255) NULL;\n"),
        _ => format!("ALTER TABLE {qualified} ADD COLUMN new_column varchar(255);\n"),
    }
}

fn create_index(family: Family, qualified: &str, table: &str) -> String {
    match family {
        Family::Postgres => format!("CREATE INDEX CONCURRENTLY {table}_column_idx ON {qualified} (column_name);\n"),
        _ => format!("CREATE INDEX {table}_column_idx ON {qualified} (column_name);\n"),
    }
}

fn rename(family: Family, object: &Object, qualified: &str) -> String {
    let keyword = match object.kind {
        Kind::Table => "TABLE",
        Kind::View => "VIEW",
        Kind::MatView => "MATERIALIZED VIEW",
        Kind::Function => "FUNCTION",
        Kind::Procedure => "PROCEDURE",
        Kind::Sequence => "SEQUENCE",
        Kind::Type => "TYPE",
        Kind::Trigger => "TRIGGER",
    };
    match family {
        Family::SqlServer => format!("EXEC sp_rename N'{qualified}', N'new_name';\n"),
        Family::MySql if object.kind == Kind::Table || object.kind == Kind::View => format!("RENAME TABLE {qualified} TO new_name;\n"),
        Family::Postgres if matches!(object.kind, Kind::Function | Kind::Procedure) => {
            format!("ALTER {keyword} {qualified}({}) RENAME TO new_name;\n", object.detail)
        }
        _ => format!("ALTER {keyword} {qualified} RENAME TO new_name;\n"),
    }
}

fn size_sql(family: Family, schema: &str, table: &str, qualified: &str) -> Option<String> {
    match family {
        Family::Postgres => Some(format!(
            "SELECT pg_size_pretty(pg_total_relation_size({})) || ' (dữ liệu ' || pg_size_pretty(pg_relation_size({0})) || ')'",
            family.quote_literal(qualified)
        )),
        Family::MySql => Some(format!(
            "SELECT CONCAT(ROUND((data_length + index_length) / 1048576, 2), ' MB') FROM information_schema.tables WHERE table_schema = {} AND table_name = {}",
            if schema.is_empty() { "DATABASE()".to_owned() } else { family.quote_literal(schema) },
            family.quote_literal(table)
        )),
        _ => None,
    }
}

/// Maintenance statements per database family.
fn maintenance(family: Family, kind: Kind, qualified: &str) -> Vec<(&'static str, String)> {
    match (family, kind) {
        (Family::Postgres, Kind::Table) => vec![
            ("Vacuum Analyze", format!("VACUUM (ANALYZE) {qualified}")),
            ("Analyze", format!("ANALYZE {qualified}")),
            ("Reindex", format!("REINDEX TABLE {qualified}")),
            ("Vacuum Full", format!("VACUUM FULL {qualified}")),
        ],
        (Family::Postgres, Kind::MatView) => vec![
            ("Refresh Data", format!("REFRESH MATERIALIZED VIEW {qualified}")),
            ("Refresh Concurrently", format!("REFRESH MATERIALIZED VIEW CONCURRENTLY {qualified}")),
        ],
        (Family::MySql, Kind::Table) => vec![
            ("Analyze Table", format!("ANALYZE TABLE {qualified}")),
            ("Optimize Table", format!("OPTIMIZE TABLE {qualified}")),
            ("Check Table", format!("CHECK TABLE {qualified}")),
        ],
        (Family::SqlServer, Kind::Table) => vec![
            ("Update Statistics", format!("UPDATE STATISTICS {qualified}")),
            ("Rebuild Indexes", format!("ALTER INDEX ALL ON {qualified} REBUILD")),
        ],
        (Family::Sqlite, Kind::Table) => vec![("Analyze", format!("ANALYZE {qualified}"))],
        (Family::ClickHouse, Kind::Table) => vec![("Optimize Final", format!("OPTIMIZE TABLE {qualified} FINAL"))],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::driver::ColumnInfo;

    fn table() -> (Object, Structure) {
        let object = Object { kind: Kind::Table, name: "res_partner".into(), detail: String::new() };
        let structure = Structure {
            columns: vec![
                ColumnInfo { name: "id".into(), primary_key: true, ..Default::default() },
                ColumnInfo { name: "name".into(), ..Default::default() },
            ],
            ..Structure::default()
        };
        (object, structure)
    }

    #[test]
    fn generates_dml_from_columns_and_keys() {
        let (object, structure) = table();
        let select = generate(Family::Postgres, "public", &object, Some(&structure), Gen::Select, None);
        assert_eq!(select, "SELECT\n    \"id\",\n    \"name\"\nFROM \"public\".\"res_partner\"\nLIMIT 100;\n");
        let update = generate(Family::Postgres, "public", &object, Some(&structure), Gen::Update, None);
        assert_eq!(update, "UPDATE \"public\".\"res_partner\"\nSET \"name\" = NULL\nWHERE \"id\" = NULL;\n");
        let top = generate(Family::SqlServer, "dbo", &object, Some(&structure), Gen::Select, None);
        assert!(top.starts_with("SELECT TOP 100"));
    }

    #[test]
    fn builds_call_statements_from_signatures() {
        let function = Object { kind: Kind::Function, name: "f".into(), detail: "a integer, b text".into() };
        assert_eq!(call_statement(Family::Postgres, &function, "\"public\".\"f\""), "SELECT * FROM \"public\".\"f\"(NULL /* a integer */, NULL /* b text */)");
        let procedure = Object { kind: Kind::Procedure, name: "p".into(), detail: String::new() };
        assert_eq!(call_statement(Family::Postgres, &procedure, "p"), "CALL p()");
    }
}
