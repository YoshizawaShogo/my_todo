-- 種類を「タスク・改善・Q&A」にする（「課題」をやめ、問い合わせへの対応を Q&A として分ける）。
-- CHECK を変えるため表を作り直す。改善はそのまま残し、課題だったものは改善にする
CREATE TABLE task_category_new (
    task_id  INTEGER PRIMARY KEY REFERENCES task(id) ON DELETE CASCADE,
    category TEXT NOT NULL CHECK (category IN ('improvement', 'qa'))
);
INSERT INTO task_category_new (task_id, category) SELECT task_id, 'improvement' FROM task_category;
DROP TABLE task_category;
ALTER TABLE task_category_new RENAME TO task_category;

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
