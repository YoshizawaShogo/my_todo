-- バーの太さの区切りを「〜以下」から「〜以上」で持つように名前を変える。
-- 値はそのまま：普通の下限 = これまでの細いの上限、太いの下限 = これまでの普通の上限（ちょうどの値だけが 1 段太くなる）
UPDATE setting SET key = 'load_medium_from_min' WHERE key = 'load_light_max_min';
UPDATE setting SET key = 'load_heavy_from_min' WHERE key = 'load_medium_max_min';
-- 元に戻すの記録に残っている古い名前も合わせる（戻したときに古い名前の行を作らないように）
UPDATE undo_journal SET sql = replace(replace(sql, 'load_light_max_min', 'load_medium_from_min'), 'load_medium_max_min', 'load_heavy_from_min');
