-- 資料を最後に開いた日時（図書館の「最近見た順」）。開いたことがなければ行がない。
-- 本の表には持たない：他の人の本も、相手のデータには書かずに自分が開いた日で並べるため、場所で覚える。
-- 開いただけのことは元に戻す対象にしないので、undo のトリガーは付けない
CREATE TABLE book_opened (
    location  TEXT PRIMARY KEY,
    opened_at TEXT NOT NULL
);
