//! 図書館：参考資料（URL・ファイルの場所）の置き場。中身は持たず、場所・名前・メモだけを持つ。
//! 開くこと・ログインはブラウザや Windows に任せる。
//! タスクとは別物として持つ：タスクに関連資料を足すと、同じ場所がなければここにも入るだけ。
//! 図書館で名前・メモを変えても、書庫に移しても消しても、タスクの関連資料には何も起きない。
//! 同じ場所の関連資料を持つタスクは、探すため・見るためにだけ「タスク」として添える。
//! 本棚から外した本は書庫（archived_at が入る）へ移り、書庫から消したときだけ本当に消える。

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::{ServiceError, ServiceResult, link_service, now_text};

const MAX_MEMO_CHARS: usize = 4000;

/// つながっているタスク（同じ場所の関連資料を持つタスク）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BookTask {
    pub id: i64,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Book {
    pub id: i64,
    pub location: String,
    pub title: String,
    pub memo: String,
    pub created_at: String,
    /// 書庫に入れた日時（本棚にあれば None）
    pub archived_at: Option<String>,
    pub tasks: Vec<BookTask>,
}

/// 全部の本（新しい順）。つながっているタスクも添える
pub fn list(conn: &Connection) -> ServiceResult<Vec<Book>> {
    let mut stmt = conn.prepare(
        "SELECT id, location, title, memo, created_at, archived_at FROM book ORDER BY id DESC",
    )?;
    let mut books = stmt
        .query_map([], |r| {
            Ok(Book {
                id: r.get(0)?,
                location: r.get(1)?,
                title: r.get(2)?,
                memo: r.get(3)?,
                created_at: r.get(4)?,
                archived_at: r.get(5)?,
                tasks: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut links = conn.prepare(
        "SELECT DISTINCT l.url, t.id, t.title FROM task_link l JOIN task t ON t.id = l.task_id ORDER BY t.id",
    )?;
    let mut by_location: std::collections::HashMap<String, Vec<BookTask>> = Default::default();
    for row in links.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            BookTask {
                id: r.get(1)?,
                title: r.get(2)?,
            },
        ))
    })? {
        let (url, task) = row?;
        by_location.entry(url).or_default().push(task);
    }
    for b in &mut books {
        b.tasks = by_location.remove(&b.location).unwrap_or_default();
    }
    Ok(books)
}

pub fn get(conn: &Connection, id: i64) -> ServiceResult<Book> {
    list(conn)?
        .into_iter()
        .find(|b| b.id == id)
        .ok_or_else(|| ServiceError::Invalid(format!("図書館に本 {id} がありません")))
}

fn find_by_location(conn: &Connection, location: &str) -> ServiceResult<Option<i64>> {
    Ok(conn
        .query_row("SELECT id FROM book WHERE location = ?1", [location], |r| {
            r.get(0)
        })
        .optional()?)
}

/// その場所が図書館にあるか（場所は normalize_url でそろえたもの）
pub fn contains(conn: &Connection, location: &str) -> ServiceResult<bool> {
    Ok(find_by_location(conn, location)?.is_some())
}

/// 足す。同じ場所がすでにあれば足さずに、その本と false を返す（足したら true）
pub fn add(conn: &Connection, location: &str, title: &str) -> ServiceResult<(Book, bool)> {
    let location = link_service::normalize_url(location)?;
    if let Some(id) = find_by_location(conn, &location)? {
        return Ok((get(conn, id)?, false));
    }
    let title = link_service::normalize_title(title, &location);
    conn.execute(
        "INSERT INTO book (location, title, created_at) VALUES (?1, ?2, ?3)",
        params![location, title, now_text()],
    )?;
    let id = conn.last_insert_rowid();
    Ok((get(conn, id)?, true))
}

/// 名前・メモ・置き場を変える（None は変えない。名前を空にすると場所から決めた名前に戻る。
/// archived が true なら書庫へ、false なら本棚へ）
pub fn update(
    conn: &Connection,
    id: i64,
    title: Option<&str>,
    memo: Option<&str>,
    archived: Option<bool>,
) -> ServiceResult<Book> {
    let book = get(conn, id)?;
    if let Some(t) = title {
        let t = link_service::normalize_title(t, &book.location);
        conn.execute("UPDATE book SET title = ?1 WHERE id = ?2", params![t, id])?;
    }
    if let Some(m) = memo {
        let m: String = m.trim_end().chars().take(MAX_MEMO_CHARS).collect();
        conn.execute("UPDATE book SET memo = ?1 WHERE id = ?2", params![m, id])?;
    }
    match archived {
        Some(true) if book.archived_at.is_none() => {
            conn.execute(
                "UPDATE book SET archived_at = ?1 WHERE id = ?2",
                params![now_text(), id],
            )?;
        }
        Some(false) if book.archived_at.is_some() => {
            conn.execute("UPDATE book SET archived_at = NULL WHERE id = ?1", [id])?;
        }
        Some(_) | None => {}
    }
    get(conn, id)
}

/// 場所ごとの、最後に開いた日時。自分の画面だけに出す（他の人が読む `list` には含めない）
pub fn opened(conn: &Connection) -> ServiceResult<BTreeMap<String, String>> {
    let mut stmt = conn.prepare("SELECT location, opened_at FROM book_opened")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// 開いたことを覚える（場所は normalize_url でそろえたもの）。図書館にない場所は、`force` のときだけ
/// （他の人の本。Jira の課題など、本ではないリンクまで覚えないように）
pub fn mark_opened(conn: &Connection, location: &str, force: bool) -> ServiceResult<()> {
    if force || contains(conn, location)? {
        conn.execute(
            "INSERT INTO book_opened (location, opened_at) VALUES (?1, ?2)
             ON CONFLICT (location) DO UPDATE SET opened_at = excluded.opened_at",
            params![location, now_text()],
        )?;
        conn.execute("DELETE FROM book_missing WHERE location = ?1", [location])?;
    }
    Ok(())
}

/// 場所ごとの、開こうとして見つからなかった日時。`opened` と同じく自分の画面だけに出す
pub fn missing(conn: &Connection) -> ServiceResult<BTreeMap<String, String>> {
    let mut stmt = conn.prepare("SELECT location, missing_at FROM book_missing")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// 開こうとして見つからなかったことを覚える（`force` は `mark_opened` と同じ）。最初に気づいた日時を残す
pub fn mark_missing(conn: &Connection, location: &str, force: bool) -> ServiceResult<()> {
    if force || contains(conn, location)? {
        conn.execute(
            "INSERT OR IGNORE INTO book_missing (location, missing_at) VALUES (?1, ?2)",
            params![location, now_text()],
        )?;
    }
    Ok(())
}

/// 本当に消す。書庫にある本だけ（本棚の本は、先に書庫へ移す）。タスクの関連資料には残る
pub fn delete(conn: &Connection, id: i64) -> ServiceResult<Book> {
    let book = get(conn, id)?;
    if book.archived_at.is_none() {
        return Err(ServiceError::Invalid(
            "本棚の本は消せません。先に書庫へ移してください".into(),
        ));
    }
    conn.execute("DELETE FROM book WHERE id = ?1", [id])?;
    Ok(book)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::model::NewTask;
    use crate::service::{task_service, undo_service};

    #[test]
    fn add_dedupes_and_links_tasks_and_undoes() {
        let conn = db::open_in_memory().unwrap();
        let t = task_service::create_task(
            &conn,
            NewTask {
                title: "設計".into(),
                ..Default::default()
            },
        )
        .unwrap();
        // 関連資料を足すと図書館にも入る（ローカルのパスも）
        undo_service::record(&conn, "資料", |c| {
            link_service::add_link(c, t.id, r#""C:\Users\you\Documents\設計書.xlsx""#, "")
        })
        .unwrap();
        let books = list(&conn).unwrap();
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].location, r"C:\Users\you\Documents\設計書.xlsx");
        assert_eq!(books[0].title, "設計書.xlsx");
        assert_eq!(
            books[0].tasks,
            vec![BookTask {
                id: t.id,
                title: "設計".into()
            }]
        );

        // 同じ場所は増えない
        let (_, added) = add(&conn, r"C:/Users/you/Documents/設計書.xlsx", "別名").unwrap();
        assert!(!added);
        let (b, added) =
            undo_service::record(&conn, "本", |c| add(c, "https://example.com/spec", "仕様"))
                .unwrap();
        assert!(added);
        assert_eq!(list(&conn).unwrap().len(), 2);

        undo_service::record(&conn, "メモ", |c| {
            update(c, b.id, None, Some("大事 "), None)
        })
        .unwrap();
        assert_eq!(get(&conn, b.id).unwrap().memo, "大事");
        undo_service::undo(&conn).unwrap();
        assert_eq!(get(&conn, b.id).unwrap().memo, "");
        undo_service::undo(&conn).unwrap();
        assert_eq!(list(&conn).unwrap().len(), 1);
    }

    #[test]
    fn opened_is_kept_apart_from_books_and_undo() {
        let conn = db::open_in_memory().unwrap();
        let (b, _) =
            undo_service::record(&conn, "本", |c| add(c, "https://example.com/spec", "仕様"))
                .unwrap();
        assert!(opened(&conn).unwrap().is_empty());
        // 本にない場所は覚えない。他の人の本（force）は覚える
        mark_opened(&conn, "https://example.com/other", false).unwrap();
        assert!(opened(&conn).unwrap().is_empty());
        mark_opened(&conn, "https://example.com/other", true).unwrap();
        mark_opened(&conn, &b.location, false).unwrap();
        mark_opened(&conn, &b.location, false).unwrap();
        assert_eq!(opened(&conn).unwrap().len(), 2);
        // 見つからなかった印は、また開けたら消える。前に開いた日は残る
        mark_missing(&conn, &b.location, false).unwrap();
        mark_missing(&conn, "https://example.com/unknown", false).unwrap();
        assert_eq!(missing(&conn).unwrap().len(), 1);
        assert_eq!(opened(&conn).unwrap().len(), 2);
        mark_opened(&conn, &b.location, false).unwrap();
        assert!(missing(&conn).unwrap().is_empty());
        // 元に戻すのは登録で、開いた記録は対象にならない
        undo_service::undo(&conn).unwrap();
        assert!(list(&conn).unwrap().is_empty());
        assert_eq!(opened(&conn).unwrap().len(), 2);
    }

    #[test]
    fn archive_then_delete_and_undo() {
        let conn = db::open_in_memory().unwrap();
        let (b, _) = add(&conn, "https://example.com/watch?v=x", "").unwrap();
        // 本棚の本は消せない
        assert!(delete(&conn, b.id).is_err());
        undo_service::record(&conn, "書庫", |c| update(c, b.id, None, None, Some(true))).unwrap();
        assert!(get(&conn, b.id).unwrap().archived_at.is_some());
        undo_service::record(&conn, "消す", |c| delete(c, b.id)).unwrap();
        assert!(list(&conn).unwrap().is_empty());
        // 戻すと書庫に戻り、もう一度戻すと本棚に戻る
        undo_service::undo(&conn).unwrap();
        assert!(get(&conn, b.id).unwrap().archived_at.is_some());
        undo_service::undo(&conn).unwrap();
        assert!(get(&conn, b.id).unwrap().archived_at.is_none());
        // 書庫にある場所をタスクに足しても、書庫のまま（増えない）
        undo_service::record(&conn, "書庫", |c| update(c, b.id, None, None, Some(true))).unwrap();
        let t = task_service::create_task(
            &conn,
            NewTask {
                title: "t".into(),
                ..Default::default()
            },
        )
        .unwrap();
        link_service::add_link(&conn, t.id, "https://example.com/watch?v=x", "").unwrap();
        let books = list(&conn).unwrap();
        assert_eq!(books.len(), 1);
        assert!(books[0].archived_at.is_some());
    }

    #[test]
    fn local_paths_and_risky_files() {
        assert!(link_service::is_local_path(r"D:\work\a.docx"));
        assert!(link_service::is_local_path(r"\\fileserver\share\a.xlsx"));
        assert!(!link_service::is_local_path(r"\\fileserver"));
        assert_eq!(link_service::path_root(r"C:\a\b.txt"), r"C:\");
        assert_eq!(
            link_service::path_root(r"\\server\share\a\b.txt"),
            r"\\server\share\"
        );
        assert!(!link_service::is_local_path("https://example.com"));
        assert!(link_service::is_executable_path(r"C:\x\setup.EXE"));
        assert!(link_service::is_executable_path(r"\\s\share\run.bat"));
        assert!(!link_service::is_executable_path(r"C:\x\仕様.pdf"));
        assert!(!link_service::is_executable_path(r"C:\x\フォルダ"));
    }
}
