//! Tab contents: query editor + results, table data, structure, sessions and
//! backup / transfer jobs.

use super::driver::{split, Cell, Client, Family, Kind, Object, Outcome, ResultSet, Structure};
use super::grid::{self, Grid};
use super::{backup, dialogs, editor, keys, Msg, Pick, Tab, TabKind, Workspace};
use crate::design::{self, Feedback, Icon};
use crate::ssh;
use eframe::egui::{self, pos2, vec2, Align, Align2, Frame, Layout, Margin, Rect, RichText, Sense, Stroke};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::PathBuf,
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

pub const PAGE: usize = 500;

// ───────────────────────────── Query tab ─────────────────────────────

pub struct QueryTab {
    pub title: String,
    pub sql: String,
    pub schema: String,
    pub editor: editor::Editor,
    pub client: Option<Arc<Client>>,
    pub connecting: bool,
    pub running: bool,
    pub started: Option<Instant>,
    pub outcome: Option<Outcome>,
    export_plan: Option<dialogs::ExportPlan>,
    pub error: Option<String>,
    pub active_set: usize,
    pub messages: bool,
    pub grid: Grid,
    pub ratio: f32,
    pub path: Option<PathBuf>,
    pub pending: Option<String>,
    pub search_path: Option<String>,
    pub requested: HashSet<String>,
    pub loading_more: bool,
    /// When the last page arrived while more rows remain (cursor open).
    pub cursor_since: Option<Instant>,
    /// The saved query (Queries folder) this tab edits.
    pub saved_id: Option<u64>,
    /// File in `db_results/` holding the last result, kept across restarts.
    pub result_file: Option<String>,
    /// The result changed since it was last written to `result_file`.
    pub result_dirty: bool,
    /// The result was restored from disk: no live cursor behind it.
    pub restored: bool,
}

impl QueryTab {
    pub fn new(sql: String, schema: &str, title: String) -> Self {
        let cursor = sql.len();
        let mut editor = editor::Editor::default();
        editor.place_cursor(cursor);
        Self {
            title,
            sql,
            schema: schema.to_owned(),
            editor,
            client: None,
            connecting: false,
            running: false,
            started: None,
            outcome: None,
            export_plan: None,
            error: None,
            active_set: 0,
            messages: false,
            grid: Grid::default(),
            ratio: 0.42,
            path: None,
            pending: None,
            search_path: (!schema.is_empty()).then(|| schema.to_owned()),
            requested: HashSet::new(),
            loading_more: false,
            cursor_since: None,
            saved_id: None,
            result_file: None,
            result_dirty: false,
            restored: false,
        }
    }
}

fn export_select(sql: &str, family: Family) -> Option<String> {
    let mut parts = split::split(sql, family);
    if parts.len() != 1 {
        return None;
    }
    let text = parts.pop()?.text;
    (matches!(split::keyword(&text).as_str(), "SELECT" | "WITH")
        && crate::tools::sql_guard::read_only(&text, family)).then_some(text)
}

#[test]
fn export_only_replays_one_read_only_select() {
    let pg = Family::Postgres;
    let sql = "SELECT * FROM products WHERE id > 2 ORDER BY id LIMIT 900";
    assert_eq!(export_select(&format!("{sql};"), pg).as_deref(), Some(sql));
    assert!(export_select("WITH x AS (SELECT 1) SELECT * FROM x", pg).is_some());
    for unsafe_sql in ["SELECT 1; SELECT 2", "DELETE FROM t RETURNING *",
        "WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x", "SELECT * INTO tmp FROM t"] {
        assert!(export_select(unsafe_sql, pg).is_none());
    }
}

fn search_path_sql(family: Family, schema: &str) -> Option<String> {
    match family {
        Family::Postgres if !schema.is_empty() => Some(format!(
            "SET search_path TO {}, public",
            family.quote_ident(schema)
        )),
        _ => None,
    }
}

/// Runs `sql` in a query tab (connecting its own client first if needed).
pub fn run_query(ws: &mut Workspace, tab_id: u64, sql: String, ssh: &mut ssh::Workspace) {
    let Some(tab) = ws.tabs.iter().find(|t| t.id == tab_id) else { return };
    let conn = tab.conn;
    let family = ws.family(conn);
    let Some(connection) = ws.conn(conn).cloned() else { return };
    let writes = split::split(&sql, family).iter().any(|s| split::writes(&s.text));
    if connection.read_only && writes {
        ws.notice = Some((Feedback::Error, "Kết nối này đang ở chế độ chỉ đọc.".into()));
        return;
    }
    if connection.production && writes {
        ws.dialog = Some(dialogs::Dialog::RunWrite { tab: tab_id, sql });
        return;
    }
    execute(ws, tab_id, sql, ssh);
}

pub fn execute(ws: &mut Workspace, tab_id: u64, sql: String, ssh: &mut ssh::Workspace) {
    let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
    let (conn, db) = (tab.conn, tab.db.clone());
    let TabKind::Query(query) = &mut tab.kind else { return };
    if query.running {
        return;
    }
    query.error = None;
    match query.client.clone() {
        None => {
            if query.connecting {
                query.pending = Some(sql);
                return;
            }
            query.connecting = true;
            query.pending = Some(sql);
            query.started = Some(Instant::now());
            match ws.spec(conn, &db, ssh) {
                Ok(spec) => {
                    let (tx, ctx) = ws.send();
                    ws.spawn(async move {
                        let result = spec.open().await.map(Arc::new);
                        let _ = tx.send(Msg::TabClient { tab: tab_id, result });
                        ctx.request_repaint();
                    });
                }
                Err(error) => {
                    if let Some(TabKind::Query(query)) = ws.tab_mut(tab_id).map(|t| &mut t.kind) {
                        query.connecting = false;
                        query.pending = None;
                        query.started = None;
                        query.error = Some(error);
                    }
                }
            }
        }
        Some(client) => {
            query.running = true;
            query.started = Some(Instant::now());
            query.loading_more = false;
            let family = client.family();
            // Bind the export to the executed selection and its original connection.
            query.export_plan = export_select(&sql, family).map(|sql| dialogs::ExportPlan {
                conn, db: db.clone(), sql, table: family.quote_ident("result"),
                name: db.clone(), format: super::transfer::Format::Csv,
                setup: search_path_sql(family, &query.schema),
            });
            let search_path = query.search_path.take().and_then(|schema| search_path_sql(family, &schema));
            let (tx, ctx) = ws.send();
            ws.spawn(async move {
                if let Some(statement) = search_path {
                    let _ = client.run(&statement, 1).await;
                }
                let result = client.run(&sql, PAGE).await;
                if result.is_ok() {
                    let mut database_list_changed = false;
                    let mut schema_changed = false;
                    for statement in split::split(&sql, family) {
                        let mut words = split::keywords(&statement.text);
                        let command = words.next().unwrap_or_default().to_ascii_uppercase();
                        if matches!(command.as_str(), "CREATE" | "ALTER" | "DROP" | "RENAME") {
                            let mut object = words.next().unwrap_or_default();
                            if object.eq_ignore_ascii_case("OR") && words.next().is_some_and(|word| word.eq_ignore_ascii_case("REPLACE")) {
                                object = words.next().unwrap_or_default();
                            }
                            if object.eq_ignore_ascii_case("DATABASE") || (family == Family::MySql && object.eq_ignore_ascii_case("SCHEMA")) {
                                database_list_changed = true;
                            } else {
                                schema_changed = true;
                            }
                        }
                    }
                    if database_list_changed {
                        let _ = tx.send(Msg::RefreshTree { conn, db: None });
                    }
                    if schema_changed {
                        let _ = tx.send(Msg::RefreshTree { conn, db: Some(db) });
                    }
                }
                let _ = tx.send(Msg::Ran { tab: tab_id, result });
                ctx.request_repaint();
            });
        }
    }
}

fn explain_sql(family: Family, statement: &str) -> String {
    let statement = statement.trim().trim_end_matches(';');
    match family {
        Family::Postgres => format!("EXPLAIN (VERBOSE, COSTS, FORMAT TEXT) {statement}"),
        Family::Sqlite => format!("EXPLAIN QUERY PLAN {statement}"),
        Family::SqlServer => format!("SET SHOWPLAN_TEXT ON\nGO\n{statement}\nGO\nSET SHOWPLAN_TEXT OFF"),
        Family::MySql | Family::ClickHouse => format!("EXPLAIN {statement}"),
    }
}

// ───────────────────────────── Data tab ─────────────────────────────

pub struct DataTab {
    pub schema: String,
    pub object: Object,
    pub filter_input: String,
    pub filter: String,
    pub order: Option<(usize, bool)>,
    pub page: usize,
    pub page_size: usize,
    pub set: Option<ResultSet>,
    pub structure: Option<Structure>,
    pub total: Option<u64>,
    pub changed: HashMap<(usize, usize), Cell>,
    pub deleted: BTreeSet<usize>,
    pub added: Vec<Vec<Cell>>,
    pub grid: Grid,
    pub loading: bool,
    pub saving: bool,
    pub error: Option<String>,
    pub count_dirty: bool,
}

impl DataTab {
    pub fn new(schema: &str, object: Object) -> Self {
        Self {
            schema: schema.to_owned(),
            object,
            filter_input: String::new(),
            filter: String::new(),
            order: None,
            page: 0,
            page_size: 200,
            set: None,
            structure: None,
            total: None,
            changed: HashMap::new(),
            deleted: BTreeSet::new(),
            added: Vec::new(),
            grid: Grid::default(),
            loading: false,
            saving: false,
            error: None,
            count_dirty: true,
        }
    }

    fn pending(&self) -> usize {
        let rows: HashSet<usize> = self.changed.keys().map(|(r, _)| *r).collect();
        rows.len() + self.deleted.len() + self.added.len()
    }

    /// Indexes of primary-key columns in the result set.
    fn key_columns(&self) -> Vec<usize> {
        let (Some(set), Some(structure)) = (&self.set, &self.structure) else { return Vec::new() };
        structure
            .columns
            .iter()
            .filter(|c| c.primary_key)
            .filter_map(|c| set.columns.iter().position(|col| col.name == c.name))
            .collect()
    }

    fn editable(&self) -> bool {
        self.object.kind == Kind::Table && !self.key_columns().is_empty()
    }
}

pub fn load_page(ws: &mut Workspace, tab_id: u64, ssh: &mut ssh::Workspace) {
    let family = {
        let Some(tab) = ws.tabs.iter().find(|t| t.id == tab_id) else { return };
        ws.family(tab.conn)
    };
    let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
    let (conn, db) = (tab.conn, tab.db.clone());
    let TabKind::Data(data) = &mut tab.kind else { return };
    data.loading = true;
    data.error = None;
    let order = match (data.order, &data.set) {
        (Some((col, asc)), Some(set)) => set
            .columns
            .get(col)
            .map(|c| format!("{} {}", family.quote_ident(&c.name), if asc { "ASC" } else { "DESC" }))
            .unwrap_or_default(),
        _ => String::new(),
    };
    let sql = family.select_page(&data.schema, &data.object.name, &data.filter, &order, data.page_size, data.page * data.page_size);
    let need_structure = data.structure.is_none() && data.object.kind == Kind::Table;
    let count_sql = data.count_dirty.then(|| {
        let table = family.qualified(&data.schema, &data.object.name);
        if data.filter.trim().is_empty() && family == Family::Postgres {
            // Fast estimate first; exact count for small tables.
            format!(
                "SELECT CASE WHEN reltuples < 200000 THEN (SELECT count(*) FROM {table}) ELSE reltuples::bigint END FROM pg_class WHERE oid = {}::regclass",
                family.quote_literal(&table)
            )
        } else if data.filter.trim().is_empty() {
            format!("SELECT count(*) FROM {table}")
        } else {
            format!("SELECT count(*) FROM {table} WHERE {}", data.filter)
        }
    });
    data.count_dirty = false;
    let schema = data.schema.clone();
    let table = data.object.name.clone();
    ws.with_client(conn, &db, ssh, move |client, tx| async move {
        let page = client.run(&sql, usize::MAX).await;
        let result = match page {
            Ok(mut outcome) => {
                let set = outcome.sets.pop().unwrap_or_default();
                let structure = if need_structure { client.structure(&schema, &table).await.ok() } else { None };
                let total = match count_sql {
                    Some(sql) => client
                        .run(&sql, 1)
                        .await
                        .ok()
                        .and_then(|o| o.sets.first().and_then(|s| s.rows.first()).and_then(|r| r.first().cloned().flatten()))
                        .and_then(|v| v.parse().ok()),
                    None => None,
                };
                Ok((set, structure, total))
            }
            Err(error) => Err(error),
        };
        let _ = tx.send(Msg::Page { tab: tab_id, result });
    });
}

/// SQL for the pending edits of a data tab (one transaction).
fn changes_sql(data: &DataTab, family: Family) -> Option<String> {
    let set = data.set.as_ref()?;
    let keys = data.key_columns();
    let table = family.qualified(&data.schema, &data.object.name);
    let literal = |v: &Cell| super::transfer::value_literal(family, v);
    let where_of = |row: usize| -> String {
        keys.iter()
            .map(|&col| {
                let value = set.rows[row].get(col).cloned().flatten();
                match value {
                    Some(v) => format!("{} = {}", family.quote_ident(&set.columns[col].name), family.quote_literal(&v)),
                    None => format!("{} IS NULL", family.quote_ident(&set.columns[col].name)),
                }
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    };
    let mut statements = Vec::new();
    let mut rows: Vec<usize> = data.changed.keys().map(|(r, _)| *r).collect::<BTreeSet<_>>().into_iter().collect();
    rows.retain(|r| !data.deleted.contains(r) && *r < set.rows.len());
    for row in rows {
        let mut assignments: Vec<(usize, String)> = data
            .changed
            .iter()
            .filter(|((r, _), _)| *r == row)
            .map(|((_, col), value)| (*col, format!("{} = {}", family.quote_ident(&set.columns[*col].name), literal(value))))
            .collect();
        assignments.sort_by_key(|(col, _)| *col);
        let assignments: Vec<String> = assignments.into_iter().map(|(_, a)| a).collect();
        statements.push(format!("UPDATE {table} SET {} WHERE {}", assignments.join(", "), where_of(row)));
    }
    for &row in &data.deleted {
        if row < set.rows.len() {
            statements.push(format!("DELETE FROM {table} WHERE {}", where_of(row)));
        }
    }
    for row in &data.added {
        let pairs: Vec<(String, String)> = row
            .iter()
            .enumerate()
            .filter_map(|(col, value)| value.as_ref().map(|v| (family.quote_ident(&set.columns[col].name), family.quote_literal(v))))
            .collect();
        if pairs.is_empty() {
            statements.push(match family {
                Family::MySql => format!("INSERT INTO {table} () VALUES ()"),
                _ => format!("INSERT INTO {table} DEFAULT VALUES"),
            });
        } else {
            let (columns, values): (Vec<String>, Vec<String>) = pairs.into_iter().unzip();
            statements.push(format!("INSERT INTO {table} ({}) VALUES ({})", columns.join(", "), values.join(", ")));
        }
    }
    if statements.is_empty() {
        return None;
    }
    let (begin, commit) = match family {
        Family::SqlServer => ("BEGIN TRANSACTION", "COMMIT"),
        Family::MySql => ("START TRANSACTION", "COMMIT"),
        Family::ClickHouse => ("", ""),
        _ => ("BEGIN", "COMMIT"),
    };
    let mut sql = String::new();
    if !begin.is_empty() {
        sql.push_str(begin);
        sql.push_str(";\n");
    }
    for statement in statements {
        sql.push_str(&statement);
        sql.push_str(";\n");
    }
    if !commit.is_empty() {
        sql.push_str(commit);
        sql.push(';');
    }
    Some(sql)
}

pub fn save_changes(ws: &mut Workspace, tab_id: u64, sql: String, ssh: &mut ssh::Workspace) {
    let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
    let (conn, db) = (tab.conn, tab.db.clone());
    if let TabKind::Data(data) = &mut tab.kind {
        data.saving = true;
    }
    ws.with_client(conn, &db, ssh, move |client, tx| async move {
        let result = client.run(&sql, 1).await.map(|_| ());
        if result.is_err() {
            let _ = client.run("ROLLBACK", 1).await;
        }
        let _ = tx.send(Msg::Saved { tab: tab_id, result });
    });
}

// ───────────────────────────── Structure / activity ─────────────────────────────

pub struct StructTab {
    pub schema: String,
    pub object: Object,
    pub structure: Option<Structure>,
    pub ddl: Option<String>,
    pub error: Option<String>,
    pub section: usize,
}

impl StructTab {
    pub fn new(schema: &str, object: Object) -> Self {
        Self { schema: schema.to_owned(), object, structure: None, ddl: None, error: None, section: 0 }
    }
}

pub fn load_structure(ws: &mut Workspace, tab_id: u64, ssh: &mut ssh::Workspace) {
    let Some(tab) = ws.tabs.iter().find(|t| t.id == tab_id) else { return };
    let (conn, db) = (tab.conn, tab.db.clone());
    let TabKind::Structure(s) = &tab.kind else { return };
    let (schema, object) = (s.schema.clone(), s.object.clone());
    ws.with_client(conn, &db, ssh, move |client, tx| async move {
        let result = async {
            let structure = client.structure(&schema, &object.name).await?;
            let ddl = client.ddl(&schema, &object).await.unwrap_or_default();
            Ok((structure, ddl))
        }
        .await;
        let _ = tx.send(Msg::Structure { tab: tab_id, result });
    });
}

#[derive(Default)]
pub struct ActivityTab {
    pub set: Option<ResultSet>,
    pub loading: bool,
    pub error: Option<String>,
    pub grid: Grid,
    pub auto: bool,
    pub last: Option<Instant>,
}

pub fn load_activity(ws: &mut Workspace, tab_id: u64, ssh: &mut ssh::Workspace) {
    let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
    let (conn, db) = (tab.conn, tab.db.clone());
    if let TabKind::Activity(a) = &mut tab.kind {
        a.loading = true;
        a.last = Some(Instant::now());
    }
    ws.with_client(conn, &db, ssh, move |client, tx| async move {
        let result = client.activity().await;
        let _ = tx.send(Msg::Activity { tab: tab_id, result });
    });
}

// ───────────────────────────── Messages ─────────────────────────────

pub fn handle(ws: &mut Workspace, message: Msg, ssh: &mut ssh::Workspace) {
    match message {
        Msg::TabClient { tab, result } => {
            let Some(t) = ws.tab_mut(tab) else { return };
            let TabKind::Query(query) = &mut t.kind else { return };
            query.connecting = false;
            match result {
                Ok(client) => {
                    query.client = Some(client);
                    query.started = None;
                    if let Some(sql) = query.pending.take() {
                        execute(ws, tab, sql, ssh);
                    }
                }
                Err(error) => {
                    query.pending = None;
                    query.started = None;
                    query.error = Some(error);
                }
            }
        }
        Msg::Ran { tab, result } => {
            let Some(t) = ws.tab_mut(tab) else { return };
            let TabKind::Query(query) = &mut t.kind else { return };
            query.running = false;
            query.started = None;
            query.grid.reset_selection();
            query.result_dirty = true;
            query.restored = false;
            match result {
                Ok(outcome) => {
                    query.active_set = outcome.sets.iter().rposition(|s| !s.columns.is_empty()).unwrap_or(0);
                    query.messages = outcome.sets.iter().all(|s| s.columns.is_empty()) && !outcome.notices.is_empty();
                    query.cursor_since = outcome.sets.iter().any(|s| s.more).then(Instant::now);
                    query.error = None;
                    query.outcome = Some(outcome);
                }
                Err(error) => {
                    query.error = Some(error);
                    query.outcome = None;
                }
            }
        }
        Msg::More { tab, result } => {
            let Some(t) = ws.tab_mut(tab) else { return };
            let TabKind::Query(query) = &mut t.kind else { return };
            query.loading_more = false;
            match result {
                Ok(Some(more)) => {
                    if let Some(set) = query.outcome.as_mut().and_then(|o| o.sets.get_mut(query.active_set)) {
                        set.rows.extend(more.rows);
                        set.more = more.more;
                        set.command = format!("{} dòng", set.rows.len());
                        query.cursor_since = more.more.then(Instant::now);
                        query.result_dirty = true;
                    }
                }
                Ok(None) => {
                    if let Some(set) = query.outcome.as_mut().and_then(|o| o.sets.get_mut(query.active_set)) {
                        set.more = false;
                    }
                }
                Err(error) => query.error = Some(error),
            }
        }
        Msg::Page { tab, result } => {
            let Some(t) = ws.tab_mut(tab) else { return };
            let TabKind::Data(data) = &mut t.kind else { return };
            data.loading = false;
            match result {
                Ok((set, structure, total)) => {
                    data.set = Some(set);
                    if structure.is_some() {
                        data.structure = structure;
                    }
                    if total.is_some() {
                        data.total = total;
                    }
                    data.changed.clear();
                    data.deleted.clear();
                    data.added.clear();
                    data.error = None;
                }
                Err(error) => data.error = Some(error),
            }
        }
        Msg::Saved { tab, result } => {
            let reload = {
                let Some(t) = ws.tab_mut(tab) else { return };
                let TabKind::Data(data) = &mut t.kind else { return };
                data.saving = false;
                match result {
                    Ok(()) => {
                        data.count_dirty = true;
                        true
                    }
                    Err(error) => {
                        data.error = Some(format!("Không lưu được: {error}"));
                        false
                    }
                }
            };
            if reload {
                ws.notice = Some((Feedback::Success, "Đã lưu thay đổi.".into()));
                load_page(ws, tab, ssh);
            }
        }
        Msg::Structure { tab, result } => {
            let Some(t) = ws.tab_mut(tab) else { return };
            let TabKind::Structure(s) = &mut t.kind else { return };
            match result {
                Ok((structure, ddl)) => {
                    s.structure = Some(structure);
                    s.ddl = Some(ddl);
                }
                Err(error) => s.error = Some(error),
            }
        }
        Msg::Activity { tab, result } => {
            let Some(t) = ws.tab_mut(tab) else { return };
            let TabKind::Activity(a) = &mut t.kind else { return };
            a.loading = false;
            match result {
                Ok(set) => {
                    a.set = Some(set);
                    a.error = None;
                }
                Err(error) => a.error = Some(error),
            }
        }
        _ => {}
    }
}

// ───────────────────────────── Rendering ─────────────────────────────

pub fn tab_title(ws: &Workspace, tab: &Tab) -> (String, Option<Kind>) {
    match &tab.kind {
        TabKind::Query(q) => {
            let name = q.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| q.title.clone());
            (format!("{} · {name}", tab.db), None)
        }
        TabKind::Data(d) => (d.object.name.clone(), Some(d.object.kind)),
        TabKind::Structure(s) => (format!("Cấu trúc · {}", s.object.name), Some(s.object.kind)),
        TabKind::Activity(_) => (format!("Phiên · {}", ws.conn(tab.conn).map(|c| c.title()).unwrap_or_default()), None),
        TabKind::Job(job) => (job.title.clone(), None),
    }
}

pub fn show_tab(ws: &mut Workspace, ui: &mut egui::Ui, ctx: &egui::Context, index: usize, ssh: &mut ssh::Workspace) {
    let palette = design::colors(ctx);
    let mut tab = ws.tabs.remove(index);
    egui::CentralPanel::default().frame(Frame::new().fill(palette.canvas)).show_inside(ui, |ui| match &mut tab.kind {
        TabKind::Query(_) => query_view(ws, ui, ctx, &mut tab, ssh),
        TabKind::Data(_) => data_view(ws, ui, &mut tab, ssh),
        TabKind::Structure(_) => structure_view(ws, ui, &mut tab),
        TabKind::Activity(_) => activity_view(ws, ui, &mut tab, ssh),
        TabKind::Job(job) => job_view(ui, job.clone()),
    });
    let at = index.min(ws.tabs.len());
    ws.tabs.insert(at, tab);
}

fn toolbar_button(ui: &mut egui::Ui, icon: Icon, label: &str, tip: &str, enabled: bool) -> egui::Response {
    let palette = design::colors(ui.ctx());
    let galley = ui.fonts(|f| f.layout_no_wrap(label.to_owned(), design::font(12.5), palette.ink));
    let width = galley.size().x + if label.is_empty() { 28.0 } else { 38.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(width, 28.0), if enabled { Sense::click() } else { Sense::hover() });
    if enabled && response.hovered() {
        ui.painter().rect_filled(rect, 7, palette.hover);
    }
    let color = if enabled { palette.ink } else { palette.border_strong };
    design::paint_icon(ui.painter(), Rect::from_center_size(pos2(rect.left() + 15.0, rect.center().y), vec2(14.0, 14.0)), icon, if enabled { palette.muted } else { color });
    if !label.is_empty() {
        ui.painter().galley(pos2(rect.left() + 28.0, rect.center().y - galley.size().y / 2.0), galley, color);
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip)
    } else {
        response
    }
}

fn run_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    let palette = design::colors(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(78.0, 28.0), if enabled { Sense::click() } else { Sense::hover() });
    let fill = if !enabled { palette.selected } else if response.hovered() { palette.action_hover } else { palette.action };
    ui.painter().rect_filled(rect, 7, fill);
    let c = pos2(rect.left() + 18.0, rect.center().y);
    ui.painter().add(egui::Shape::convex_polygon(vec![c + vec2(-3.5, -5.0), c + vec2(5.0, 0.0), c + vec2(-3.5, 5.0)], egui::Color32::WHITE, Stroke::NONE));
    ui.painter().text(pos2(rect.left() + 30.0, rect.center().y), Align2::LEFT_CENTER, "Chạy", design::medium_font(13.0), egui::Color32::WHITE);
    response.on_hover_text(keys::tip("Chạy câu tại con trỏ hoặc đoạn chọn", keys::Action::Run))
}

fn query_view(ws: &mut Workspace, ui: &mut egui::Ui, ctx: &egui::Context, tab: &mut Tab, ssh: &mut ssh::Workspace) {
    let palette = design::colors(ctx);
    let dark = ctx.theme() == egui::Theme::Dark;
    let family = ws.family(tab.conn);
    let tab_id = tab.id;
    let TabKind::Query(query) = &mut tab.kind else { return };
    let mut run: Option<String> = None;
    let mut stop = false;
    let mut more = false;
    let mut change_db: Option<(u64, String)> = None;
    let mut change_schema: Option<String> = None;
    let mut explain = false;
    let mut format = false;
    let mut export = false;
    let mut save_query = false;

    // Tab-wide shortcuts (Run / Format also work while the editor has focus).
    if ws.dialog.is_none() {
        let busy = query.running || query.connecting;
        if query.running && keys::pressed(ctx, keys::Action::Stop) {
            stop = true;
        }
        if !busy && keys::pressed(ctx, keys::Action::Explain) {
            explain = true;
        }
        if keys::pressed(ctx, keys::Action::Save) {
            save_query = true;
        }
        if !ctx.wants_keyboard_input() {
            if !busy && keys::pressed(ctx, keys::Action::RunAll) {
                run = Some(String::from("\u{0}all"));
            } else if !busy && keys::pressed(ctx, keys::Action::Run) {
                run = Some(String::from("\u{0}current"));
            }
            if keys::pressed(ctx, keys::Action::Format) {
                format = true;
            }
        }
    }

    // Toolbar.
    Frame::new().inner_margin(Margin::symmetric(12, 7)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let busy = query.running || query.connecting;
            if run_button(ui, !busy).clicked() {
                run = Some(String::from("\u{0}current"));
            }
            if toolbar_button(ui, Icon::Send, "Chạy tất cả", &keys::tip("Chạy cả script", keys::Action::RunAll), !busy).clicked() {
                run = Some(String::from("\u{0}all"));
            }
            if busy && toolbar_button(ui, Icon::Stop, "Dừng", &keys::tip("Huỷ câu lệnh đang chạy", keys::Action::Stop), query.running).clicked() {
                stop = true;
            }
            ui.add_space(6.0);
            if toolbar_button(ui, Icon::Search, "Explain", &keys::tip("Xem kế hoạch thực thi", keys::Action::Explain), !busy).clicked() {
                explain = true;
            }
            if toolbar_button(ui, Icon::Edit, "Format", &keys::tip("Định dạng SQL", keys::Action::Format), true).clicked() {
                format = true;
            }
            if toolbar_button(ui, Icon::Pin, "", &keys::tip("Lưu vào Queries", keys::Action::Save), true).clicked() {
                save_query = true;
            }
            if save_query && query.saved_id.is_none() && query.path.is_some() {
                // Opened from a .sql file: Save writes the file back.
                save_query = false;
                if let Some(path) = &query.path {
                    match std::fs::write(path, &query.sql) {
                        Ok(()) => ws.notice = Some((Feedback::Success, format!("Đã lưu {}", path.display()))),
                        Err(e) => ws.notice = Some((Feedback::Error, e.to_string())),
                    }
                }
            }
            if save_query {
                let existing = query.saved_id.and_then(|id| ws.saved.iter_mut().find(|q| q.id == id)).map(|saved| {
                    saved.sql = query.sql.clone();
                    saved.name.clone()
                });
                match existing {
                    Some(name) => {
                        ws.save_queries();
                        ws.notice = Some((Feedback::Success, format!("Đã lưu “{name}”")));
                    }
                    None => ws.dialog = Some(dialogs::Dialog::SaveQuery { tab: Some(tab_id), id: None, name: query.title.clone() }),
                }
            }
            if toolbar_button(ui, Icon::Folder, "", "Mở file .sql", true).clicked() {
                ws.pick(Pick::OpenSql(tab_id), None, crate::run::Picker::File);
            }
            if toolbar_button(ui, Icon::Download, "", "Lưu file .sql", true).clicked() {
                match &query.path {
                    Some(path) => match std::fs::write(path, &query.sql) {
                        Ok(()) => ws.notice = Some((Feedback::Success, format!("Đã lưu {}", path.display()))),
                        Err(e) => ws.notice = Some((Feedback::Error, e.to_string())),
                    },
                    None => ws.pick(Pick::SaveSql(tab_id), Some(format!("{}.sql", query.title.replace(' ', "_"))), crate::run::Picker::File),
                }
            }
            super::status_label(ui, query.started);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                // Schema picker (PostgreSQL / SQL Server).
                if family.has_schemas() {
                    let schemas: Vec<String> = ws.db_node(tab.conn, &tab.db).map(|d| d.schemas.iter().map(|s| s.name.clone()).collect()).unwrap_or_default();
                    egui::ComboBox::from_id_salt(("schema", tab_id))
                        .selected_text(RichText::new(if query.schema.is_empty() { "schema" } else { &query.schema }).size(12.5))
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for schema in schemas {
                                if ui.selectable_label(schema == query.schema, &schema).clicked() {
                                    change_schema = Some(schema);
                                }
                            }
                        });
                }
                let databases: Vec<String> = ws.tree.get(&tab.conn).map(|n| n.dbs.iter().map(|d| d.name.clone()).collect()).unwrap_or_default();
                egui::ComboBox::from_id_salt(("database", tab_id))
                    .selected_text(RichText::new(&tab.db).size(12.5))
                    .width(130.0)
                    .show_ui(ui, |ui| {
                        for db in databases {
                            if ui.selectable_label(db == tab.db, &db).clicked() {
                                change_db = Some((tab.conn, db));
                            }
                        }
                    });
                let current = ws.conn(tab.conn).map(|c| c.title()).unwrap_or_default();
                let list: Vec<(u64, String, String)> = ws.conns.list.iter().map(|c| (c.id, c.title(), c.initial_database())).collect();
                egui::ComboBox::from_id_salt(("connection", tab_id))
                    .selected_text(RichText::new(current).size(12.5))
                    .width(150.0)
                    .show_ui(ui, |ui| {
                        for (id, title, db) in list {
                            if ui.selectable_label(id == tab.conn, title).clicked() {
                                change_db = Some((id, db));
                            }
                        }
                    });
            });
        });
    });
    design::divider(ui);

    // Editor / results split.
    let area = ui.available_rect_before_wrap();
    let editor_h = (area.height() * query.ratio).clamp(90.0, area.height() - 120.0);
    let editor_rect = Rect::from_min_size(area.min, vec2(area.width(), editor_h));
    let results_rect = Rect::from_min_max(pos2(area.left(), editor_rect.bottom() + 6.0), area.max);
    let completions = ws.completions.entry((tab.conn, tab.db.clone())).or_default();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(editor_rect).layout(Layout::top_down(Align::Min)));
    let output = query.editor.show(&mut child, egui::Id::new(("sql", tab_id)), &mut query.sql, dark, completions, 13.5, family, !query.running && !query.connecting);
    if let Some(table) = output.wants_columns.clone() {
        if query.requested.insert(table.to_lowercase()) {
            let key = (tab.conn, tab.db.clone());
            let schema = query.schema.clone();
            ws.with_client(tab.conn, &tab.db, ssh, move |client, tx| async move {
                let result = client.structure(&schema, &table).await.map(|s| s.columns.into_iter().map(|c| c.name).collect());
                let _ = tx.send(Msg::Columns { key, table, result });
            });
        }
    }
    // Splitter.
    let handle = Rect::from_min_max(pos2(area.left(), editor_rect.bottom()), pos2(area.right(), results_rect.top()));
    let split = ui.interact(handle, egui::Id::new(("split", tab_id)), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeVertical);
    if split.dragged() {
        query.ratio = (query.ratio + split.drag_delta().y / area.height()).clamp(0.15, 0.85);
    }
    ui.painter().hline(area.x_range(), handle.center().y, Stroke::new(if split.hovered() || split.dragged() { 2.0_f32 } else { 1.0_f32 }, if split.hovered() || split.dragged() { palette.accent } else { palette.border }));

    let run_kind = run.as_deref().map(|r| r.to_owned());
    let mut statement = None;
    match (output.run, run_kind.as_deref()) {
        (Some(editor::Run::Statement(sql)), _) => statement = Some(sql),
        (Some(editor::Run::All), _) | (_, Some("\u{0}all")) => statement = Some(query.sql.clone()),
        (Some(editor::Run::Current), _) | (_, Some("\u{0}current")) => {
            statement = Some(match output.selection {
                Some((a, b)) => query.sql[a..b].to_owned(),
                None => split::at_cursor(&query.sql, output.cursor, family).map(|s| s.text).unwrap_or_default(),
            });
        }
        _ => {}
    }
    if explain {
        let current = match output.selection {
            Some((a, b)) => query.sql[a..b].to_owned(),
            None => split::at_cursor(&query.sql, output.cursor, family).map(|s| s.text).unwrap_or_default(),
        };
        if !current.trim().is_empty() {
            statement = Some(explain_sql(family, &current));
        }
    }
    if format || output.format {
        query.sql = editor::format_sql(&query.sql, family);
    }

    // Results.
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(results_rect).layout(Layout::top_down(Align::Min)));
    let ui = &mut child;
    ui.set_clip_rect(results_rect);
    Frame::new().inner_margin(Margin::symmetric(12, 4)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            if let Some(outcome) = &query.outcome {
                let tables: Vec<(usize, &ResultSet)> = outcome.sets.iter().enumerate().filter(|(_, s)| !s.columns.is_empty()).collect();
                for (n, (index, set)) in tables.iter().enumerate() {
                    let label = if tables.len() > 1 { format!("Kết quả {} · {}", n + 1, set.rows.len()) } else { format!("Kết quả · {}{}", set.rows.len(), if set.more { "+" } else { "" }) };
                    if result_tab(ui, &label, !query.messages && query.active_set == *index).clicked() {
                        query.active_set = *index;
                        query.messages = false;
                        query.grid.reset_selection();
                    }
                }
                let messages = outcome.notices.len() + outcome.sets.iter().filter(|s| s.columns.is_empty()).count();
                if result_tab(ui, &format!("Thông báo · {messages}"), query.messages || tables.is_empty()).clicked() {
                    query.messages = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let has_rows = outcome.sets.get(query.active_set).is_some_and(|s| !s.columns.is_empty());
                    if has_rows && toolbar_button(ui, Icon::Download, "Xuất", "Xuất kết quả ra file", true).clicked() {
                        export = true;
                    }
                    if outcome.sets.get(query.active_set).is_some_and(|s| s.more) {
                        if query.loading_more {
                            ui.add(egui::Spinner::new().size(13.0).color(palette.accent));
                        } else if toolbar_button(ui, Icon::Plus, &format!("Tải thêm {PAGE}"), "Lấy tiếp dòng từ máy chủ", query.client.is_some()).clicked() {
                            more = true;
                        }
                    }
                    ui.label(RichText::new(format!("{:.0} ms", outcome.elapsed.as_secs_f64() * 1000.0)).size(12.0).color(palette.faint));
                    if query.restored {
                        ui.label(RichText::new("Kết quả lần chạy trước").size(12.0).color(palette.faint))
                            .on_hover_text("Khôi phục khi mở lại Map AI. Bấm Chạy để lấy dữ liệu mới.");
                    }
                });
            }
        });
    });
    if let Some(error) = &query.error {
        Frame::new().inner_margin(Margin::symmetric(12, 6)).show(ui, |ui| {
            Frame::new().fill(palette.accent_soft).corner_radius(10).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(RichText::new(error).font(egui::FontId::monospace(12.5)).color(palette.accent)).wrap().selectable(true));
            });
        });
    } else if let Some(outcome) = &query.outcome {
        let show_messages = query.messages || outcome.sets.iter().all(|s| s.columns.is_empty());
        if show_messages {
            egui::ScrollArea::vertical().id_salt(("messages", tab_id)).auto_shrink([false, false]).show(ui, |ui| {
                Frame::new().inner_margin(Margin::symmetric(14, 6)).show(ui, |ui| {
                    for (i, set) in outcome.sets.iter().enumerate() {
                        ui.label(RichText::new(format!("{}. {}", i + 1, if set.command.is_empty() { "OK".to_owned() } else { set.command.clone() })).font(egui::FontId::monospace(12.5)).color(palette.success));
                    }
                    for notice in &outcome.notices {
                        ui.label(RichText::new(notice).font(egui::FontId::monospace(12.5)).color(palette.muted));
                    }
                    ui.label(RichText::new(format!("Hoàn tất sau {:.3}s", outcome.elapsed.as_secs_f64())).size(12.0).color(palette.faint));
                });
            });
        } else if let Some(set) = outcome.sets.get(query.active_set) {
            let actions = query.grid.show(ui, egui::Id::new(("grid", tab_id)), set, &set.rows, None, None, None);
            for action in actions {
                if let grid::Action::OpenValue { row, col } = action {
                    let value = set.rows.get(row).and_then(|r| r.get(col)).cloned().flatten();
                    ws.dialog = Some(dialogs::Dialog::Value { title: set.columns[col].name.clone(), value: value.unwrap_or_else(|| "NULL".into()) });
                }
            }
        }
    }

    // Apply actions (after borrows of `query` end).
    if stop {
        if let Some(client) = &query.client {
            let canceller = client.canceller();
            let tx = ws.tx.clone();
            ws.spawn(async move {
                if let Err(error) = canceller.cancel().await {
                    let _ = tx.send(Msg::Done { refresh: None, result: Err(error) });
                }
            });
        }
    }
    if more {
        if let Some(client) = query.client.clone() {
            query.loading_more = true;
            let (tx, ctx) = ws.send();
            ws.spawn(async move {
                let result = client.more(PAGE).await;
                let _ = tx.send(Msg::More { tab: tab_id, result });
                ctx.request_repaint();
            });
        }
    }
    if export {
        if let Some(set) = query.outcome.as_ref().and_then(|o| o.sets.get(query.active_set)) {
            let plan = query.export_plan.clone().filter(|_| !query.running && !query.restored
                && query.outcome.as_ref().is_some_and(|o| o.sets.len() == 1));
            let all = plan.is_some();
            ws.dialog = Some(dialogs::Dialog::ExportRows { plan, all, set: set.clone(), format: super::transfer::Format::Csv, name: tab.db.clone() });
        }
    }
    if let Some(schema) = change_schema {
        query.schema = schema.clone();
        query.search_path = Some(schema);
    }
    // An idle paging cursor holds a transaction (and table locks): close it.
    if query.cursor_since.is_some_and(|t| t.elapsed() > Duration::from_secs(300)) {
        query.cursor_since = None;
        if let Some(set) = query.outcome.as_mut().and_then(|o| o.sets.iter_mut().find(|s| s.more)) {
            set.more = false;
        }
        if let Some(client) = query.client.clone() {
            ws.spawn(async move { client.finish().await });
        }
    } else if query.cursor_since.is_some() {
        ui.ctx().request_repaint_after(Duration::from_secs(30));
    }
    if let Some((conn, db)) = change_db {
        if let Some(client) = query.client.clone() {
            ws.spawn(async move { client.finish().await });
        }
        tab.conn = conn;
        tab.db = db;
        if let TabKind::Query(query) = &mut tab.kind {
            query.client = None;
            query.requested.clear();
            if ws.family(conn) != Family::Postgres {
                query.schema.clear();
            }
        }
        if !ws.tree.get(&conn).is_some_and(|n| n.open) {
            ws.open_connection(conn, ssh);
        }
    }
    if let Some(sql) = statement {
        if !sql.trim().is_empty() {
            // The tab is detached while drawing: put it back before running.
            let id = tab.id;
            ws.tabs.push(std::mem::replace(tab, placeholder(id)));
            run_query(ws, id, sql, ssh);
            if let Some(index) = ws.tabs.iter().position(|t| t.id == id) {
                *tab = ws.tabs.remove(index);
            }
        }
    }
}

fn placeholder(id: u64) -> Tab {
    Tab { id, conn: 0, db: String::new(), kind: TabKind::Activity(Box::default()) }
}

fn result_tab(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let palette = design::colors(ui.ctx());
    let galley = ui.fonts(|f| f.layout_no_wrap(label.to_owned(), if active { design::medium_font(12.5) } else { design::font(12.5) }, palette.ink));
    let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 20.0, 26.0), Sense::click());
    if active {
        ui.painter().rect_filled(rect, 7, palette.selected);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, 7, palette.hover);
    }
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, if active { palette.ink } else { palette.muted });
    response
}

fn data_view(ws: &mut Workspace, ui: &mut egui::Ui, tab: &mut Tab, ssh: &mut ssh::Workspace) {
    let palette = design::colors(ui.ctx());
    let family = ws.family(tab.conn);
    let tab_id = tab.id;
    let TabKind::Data(data) = &mut tab.kind else { return };
    let mut reload = false;
    let mut save = false;
    let mut add_row = false;
    if ws.dialog.is_none() {
        let ctx = ui.ctx().clone();
        if !data.loading && keys::pressed(&ctx, keys::Action::Refresh) {
            data.count_dirty = true;
            reload = true;
        }
        if data.editable() {
            if data.pending() > 0 && keys::pressed(&ctx, keys::Action::Save) {
                save = true;
            }
            if !ctx.wants_keyboard_input() && keys::pressed(&ctx, keys::Action::AddRow) {
                add_row = true;
            }
        }
    }
    Frame::new().inner_margin(Margin::symmetric(12, 7)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if design::refresh_button(ui, &keys::tip("Tải lại", keys::Action::Refresh), data.loading).clicked() {
                data.count_dirty = true;
                reload = true;
            }
            ui.label(RichText::new("WHERE").font(egui::FontId::monospace(12.5)).color(palette.faint));
            let edit = ui.add(
                egui::TextEdit::singleline(&mut data.filter_input)
                    .hint_text("điều kiện lọc, ví dụ  active AND id > 10   (Enter)")
                    .font(egui::FontId::monospace(12.5))
                    .desired_width((ui.available_width() - 300.0).max(200.0))
                    .margin(vec2(8.0, 5.0)),
            );
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                data.filter = data.filter_input.clone();
                data.page = 0;
                data.count_dirty = true;
                reload = true;
            }
            let editable = data.editable();
            if editable {
                if toolbar_button(ui, Icon::Plus, "Thêm dòng", &keys::tip("Thêm dòng mới", keys::Action::AddRow), true).clicked() || add_row {
                    let columns = data.set.as_ref().map(|s| s.columns.len()).unwrap_or(0);
                    data.added.push(vec![None; columns]);
                }
                let pending = data.pending();
                if pending > 0 {
                    ui.label(RichText::new(format!("{pending} thay đổi")).size(12.5).color(palette.warning));
                    if ui.add(design::quiet("Huỷ")).clicked() {
                        data.changed.clear();
                        data.deleted.clear();
                        data.added.clear();
                    }
                    if ui.add(design::primary(ui.ctx(), "Lưu").min_size(vec2(64.0, 28.0))).on_hover_text(keys::label(keys::Action::Save)).clicked() {
                        save = true;
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let rows = data.set.as_ref().map(|s| s.rows.len()).unwrap_or(0);
                let start = data.page * data.page_size;
                let has_next = rows == data.page_size;
                if design::icon_button(ui, Icon::Forward, "Trang sau", has_next && !data.loading).clicked() {
                    data.page += 1;
                    reload = true;
                }
                let total = data.total.map(|t| format!(" / {}", group_digits(t))).unwrap_or_default();
                ui.label(RichText::new(format!("{}–{}{total}", if rows == 0 { 0 } else { start + 1 }, start + rows)).size(12.5).color(palette.muted));
                if design::icon_button(ui, Icon::Back, "Trang trước", data.page > 0 && !data.loading).clicked() {
                    data.page -= 1;
                    reload = true;
                }
            });
        });
    });
    design::divider(ui);
    if let Some(error) = data.error.clone() {
        Frame::new().inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
            if design::feedback(ui, Feedback::Error, &error, true) {
                data.error = None;
            }
        });
    }
    let mut actions = Vec::new();
    if let Some(set) = &data.set {
        let mut rows = set.rows.clone();
        rows.extend(data.added.iter().cloned());
        let edits = data.editable().then(|| grid::Edits { changed: &data.changed, deleted: &data.deleted, first_new: set.rows.len() });
        let table = family.qualified(&data.schema, &data.object.name);
        actions = data.grid.show(ui, egui::Id::new(("data", tab_id)), set, &rows, edits, data.order, Some((&table, family)));
    } else if data.loading {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.add(egui::Spinner::new().size(18.0).color(palette.accent));
        });
    }
    let original_rows = data.set.as_ref().map(|s| s.rows.len()).unwrap_or(0);
    for action in actions {
        match action {
            grid::Action::Edit { row, col, value } => {
                if row >= original_rows {
                    if let Some(added) = data.added.get_mut(row - original_rows) {
                        if col < added.len() {
                            added[col] = value;
                        }
                    }
                } else {
                    let original = data.set.as_ref().and_then(|s| s.rows.get(row)).and_then(|r| r.get(col)).cloned().flatten();
                    if value == original {
                        data.changed.remove(&(row, col));
                    } else {
                        data.changed.insert((row, col), value);
                    }
                }
            }
            grid::Action::Delete(rows) => {
                let mut added_remove: Vec<usize> = Vec::new();
                for row in rows {
                    if row >= original_rows {
                        added_remove.push(row - original_rows);
                    } else if !data.deleted.remove(&row) {
                        data.deleted.insert(row);
                    }
                }
                added_remove.sort_unstable_by(|a, b| b.cmp(a));
                for index in added_remove {
                    if index < data.added.len() {
                        data.added.remove(index);
                    }
                }
            }
            grid::Action::Duplicate(row) => {
                let keys = data.key_columns();
                let source = if row >= original_rows { data.added.get(row - original_rows).cloned() } else { data.set.as_ref().and_then(|s| s.rows.get(row).cloned()) };
                if let Some(mut copy) = source {
                    for key in keys {
                        if key < copy.len() {
                            copy[key] = None;
                        }
                    }
                    data.added.push(copy);
                }
            }
            grid::Action::FilterBy { col, value } => {
                if let Some(column) = data.set.as_ref().and_then(|s| s.columns.get(col)) {
                    let name = family.quote_ident(&column.name);
                    data.filter_input = match value {
                        Some(v) => format!("{name} = {}", family.quote_literal(&v)),
                        None => format!("{name} IS NULL"),
                    };
                    data.filter = data.filter_input.clone();
                    data.page = 0;
                    data.count_dirty = true;
                    reload = true;
                }
            }
            grid::Action::Sort(col) => {
                data.order = match data.order {
                    Some((c, true)) if c == col => Some((col, false)),
                    Some((c, false)) if c == col => None,
                    _ => Some((col, true)),
                };
                data.page = 0;
                reload = true;
            }
            grid::Action::OpenValue { row, col } => {
                let value = data.set.as_ref().and_then(|s| s.rows.get(row)).and_then(|r| r.get(col)).cloned().flatten();
                let title = data.set.as_ref().map(|s| s.columns[col].name.clone()).unwrap_or_default();
                ws.dialog = Some(dialogs::Dialog::Value { title, value: value.unwrap_or_else(|| "NULL".into()) });
            }
        }
    }
    let commit = if save { changes_sql(data, family) } else { None };
    let id = tab.id;
    if reload || commit.is_some() {
        ws.tabs.push(std::mem::replace(tab, placeholder(id)));
        if reload {
            load_page(ws, id, ssh);
        }
        if let Some(sql) = commit {
            ws.dialog = Some(dialogs::Dialog::Commit { tab: id, sql });
        }
        if let Some(index) = ws.tabs.iter().position(|t| t.id == id) {
            *tab = ws.tabs.remove(index);
        }
    }
}

fn group_digits(value: u64) -> String {
    let text = value.to_string();
    let mut out = String::new();
    for (i, c) in text.chars().enumerate() {
        if i > 0 && (text.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(c);
    }
    out
}

fn structure_view(ws: &mut Workspace, ui: &mut egui::Ui, tab: &mut Tab) {
    let palette = design::colors(ui.ctx());
    let dark = ui.ctx().theme() == egui::Theme::Dark;
    let family = ws.family(tab.conn);
    let (conn, db) = (tab.conn, tab.db.clone());
    let TabKind::Structure(s) = &mut tab.kind else { return };
    let mut open_query = None;
    Frame::new().inner_margin(Margin::symmetric(16, 10)).show(ui, |ui| {
        ui.horizontal(|ui| {
            super::paint_kind(ui.painter(), Rect::from_min_size(ui.cursor().min + vec2(0.0, 4.0), vec2(16.0, 16.0)), s.object.kind);
            ui.add_space(22.0);
            ui.label(design::headline(&s.object.name, 18.0));
            ui.label(design::note(format!("{} · {}", s.object.kind.noun(), if s.schema.is_empty() { db.clone() } else { s.schema.clone() })));
        });
        ui.add_space(8.0);
        let count = |n: usize| if n > 0 { format!(" · {n}") } else { String::new() };
        let structure = s.structure.as_ref();
        let options = [
            (0usize, format!("Cột{}", count(structure.map(|x| x.columns.len()).unwrap_or(0)))),
            (1, format!("Index{}", count(structure.map(|x| x.indexes.len()).unwrap_or(0)))),
            (2, format!("Ràng buộc{}", count(structure.map(|x| x.constraints.len()).unwrap_or(0)))),
            (3, format!("Trigger{}", count(structure.map(|x| x.triggers.len()).unwrap_or(0)))),
            (4, "DDL".to_owned()),
        ];
        let labels: Vec<(usize, &str)> = options.iter().map(|(i, l)| (*i, l.as_str())).collect();
        if let Some(section) = design::segmented(ui, &labels, s.section, true) {
            s.section = section;
        }
    });
    design::divider(ui);
    if let Some(error) = &s.error {
        Frame::new().inner_margin(Margin::same(16)).show(ui, |ui| {
            design::feedback(ui, Feedback::Error, error, false);
        });
        return;
    }
    let Some(structure) = &s.structure else {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.add(egui::Spinner::new().size(18.0).color(palette.accent));
        });
        return;
    };
    egui::ScrollArea::both().id_salt(("structure", tab.id)).auto_shrink([false, false]).show(ui, |ui| {
        Frame::new().inner_margin(Margin::symmetric(16, 12)).show(ui, |ui| match s.section {
            0 => {
                egui::Grid::new(("columns", tab.id)).striped(true).spacing(vec2(24.0, 8.0)).show(ui, |ui| {
                    for title in ["", "Tên", "Kiểu", "Null", "Mặc định", "Ghi chú"] {
                        ui.label(design::caption(title));
                    }
                    ui.end_row();
                    for column in &structure.columns {
                        ui.label(RichText::new(if column.primary_key { "PK" } else { "" }).size(11.0).color(palette.warning));
                        ui.label(design::medium(&column.name, 13.0));
                        ui.label(RichText::new(&column.data_type).font(egui::FontId::monospace(12.5)).color(palette.muted));
                        ui.label(RichText::new(if column.nullable { "có" } else { "không" }).size(12.0).color(if column.nullable { palette.muted } else { palette.faint }));
                        ui.label(RichText::new(column.default.clone().unwrap_or_default()).font(egui::FontId::monospace(12.0)).color(palette.faint));
                        ui.label(RichText::new(&column.comment).size(12.5).color(palette.muted));
                        ui.end_row();
                    }
                });
            }
            1 | 2 | 3 => {
                let list = match s.section {
                    1 => &structure.indexes,
                    2 => &structure.constraints,
                    _ => &structure.triggers,
                };
                if list.is_empty() {
                    ui.label(design::note("Không có."));
                }
                for (name, definition) in list {
                    ui.label(design::medium(name, 13.0));
                    ui.add(egui::Label::new(egui::WidgetText::LayoutJob(editor::highlight(definition, egui::FontId::monospace(12.5), dark).into())).wrap().selectable(true));
                    ui.add_space(10.0);
                }
            }
            _ => {
                let ddl = s.ddl.clone().unwrap_or_default();
                ui.horizontal(|ui| {
                    if ui.add(design::secondary("Sao chép")).clicked() {
                        ui.ctx().copy_text(ddl.clone());
                    }
                    if ui.add(design::secondary("Mở trong query")).clicked() {
                        open_query = Some(ddl.clone());
                    }
                });
                ui.add_space(8.0);
                ui.add(egui::Label::new(egui::WidgetText::LayoutJob(editor::highlight(&ddl, egui::FontId::monospace(12.5), dark).into())).selectable(true));
            }
        });
    });
    let schema = s.schema.clone();
    let title = s.object.name.clone();
    let _ = family;
    if let Some(sql) = open_query {
        ws.open_query(conn, &db, &schema, sql, Some(title));
    }
}

fn activity_view(ws: &mut Workspace, ui: &mut egui::Ui, tab: &mut Tab, ssh: &mut ssh::Workspace) {
    let id = tab.id;
    let (conn, db) = (tab.conn, tab.db.clone());
    let TabKind::Activity(a) = &mut tab.kind else { return };
    let mut reload = false;
    let mut kill = None;
    Frame::new().inner_margin(Margin::symmetric(12, 7)).show(ui, |ui| {
        ui.horizontal(|ui| {
            if design::refresh_button(ui, "Tải lại", a.loading).clicked() {
                reload = true;
            }
            design::checkbox(ui, &mut a.auto, "Tự làm mới mỗi 3 giây");
            let rows = a.grid.selected_rows();
            let pid = rows.first().and_then(|r| a.set.as_ref().and_then(|s| s.rows.get(*r)).and_then(|row| row.first().cloned().flatten()));
            if ui.add_enabled(pid.is_some(), design::secondary("Kết thúc phiên đã chọn")).clicked() {
                kill = pid;
            }
        });
    });
    design::divider(ui);
    if a.auto && a.last.is_some_and(|t| t.elapsed() > Duration::from_secs(3)) && !a.loading {
        reload = true;
    }
    if a.auto {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }
    if let Some(error) = &a.error {
        Frame::new().inner_margin(Margin::same(12)).show(ui, |ui| {
            design::feedback(ui, Feedback::Error, error, false);
        });
    }
    if let Some(set) = &a.set {
        let actions = a.grid.show(ui, egui::Id::new(("activity", id)), set, &set.rows, None, None, None);
        for action in actions {
            if let grid::Action::OpenValue { row, col } = action {
                let value = set.rows.get(row).and_then(|r| r.get(col)).cloned().flatten();
                ws.dialog = Some(dialogs::Dialog::Value { title: set.columns[col].name.clone(), value: value.unwrap_or_else(|| "NULL".into()) });
            }
        }
    }
    if let Some(pid) = kill {
        ws.dialog = Some(dialogs::Dialog::Terminate { conn, db: db.clone(), tab: id, pid });
    }
    if reload {
        ws.tabs.push(std::mem::replace(tab, placeholder(id)));
        load_activity(ws, id, ssh);
        if let Some(index) = ws.tabs.iter().position(|t| t.id == id) {
            *tab = ws.tabs.remove(index);
        }
    }
}

fn job_view(ui: &mut egui::Ui, job: Arc<backup::Job>) {
    let palette = design::colors(ui.ctx());
    let stage = job.stage();
    let bytes = job.bytes.load(Ordering::Relaxed);
    let elapsed = job.elapsed().as_secs_f32().max(0.01);
    Frame::new().inner_margin(Margin { left: 28, right: 28, top: 22, bottom: 16 }).show(ui, |ui| {
        ui.set_width(ui.available_width().min(900.0));
        ui.horizontal(|ui| {
            let (icon, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
            ui.painter().rect_filled(icon, 11, palette.accent_soft);
            design::paint_icon(ui.painter(), icon.shrink(10.0), Icon::Database, palette.accent);
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(design::headline(&job.title, 18.0));
                let color = match &stage {
                    backup::Stage::Done => palette.success,
                    backup::Stage::Failed(_) => palette.accent,
                    backup::Stage::Cancelled => palette.faint,
                    _ => palette.muted,
                };
                let rows = job.export_rows.load(Ordering::Relaxed);
                let count = if rows > 0 { format!(" · {rows} dòng") } else { String::new() };
                ui.label(RichText::new(format!("{}{count} · {:.0}s", stage.label(), elapsed)).size(12.5).color(color));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !stage.finished() {
                    if ui.add(design::secondary("Huỷ")).clicked() {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                } else if let Some(path) = job.output.lock().unwrap().clone() {
                    if ui.add(design::secondary("Mở thư mục")).clicked() {
                        let folder = if path.is_dir() { path.clone() } else { path.parent().map(|p| p.to_path_buf()).unwrap_or(path.clone()) };
                        let _ = crate::platform::open(folder);
                    }
                }
            });
        });
        ui.add_space(16.0);
        // Export jobs do not go through backup and restore stages.
        let stages = [
            (backup::Stage::Dumping, "Sao lưu"),
            (backup::Stage::Creating, "Tạo DB"),
            (backup::Stage::Restoring, "Khôi phục"),
            (backup::Stage::Analyzing, "Thống kê"),
        ];
        let order = |s: &backup::Stage| match s {
            backup::Stage::Preparing => 0,
            backup::Stage::Dumping | backup::Stage::Working(_) => 1,
            backup::Stage::Creating => 2,
            backup::Stage::Restoring | backup::Stage::Streaming => 3,
            backup::Stage::Analyzing => 4,
            _ => 5,
        };
        let current = order(&stage);
        let failed = matches!(stage, backup::Stage::Failed(_) | backup::Stage::Cancelled);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if job.is_export { return; }
            for (s, label) in stages {
                let n = order(&s);
                let streaming = matches!(stage, backup::Stage::Streaming);
                let done = (current > n && !failed && !(streaming && n == 1)) || matches!(stage, backup::Stage::Done);
                let active = (current == n || streaming && n == 1) && !stage.finished();
                let color = if done { palette.success } else if active { palette.accent } else { palette.border_strong };
                let (rect, _) = ui.allocate_exact_size(vec2(110.0, 30.0), Sense::hover());
                ui.painter().rect(rect, 8, if active { palette.accent_soft } else { palette.card }, Stroke::new(1.0_f32, color), egui::StrokeKind::Inside);
                ui.painter().circle_filled(pos2(rect.left() + 14.0, rect.center().y), 4.0, color);
                ui.painter().text(pos2(rect.left() + 26.0, rect.center().y), Align2::LEFT_CENTER, label, design::font(12.5), if done || active { palette.ink } else { palette.faint });
            }
        });
        ui.add_space(14.0);
        // Progress bar.
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
        ui.painter().rect_filled(bar, 4, palette.side);
        let fraction = match &stage {
            backup::Stage::Done => 1.0,
            backup::Stage::Restoring => job.permille.load(Ordering::Relaxed) as f32 / 1000.0,
            backup::Stage::Analyzing => 0.97,
            _ => -1.0,
        };
        if fraction >= 0.0 {
            let mut fill = bar;
            fill.set_width(bar.width() * fraction);
            ui.painter().rect_filled(fill, 4, if failed { palette.accent } else if fraction >= 1.0 { palette.success } else { palette.action });
        } else if !stage.finished() {
            // Indeterminate: a sliding segment.
            let t = (ui.input(|i| i.time) as f32 * 0.6).fract();
            let width = bar.width() * 0.25;
            let x = bar.left() + (bar.width() + width) * t - width;
            let segment = Rect::from_min_max(pos2(x.max(bar.left()), bar.top()), pos2((x + width).min(bar.right()), bar.bottom()));
            ui.painter().rect_filled(segment, 4, palette.action);
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if bytes > 0 {
                ui.label(RichText::new(format!("{} · {}/s", crate::ssh::sftp::human_size(bytes), crate::ssh::sftp::human_size((bytes as f32 / elapsed) as u64))).size(12.5).color(palette.muted));
            }
            if matches!(stage, backup::Stage::Restoring) {
                ui.label(RichText::new(format!("{:.0}%", job.permille.load(Ordering::Relaxed) as f32 / 10.0)).size(12.5).color(palette.muted));
            }
            if matches!(stage, backup::Stage::Streaming) {
                ui.label(RichText::new(format!("{} bảng đã nạp", job.permille.load(Ordering::Relaxed))).size(12.5).color(palette.muted));
            }
        });
        let summary = job.summary.lock().unwrap().clone();
        if !summary.is_empty() {
            ui.add_space(6.0);
            design::feedback(ui, Feedback::Success, &summary, false);
        }
        if let backup::Stage::Failed(error) = &stage {
            ui.add_space(6.0);
            design::feedback(ui, Feedback::Error, error, false);
        }
        ui.add_space(14.0);
        ui.label(design::caption("NHẬT KÝ"));
        ui.add_space(4.0);
        Frame::new().fill(palette.code_bg).corner_radius(10).inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let log = job.log.lock().unwrap().clone();
            egui::ScrollArea::vertical().id_salt(("job-log", job.id)).max_height(ui.available_height().max(160.0)).stick_to_bottom(true).auto_shrink([false, false]).show_rows(ui, 17.0, log.len(), |ui, range| {
                for line in &log[range] {
                    ui.label(RichText::new(line).font(egui::FontId::monospace(11.5)).color(palette.muted));
                }
            });
        });
    });
}

/// Starter SQL for "Bảng mới / View mới / Hàm mới / Thủ tục mới".
pub fn template(family: Family, schema: &str, kind: Kind) -> String {
    let q = |name: &str| family.qualified(schema, name);
    match (family, kind) {
        (Family::Postgres, Kind::Table) => format!(
            "CREATE TABLE {} (\n    id bigserial PRIMARY KEY,\n    name varchar(255) NOT NULL,\n    active boolean NOT NULL DEFAULT true,\n    create_date timestamp NOT NULL DEFAULT now()\n);\n",
            q("new_table")
        ),
        (Family::MySql, Kind::Table) => format!(
            "CREATE TABLE {} (\n    id BIGINT AUTO_INCREMENT PRIMARY KEY,\n    name VARCHAR(255) NOT NULL,\n    active TINYINT(1) NOT NULL DEFAULT 1,\n    created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;\n",
            q("new_table")
        ),
        (Family::SqlServer, Kind::Table) => format!(
            "CREATE TABLE {} (\n    id BIGINT IDENTITY(1,1) PRIMARY KEY,\n    name NVARCHAR(255) NOT NULL,\n    active BIT NOT NULL DEFAULT 1,\n    created_at DATETIME2 NOT NULL DEFAULT SYSDATETIME()\n);\n",
            q("new_table")
        ),
        (Family::Sqlite, Kind::Table) => format!(
            "CREATE TABLE {} (\n    id INTEGER PRIMARY KEY AUTOINCREMENT,\n    name TEXT NOT NULL,\n    active INTEGER NOT NULL DEFAULT 1,\n    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP\n);\n",
            q("new_table")
        ),
        (Family::ClickHouse, Kind::Table) => format!(
            "CREATE TABLE {} (\n    id UInt64,\n    name String,\n    created_at DateTime DEFAULT now()\n) ENGINE = MergeTree ORDER BY id;\n",
            q("new_table")
        ),
        (_, Kind::View) => format!("CREATE VIEW {} AS\nSELECT\n    *\nFROM {}\nWHERE true;\n", q("new_view"), q("some_table")),
        (Family::Postgres, Kind::Function) => format!(
            "CREATE OR REPLACE FUNCTION {}(p_id integer)\nRETURNS integer\nLANGUAGE plpgsql\nAS $$\nBEGIN\n    RETURN p_id;\nEND;\n$$;\n",
            q("new_function")
        ),
        (Family::Postgres, Kind::Procedure) => format!(
            "CREATE OR REPLACE PROCEDURE {}(p_id integer)\nLANGUAGE plpgsql\nAS $$\nBEGIN\n    RAISE NOTICE 'id = %', p_id;\nEND;\n$$;\n\n-- CALL {}(1);\n",
            q("new_procedure"),
            q("new_procedure")
        ),
        (Family::MySql, Kind::Function) => format!(
            "CREATE FUNCTION {}(p_id INT)\nRETURNS INT\nDETERMINISTIC\nRETURN p_id;\n",
            q("new_function")
        ),
        (Family::MySql, Kind::Procedure) => format!(
            "CREATE PROCEDURE {}(IN p_id INT)\nSELECT p_id;\n",
            q("new_procedure")
        ),
        (Family::SqlServer, Kind::Function) => format!(
            "CREATE OR ALTER FUNCTION {}(@id INT)\nRETURNS INT\nAS\nBEGIN\n    RETURN @id;\nEND\nGO\n",
            q("new_function")
        ),
        (Family::SqlServer, Kind::Procedure) => format!(
            "CREATE OR ALTER PROCEDURE {}\n    @id INT\nAS\nBEGIN\n    SELECT @id;\nEND\nGO\n",
            q("new_procedure")
        ),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::driver::Column;

    #[test]
    fn data_edits_become_one_transaction() {
        let mut data = DataTab::new("public", Object { kind: Kind::Table, name: "res_partner".into(), detail: String::new() });
        data.set = Some(ResultSet {
            columns: vec![
                Column { name: "id".into(), type_name: "int4".into(), numeric: true },
                Column { name: "name".into(), type_name: "text".into(), numeric: false },
            ],
            rows: vec![vec![Some("1".into()), Some("A".into())], vec![Some("2".into()), Some("B".into())]],
            ..ResultSet::default()
        });
        data.structure = Some(Structure {
            columns: vec![
                crate::db::driver::ColumnInfo { name: "id".into(), primary_key: true, ..Default::default() },
                crate::db::driver::ColumnInfo { name: "name".into(), ..Default::default() },
            ],
            ..Structure::default()
        });
        data.changed.insert((0, 1), Some("O'Neil".into()));
        data.deleted.insert(1);
        data.added.push(vec![None, Some("C".into())]);
        let sql = changes_sql(&data, Family::Postgres).unwrap();
        assert_eq!(
            sql,
            "BEGIN;\nUPDATE \"public\".\"res_partner\" SET \"name\" = 'O''Neil' WHERE \"id\" = '1';\nDELETE FROM \"public\".\"res_partner\" WHERE \"id\" = '2';\nINSERT INTO \"public\".\"res_partner\" (\"name\") VALUES ('C');\nCOMMIT;"
        );
    }

    #[test]
    fn groups_large_counts() {
        assert_eq!(group_digits(1234567), "1.234.567");
        assert_eq!(group_digits(12), "12");
    }
}
