-- 他の人のタスクとの依存関係（自分のメモ）。相手のファイルには書かず、自分のデータベースにだけ持つ。
-- 相手は場所（表示する人に足したときの場所）とタスクの番号で指し、番号の使い回しで別のタスクにつながらないように
-- 相手のタスクを作った日時も覚えておく（食い違えば「見つからない」）。名前は相手が消したときに見せるための控え。
-- own_side：自分のタスクが先（pre）か後（post）か。元に戻すの対象
CREATE TABLE peer_dependency (
    own_id          INTEGER NOT NULL REFERENCES task(id) ON DELETE CASCADE,
    peer_path       TEXT NOT NULL,
    peer_task_id    INTEGER NOT NULL,
    peer_created_at TEXT NOT NULL,
    peer_title      TEXT NOT NULL,
    own_side        TEXT NOT NULL CHECK (own_side IN ('pre', 'post')),
    PRIMARY KEY (own_id, peer_path, peer_task_id, own_side)
);

CREATE TRIGGER undo_peer_dependency_insert AFTER INSERT ON peer_dependency BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step,
        'DELETE FROM peer_dependency WHERE own_id=' || quote(new.own_id) || ' AND peer_path=' || quote(new.peer_path)
        || ' AND peer_task_id=' || quote(new.peer_task_id) || ' AND own_side=' || quote(new.own_side)
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;

CREATE TRIGGER undo_peer_dependency_delete BEFORE DELETE ON peer_dependency BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step,
        'INSERT INTO peer_dependency (own_id,peer_path,peer_task_id,peer_created_at,peer_title,own_side) VALUES ('
        || quote(old.own_id) || ',' || quote(old.peer_path) || ',' || quote(old.peer_task_id) || ','
        || quote(old.peer_created_at) || ',' || quote(old.peer_title) || ',' || quote(old.own_side) || ')'
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;
