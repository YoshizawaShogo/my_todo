-- 開こうとして見つからなかった資料（図書館の「見つからなかった」の印）。押したときに分かったものだけで、先回りして調べはしない。
-- また開けたら消す。book_opened と同じく、他の人の本も含めて場所で覚え、元に戻す対象にはしない
CREATE TABLE book_missing (
    location   TEXT PRIMARY KEY,
    missing_at TEXT NOT NULL
);
