-- 図書館の書庫：本棚に出さない本。archived_at が入っていれば書庫にある（入れた日時）。
-- 本棚から外した本は書庫へ移り、書庫から消したときだけ本当に消える
ALTER TABLE book ADD COLUMN archived_at TEXT;

DROP TRIGGER undo_book_delete;
DROP TRIGGER undo_book_update;

CREATE TRIGGER undo_book_delete BEFORE DELETE ON book BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'INSERT INTO book (id,location,title,memo,created_at,archived_at) VALUES (' || quote(old.id) || ',' || quote(old.location) || ',' || quote(old.title) || ',' || quote(old.memo) || ',' || quote(old.created_at) || ',' || quote(old.archived_at) || ')'
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;

CREATE TRIGGER undo_book_update AFTER UPDATE ON book BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'UPDATE book SET location=' || quote(old.location) || ',title=' || quote(old.title) || ',memo=' || quote(old.memo) || ',created_at=' || quote(old.created_at) || ',archived_at=' || quote(old.archived_at) || ' WHERE id=' || quote(old.id)
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;
