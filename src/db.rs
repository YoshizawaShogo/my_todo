use std::path::Path;

use crate::error::{AppError, AppResult};
use rusqlite::{Connection, Transaction, TransactionBehavior};

/// 番号順に適用するマイグレーション。PRAGMA user_version に適用済みの数を記録する。
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/001_initial.sql"),
    include_str!("../migrations/002_schedule_and_history.sql"),
    include_str!("../migrations/003_tags.sql"),
    include_str!("../migrations/004_undo.sql"),
    include_str!("../migrations/005_time_tracking.sql"),
    include_str!("../migrations/006_jira.sql"),
    include_str!("../migrations/007_templates.sql"),
    include_str!("../migrations/008_template_workdays.sql"),
    include_str!("../migrations/009_task_links.sql"),
    include_str!("../migrations/010_dependencies.sql"),
    include_str!("../migrations/011_reviews.sql"),
    include_str!("../migrations/012_progress.sql"),
    include_str!("../migrations/013_load_thresholds_from.sql"),
    include_str!("../migrations/014_category.sql"),
    include_str!("../migrations/015_category_qa.sql"),
    include_str!("../migrations/016_peer_dependency.sql"),
    include_str!("../migrations/017_undo_history.sql"),
    include_str!("../migrations/018_library.sql"),
    include_str!("../migrations/019_library_archive.sql"),
    include_str!("../migrations/020_book_opened.sql"),
    include_str!("../migrations/021_book_missing.sql"),
];

pub fn open(path: &Path) -> AppResult<Connection> {
    let conn = Connection::open(path)
        .map_err(|e| AppError::db(format!("データベースを開けません: {}", path.display()), e))?;
    // 画面（serve）と MCP（mcp）が別プロセスで同じファイルを開くので、書き込みが重なったら待つ
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    // ほかのアプリの SQLite ファイルを選んでしまったときに、表を足したり書き込み方式を変えたりしない
    check_is_my_todo(&conn, path).map_err(|e| e.in_file(path))?;
    set_rollback_journal(&conn)?;
    prepare(conn)
}

/// この版で読めるデータベースの形式（適用できるマイグレーションの数）
pub fn latest_version() -> usize {
    MIGRATIONS.len()
}

/// ファイルの中身（バイト列）から、メモリ上のデータベースを作る。元のファイルには一切触れない。
/// 古い形式ならメモリ上でだけマイグレーションする（他の人のファイルを読むとき用）。
/// 新しい形式かどうかは呼び出し側が `snapshot_version` で先に確かめる
pub fn open_snapshot(path: &Path, conn: Connection) -> AppResult<Connection> {
    check_is_my_todo(&conn, path).map_err(|e| e.in_file(path))?;
    prepare(conn)
}

/// バイト列をメモリ上のデータベースとして読み込み、その形式（user_version）を返す
pub fn deserialize(bytes: &[u8]) -> AppResult<(Connection, usize)> {
    let mut conn = Connection::open_in_memory()?;
    conn.deserialize_read_exact(rusqlite::MAIN_DB, bytes, bytes.len(), false)
        .map_err(|e| AppError::db("データベースとして読めません", e))?;
    let version = user_version(&conn)?;
    Ok((conn, version))
}

#[cfg(test)]
pub fn open_in_memory() -> AppResult<Connection> {
    prepare(Connection::open_in_memory()?)
}

fn prepare(conn: Connection) -> AppResult<Connection> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    migrate(&conn)?;
    // 前回の実行が途中で止まり、元に戻すの記録モードのまま残っていたら戻す
    conn.execute(
        "UPDATE undo_state SET mode = NULL, step = NULL WHERE id = 1",
        [],
    )?;
    Ok(conn)
}

/// 書き込み方式を SQLite の既定（ロールバックジャーナル、DELETE）にする。ふだんは .db の 1 ファイルだけで、
/// 書き込みの間だけ -journal ができてすぐ消える（WAL のように -wal・-shm が残らず、OneDrive でも 1 ファイルで完結する）。
/// 前の版で WAL にしたファイルもここで戻す。戻すにはほかの接続がないことが要るので、
/// ほかのプロセス（MCP など）が開いていて戻せないときは、今の方式のまま使う（次に 1 つだけで開いたときに戻る）
fn set_rollback_journal(conn: &Connection) -> AppResult<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match conn.pragma_update(None, "journal_mode", "DELETE") {
            Ok(()) => return Ok(()),
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::DatabaseBusy =>
            {
                if std::time::Instant::now() >= deadline {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(AppError::db("書き込み方式を切り替えられません", e)),
        }
    }
}

fn user_version(conn: &Connection) -> AppResult<usize> {
    let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    Ok(usize::try_from(v).unwrap_or(usize::MAX))
}

/// 空のファイルか、my_todo のデータベースか。新しい版の my_todo で作られたものも開かない
fn check_is_my_todo(conn: &Connection, path: &Path) -> AppResult<()> {
    // 版と表の一覧を同じ時点で読む（別々に読むと、間にほかのプロセスがマイグレーションを確定して食い違う）
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?;
    let conn = &*tx;
    let version = user_version(conn)?;
    if version > MIGRATIONS.len() {
        return Err(AppError::not_my_todo(
            path,
            format!(
                "このデータベースは新しい版の my_todo で作られています（形式 {version}、この版は {} まで）。新しい版の my_todo で開いてください",
                MIGRATIONS.len()
            ),
        ));
    }
    let has_tables: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name NOT LIKE 'sqlite_%')",
        [],
        |r| r.get(0),
    )?;
    let has_task: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'task')",
        [],
        |r| r.get(0),
    )?;
    if has_tables && (version == 0 || !has_task) {
        return Err(AppError::not_my_todo(
            path,
            "my_todo のデータベースではありません（ほかのアプリのファイルかもしれません）",
        ));
    }
    tx.commit()?;
    Ok(())
}

/// 未適用のマイグレーションを 1 つずつ適用する。画面と MCP が同時に起動しても二重に適用しないよう、
/// 書き込みのロックを取ってから（BEGIN IMMEDIATE）適用済みの数を読み直す
fn migrate(conn: &Connection) -> AppResult<()> {
    loop {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let applied = user_version(&tx)?;
        let Some(sql) = MIGRATIONS.get(applied) else {
            return Ok(());
        };
        tx.execute_batch(sql).map_err(|e| {
            AppError::db(
                format!("マイグレーション {} に失敗しました", applied + 1),
                e,
            )
        })?;
        tx.pragma_update(None, "user_version", (applied + 1) as i64)?;
        tx.commit()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("my_todo_db_test_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn refuses_other_apps_and_newer_files() {
        let d = dir();
        let other = d.join("other.db");
        let _ = std::fs::remove_file(&other);
        Connection::open(&other)
            .unwrap()
            .execute_batch("CREATE TABLE notes (id INTEGER PRIMARY KEY)")
            .unwrap();
        assert!(open(&other).is_err());
        // 書き込み方式も変えていない
        let mode: String = Connection::open(&other)
            .unwrap()
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");

        let newer = d.join("newer.db");
        let _ = std::fs::remove_file(&newer);
        drop(open(&newer).unwrap());
        Connection::open(&newer)
            .unwrap()
            .pragma_update(None, "user_version", 999)
            .unwrap();
        assert!(open(&newer).is_err());
    }

    /// 前の版で WAL にしたファイルも、開くと既定の方式に戻り、閉じたあと -wal・-shm が残らない
    #[test]
    fn wal_files_are_switched_back() {
        let d = dir();
        let path = d.join("was_wal.db");
        for ext in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
        drop(open(&path).unwrap());
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "journal_mode", "WAL")
            .unwrap();
        let conn = open(&path).unwrap();
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        conn.execute("INSERT INTO tag (name) VALUES ('x')", [])
            .unwrap();
        drop(conn);
        for ext in ["-wal", "-shm", "-journal"] {
            assert!(
                !std::path::Path::new(&format!("{}{ext}", path.display())).exists(),
                "{ext} が残っている"
            );
        }
    }

    /// 画面と MCP が同時に新しいファイルを開いても、どちらも失敗しない
    #[test]
    fn concurrent_first_open_succeeds() {
        let d = dir();
        for round in 0..10 {
            let path = d.join(format!("race{round}.db"));
            for ext in ["", "-wal", "-shm", "-journal"] {
                let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
            }
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let p = path.clone();
                    std::thread::spawn(move || open(&p).map(|_| ()).map_err(|e| format!("{e}")))
                })
                .collect();
            for h in handles {
                h.join().unwrap().unwrap();
            }
        }
    }
}
