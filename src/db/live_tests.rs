//! Live checks against a local PostgreSQL. Run with:
//! MAPAI_PG_USER=odoo MAPAI_PG_DB=odoo20 cargo test db::live -- --ignored --nocapture

use super::backup::{self, BackupPlan, DumpOptions, Job, LocalTarget, RestoreOptions, Source};
use super::driver::{Client, Endpoint, Family, Kind, SslMode};
use std::time::Duration;
use zeroize::Zeroizing;

fn endpoint(database: &str) -> Endpoint {
    Endpoint {
        family: Family::Postgres,
        host: "127.0.0.1".into(),
        port: 5432,
        user: std::env::var("MAPAI_PG_USER").unwrap_or_else(|_| "odoo".into()),
        password: Zeroizing::new(std::env::var("MAPAI_PG_PASSWORD").unwrap_or_default()),
        database: database.into(),
        ssl: SslMode::Prefer,
        connect_timeout: Duration::from_secs(5),
        init_sql: String::new(),
        read_only: false,
        application_name: "Map AI test".into(),
    }
}

fn db() -> String {
    std::env::var("MAPAI_PG_DB").unwrap_or_else(|_| "odoo20".into())
}

#[test]
#[ignore]
fn live_postgres_browse_query_page_and_export() {
    crate::ssh::conn::runtime().block_on(async {
        let client = Client::connect(&endpoint(&db())).await.expect("connect");
        println!("{}", client.version());
        let databases = client.databases().await.unwrap();
        assert!(databases.contains(&db()));
        let schemas = client.schemas().await.unwrap();
        assert_eq!(schemas.first().map(String::as_str), Some("public"));
        let objects = client.objects("public").await.unwrap();
        let tables = objects.iter().filter(|o| o.kind == Kind::Table).count();
        println!("objects: {} ({} tables)", objects.len(), tables);
        assert!(tables > 0);
        let table = objects.iter().find(|o| o.kind == Kind::Table && o.name == "res_partner").or(objects.iter().find(|o| o.kind == Kind::Table)).unwrap().clone();
        let structure = client.structure("public", &table.name).await.unwrap();
        assert!(structure.columns.iter().any(|c| c.primary_key));
        let ddl = client.ddl("public", &table).await.unwrap();
        assert!(ddl.starts_with("CREATE TABLE"));
        if let Some(function) = objects.iter().find(|o| o.kind == Kind::Function) {
            let ddl = client.ddl("public", function).await.unwrap();
            assert!(ddl.contains("FUNCTION"), "{ddl}");
        }

        // Paging through a cursor: 3 + 3 rows of a generated series.
        let outcome = client.run("SELECT 1 AS a; SELECT g AS n, 'x' || g AS label FROM generate_series(1, 7) g", 3).await.unwrap();
        let set = outcome.sets.last().unwrap();
        assert_eq!(set.rows.len(), 3);
        assert!(set.more);
        assert_eq!(set.columns[0].type_name, "int4");
        assert!(set.columns[0].numeric);
        let more = client.more(3).await.unwrap().unwrap();
        assert_eq!(more.rows[0][0].as_deref(), Some("4"));
        let rest = client.more(3).await.unwrap().unwrap();
        assert_eq!(rest.rows.len(), 1);
        assert!(!rest.more);
        // Cursor closed: plain statements work again and NOTICE is captured.
        let outcome = client
            .run("DO $$ BEGIN RAISE NOTICE 'xin chào'; END $$; SELECT NULL::text AS empty", 10)
            .await
            .unwrap();
        assert!(outcome.notices.iter().any(|n| n.contains("xin chào")), "{:?}", outcome.notices);
        assert_eq!(outcome.sets.last().unwrap().rows[0][0], None);
        // Errors carry position and statement number.
        let error = client.run("SELECT 1; SELEC 2", 10).await.unwrap_err();
        assert!(error.starts_with("Câu lệnh 2"), "{error}");
        // User transaction: cursor uses a savepoint inside it.
        client.run("BEGIN", 1).await.unwrap();
        let set = client.run("SELECT g FROM generate_series(1, 5) g", 2).await.unwrap();
        assert!(set.sets[0].more);
        client.run("ROLLBACK", 1).await.unwrap();

        // Export through COPY and through the cursor stream.
        let dir = std::env::temp_dir().join(format!("mapai-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let progress = super::transfer::Progress::default();
        let sql = format!("SELECT * FROM {}", Family::Postgres.qualified("public", &table.name));
        let rows = super::transfer::export(&client, &sql, &dir.join("t.csv"), super::transfer::Format::Csv, "t", &progress).await.unwrap();
        let json = super::transfer::export(&client, &sql, &dir.join("t.json"), super::transfer::Format::Json, "t", &progress).await.unwrap();
        assert_eq!(rows, json);
        println!("exported {rows} rows");
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
#[ignore]
fn live_postgres_backup_into_new_local_database() {
    let ctx = eframe::egui::Context::default();
    crate::ssh::conn::runtime().block_on(async {
        let source_client = Client::connect(&endpoint(&db())).await.unwrap();
        let major = match &source_client {
            Client::Postgres(pg) => pg.major(),
            _ => unreachable!(),
        };
        let copy = format!("mapai_test_copy_{}", std::process::id());
        let job = Job::new(1, "test".into(), ctx.clone());
        let plan = BackupPlan {
            options: DumpOptions::default(),
            file: None,
            target: Some(LocalTarget {
                endpoint: endpoint("postgres"),
                database: copy.clone(),
                replace: false,
            }),
            restore: RestoreOptions::default(),
        };
        let source = Source {
            endpoint: endpoint(&db()),
            database: db(),
            server_major: major,
            remote: None,
        };
        backup::backup_postgres(job.clone(), source, plan).await;
        for line in job.log.lock().unwrap().iter() {
            println!("{line}");
        }
        assert_eq!(job.stage(), backup::Stage::Done, "{:?}", job.stage());
        // Same number of tables in the copy.
        let count = "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'";
        let original = source_client.run(count, 1).await.unwrap().sets[0].rows[0][0].clone();
        let restored_client = Client::connect(&endpoint(&copy)).await.unwrap();
        let restored = restored_client.run(count, 1).await.unwrap().sets[0].rows[0][0].clone();
        assert_eq!(original, restored);
        drop(restored_client);
        let admin = Client::connect(&endpoint("postgres")).await.unwrap();
        admin.run(&format!("DROP DATABASE \"{copy}\" WITH (FORCE)"), 1).await.unwrap();
    });
}

/// Fast path through SSH: pg_dump runs on the "server" and streams back.
/// Needs the temp sshd (MAPAI_SSH_TEST_PORT / MAPAI_SSH_TEST_KEY).
#[test]
#[ignore]
fn live_postgres_backup_over_ssh_runs_pg_dump_on_the_server() {
    use crate::ssh::{conn::Target, hosts::Auth, vault::Secret};
    let ctx = eframe::egui::Context::default();
    crate::ssh::conn::runtime().block_on(async {
        let mut secret = Secret::default();
        secret.key = std::fs::read_to_string(std::env::var("MAPAI_SSH_TEST_KEY").unwrap()).unwrap();
        let target = Target {
            address: "127.0.0.1".into(),
            port: std::env::var("MAPAI_SSH_TEST_PORT").unwrap().parse().unwrap(),
            user: std::env::var("USER").unwrap(),
            auth: Auth::Key,
            secret,
            known: Vec::new(),
            cols: 80,
            rows: 24,
        };
        let (events, mut questions) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(event) = questions.recv().await {
                if let crate::ssh::conn::Event::HostKey(q) = event {
                    let _ = q.reply.send(true);
                }
            }
        });
        let registry: super::tunnel::Registry = Default::default();
        let tunnel = super::tunnel::get_or_open(&registry, "t".into(), target, "127.0.0.1".into(), 5432, events, ctx.clone()).await.expect("tunnel");
        let mut through = endpoint(&db());
        through.port = tunnel.port;
        let client = Client::connect(&through).await.expect("connect through tunnel");
        let major = match &client {
            Client::Postgres(pg) => pg.major(),
            _ => unreachable!(),
        };
        let copy = format!("mapai_ssh_copy_{}", std::process::id());
        let job = Job::new(2, "ssh".into(), ctx.clone());
        backup::backup_postgres(
            job.clone(),
            Source { endpoint: through, database: db(), server_major: major, remote: Some((tunnel.session.clone(), "127.0.0.1".into(), 5432)) },
            BackupPlan {
                options: DumpOptions::default(),
                file: None,
                target: Some(LocalTarget { endpoint: endpoint("postgres"), database: copy.clone(), replace: false }),
                restore: RestoreOptions::default(),
            },
        )
        .await;
        let log = job.log.lock().unwrap().join("\n");
        for line in log.lines().filter(|l| !l.contains("processing data") && !l.contains("creating INDEX")) {
            println!("{line}");
        }
        assert_eq!(job.stage(), backup::Stage::Done, "{:?}", job.stage());
        assert!(log.contains("chạy trên máy chủ"), "remote mode expected");
        assert!(log.contains("nén zstd"), "zstd expected");
        let admin = Client::connect(&endpoint("postgres")).await.unwrap();
        admin.run(&format!("DROP DATABASE \"{copy}\" WITH (FORCE)"), 1).await.unwrap();
    });
}

#[test]
#[ignore]
fn live_postgres_tree_extras_and_role_ddl() {
    crate::ssh::conn::runtime().block_on(async {
        let client = Client::connect(&endpoint(&db())).await.unwrap();
        for extra in [super::Extra::Extensions, super::Extra::EventTriggers, super::Extra::Users] {
            let outcome = client.run(super::extra_list_sql(Family::Postgres, extra), 1000).await.unwrap();
            println!("{:?}: {} rows", extra, outcome.sets[0].rows.len());
        }
        let user = std::env::var("MAPAI_PG_USER").unwrap_or_else(|_| "odoo".into());
        for statement in super::extra_ddl_sql(Family::Postgres, super::Extra::Users, &user) {
            let outcome = client.run(&statement, 1000).await.unwrap();
            let lines: Vec<String> = outcome.sets.iter().flat_map(|s| s.rows.iter()).filter_map(|r| r.last().cloned().flatten()).collect();
            println!("{}", lines.join("\n"));
            assert!(lines[0].starts_with("CREATE ROLE"));
        }
    });
}
