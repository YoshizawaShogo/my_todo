-- 図書館：参考資料（URL・ファイルの場所）の置き場。中身は持たず、場所と名前とメモだけ。
-- 同じ場所は 1 冊（location は関連資料と同じ形にそろえたもの）。タスクに関連資料を足すと、なければここにも入る
CREATE TABLE book (
    id         INTEGER PRIMARY KEY,
    location   TEXT NOT NULL UNIQUE,
    title      TEXT NOT NULL,
    memo       TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE TRIGGER undo_book_insert AFTER INSERT ON book BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'DELETE FROM book WHERE id=' || quote(new.id)
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;

CREATE TRIGGER undo_book_delete BEFORE DELETE ON book BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'INSERT INTO book (id,location,title,memo,created_at) VALUES (' || quote(old.id) || ',' || quote(old.location) || ',' || quote(old.title) || ',' || quote(old.memo) || ',' || quote(old.created_at) || ')'
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;

CREATE TRIGGER undo_book_update AFTER UPDATE ON book BEGIN
    INSERT INTO undo_journal (stack, step, sql)
    SELECT CASE mode WHEN 'undo' THEN 'redo' ELSE 'undo' END, step, 'UPDATE book SET location=' || quote(old.location) || ',title=' || quote(old.title) || ',memo=' || quote(old.memo) || ',created_at=' || quote(old.created_at) || ' WHERE id=' || quote(old.id)
    FROM undo_state WHERE id = 1 AND mode IS NOT NULL;
END;

-- 今ある関連資料を図書館に入れる（同じ場所は最初のもの）
INSERT OR IGNORE INTO book (location, title, created_at)
SELECT url, title, created_at FROM task_link ORDER BY id;
