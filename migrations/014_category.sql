-- タスクの種類：タスク（予定していた作業）・課題（不具合などの予定外の対応）・改善。
-- 行がなければ「タスク」。task の表に列を足すと元に戻すのトリガーを作り直すことになるので、別の表に持つ。元に戻すの対象
CREATE TABLE task_category (
    task_id  INTEGER PRIMARY KEY REFERENCES task(id) ON DELETE CASCADE,
    category TEXT NOT NULL CHECK (category IN ('issue', 'improvement'))
);

CREATE TRIGGER undo_task_category_insert AFTER INSERT ON task_category BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'DELETE FROM task_category WHERE task_id=' || quote(new.task_id)
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;

CREATE TRIGGER undo_task_category_delete BEFORE DELETE ON task_category BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'INSERT INTO task_category (task_id,category) VALUES (' || quote(old.task_id) || ',' || quote(old.category) || ')'
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;

CREATE TRIGGER undo_task_category_update AFTER UPDATE ON task_category BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'UPDATE task_category SET category=' || quote(old.category) || ' WHERE task_id=' || quote(old.task_id)
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;
