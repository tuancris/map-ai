//! Export (XLSX, CSV, TSV, JSON, SQL INSERT, Markdown) and CSV import.
//!
//! Exports stream from the server in batches straight to a buffered file, so
//! a million-row table never sits in memory; PostgreSQL CSV goes through
//! `COPY … TO STDOUT`, the fastest path the server offers. CSV import into
//! PostgreSQL uses `COPY … FROM STDIN`; other databases get batched
//! multi-row INSERTs inside one transaction.

use super::driver::{Cell, Client, Column, Family};
use futures_util::{SinkExt, StreamExt};
use std::{
    io::{BufWriter, Write},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Xlsx,
    Csv,
    Tsv,
    Json,
    Insert,
    Markdown,
}

impl Format {
    pub const ALL: [Format; 6] = [Format::Xlsx, Format::Csv, Format::Tsv, Format::Json, Format::Insert, Format::Markdown];

    pub fn label(self) -> &'static str {
        match self {
            Format::Xlsx => "XLSX",
            Format::Csv => "CSV",
            Format::Tsv => "TSV",
            Format::Json => "JSON",
            Format::Insert => "SQL INSERT",
            Format::Markdown => "Markdown",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Xlsx => "xlsx",
            Format::Csv => "csv",
            Format::Tsv => "tsv",
            Format::Json => "json",
            Format::Insert => "sql",
            Format::Markdown => "md",
        }
    }
}

pub fn csv_field(value: &str, delimiter: char) -> String {
    if value.contains([delimiter, '"', '\n', '\r']) || value.starts_with(' ') || value.ends_with(' ') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn json_value(value: &Cell, numeric: bool) -> String {
    match value {
        None => "null".into(),
        Some(text) if numeric && text.parse::<f64>().is_ok() && !text.starts_with('0') || numeric && text == "0" => text.clone(),
        Some(text) if text == "t" || text == "f" => serde_json::Value::String(text.clone()).to_string(),
        Some(text) => serde_json::Value::String(text.clone()).to_string(),
    }
}

pub fn rows_csv(columns: &[Column], rows: &[&Vec<Cell>], delimiter: char) -> String {
    let mut out = columns.iter().map(|c| csv_field(&c.name, delimiter)).collect::<Vec<_>>().join(&delimiter.to_string());
    out.push('\n');
    for row in rows {
        let line: Vec<String> = row.iter().map(|v| v.as_deref().map(|t| csv_field(t, delimiter)).unwrap_or_default()).collect();
        out.push_str(&line.join(&delimiter.to_string()));
        out.push('\n');
    }
    out
}

pub fn rows_json(columns: &[Column], rows: &[&Vec<Cell>]) -> String {
    let objects: Vec<String> = rows
        .iter()
        .map(|row| {
            let fields: Vec<String> = columns
                .iter()
                .zip(row.iter())
                .map(|(column, value)| format!("  {}: {}", serde_json::Value::String(column.name.clone()), json_value(value, column.numeric)))
                .collect();
            format!("{{\n{}\n}}", fields.join(",\n"))
        })
        .collect();
    if objects.len() == 1 {
        objects[0].clone()
    } else {
        format!("[\n{}\n]", objects.join(",\n"))
    }
}

pub fn value_literal(family: Family, value: &Cell) -> String {
    match value {
        None => "NULL".into(),
        Some(text) => family.quote_literal(text),
    }
}

pub fn rows_insert(table: &str, family: Family, columns: &[Column], rows: &[&Vec<Cell>]) -> String {
    let names: Vec<String> = columns.iter().map(|c| family.quote_ident(&c.name)).collect();
    rows.iter()
        .map(|row| {
            let values: Vec<String> = row.iter().map(|v| value_literal(family, v)).collect();
            format!("INSERT INTO {table} ({}) VALUES ({});", names.join(", "), values.join(", "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// Excel rounds beyond 15 digits. Keep non-round-trippable values as text.
fn excel_number(column: &Column, value: &str) -> Option<f64> {
    if !column.numeric || value.bytes().filter(u8::is_ascii_digit).count() > 15 {
        return None;
    }
    let n = value.parse::<f64>().ok()?;
    (n.is_finite() && n.to_string() == value).then_some(n)
}

/// Writes rows in a format to any writer; used for in-memory results and streams.
pub struct Writer<W: Write> {
    out: W,
    format: Format,
    table: String,
    family: Family,
    rows: u64,
    header_done: bool,
    workbook: Option<Box<rust_xlsxwriter::Workbook>>,
}

impl<W: Write + Send> Writer<W> {
    pub fn new(out: W, format: Format, table: &str, family: Family) -> Self {
        Self {
            out,
            format,
            table: table.to_owned(),
            family,
            rows: 0,
            header_done: false,
            workbook: (format == Format::Xlsx).then(|| Box::new(rust_xlsxwriter::Workbook::new())),
        }
    }

    fn sheet(&mut self, columns: &[Column]) -> std::io::Result<()> {
        let sheet = self.workbook.as_mut().unwrap().add_worksheet_with_constant_memory()
            .map_err(std::io::Error::other)?;
        sheet.set_freeze_panes(1, 0).map_err(std::io::Error::other)?;
        let bold = rust_xlsxwriter::Format::new().set_bold();
        for (i, col) in columns.iter().enumerate() {
            sheet.set_column_width(i as u16, 22).map_err(std::io::Error::other)?;
            sheet.write_string_with_format(0, i as u16, &col.name, &bold).map_err(std::io::Error::other)?;
        }
        Ok(())
    }

    pub fn write(&mut self, columns: &[Column], rows: &[Vec<Cell>]) -> std::io::Result<()> {
        if !self.header_done {
            self.header_done = true;
            match self.format {
                Format::Xlsx => self.sheet(columns)?,
                Format::Csv | Format::Tsv => {
                    let delimiter = if self.format == Format::Csv { ',' } else { '\t' };
                    let header: Vec<String> = columns.iter().map(|c| csv_field(&c.name, delimiter)).collect();
                    writeln!(self.out, "{}", header.join(&delimiter.to_string()))?;
                }
                Format::Json => write!(self.out, "[")?,
                Format::Markdown => {
                    let names: Vec<String> = columns.iter().map(|c| c.name.replace('|', "\\|")).collect();
                    writeln!(self.out, "| {} |", names.join(" | "))?;
                    writeln!(self.out, "|{}|", columns.iter().map(|c| if c.numeric { " ---: " } else { " --- " }).collect::<Vec<_>>().join("|"))?;
                }
                Format::Insert => {}
            }
        }
        for row in rows {
            match self.format {
                Format::Xlsx => {
                    const DATA_ROWS: u64 = 1_048_575;
                    let index = (self.rows % DATA_ROWS) as u32 + 1;
                    if index == 1 && self.rows > 0 {
                        self.sheet(columns)?;
                    }
                    let sheet = self.workbook.as_mut().unwrap().worksheets_mut().last_mut().unwrap();
                    if row.iter().all(|v| v.as_deref().unwrap_or_default().is_empty()) {
                        sheet.set_row_height(index, 16).map_err(std::io::Error::other)?;
                    }
                    for (i, cell) in row.iter().enumerate() {
                        if let Some(value) = cell {
                            if let Some(n) = excel_number(&columns[i], value) {
                                sheet.write_number(index, i as u16, n).map_err(std::io::Error::other)?;
                            } else {
                                // Explicit strings preserve IDs, Unicode and literal formula-like text.
                                sheet.write_string(index, i as u16, value).map_err(std::io::Error::other)?;
                            }
                        }
                    }
                }
                Format::Csv | Format::Tsv => {
                    let delimiter = if self.format == Format::Csv { ',' } else { '\t' };
                    let line: Vec<String> = row.iter().map(|v| v.as_deref().map(|t| csv_field(t, delimiter)).unwrap_or_default()).collect();
                    writeln!(self.out, "{}", line.join(&delimiter.to_string()))?;
                }
                Format::Json => {
                    let fields: Vec<String> = columns
                        .iter()
                        .zip(row.iter())
                        .map(|(column, value)| format!("{}:{}", serde_json::Value::String(column.name.clone()), json_value(value, column.numeric)))
                        .collect();
                    write!(self.out, "{}\n{{{}}}", if self.rows == 0 { "" } else { "," }, fields.join(","))?;
                }
                Format::Insert => {
                    let refs = [row];
                    writeln!(self.out, "{}", rows_insert(&self.table, self.family, columns, &refs))?;
                }
                Format::Markdown => {
                    let cells: Vec<String> = row
                        .iter()
                        .map(|v| v.as_deref().unwrap_or("NULL").replace('|', "\\|").replace('\n', " "))
                        .collect();
                    writeln!(self.out, "| {} |", cells.join(" | "))?;
                }
            }
            self.rows += 1;
        }
        Ok(())
    }

    pub fn finish(mut self, columns: &[Column]) -> std::io::Result<u64> {
        if !self.header_done {
            self.write(columns, &[])?;
        }
        if self.format == Format::Json {
            writeln!(self.out, "\n]")?;
        }
        if let Some(mut book) = self.workbook {
            book.save_to_writer(&mut self.out).map_err(std::io::Error::other)?;
        }
        self.out.flush()?;
        Ok(self.rows)
    }
}

/// Live counters a background transfer updates for the UI.
#[derive(Clone, Default)]
pub struct Progress {
    pub rows: Arc<AtomicU64>,
    pub bytes: Arc<AtomicU64>,
    pub cancel: Arc<AtomicBool>,
}

impl Progress {
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("Đã huỷ".into())
        } else {
            Ok(())
        }
    }
}

/// Exports every row of `sql` to `path`.
pub async fn export(
    client: &Client,
    sql: &str,
    path: &Path,
    format: Format,
    table: &str,
    progress: &Progress,
) -> Result<u64, String> {
    progress.check()?;
    let tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    let count = export_file(client, sql, tmp.path(), format, table, progress).await?;
    progress.check()?;
    tmp.persist(path).map_err(|e| e.to_string())?;
    Ok(count)
}

async fn export_file(client: &Client, sql: &str, path: &Path, format: Format, table: &str, progress: &Progress) -> Result<u64, String> {
    // PostgreSQL CSV: COPY is several times faster than fetching rows.
    if format == Format::Csv {
        if let Client::Postgres(pg) = client {
            let statement = format!("COPY ({}) TO STDOUT WITH (FORMAT csv, HEADER true)", sql.trim().trim_end_matches(';'));
            if let Ok(stream) = pg.client().copy_out(statement.as_str()).await {
                let mut file = BufWriter::with_capacity(1 << 20, std::fs::File::create(path).map_err(|e| e.to_string())?);
                futures_util::pin_mut!(stream);
                let mut lines = 0u64;
                while let Some(chunk) = stream.next().await {
                    progress.check()?;
                    let chunk = chunk.map_err(super::driver::tidy)?;
                    // COPY OUT sends a single record per CopyData message, including
                    // any embedded newlines in quoted fields.
                    lines += 1;
                    progress.bytes.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                    progress.rows.store(lines.saturating_sub(1), Ordering::Relaxed);
                    file.write_all(&chunk).map_err(|e| e.to_string())?;
                }
                file.flush().map_err(|e| e.to_string())?;
                return Ok(lines.saturating_sub(1));
            }
        }
    }
    let file = BufWriter::with_capacity(1 << 20, std::fs::File::create(path).map_err(|e| e.to_string())?);
    let mut writer = Writer::new(file, format, table, client.family());
    let mut last_columns: Vec<Column> = Vec::new();
    let mut sink = |columns: &[Column], rows: Vec<Vec<Cell>>| -> Result<(), String> {
        progress.check()?;
        if last_columns.is_empty() {
            last_columns = columns.to_vec();
        }
        writer.write(columns, &rows).map_err(|e| e.to_string())?;
        progress.rows.fetch_add(rows.len() as u64, Ordering::Relaxed);
        Ok(())
    };
    let total = client.stream(sql, &mut sink).await?;
    writer.finish(&last_columns).map_err(|e| e.to_string())?;
    Ok(total)
}

/// Minimal RFC 4180 reader (quoted fields, doubled quotes, embedded newlines).
pub fn parse_csv(text: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            quoted = true;
        } else if c == delimiter {
            row.push(std::mem::take(&mut field));
        } else if c == '\n' || c == '\r' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut field));
            if !(row.len() == 1 && row[0].is_empty()) {
                rows.push(std::mem::take(&mut row));
            } else {
                row.clear();
            }
        } else {
            field.push(c);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Guesses `,` `;` or tab from the first line.
pub fn sniff_delimiter(text: &str) -> char {
    let line = text.lines().next().unwrap_or("");
    [',', ';', '\t', '|']
        .into_iter()
        .max_by_key(|d| line.matches(*d).count())
        .unwrap_or(',')
}

/// Imports CSV rows into `table`. `mapping[i]` = target column of CSV column i.
#[allow(clippy::too_many_arguments)]
pub async fn import_csv(
    client: &Client,
    family: Family,
    table: &str,
    targets: &[String],
    rows: Vec<Vec<String>>,
    empty_is_null: bool,
    truncate: bool,
    progress: &Progress,
) -> Result<u64, String> {
    if targets.is_empty() {
        return Err("Không có cột nào khớp với bảng.".into());
    }
    let columns = targets.iter().map(|c| family.quote_ident(c)).collect::<Vec<_>>().join(", ");
    if truncate {
        let statement = match family {
            Family::Sqlite => format!("DELETE FROM {table}"),
            _ => format!("TRUNCATE TABLE {table}"),
        };
        client.run(&statement, 1).await?;
    }
    if let Client::Postgres(pg) = client {
        // CSV COPY: an unquoted empty field is NULL, a quoted "" an empty string.
        let copy = format!("COPY {table} ({columns}) FROM STDIN WITH (FORMAT csv)");
        let sink = pg.client().copy_in::<_, bytes::Bytes>(copy.as_str()).await.map_err(super::driver::tidy)?;
        futures_util::pin_mut!(sink);
        let mut buffer = String::with_capacity(1 << 16);
        let mut count = 0u64;
        for row in rows {
            progress.check()?;
            let line: Vec<String> = row
                .iter()
                .take(targets.len())
                .map(|v| if v.is_empty() && empty_is_null { String::new() } else if v.is_empty() { "\"\"".into() } else { csv_field(v, ',') })
                .collect();
            buffer.push_str(&line.join(","));
            buffer.push('\n');
            count += 1;
            if buffer.len() > 1 << 16 {
                progress.rows.store(count, Ordering::Relaxed);
                sink.send(bytes::Bytes::from(std::mem::take(&mut buffer).into_bytes())).await.map_err(super::driver::tidy)?;
            }
        }
        if !buffer.is_empty() {
            sink.send(bytes::Bytes::from(buffer.into_bytes())).await.map_err(super::driver::tidy)?;
        }
        sink.finish().await.map_err(super::driver::tidy)?;
        progress.rows.store(count, Ordering::Relaxed);
        return Ok(count);
    }
    let (begin, commit) = match family {
        Family::SqlServer => ("BEGIN TRANSACTION", "COMMIT"),
        Family::MySql => ("START TRANSACTION", "COMMIT"),
        Family::ClickHouse => ("", ""),
        _ => ("BEGIN", "COMMIT"),
    };
    if !begin.is_empty() {
        client.run(begin, 1).await?;
    }
    let mut count = 0u64;
    let result = async {
        for chunk in rows.chunks(500) {
            progress.check()?;
            let values: Vec<String> = chunk
                .iter()
                .map(|row| {
                    let cells: Vec<String> = (0..targets.len())
                        .map(|i| {
                            let value = row.get(i).cloned().unwrap_or_default();
                            if value.is_empty() && empty_is_null {
                                "NULL".to_owned()
                            } else {
                                family.quote_literal(&value)
                            }
                        })
                        .collect();
                    format!("({})", cells.join(", "))
                })
                .collect();
            client
                .run(&format!("INSERT INTO {table} ({columns}) VALUES {}", values.join(",\n")), 1)
                .await?;
            count += chunk.len() as u64;
            progress.rows.store(count, Ordering::Relaxed);
        }
        Ok::<(), String>(())
    }
    .await;
    match result {
        Ok(()) => {
            if !commit.is_empty() {
                client.run(commit, 1).await?;
            }
            Ok(count)
        }
        Err(error) => {
            if !begin.is_empty() {
                let _ = client.run("ROLLBACK", 1).await;
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns(names: &[&str]) -> Vec<Column> {
        names
            .iter()
            .map(|n| Column {
                name: n.to_string(),
                type_name: String::new(),
                numeric: *n == "id",
            })
            .collect()
    }

    #[test]
    fn excel_keeps_codes_and_long_integers_as_text() {
        let cols = columns(&["id", "code"]);
        assert_eq!(excel_number(&cols[0], "42.25"), Some(42.25));
        for value in ["012", "1234567890123456", "=1+1", "NaN"] {
            assert_eq!(excel_number(&cols[0], value), None);
        }
        assert_eq!(excel_number(&cols[1], "42"), None);
    }

    #[test]
    fn csv_round_trips_quotes_and_newlines() {
        let text = "id,name\n1,\"Nguyễn, Văn A\"\n2,\"line\nbreak \"\"q\"\"\"\n";
        let rows = parse_csv(text, ',');
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1][1], "Nguyễn, Văn A");
        assert_eq!(rows[2][1], "line\nbreak \"q\"");
        assert_eq!(sniff_delimiter("a;b;c\n1;2;3"), ';');
    }

    #[test]
    fn exports_insert_and_json() {
        let cols = columns(&["id", "name"]);
        let row = vec![Some("1".to_owned()), Some("O'Brien".to_owned())];
        let rows = [&row];
        assert_eq!(
            rows_insert("\"t\"", Family::Postgres, &cols, &rows),
            "INSERT INTO \"t\" (\"id\", \"name\") VALUES ('1', 'O''Brien');"
        );
        assert!(rows_json(&cols, &rows).contains("\"id\": 1"));
        let mut out = Vec::new();
        let mut writer = Writer::new(&mut out, Format::Markdown, "t", Family::Postgres);
        writer.write(&cols, &[row.clone()]).unwrap();
        writer.finish(&cols).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("| 1 | O'Brien |"));
    }
}
