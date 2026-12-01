-- 進捗：タスクが何 % 終わったか（0〜100。自分で入れる。工数の消化率とは別）。元に戻すの対象
CREATE TABLE task_progress (
    task_id INTEGER PRIMARY KEY REFERENCES task(id) ON DELETE CASCADE,
    percent INTEGER NOT NULL CHECK (percent BETWEEN 0 AND 100)
);

CREATE TRIGGER undo_task_progress_insert AFTER INSERT ON task_progress BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'DELETE FROM task_progress WHERE task_id=' || quote(new.task_id)
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;

CREATE TRIGGER undo_task_progress_delete BEFORE DELETE ON task_progress BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'INSERT INTO task_progress (task_id,percent) VALUES (' || quote(old.task_id) || ',' || quote(old.percent) || ')'
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;

CREATE TRIGGER undo_task_progress_update AFTER UPDATE ON task_progress BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'UPDATE task_progress SET percent=' || quote(old.percent) || ' WHERE task_id=' || quote(old.task_id)
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;
