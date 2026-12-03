//! Saved database connections (non-secret fields; passwords live in the vault).

use super::driver::{Family, SslMode};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

const FILE: &str = "db_connections.json";

/// Database products offered in the connection dialog. Several share a wire
/// protocol and therefore one driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    PostgreSql,
    MySql,
    MariaDb,
    Sqlite,
    SqlServer,
    ClickHouse,
    CockroachDb,
    TimescaleDb,
    YugabyteDb,
    Redshift,
    Supabase,
    Neon,
    Greenplum,
    TiDb,
    OceanBase,
    Doris,
    StarRocks,
    PlanetScale,
    AzureSql,
    OpenGauss,
}

impl Engine {
    pub const ALL: [Engine; 20] = [
        Engine::PostgreSql,
        Engine::MySql,
        Engine::MariaDb,
        Engine::Sqlite,
        Engine::SqlServer,
        Engine::ClickHouse,
        Engine::Supabase,
        Engine::Neon,
        Engine::TimescaleDb,
        Engine::CockroachDb,
        Engine::YugabyteDb,
        Engine::Redshift,
        Engine::Greenplum,
        Engine::OpenGauss,
        Engine::TiDb,
        Engine::PlanetScale,
        Engine::OceanBase,
        Engine::Doris,
        Engine::StarRocks,
        Engine::AzureSql,
    ];

    pub fn family(self) -> Family {
        match self {
            Engine::PostgreSql
            | Engine::CockroachDb
            | Engine::TimescaleDb
            | Engine::YugabyteDb
            | Engine::Redshift
            | Engine::Supabase
            | Engine::Neon
            | Engine::Greenplum
            | Engine::OpenGauss => Family::Postgres,
            Engine::MySql
            | Engine::MariaDb
            | Engine::TiDb
            | Engine::OceanBase
            | Engine::Doris
            | Engine::StarRocks
            | Engine::PlanetScale => Family::MySql,
            Engine::Sqlite => Family::Sqlite,
            Engine::SqlServer | Engine::AzureSql => Family::SqlServer,
            Engine::ClickHouse => Family::ClickHouse,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Engine::PostgreSql => "PostgreSQL",
            Engine::MySql => "MySQL",
            Engine::MariaDb => "MariaDB",
            Engine::Sqlite => "SQLite",
            Engine::SqlServer => "SQL Server",
            Engine::ClickHouse => "ClickHouse",
            Engine::CockroachDb => "CockroachDB",
            Engine::TimescaleDb => "TimescaleDB",
            Engine::YugabyteDb => "YugabyteDB",
            Engine::Redshift => "Redshift",
            Engine::Supabase => "Supabase",
            Engine::Neon => "Neon",
            Engine::Greenplum => "Greenplum",
            Engine::TiDb => "TiDB",
            Engine::OceanBase => "OceanBase",
            Engine::Doris => "Apache Doris",
            Engine::StarRocks => "StarRocks",
            Engine::PlanetScale => "PlanetScale",
            Engine::AzureSql => "Azure SQL",
            Engine::OpenGauss => "openGauss",
        }
    }

    /// Two letters drawn in the engine badge.
    pub fn badge(self) -> &'static str {
        match self {
            Engine::PostgreSql => "Pg",
            Engine::MySql => "My",
            Engine::MariaDb => "Ma",
            Engine::Sqlite => "Lt",
            Engine::SqlServer => "Ms",
            Engine::ClickHouse => "Ch",
            Engine::CockroachDb => "Cr",
            Engine::TimescaleDb => "Ts",
            Engine::YugabyteDb => "Yb",
            Engine::Redshift => "Rs",
            Engine::Supabase => "Sb",
            Engine::Neon => "Ne",
            Engine::Greenplum => "Gp",
            Engine::TiDb => "Ti",
            Engine::OceanBase => "Ob",
            Engine::Doris => "Do",
            Engine::StarRocks => "Sr",
            Engine::PlanetScale => "Ps",
            Engine::AzureSql => "Az",
            Engine::OpenGauss => "Og",
        }
    }

    /// Brand-ish color for the badge.
    pub fn color(self) -> eframe::egui::Color32 {
        use eframe::egui::Color32;
        match self {
            Engine::PostgreSql | Engine::Greenplum => Color32::from_rgb(51, 103, 145),
            Engine::MySql => Color32::from_rgb(0, 117, 143),
            Engine::MariaDb => Color32::from_rgb(192, 118, 90),
            Engine::Sqlite => Color32::from_rgb(68, 138, 196),
            Engine::SqlServer | Engine::AzureSql => Color32::from_rgb(204, 41, 39),
            Engine::ClickHouse => Color32::from_rgb(210, 165, 20),
            Engine::CockroachDb => Color32::from_rgb(105, 51, 255),
            Engine::TimescaleDb => Color32::from_rgb(253, 184, 51),
            Engine::YugabyteDb => Color32::from_rgb(255, 97, 71),
            Engine::Redshift => Color32::from_rgb(140, 79, 255),
            Engine::Supabase => Color32::from_rgb(62, 207, 142),
            Engine::Neon => Color32::from_rgb(0, 200, 170),
            Engine::TiDb => Color32::from_rgb(220, 21, 11),
            Engine::OceanBase => Color32::from_rgb(0, 106, 255),
            Engine::Doris => Color32::from_rgb(0, 82, 204),
            Engine::StarRocks => Color32::from_rgb(92, 45, 145),
            Engine::PlanetScale => Color32::from_rgb(80, 80, 80),
            Engine::OpenGauss => Color32::from_rgb(43, 123, 217),
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Engine::CockroachDb => 26257,
            Engine::YugabyteDb => 5433,
            Engine::Redshift => 5439,
            Engine::OpenGauss => 5432,
            Engine::TiDb => 4000,
            Engine::OceanBase => 2881,
            Engine::Doris | Engine::StarRocks => 9030,
            Engine::ClickHouse => 8123,
            Engine::Sqlite => 0,
            _ => match self.family() {
                Family::Postgres => 5432,
                Family::MySql => 3306,
                Family::SqlServer => 1433,
                _ => 0,
            },
        }
    }

    pub fn default_user(self) -> &'static str {
        match self.family() {
            Family::Postgres => "postgres",
            Family::MySql => "root",
            Family::SqlServer => "sa",
            Family::ClickHouse => "default",
            Family::Sqlite => "",
        }
    }

    /// Cloud services that require TLS.
    pub fn default_ssl(self) -> SslMode {
        match self {
            Engine::Supabase | Engine::Neon | Engine::PlanetScale | Engine::AzureSql | Engine::Redshift => {
                SslMode::Require
            }
            Engine::Sqlite => SslMode::Disable,
            _ => SslMode::Prefer,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Connection {
    pub id: u64,
    pub name: String,
    pub engine: Engine,
    pub group: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Default database (file path for SQLite).
    pub database: String,
    pub ssl: SslMode,
    /// Saved SSH host (from the SSH screen) to tunnel through.
    pub ssh_host: Option<u64>,
    pub read_only: bool,
    /// Ask before running statements that write.
    pub production: bool,
    pub color: Option<u8>,
    pub show_system: bool,
    pub init_sql: String,
    pub timeout_secs: u16,
    pub saved_password: bool,
    pub last_used: u64,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            engine: Engine::PostgreSql,
            group: String::new(),
            host: "127.0.0.1".into(),
            port: 5432,
            user: String::new(),
            database: String::new(),
            ssl: SslMode::Prefer,
            ssh_host: None,
            read_only: false,
            production: false,
            color: None,
            show_system: false,
            init_sql: String::new(),
            timeout_secs: 10,
            saved_password: false,
            last_used: 0,
        }
    }
}

impl Connection {
    pub fn family(&self) -> Family {
        self.engine.family()
    }

    pub fn title(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.trim().to_owned();
        }
        if self.family() == Family::Sqlite {
            return Path::new(&self.database)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "SQLite".into());
        }
        format!("{}@{}", self.user, self.host)
    }

    /// `PostgreSQL · user@host:port` (secrets never shown).
    pub fn subtitle(&self) -> String {
        if self.family() == Family::Sqlite {
            return format!("SQLite · {}", self.database);
        }
        let mut text = format!("{} · ", self.engine.label());
        if !self.user.is_empty() {
            text.push_str(&self.user);
            text.push('@');
        }
        text.push_str(&self.host);
        if self.port != self.engine.default_port() {
            text.push_str(&format!(":{}", self.port));
        }
        text
    }

    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        query.is_empty()
            || [&self.name, &self.host, &self.database, &self.user, &self.group]
                .iter()
                .any(|field| field.to_lowercase().contains(&query))
            || self.engine.label().to_lowercase().contains(&query)
    }

    pub fn initial_database(&self) -> String {
        if !self.database.trim().is_empty() {
            return self.database.trim().to_owned();
        }
        match self.family() {
            Family::Postgres => "postgres".into(),
            Family::SqlServer => "master".into(),
            Family::ClickHouse => "default".into(),
            _ => String::new(),
        }
    }
}

/// Accent colors a connection can be tagged with (production in red, …).
pub const TAGS: [(u8, eframe::egui::Color32, &str); 5] = [
    (1, eframe::egui::Color32::from_rgb(220, 72, 60), "Đỏ"),
    (2, eframe::egui::Color32::from_rgb(232, 150, 40), "Cam"),
    (3, eframe::egui::Color32::from_rgb(52, 160, 90), "Xanh lá"),
    (4, eframe::egui::Color32::from_rgb(60, 120, 220), "Xanh dương"),
    (5, eframe::egui::Color32::from_rgb(140, 90, 210), "Tím"),
];

pub fn tag_color(tag: Option<u8>) -> Option<eframe::egui::Color32> {
    let tag = tag?;
    TAGS.iter().find(|(id, _, _)| *id == tag).map(|(_, color, _)| *color)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Connections {
    pub list: Vec<Connection>,
    pub next_id: u64,
    #[serde(skip)]
    path: PathBuf,
}

impl Connections {
    pub fn load(root: &Path) -> Self {
        let path = root.join(FILE);
        let mut connections: Connections = fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        connections.next_id = connections
            .next_id
            .max(connections.list.iter().map(|c| c.id + 1).max().unwrap_or(1));
        connections.path = path;
        connections
    }

    pub fn save(&self) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        crate::ssh::vault::write_private(&self.path, &data)
            .map_err(|e| format!("Không lưu được danh sách kết nối: {e}"))
    }

    pub fn get(&self, id: u64) -> Option<&Connection> {
        self.list.iter().find(|c| c.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Connection> {
        self.list.iter_mut().find(|c| c.id == id)
    }

    pub fn upsert(&mut self, mut connection: Connection) -> u64 {
        if connection.id == 0 {
            connection.id = self.next_id.max(1);
            self.next_id = connection.id + 1;
        }
        let id = connection.id;
        match self.get_mut(id) {
            Some(existing) => *existing = connection,
            None => self.list.push(connection),
        }
        id
    }

    pub fn remove(&mut self, id: u64) {
        self.list.retain(|c| c.id != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_map_to_drivers_and_ports() {
        assert_eq!(Engine::Supabase.family(), Family::Postgres);
        assert_eq!(Engine::TiDb.family(), Family::MySql);
        assert_eq!(Engine::CockroachDb.default_port(), 26257);
        assert_eq!(Engine::SqlServer.default_port(), 1433);
        assert_eq!(Engine::ALL.len(), 20);
    }

    #[test]
    fn titles_never_expose_secrets() {
        let connection = Connection {
            user: "odoo".into(),
            host: "10.0.0.5".into(),
            ..Connection::default()
        };
        assert_eq!(connection.title(), "odoo@10.0.0.5");
        assert_eq!(connection.subtitle(), "PostgreSQL · odoo@10.0.0.5");
    }
}
