//! 他の人のタスクとの依存関係（自分のメモ）。
//! 相手のファイルには一切書かず、自分のデータベースの peer_dependency にだけ持つ。
//! 自分の画面にだけ出し、他の人が自分のファイルを読んでも出さない（相手の読む処理はこの表を見ない）。

use rusqlite::{Connection, params};
use serde::Serialize;

use super::{ServiceError, ServiceResult, task_service};
use crate::model::OwnSide;

/// 1 本の関係。相手は場所とタスクの番号で指す
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PeerLink {
    pub own_id: i64,
    pub peer_path: String,
    pub peer_task_id: i64,
    /// 相手のタスクを作った日時（番号が使い回されたときに、別のタスクとつながらないように見比べる）
    pub peer_created_at: String,
    /// 足したときの相手のタスクの名前（相手が消したときに何だったかを見せる控え）
    pub peer_title: String,
    pub own_side: OwnSide,
}

pub fn list(conn: &Connection) -> ServiceResult<Vec<PeerLink>> {
    let mut stmt = conn.prepare(
        "SELECT own_id, peer_path, peer_task_id, peer_created_at, peer_title, own_side
         FROM peer_dependency ORDER BY own_id, peer_path, peer_task_id, own_side",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(PeerLink {
            own_id: r.get(0)?,
            peer_path: r.get(1)?,
            peer_task_id: r.get(2)?,
            peer_created_at: r.get(3)?,
            peer_title: r.get(4)?,
            own_side: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// 足す（同じものがあれば何もしない）。相手のタスクが本当にあるかは、呼ぶ側が読んだ相手のファイルで確かめる
pub fn add(conn: &Connection, link: &PeerLink) -> ServiceResult<()> {
    task_service::get_task(conn, link.own_id)?;
    if link.peer_path.trim().is_empty() {
        return Err(ServiceError::Invalid(
            "相手のファイルの場所がありません".into(),
        ));
    }
    conn.execute(
        "INSERT OR IGNORE INTO peer_dependency
         (own_id, peer_path, peer_task_id, peer_created_at, peer_title, own_side)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            link.own_id,
            link.peer_path,
            link.peer_task_id,
            link.peer_created_at,
            link.peer_title,
            link.own_side
        ],
    )?;
    Ok(())
}

pub fn remove(
    conn: &Connection,
    own_id: i64,
    peer_path: &str,
    peer_task_id: i64,
    own_side: OwnSide,
) -> ServiceResult<()> {
    conn.execute(
        "DELETE FROM peer_dependency
         WHERE own_id = ?1 AND peer_path = ?2 AND peer_task_id = ?3 AND own_side = ?4",
        params![own_id, peer_path, peer_task_id, own_side],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::NewTask;

    fn link(own_id: i64, side: OwnSide) -> PeerLink {
        PeerLink {
            own_id,
            peer_path: r"\\server\share\tanaka.db".into(),
            peer_task_id: 7,
            peer_created_at: "2026-12-01 09:00:00".into(),
            peer_title: "相手の作業".into(),
            own_side: side,
        }
    }

    #[test]
    fn add_list_remove_and_cascade() {
        let conn = crate::db::open_in_memory().unwrap();
        let a = task_service::create_task(
            &conn,
            NewTask {
                title: "A".into(),
                ..Default::default()
            },
        )
        .unwrap();
        add(&conn, &link(a.id, OwnSide::Post)).unwrap();
        add(&conn, &link(a.id, OwnSide::Post)).unwrap(); // 同じものは増えない
        add(&conn, &link(a.id, OwnSide::Pre)).unwrap();
        assert_eq!(list(&conn).unwrap().len(), 2);
        assert!(add(&conn, &link(9999, OwnSide::Pre)).is_err());

        remove(&conn, a.id, r"\\server\share\tanaka.db", 7, OwnSide::Pre).unwrap();
        assert_eq!(list(&conn).unwrap(), vec![link(a.id, OwnSide::Post)]);

        // 自分のタスクを消すと、関係も消える
        task_service::delete_task(&conn, a.id).unwrap();
        assert!(list(&conn).unwrap().is_empty());
    }
}
