//! 元に戻す・やり直し。
//!
//! 変更を打ち消す SQL は、マイグレーション 004 のトリガーが undo_journal に書き留める。
//! ここでは「1 回の操作」をステップとしてまとめ、そのステップ単位で打ち消し SQL を実行する。
//! 画面・MCP のどの入口から変更しても、`record` で包めば元に戻せる。

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::{ServiceError, ServiceResult, Tx, now_text};

/// 元に戻せる操作の数の上限
const MAX_STEPS: i64 = 200;

str_enum! {
    /// undo_journal のどちらの山か（マイグレーション 004 のトリガーの 'undo' / 'redo' と同じ文字列）
    enum Stack {
        Undo => "undo",
        Redo => "redo",
    }
}

str_enum! {
    /// undo_state.mode：いま何をしているか（トリガーはこれを見て記録先を決める）
    enum UndoMode {
        /// 通常の操作（打ち消し SQL を undo の山へ）
        Record => "record",
        /// 元に戻している（打ち消し SQL を redo の山へ）
        Undo => "undo",
        /// やり直している（打ち消し SQL を undo の山へ）
        Redo => "redo",
    }
}

impl Stack {
    /// この山から取り出して実行している間のモード
    fn applying_mode(self) -> UndoMode {
        match self {
            Stack::Undo => UndoMode::Undo,
            Stack::Redo => UndoMode::Redo,
        }
    }
}

/// `f` の中で行った変更を 1 ステップとして記録する。新しい操作をしたらやり直しの履歴は消える
pub fn record<T>(
    conn: &Connection,
    label: &str,
    f: impl FnOnce(&Connection) -> ServiceResult<T>,
) -> ServiceResult<T> {
    record_for(conn, label, |_| None, f)
}

/// `record` と同じ。1 つのタスクの操作なら、そのタスクを履歴に添える（「操作履歴」タブで押すと開く）。
/// `task_of` は `f` の結果からタスクの番号を取り出す（足したタスクのように、終わるまで番号が決まらないもののため）
pub fn record_for<T>(
    conn: &Connection,
    label: &str,
    task_of: impl FnOnce(&T) -> Option<i64>,
    f: impl FnOnce(&Connection) -> ServiceResult<T>,
) -> ServiceResult<T> {
    // 1 回の操作はまるごと成功させるか、まるごと取り消す（途中で失敗したら記録ごと残さない）
    let tx = Tx::begin(conn)?;
    let step: i64 = tx.query_row(
        "SELECT COALESCE(MAX(step), 0) + 1 FROM \
         (SELECT step FROM undo_step UNION ALL SELECT step FROM undo_journal)",
        [],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE undo_state SET mode = ?1, step = ?2 WHERE id = 1",
        params![UndoMode::Record, step],
    )?;
    let value = f(&tx)?; // 失敗したら tx を捨てて取り消す
    tx.execute(
        "UPDATE undo_state SET mode = NULL, step = NULL WHERE id = 1",
        [],
    )?;

    let recorded: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM undo_journal WHERE stack = ?1 AND step = ?2)",
        params![Stack::Undo, step],
        |r| r.get(0),
    )?;
    if recorded {
        tx.execute("DELETE FROM undo_journal WHERE stack = ?1", [Stack::Redo])?;
        tx.execute(
            "INSERT OR REPLACE INTO undo_step (step, label, at, task_id) VALUES (?1, ?2, ?3, ?4)",
            params![step, label, now_text(), task_of(&value)],
        )?;
        // 古いステップを捨てる
        tx.execute(
            "DELETE FROM undo_journal WHERE stack = ?1 AND step <= \
             (SELECT step FROM undo_step ORDER BY step DESC LIMIT 1 OFFSET ?2)",
            params![Stack::Undo, MAX_STEPS],
        )?;
        tx.execute(
            "DELETE FROM undo_step WHERE step NOT IN (SELECT step FROM undo_journal)",
            [],
        )?;
    }
    tx.commit()?;
    Ok(value)
}

/// 「操作履歴」タブの 1 行（元に戻せる・やり直せる操作 1 回分）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryItem {
    pub step: i64,
    pub label: String,
    /// 行った日時（記録し始める前の操作は null）
    pub at: Option<String>,
    /// 1 つのタスクの操作なら、そのタスク（消したタスクのこともある）
    pub task_id: Option<i64>,
    /// 元に戻した（やり直しの山にある）操作
    pub undone: bool,
}

/// 元に戻せる・やり直せる操作の一覧。新しい順（やり直しの山は、いま戻せる操作より上に来る）。見るだけ
pub fn history(conn: &Connection) -> ServiceResult<Vec<HistoryItem>> {
    let mut stmt = conn.prepare(
        "SELECT s.step, s.label, s.at, s.task_id, j.stack FROM undo_step s \
         JOIN (SELECT DISTINCT step, stack FROM undo_journal) j ON j.step = s.step \
         ORDER BY s.step DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        let stack: Stack = r.get(4)?;
        Ok(HistoryItem {
            step: r.get(0)?,
            label: r.get(1)?,
            at: r.get(2)?,
            task_id: r.get(3)?,
            undone: match stack {
                Stack::Undo => false,
                Stack::Redo => true,
            },
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// 直前の操作を元に戻す。戻せたときは操作の名前を返す
pub fn undo(conn: &Connection) -> ServiceResult<Option<String>> {
    apply(conn, Stack::Undo)
}

/// 元に戻した操作をやり直す
pub fn redo(conn: &Connection) -> ServiceResult<Option<String>> {
    apply(conn, Stack::Redo)
}

fn apply(conn: &Connection, from: Stack) -> ServiceResult<Option<String>> {
    match apply_step(conn, from) {
        Err(ServiceError::Db(rusqlite::Error::SqliteFailure(e, _)))
            if e.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            // あとから別の変更（AI など）があって、もう打ち消せない（例：戻そうとした子の親が消されている）。
            // 残すと、それより前の操作もずっと戻せなくなるので、このステップだけ履歴から外す
            let tx = Tx::begin(conn)?;
            let order = match from {
                Stack::Undo => "DESC",
                Stack::Redo => "ASC",
            };
            let top: Option<(i64, Option<String>)> = tx
                .query_row(
                    &format!(
                        "SELECT j.step, s.label FROM undo_journal j LEFT JOIN undo_step s ON s.step = j.step \
                         WHERE j.stack = ?1 ORDER BY j.step {order} LIMIT 1"
                    ),
                    [from],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((step, _)) = top {
                tx.execute(
                    "DELETE FROM undo_journal WHERE stack = ?1 AND step = ?2",
                    params![from, step],
                )?;
            }
            tx.commit()?;
            let label = top.and_then(|(_, l)| l).unwrap_or_else(|| "操作".into());
            Err(ServiceError::Invalid(format!(
                "「{label}」は、そのあとの別の変更と食い違うため{}ませんでした。この操作は履歴から外しました",
                match from {
                    Stack::Undo => "元に戻せ",
                    Stack::Redo => "やり直せ",
                }
            )))
        }
        other => other,
    }
}

fn apply_step(conn: &Connection, from: Stack) -> ServiceResult<Option<String>> {
    // 元に戻すのは一番新しいステップ、やり直すのは一番最近に戻したステップ
    let order = match from {
        Stack::Undo => "DESC",
        Stack::Redo => "ASC",
    };
    // どのステップを戻すかは、書き込みのロックを取ってから決める（ロック待ちの間に別のプロセスが
    // 変更すると、古い一覧で選んだステップを戻して新しい変更を上書きしてしまうため）
    let tx = Tx::begin(conn)?;
    let step: Option<i64> = tx
        .query_row(
            &format!(
                "SELECT step FROM undo_journal WHERE stack = ?1 ORDER BY step {order} LIMIT 1"
            ),
            [from],
            |r| r.get(0),
        )
        .optional()?;
    let Some(step) = step else {
        return Ok(None);
    };

    // 打ち消しの途中では親子の順序が前後するので、外部キーの確認はコミット時に行う
    tx.pragma_update(None, "defer_foreign_keys", "ON")?;
    let statements: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT sql FROM undo_journal WHERE stack = ?1 AND step = ?2 ORDER BY seq DESC",
        )?;
        stmt.query_map(params![from, step], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    tx.execute(
        "DELETE FROM undo_journal WHERE stack = ?1 AND step = ?2",
        params![from, step],
    )?;
    // 実行中の変更は反対側の履歴に記録される（undo 中 → redo へ、redo 中 → undo へ）
    tx.execute(
        "UPDATE undo_state SET mode = ?1, step = ?2 WHERE id = 1",
        params![from.applying_mode(), step],
    )?;
    for sql in &statements {
        tx.execute_batch(sql)?;
    }
    tx.execute(
        "UPDATE undo_state SET mode = NULL, step = NULL WHERE id = 1",
        [],
    )?;
    let label: Option<String> = tx
        .query_row("SELECT label FROM undo_step WHERE step = ?1", [step], |r| {
            r.get(0)
        })
        .optional()?;
    tx.commit()?;
    Ok(Some(label.unwrap_or_else(|| "操作".into())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::model::{MoveTarget, NewTask, Task, TaskPatch};
    use crate::service::task_service as ts;

    /// 打ち消せないステップ（戻す子の親が、履歴に残らない形で消された）でも、
    /// トランザクションが開きっぱなしにならず、そのステップだけ外れて前の操作は戻せる
    #[test]
    fn unundoable_step_is_dropped_and_connection_stays_usable() {
        let conn = db::open_in_memory().unwrap();
        let first = add(&conn, "先", None);
        let p = add(&conn, "親", None);
        let x = add(&conn, "子", Some(p.id));
        record(&conn, "子の削除", |c| ts::delete_task(c, x.id)).unwrap();
        // 別の経路で親が消された（履歴には残らない）
        conn.execute("DELETE FROM task WHERE id = ?1", [p.id])
            .unwrap();

        let err = undo(&conn).unwrap_err().to_string();
        assert!(err.contains("子の削除"), "{err}");
        assert!(conn.is_autocommit(), "トランザクションが開いたまま");
        // 次の Ctrl+Z はその前の操作へ進む
        assert_eq!(undo(&conn).unwrap().as_deref(), Some("追加"));
        assert!(ts::get_task(&conn, first.id).is_ok());
    }

    fn add(conn: &Connection, title: &str, parent_id: Option<i64>) -> Task {
        record(conn, "追加", |c| {
            ts::create_task(
                c,
                NewTask {
                    title: title.into(),
                    parent_id,
                    ..Default::default()
                },
            )
        })
        .unwrap()
    }

    fn snapshot(conn: &Connection) -> (Vec<Task>, i64) {
        let tasks = ts::list_tasks(conn).unwrap();
        let events: i64 = conn
            .query_row("SELECT COUNT(*) FROM task_event", [], |r| r.get(0))
            .unwrap();
        (tasks, events)
    }

    #[test]
    fn undo_and_redo_update() {
        let conn = db::open_in_memory().unwrap();
        let a = add(&conn, "a", None);
        let before = snapshot(&conn);
        let patch: TaskPatch =
            serde_json::from_str(r#"{"title":"b","planned_end":"2026-11-30","tags":["x"]}"#)
                .unwrap();
        record(&conn, "変更", |c| ts::update_task(c, a.id, patch)).unwrap();
        let after = snapshot(&conn);

        assert_eq!(undo(&conn).unwrap().as_deref(), Some("変更"));
        assert_eq!(snapshot(&conn), before);
        assert!(ts::list_tags(&conn).unwrap().is_empty());
        assert_eq!(redo(&conn).unwrap().as_deref(), Some("変更"));
        assert_eq!(snapshot(&conn), after);
    }

    #[test]
    fn undo_delete_restores_subtree_tags_and_history() {
        let conn = db::open_in_memory().unwrap();
        let p = add(&conn, "親", None);
        let c = add(&conn, "子", Some(p.id));
        add(&conn, "孫", Some(c.id));
        let patch: TaskPatch = serde_json::from_str(r#"{"tags":["案件A"]}"#).unwrap();
        record(&conn, "タグ", |cn| ts::update_task(cn, c.id, patch)).unwrap();
        let before = snapshot(&conn);

        record(&conn, "削除", |cn| ts::delete_task(cn, p.id)).unwrap();
        assert!(ts::list_tasks(&conn).unwrap().is_empty());

        undo(&conn).unwrap();
        assert_eq!(snapshot(&conn), before);
        redo(&conn).unwrap();
        assert!(ts::list_tasks(&conn).unwrap().is_empty());
        undo(&conn).unwrap();
        assert_eq!(snapshot(&conn), before);
    }

    #[test]
    fn undo_move_and_create_in_order() {
        let conn = db::open_in_memory().unwrap();
        let a = add(&conn, "a", None);
        let b = add(&conn, "b", None);
        let s1 = snapshot(&conn);
        record(&conn, "移動", |c| {
            ts::move_task(
                c,
                b.id,
                MoveTarget {
                    parent_id: Some(a.id),
                    ..Default::default()
                },
            )
        })
        .unwrap();
        undo(&conn).unwrap();
        assert_eq!(snapshot(&conn), s1);
        undo(&conn).unwrap(); // b の追加
        undo(&conn).unwrap(); // a の追加
        assert!(ts::list_tasks(&conn).unwrap().is_empty());
        assert_eq!(undo(&conn).unwrap(), None);
        redo(&conn).unwrap();
        redo(&conn).unwrap();
        assert_eq!(snapshot(&conn), s1);
    }

    #[test]
    fn new_action_clears_redo() {
        let conn = db::open_in_memory().unwrap();
        add(&conn, "a", None);
        undo(&conn).unwrap();
        add(&conn, "b", None);
        assert_eq!(redo(&conn).unwrap(), None);
        let titles: Vec<_> = ts::list_tasks(&conn)
            .unwrap()
            .into_iter()
            .map(|t| t.title)
            .collect();
        assert_eq!(titles, ["b"]);
    }

    /// 画面と MCP のように、別々の接続が同じファイルに同時に書いても失敗しない
    #[test]
    fn concurrent_writers_on_same_file_do_not_fail() {
        let path =
            std::env::temp_dir().join(format!("my_todo_concurrency_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let setup = db::open(&path).unwrap();
        let a = add(&setup, "a", None);
        drop(setup);
        let writers: Vec<_> = (0..2)
            .map(|w| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let conn = db::open(&path).unwrap();
                    for i in 0..50 {
                        let patch = TaskPatch {
                            title: Some(format!("w{w}-{i}")),
                            ..Default::default()
                        };
                        record(&conn, "変更", |c| ts::update_task(c, a.id, patch)).unwrap();
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().expect("書き込みが失敗した");
        }
        let conn = db::open(&path).unwrap();
        let steps: i64 = conn
            .query_row("SELECT COUNT(*) FROM undo_step", [], |r| r.get(0))
            .unwrap();
        assert_eq!(steps, 101); // 追加 1 + 変更 100
        drop(conn);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
        }
    }

    #[test]
    fn failed_action_records_nothing() {
        let conn = db::open_in_memory().unwrap();
        add(&conn, "a", None);
        let r = record(&conn, "失敗", |c| ts::create_task(c, NewTask::default()));
        assert!(r.is_err());
        // 直前の「a の追加」が戻る
        assert_eq!(undo(&conn).unwrap().as_deref(), Some("追加"));
    }

    /// 履歴：新しい順に、時刻とタスクを添えて出る。戻した操作は undone になり、新しい操作で消える
    #[test]
    fn history_lists_steps_with_time_task_and_undone() {
        let conn = db::open_in_memory().unwrap();
        let a = add(&conn, "a", None);
        let b = record_for(
            &conn,
            "b の追加",
            |t: &Task| Some(t.id),
            |c| {
                ts::create_task(
                    c,
                    NewTask {
                        title: "b".into(),
                        ..Default::default()
                    },
                )
            },
        )
        .unwrap();
        let h = history(&conn).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(
            (h[0].label.as_str(), h[0].task_id, h[0].undone),
            ("b の追加", Some(b.id), false)
        );
        assert_eq!((h[1].label.as_str(), h[1].task_id), ("追加", None));
        assert!(h.iter().all(|x| x.at.is_some()));

        undo(&conn).unwrap();
        let h = history(&conn).unwrap();
        assert_eq!(
            h.iter().map(|x| x.undone).collect::<Vec<_>>(),
            vec![true, false]
        );

        // 新しい操作をすると、やり直しの分は消える
        record(&conn, "a の変更", |c| {
            ts::update_task(
                c,
                a.id,
                TaskPatch {
                    title: Some("a2".into()),
                    ..Default::default()
                },
            )
        })
        .unwrap();
        let labels: Vec<_> = history(&conn)
            .unwrap()
            .into_iter()
            .map(|x| x.label)
            .collect();
        assert_eq!(labels, vec!["a の変更", "追加"]);
    }
}
