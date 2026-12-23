//! 他の人のデータベースを、読むだけで表示する。
//!
//! 相手のファイルは SQLite として開かない。SQLite として開くと、読む間に「読んでいる」印を付けて
//! 相手の書き込みを待たせたり、相手が書き込みの途中で止まっていたときに元に戻すため相手のファイルを
//! 書き換えたりするため。代わりにファイルの中身をそのままメモリに読み込み、メモリ上のデータベースとして使う。
//! 読んでいる間に相手が書き込んだら（-journal がある・更新日時や大きさが変わった）、少し待って読み直す。

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use rusqlite::Connection;
use serde::Serialize;

use crate::model::Task;
use crate::service::analysis_service::{self, Dependency, TaskInfo};

/// 読めなかった理由
#[derive(Debug)]
pub enum PeerError {
    /// ファイルがない（場所が変わった・共有フォルダにつながっていない）
    Missing,
    /// 自分が今開いているファイル
    Own,
    /// 書き込みの途中のまま（-journal が残っている）。相手の my_todo が途中で止まったかもしれない
    Busy,
    /// 相手が前の版の my_todo（WAL 方式）で使っていて、ファイルだけでは最新の内容がそろわない
    OldWal,
    /// 相手が新しい版の my_todo で保存している
    Newer { version: usize, latest: usize },
    /// my_todo のデータベースではない（別のファイルを指定した）
    NotMyTodo,
    /// 壊れている・読み込みの途中で失敗した
    Unreadable(String),
    /// ファイルを読めない（権限・ネットワーク）
    Io(std::io::Error),
}

impl fmt::Display for PeerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PeerError::Missing => write!(
                f,
                "ファイルが見つかりません（場所が変わったか、共有フォルダにつながっていません）"
            ),
            PeerError::Own => write!(f, "自分が今開いているファイルです"),
            PeerError::Busy => write!(
                f,
                "書き込みの途中のままです。相手の my_todo が途中で止まったのかもしれません（相手が my_todo を開き直すと直ります）"
            ),
            PeerError::OldWal => write!(
                f,
                "相手が前の版の my_todo を使っているため、最新の内容を読めません。相手に my_todo を更新してもらってください"
            ),
            PeerError::Newer { version, latest } => write!(
                f,
                "新しい版の my_todo で保存されています（形式 {version}、この版は {latest} まで）。my_todo を更新してください"
            ),
            PeerError::NotMyTodo => write!(
                f,
                "my_todo のデータベースではありません（別のファイルを指定したのかもしれません）"
            ),
            PeerError::Unreadable(m) => write!(f, "読み込めませんでした（{m}）"),
            PeerError::Io(e) => write!(f, "ファイルを読めません: {e}"),
        }
    }
}

/// ファイルの更新日時と大きさ。変わっていなければ読み直さない
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl Stamp {
    /// 相手が最後に保存した時刻（この PC の時刻で「2026-12-03 10:20」）
    pub fn saved_at(&self) -> Option<String> {
        let ts = jiff::Timestamp::try_from(self.modified?).ok()?;
        Some(
            ts.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string(),
        )
    }
}

pub fn stamp(path: &Path) -> Result<Stamp, PeerError> {
    // io::ErrorKind は種類が多く増えていくので、「ない」だけを見分ける
    let m = std::fs::metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            PeerError::Missing
        } else {
            PeerError::Io(e)
        }
    })?;
    Ok(Stamp {
        modified: m.modified().ok(),
        len: m.len(),
    })
}

fn side_file(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// 中身のある付属ファイル（-journal・-wal）があるか
fn has_side_file(path: &Path, suffix: &str) -> bool {
    std::fs::metadata(side_file(path, suffix)).is_ok_and(|m| m.len() > 0)
}

/// 書き込みが終わるのを待つ長さ
const WAIT_FOR_WRITER: Duration = Duration::from_secs(2);

/// 相手のファイルを、書き込みの途中でない状態でメモリに読み込む
fn read_whole(path: &Path) -> Result<(Vec<u8>, Stamp), PeerError> {
    let deadline = Instant::now() + WAIT_FOR_WRITER;
    loop {
        let before = stamp(path)?;
        if !has_side_file(path, "-journal") {
            let bytes = std::fs::read(path).map_err(PeerError::Io)?;
            let after = stamp(path)?;
            if before == after
                && bytes.len() as u64 == after.len
                && !has_side_file(path, "-journal")
            {
                return Ok((bytes, after));
            }
        }
        if Instant::now() >= deadline {
            return Err(PeerError::Busy);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 相手のファイルを読み、メモリ上のデータベースにする（古い形式ならメモリ上でだけ新しくする）
pub fn open(path: &Path) -> Result<(Connection, Stamp), PeerError> {
    let (mut bytes, st) = read_whole(path)?;
    if bytes.is_empty() {
        return Err(PeerError::NotMyTodo);
    }
    // ファイルの先頭 18・19 バイト目が 2 なら WAL 方式。-wal に中身があれば、ファイルだけでは最新でない。
    // -wal が空なら中身はファイルにそろっているので、メモリ上でだけふつうの方式として読む（メモリ上は WAL を扱えない）
    if bytes.len() >= 20 && bytes[18] == 2 && bytes[19] == 2 {
        if has_side_file(path, "-wal") {
            return Err(PeerError::OldWal);
        }
        bytes[18] = 1;
        bytes[19] = 1;
    }
    let (conn, version) = crate::db::deserialize(&bytes).map_err(|_| PeerError::NotMyTodo)?;
    let latest = crate::db::latest_version();
    if version > latest {
        return Err(PeerError::Newer { version, latest });
    }
    let ok: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(|e| PeerError::Unreadable(e.to_string()))?;
    if ok != "ok" {
        return Err(PeerError::Unreadable(format!(
            "ファイルが壊れています（{ok}）"
        )));
    }
    let conn = crate::db::open_snapshot(path, conn).map_err(|e| match e {
        crate::error::AppError::NotMyTodo { .. } => PeerError::NotMyTodo,
        other @ (crate::error::AppError::Args(_)
        | crate::error::AppError::Db { .. }
        | crate::error::AppError::Io { .. }
        | crate::error::AppError::Json(_)
        | crate::error::AppError::Task(_)) => PeerError::Unreadable(other.to_string()),
    })?;
    Ok((conn, st))
}

/// 相手のタスク・判定・依存関係。「その他」も含めて返す（線表には出さず、一覧タブにだけ出すのは画面の役目）
#[derive(Debug, Clone, Serialize)]
pub struct PeerBoard {
    pub tasks: Vec<Task>,
    pub info: Vec<TaskInfo>,
    pub dependencies: Vec<Dependency>,
    /// 相手の図書館（相手が図書館のない版なら空。関連資料は tasks の links にもある）
    pub books: Vec<crate::service::library_service::Book>,
}

pub fn board(conn: &Connection, today: &str) -> Result<PeerBoard, PeerError> {
    let b =
        analysis_service::board(conn, today).map_err(|e| PeerError::Unreadable(e.to_string()))?;
    Ok(PeerBoard {
        tasks: b.tasks,
        info: b.info,
        dependencies: b.dependencies,
        books: crate::service::library_service::list(conn).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::NewTask;
    use crate::service::task_service;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("my_todo_peer_test_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn new_task(title: &str, inbox: bool) -> NewTask {
        serde_json::from_value(serde_json::json!({ "title": title, "inbox": inbox })).unwrap()
    }

    /// 読んでも相手のファイルは変わらない（「その他」も読める）。書き込み中（-journal あり）は待ってから諦める
    #[test]
    fn reads_without_touching_the_file() {
        let path = dir().join("peer.db");
        for ext in ["", "-journal", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
        {
            let conn = crate::db::open(&path).unwrap();
            task_service::create_task(&conn, new_task("線表の作業", false)).unwrap();
            task_service::create_task(&conn, new_task("書き留め", true)).unwrap();
        }
        let before = std::fs::read(&path).unwrap();
        let (conn, _) = open(&path).unwrap();
        let b = board(&conn, "2026-12-03").unwrap();
        let mut titles: Vec<_> = b
            .tasks
            .iter()
            .map(|t| (t.title.as_str(), t.is_inbox))
            .collect();
        titles.sort();
        assert_eq!(titles, [("書き留め", true), ("線表の作業", false)]);
        // メモリ上で書き込んでも、相手のファイルは変わらない
        conn.execute("DELETE FROM task", []).unwrap();
        drop(conn);
        assert_eq!(std::fs::read(&path).unwrap(), before);

        std::fs::write(side_file(&path, "-journal"), b"x").unwrap();
        assert!(matches!(open(&path), Err(PeerError::Busy)));
        std::fs::remove_file(side_file(&path, "-journal")).unwrap();
    }

    #[test]
    fn refuses_newer_and_missing_files() {
        let path = dir().join("newer.db");
        let _ = std::fs::remove_file(&path);
        drop(crate::db::open(&path).unwrap());
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", 999)
            .unwrap();
        assert!(matches!(
            open(&path),
            Err(PeerError::Newer { version: 999, .. })
        ));
        assert!(matches!(
            open(&dir().join("none.db")),
            Err(PeerError::Missing)
        ));
        let other = dir().join("other.txt");
        std::fs::write(&other, "not a db").unwrap();
        assert!(matches!(open(&other), Err(PeerError::NotMyTodo)));
    }
}
