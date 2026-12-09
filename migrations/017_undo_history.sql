-- 操作の履歴（「操作履歴」タブ）：元に戻せる操作ごとに、いつ行ったかと、どのタスクの操作か（あれば）を持つ。
-- 履歴として見るだけ。task_id は消したタスクも指したままになるので、外部キーにしない
ALTER TABLE undo_step ADD COLUMN at TEXT;
ALTER TABLE undo_step ADD COLUMN task_id INTEGER;
