"use strict";
// 図書館タブ：参考資料（URL・ファイルの場所）の置き場。中身は持たず、場所・名前・メモだけ。開くのはブラウザや Windows に任せる。
// 自分の本（データベースの book）と、読み込んだ他の人の本（相手の図書館と関連資料）をまとめて並べる。他の人の本は読むだけ。
// 入れ子もタグも持たず、名前・ファイル名・フォルダ・URL・持ち主・メモ・つながっているタスクの名前で探す。
// 見た目は本棚だけ（背表紙が並び、押すと表紙が出る）。まとめ方は人ごと（既定）・種類ごと・すべて、
// 並び順は名前順（既定）・登録順・最近見た順。
// タスクとは別物：タスクに関連資料を足すとここにも入るだけで、ここで何をしてもタスクには影響しない。
// 外した本は書庫（ふだんは出さない置き場）へ移り、書庫から消したときだけ本当に消える。

// [種類, 名前, 背表紙の下のラベル]。帯の色は種類ごと（style.css の .lib_cloth）
const LIB_KINDS = [
  ["web", "Web", "Web"],
  ["excel", "Excel", "Excel"],
  ["word", "Word", "Word"],
  ["powerpoint", "PowerPoint", "PPT"],
  ["pdf", "PDF", "PDF"],
  ["folder", "フォルダ", "フォルダ"],
  ["file", "ファイル", "ファイル"],
];
const LIB_KIND = Object.fromEntries(LIB_KINDS.map(([k, label, tag]) => [k, { label, tag }]));
const LIB_ARRANGE = { person: "人ごと", kind: "種類ごと", all: "すべて" };
// 探しているときの出し方と、打ち間違いも探すか
const LIB_FOUND = { only: "それだけ並べる", pop: "棚のまま目立たせる" };
const LIB_FUZZY = { on: "する", off: "しない" };
// 名前順：日本語の並べ方の規則で、数字は数として比べる（v2、v10 の順）
const LIB_COLLATOR = new Intl.Collator("ja", { numeric: true });
const LIB_ORDER = { name: "名前順", recent: "登録順", opened: "最近見た順" };
const LIB_ORDER_TIP = { recent: "新しく登録した本から", opened: "最後に開いたのが新しい本から。開いたことのない本は後ろに名前順" };
// 本棚の 1 段の高さ（棚の上の縁か下の板を上下に引っ張って変える。背表紙はこの中で名前の長さに合わせて伸びる）
const LIB_SHELF_MIN = 120;
const LIB_SHELF_MAX = 720;
// 置き場。見つからない本は、押したときにファイルがなかった本（アプリが自動で移し、また開けたら戻す）
const LIB_PLACE = { open: "本棚", missing: "見つからない本", archive: "書庫" };
// そのほかの絞り込み（選んだものをすべて満たす本だけ）
const LIB_EXTRAS = [
  ["with_task", "タスクあり", (it) => it.tasks.length > 0],
  ["no_task", "タスクなし", (it) => it.tasks.length === 0],
  ["with_memo", "メモあり", (it) => !!it.memo],
];
// 検索で当たった場所の重み（大きいほど上に出す）。つながっているタスクの名前は低め
const LIB_FIELDS = [
  ["title", 100],
  ["file", 60],
  ["place", 40],
  ["owner", 25],
  ["memo", 15],
  ["tasks", 10],
];

const lib = {
  books: null, // 自分の本（/api/library）
  missing: {}, // 場所 → 開こうとして見つからなかった日時
  opened: {}, // 場所 → 最後に自分が開いた日時（他の人の本も）
  raw: "",
  arrange: LIB_ARRANGE[load_json("library_arrange", "person")] ? load_json("library_arrange", "person") : "person",
  order: LIB_ORDER[load_json("library_order", "name")] ? load_json("library_order", "name") : "name",
  kinds: new Set(load_json("library_kinds", [])), // 空ならすべて
  owners: new Set(load_json("library_owners", [])), // 持ち主のキー（"self" か相手の場所）。空ならすべて
  extras: new Set(load_json("library_extras", []).filter((k) => LIB_EXTRAS.some(([x]) => x === k))),
  hitsOnly: load_json("library_hits_only", true), // 探しているとき、当たった本だけを並べるか（切ると、棚の並びのまま、当たらなかった本を薄くする）
  fuzzy: load_json("library_fuzzy", true), // 打ち間違いも探すか（そのままでは見つからない語だけ、近い文字列を探す）
  place: "open", // どの置き場を見ているか（開き直したら本棚から）
  // 開けない本（他の人の PC の中のファイル）も出すか。ふだんは出さない
  showUnreachable: load_json("library_show_unreachable", false),
  shelfPx: Math.min(LIB_SHELF_MAX, Math.max(LIB_SHELF_MIN, Number(load_json("library_shelf_px", 280)) || 280)),
  drawn: "",
  pending: false, // 入力中で描き直しを待っている
};

// ---------- 本の一覧（自分と他の人をまとめる） ----------

function lib_kind(location) {
  if (!is_local_path(location)) return "web";
  const name = location.replace(/[\\/]+$/, "").split(/[\\/]/).pop();
  const m = /\.([A-Za-z0-9]+)$/.exec(name);
  if (!m || location.endsWith("\\")) return "folder";
  const ext = m[1].toLowerCase();
  if (["xlsx", "xls", "xlsm", "xlsb", "csv"].includes(ext)) return "excel";
  if (["docx", "doc", "docm", "rtf"].includes(ext)) return "word";
  if (["pptx", "ppt", "pptm"].includes(ext)) return "powerpoint";
  if (ext === "pdf") return "pdf";
  return "file";
}

/// 場所をファイル名（URL なら最後の部分）と、それより前（フォルダ・ホスト）に分ける
function lib_split(location) {
  if (is_local_path(location)) {
    const parts = location.replace(/[\\/]+$/, "").split(/[\\/]/);
    const file = parts.pop();
    return { file, place: parts.join("\\") };
  }
  let text = location;
  try { text = decodeURI(location); } catch { /* そのまま */ }
  const u = text.replace(/^https?:\/\//, "").replace(/\/+$/, "");
  const i = u.lastIndexOf("/");
  return i < 0 ? { file: "", place: u } : { file: u.slice(i + 1), place: u.slice(0, i) };
}

function lib_items() {
  const items = [];
  for (const b of lib.books || []) {
    items.push({
      key: `self#${b.id}`, id: b.id, own: true, ownerKey: "self", owner: "自分",
      location: b.location, title: b.title, memo: b.memo, created_at: b.created_at, archived: !!b.archived_at,
      tasks: b.tasks.map((t) => ({ id: t.id, title: t.title })),
    });
  }
  for (const p of people.list) {
    if (!p.ok) continue;
    const byLoc = new Map();
    // 相手が書庫に入れた本は出さない（関連資料から作り直さないよう、場所だけ覚える）
    const archived = new Set((p.board.books || []).filter((b) => b.archived_at).map((b) => b.location));
    for (const b of p.board.books || []) {
      if (b.archived_at) continue;
      byLoc.set(b.location, {
        key: `${p.path}#${b.location}`, own: false, ownerKey: p.path, owner: p.name, peerPath: p.path,
        location: b.location, title: b.title, memo: b.memo, created_at: b.created_at,
        tasks: b.tasks.map((t) => ({ id: t.id, title: t.title, peer: p.path })),
      });
    }
    // 図書館のない版の相手でも、関連資料から本にする
    for (const t of p.board.tasks) {
      for (const l of t.links || []) {
        if (archived.has(l.url)) continue;
        let it = byLoc.get(l.url);
        if (!it) {
          it = { key: `${p.path}#${l.url}`, own: false, ownerKey: p.path, owner: p.name, peerPath: p.path, location: l.url, title: l.title, memo: "", created_at: "", tasks: [] };
          byLoc.set(l.url, it);
        }
        if (!it.tasks.some((x) => x.id === t.id)) it.tasks.push({ id: t.id, title: t.title, peer: p.path });
      }
    }
    items.push(...byLoc.values());
  }
  for (const it of items) {
    it.kind = lib_kind(it.location);
    it.opened_at = lib.opened[it.location] || null;
    it.missing_at = lib.missing[it.location] || null; // 開こうとして見つからなかった日時
    it.openable = it.own || !unreachable_for_others(it.location);
    Object.assign(it, lib_split(it.location));
    it.shownLocation = it.location;
    if (!is_local_path(it.location)) {
      try { it.shownLocation = decodeURI(it.location); } catch { /* そのまま */ }
    }
  }
  return items;
}

// ---------- 検索 ----------

/// 比べるための形：全角・半角、大文字・小文字、ひらがな・カタカナの違いをなくす。1 文字ずつ変えて、元の位置を覚える
function lib_norm(text) {
  let out = "";
  const pos = [];
  for (let i = 0; i < text.length;) {
    const cp = text.codePointAt(i);
    const ch = String.fromCodePoint(cp);
    const n = ch.normalize("NFKC").toLowerCase().replace(/[\u30a1-\u30f6]/g, (c) => String.fromCharCode(c.charCodeAt(0) - 0x60));
    for (let k = 0; k < n.length; k++) pos.push(i);
    out += n;
    i += ch.length;
  }
  pos.push(text.length);
  return { text: out, pos };
}

function lib_tokens(q) {
  return lib_norm(q).text.split(/\s+/).filter(Boolean);
}

function lib_field_text(it, f) {
  switch (f) {
    case "title": return it.title;
    case "file": return it.file;
    case "place": return it.place;
    case "owner": return it.owner;
    case "memo": return it.memo || "";
    case "tasks": return it.tasks.map((t) => t.title).join(" ");
    default: return "";
  }
}

/// すべての言葉を含めば、点数（当たった場所の重みの合計）と、言葉ごとの当たった場所を返す。含まなければ null。
/// found は { f: 項目, text: その項目の文字, s, e: 当たった範囲（text の中の位置） }
function lib_match(it, tokens) {
  if (!tokens.length) return { score: 0, found: [] };
  const fields = LIB_FIELDS.map(([f, w]) => {
    const raw = lib_field_text(it, f);
    return { f, w, raw, ...lib_norm(raw) };
  }); // 重みの大きい順
  let score = 0;
  const found = [];
  for (const tk of tokens) {
    let hit = null;
    for (const fd of fields) {
      const i = fd.text.indexOf(tk);
      if (i >= 0) { hit = { fd, s: i, e: i + tk.length, w: fd.w }; break; }
    }
    // そのままでは見つからない語は、打ち間違いを許して探す（当たっても点は半分）
    const k = lib_typos(tk);
    if (!hit && lib.fuzzy && k) {
      for (const fd of fields) {
        const r = lib_near(fd.text, tk, k);
        if (r) { hit = { fd, s: r[0], e: r[1], w: fd.w / 2 }; break; }
      }
    }
    if (!hit) return null;
    score += hit.w;
    found.push({ f: hit.fd.f, text: hit.fd.raw, s: hit.fd.pos[hit.s], e: hit.fd.pos[hit.e] });
  }
  return { score, found };
}

/// 許す打ち間違いの数：2 文字までの語は許さない（何にでも当たってしまう）、3〜5 文字は 1 文字、6 文字からは 2 文字
function lib_typos(token) {
  const n = [...token].length;
  return n >= 6 ? 2 : n >= 3 ? 1 : 0;
}

/// text の中で、pat から k 文字以内の違い（抜け・余分・入れ違い）で一致する一番近い範囲（同じ近さなら長く取る）[始め, 終わり]。なければ null
/// （Sellers の方法。text の長さ × pat の長さ）。from は、そのます目に来た一致がどこから始まったか
function lib_near(text, pat, k) {
  const p = [...pat];
  let prev = p.map((_, i) => i + 1);
  let prevFrom = p.map(() => 0);
  let best = null;
  let at = 0;
  for (const ch of text) {
    const next = at + ch.length;
    // 部分一致なので、どの文字からでも 0 で始められる
    let diag = 0, diagFrom = at, up = 0, upFrom = next;
    const cur = new Array(p.length), curFrom = new Array(p.length);
    for (let i = 0; i < p.length; i++) {
      let v = diag + (p[i] === ch ? 0 : 1), from = diagFrom;
      if (prev[i] + 1 < v) { v = prev[i] + 1; from = prevFrom[i]; }
      if (up + 1 < v) { v = up + 1; from = upFrom; }
      diag = prev[i];
      diagFrom = prevFrom[i];
      cur[i] = up = v;
      curFrom[i] = upFrom = from;
    }
    const d = cur[p.length - 1], from = curFrom[p.length - 1];
    if (d <= k && from < next && (!best || d < best.d || (d === best.d && from === best.range[0]))) best = { d, range: [from, next] };
    prev = cur;
    prevFrom = curFrom;
    at = next;
  }
  return best && best.range;
}

/// 見せる名前（後ろの拡張子は外してある）の中で、色を付ける範囲。そのまま当たる所は全部、打ち間違いで当たった所は 1 か所
function lib_title_marks(it, tokens) {
  const shown = lib_shown_title(it);
  if (!tokens.length || !it.match) return [];
  const { text, pos } = lib_norm(shown);
  const marks = it.match.found.filter((h) => h.f === "title" && h.s < shown.length).map((h) => [h.s, Math.min(h.e, shown.length)]);
  for (const tk of tokens) {
    for (let i = text.indexOf(tk); i >= 0; i = text.indexOf(tk, i + tk.length)) marks.push([pos[i], pos[i + tk.length]]);
  }
  // 重なり・つながりをまとめる
  const out = [];
  for (const [s, e] of marks.sort((a, b) => a[0] - b[0])) {
    const last = out[out.length - 1];
    if (last && s <= last[1]) last[1] = Math.max(last[1], e);
    else out.push([s, e]);
  }
  return out;
}

// 背表紙に付ける札（名前のほかで見つけたとき。背表紙の幅に入る短い言い方）
const LIB_WHY = { title: "拡張子", file: "リンク", place: "リンク", owner: "持ち主", memo: "メモ", tasks: "タスク" };

/// 見えている名前のほかで見つけた言葉の、当たった場所（名前で当たっても、出していない拡張子なら含める）
function lib_found_elsewhere(it) {
  const n = lib_shown_title(it).length;
  return (it.match?.found || []).filter((h) => h.f !== "title" || h.s >= n);
}

/// 表紙に出ている場所の中で、当たった範囲（フォルダ・URL とファイル名。出していない拡張子は、場所の末尾にあるもの）
function lib_place_marks(it) {
  const text = it.shownLocation;
  const at = { place: text.indexOf(it.place), file: text.lastIndexOf(it.file) };
  return lib_found_elsewhere(it).map((h) => {
    const word = h.text.slice(h.s, h.e);
    const s = h.f === "title" ? text.toLowerCase().lastIndexOf(word.toLowerCase()) : h.f in at && at[h.f] >= 0 ? at[h.f] + h.s : -1;
    return [s, s + word.length];
  }).filter(([s]) => s >= 0).sort((a, b) => a[0] - b[0]);
}

/// 項目 f の文字の from 文字目からの部分（つながっているタスクなら 1 件の名前）の中で、当たった範囲
function lib_field_marks(it, f, from = 0) {
  return (it.match?.found || []).filter((h) => h.f === f).map((h) => [Math.max(0, h.s - from), h.e - from]).sort((a, b) => a[0] - b[0]);
}

/// text の start から end までを、marks（重ならない範囲。小さい順）の文字に色を付けて返す
function lib_highlight(text, marks, start = 0, end = text.length) {
  const frag = document.createDocumentFragment();
  let at = start;
  for (const [s, e] of marks) {
    const from = Math.max(s, at), to = Math.min(e, end);
    if (from >= to) continue;
    if (from > at) frag.append(text.slice(at, from));
    frag.append(el("mark", { class: "lib_mark" }, text.slice(from, to)));
    at = to;
  }
  if (at < end) frag.append(text.slice(at, end));
  return frag;
}

// ---------- 長い名前 ----------

/// 見せる名前：ファイルの名前の末尾の拡張子（.xlsx など）は種類のアイコンで分かるので外す。
/// 名前そのものは変えない（検索・名前の欄・表紙の欄は元のまま）
function lib_shown_title(it) {
  if (it.kind === "web" || it.kind === "folder") return it.title;
  const m = /\.[A-Za-z0-9]{1,8}$/.exec(it.file);
  if (!m || !it.title.toLowerCase().endsWith(m[0].toLowerCase())) return it.title;
  return it.title.slice(0, -m[0].length) || it.title;
}

// 収まらないときは真ん中を省く：後ろのこの文字数を残し、前のほうを「…」で切る
// （版・日付・「最終」など、見分けたいところは後ろに来やすい）
const LIB_TAIL = 6;

/// 名前を、縮められる部分（はみ出す分を「…」にする）と縮めない部分に分けて並べる。
/// marks（当たった所）があれば、最初の当たりも縮めない部分にして、省かれて見えなくならないようにする
function lib_mid(text, marks = []) {
  // 絵文字などの 2 つで 1 文字のものを割らない
  const safe = (i) => (/[\udc00-\udfff]/.test(text[i] || "") ? i - 1 : i);
  const part = (a, b, keep) => a < b ? el("span", { class: keep ? "lib_mid_tail" : "lib_mid_head" }, lib_highlight(text, marks, a, b)) : "";
  const tail = (from) => text.length - from <= LIB_TAIL + 4 ? from : safe(text.length - LIB_TAIL);
  const [s, e] = marks[0] || [0, 0];
  const cut = tail(e);
  return el("span", { class: "lib_mid" }, part(0, s, false), part(s, e, true),
    ...(cut > e ? [part(e, cut, false), part(cut, text.length, true)] : [part(e, text.length, e > 0)]));
}

// ---------- 並べる ----------

/// 絞り込み・検索を通った本を、まとめ方ごとのまとまり（中は並び順）にする。[{ key, title, items }]
/// 今の置き場（本棚・書庫）にある本。書庫は自分の本だけ（他の人の書庫は出さない）
function lib_in_place(items, place = lib.place) {
  return items.filter((it) => {
    if (place === "archive") return it.own && it.archived;
    return !it.archived && Boolean(it.missing_at) === (place === "missing");
  });
}

/// 本棚を探しているときの、見つからない本のほうにある当たり。登録していなかったと思い違いしないように知らせる
function lib_missing_hint(items, tokens) {
  if (lib.place !== "open" || !tokens.length) return "";
  const n = lib_in_place(items, "missing").filter((it) => lib_passes(it) && lib_match(it, tokens)).length;
  if (!n) return "";
  return el("p", { class: "lib_hint" }, `「見つからない本」に ${n} 冊あります `,
    el("button", { type: "button", class: "small_button", onclick: () => { lib.place = "missing"; render_library(); } }, "見る"));
}

/// 絞り込み（種類・持ち主・そのほか）を通るか。except に挙げた絞り込みは見ない（チップの件数を数えるため）
function lib_passes(it, except = "") {
  return (except === "unreachable" || lib.showUnreachable || it.openable)
    && (except === "kind" || !lib.kinds.size || lib.kinds.has(it.kind))
    && (except === "owner" || !lib.owners.size || lib.owners.has(it.ownerKey))
    && (except === "extra" || LIB_EXTRAS.every(([k, , ok]) => !lib.extras.has(k) || ok(it)));
}

function lib_groups(items, tokens) {
  const shown = lib_in_place(items).filter((it) => lib_passes(it));
  for (const it of shown) it.match = lib_match(it, tokens);
  const byTitle = (a, b) => LIB_COLLATOR.compare(a.title, b.title);
  // 登録順は、新しく登録したものから（他の人の関連資料から作った本は日時がないので後ろ）
  const newest = (key) => (a, b) => (b[key] || "").localeCompare(a[key] || "") || byTitle(a, b);
  const byOrder = { name: byTitle, recent: newest("created_at"), opened: newest("opened_at") }[lib.order];
  if (lib.arrange === "all") return [{ key: "all", title: "すべて", items: [...shown].sort(byOrder) }];
  const groups = new Map();
  const order = lib.arrange === "kind"
    ? LIB_KINDS.map(([k, label]) => [k, label])
    : [["self", "自分"], ...people.list.filter((p) => p.ok).map((p) => [p.path, p.name])];
  for (const [k, label] of order) groups.set(k, { key: k, title: label, items: [] });
  for (const it of shown) groups.get(lib.arrange === "kind" ? it.kind : it.ownerKey)?.items.push(it);
  return [...groups.values()].filter((g) => g.items.length).map((g) => ({ ...g, items: g.items.sort(byOrder) }));
}

// ---------- 描く ----------

/// サーバーの応答を入れる。前と変わっていれば true
function set_library(r) {
  const raw = JSON.stringify(r);
  if (raw === lib.raw) return false;
  lib.raw = raw;
  lib.books = r.books;
  lib.opened = r.opened;
  lib.missing = r.missing;
  return true;
}

function render_library() {
  draw_library_bar();
  if (lib.books !== null) draw_library();
  api("GET", "/library").then((r) => {
    if (!set_library(r)) return;
    if (state.tab === "library") {
      draw_library_bar();
      draw_library();
    }
  }).catch(() => {
    if (lib.books === null) $("lib_body").replaceChildren(el("p", { class: "empty_hint warn" }, "図書館を読み込めませんでした"));
  });
}

function draw_library_bar() {
  const sw = (id, labels, cur, set, counts = {}, tips = {}) => $(id).replaceChildren(...Object.entries(labels).map(([k, label]) =>
    el("button", { type: "button", class: "small_button" + (k === cur ? " active" : ""), title: tips[k], onclick: () => { set(k); render_library(); } },
      label + (counts[k] !== undefined ? `（${counts[k]}）` : ""))));
  const items = lib.books === null ? [] : lib_items();
  sw("lib_place", LIB_PLACE, lib.place, (k) => { lib.place = k; }, {
    open: lib_in_place(items, "open").filter((it) => lib.showUnreachable || it.openable).length,
    missing: lib_in_place(items, "missing").filter((it) => lib.showUnreachable || it.openable).length,
    archive: items.filter((it) => it.own && it.archived).length,
  });
  sw("lib_found", LIB_FOUND, lib.hitsOnly ? "only" : "pop", (k) => { lib.hitsOnly = k === "only"; save_json("library_hits_only", lib.hitsOnly); });
  sw("lib_fuzzy", LIB_FUZZY, lib.fuzzy ? "on" : "off", (k) => { lib.fuzzy = k === "on"; save_json("library_fuzzy", lib.fuzzy); });
  sw("lib_arrange", LIB_ARRANGE, lib.arrange, (k) => { lib.arrange = k; save_json("library_arrange", k); });
  sw("lib_order", LIB_ORDER, lib.order, (k) => { lib.order = k; save_json("library_order", k); }, {}, LIB_ORDER_TIP);
  const here = lib_in_place(items);
  const toggle = (set, key, store) => { if (set.has(key)) set.delete(key); else set.add(key); save_json(store, [...set]); render_library(); };
  // チップ：どの種類があり得るかが分かるよう、0 冊のものも並べる（押せない）。数は、ほかの絞り込みを通った本のうち
  const chip = (set, key, store, label, n) => el("button", {
    type: "button", class: "chip" + (set.has(key) ? " active" : ""), disabled: n === 0 && !set.has(key),
    title: n === 0 ? "今の条件では 0 冊" : "", onclick: () => toggle(set, key, store),
  }, label, el("span", { class: "lib_chip_n" }, String(n)));
  $("lib_kinds").replaceChildren(...LIB_KINDS.map(([k, label]) =>
    chip(lib.kinds, k, "library_kinds", el("span", { class: "lib_kind" }, el("span", { class: `lib_swatch lib_cloth k_${k}` }), label), here.filter((it) => it.kind === k && lib_passes(it, "kind")).length)));
  const owners = [["self", "自分"], ...people.list.filter((p) => p.ok).map((p) => [p.path, p.name])];
  $("lib_owners").replaceChildren(...owners.map(([k, label]) =>
    chip(lib.owners, k, "library_owners", label, here.filter((it) => it.ownerKey === k && lib_passes(it, "owner")).length)));
  $("lib_extras").replaceChildren(...LIB_EXTRAS.map(([k, label, ok]) =>
    chip(lib.extras, k, "library_extras", label, here.filter((it) => ok(it) && lib_passes(it, "extra")).length)),
    // 開けない本は、ふだんは出さない（押すと出す）。数は、今隠している（出せる）冊数
    el("button", {
      type: "button", class: "chip" + (lib.showUnreachable ? " active" : ""),
      title: "他の人の PC の中のファイルなど、ここからは開けない本も出す",
      onclick: () => { lib.showUnreachable = !lib.showUnreachable; save_json("library_show_unreachable", lib.showUnreachable); render_library(); },
    }, "開けないものも表示", el("span", { class: "lib_chip_n" }, String(here.filter((it) => !it.openable && lib_passes(it, "unreachable")).length))));

  const any = lib.kinds.size || lib.owners.size || lib.extras.size;
  $("lib_clear").hidden = !any;
}

function draw_library() {
  const body = $("lib_body");
  // メモや名前を書いている間は描き直さない（書き終わったら描く）
  if (body.contains(document.activeElement) && document.activeElement.matches("input, textarea")) {
    lib.pending = true;
    return;
  }
  lib.pending = false;
  body.style.setProperty("--shelf", `${lib.shelfPx}px`);
  const tokens = lib_tokens($("lib_q").value);
  const items = lib_items();
  let groups = lib_groups(items, tokens).map((g) => ({ ...g, total: g.items.length, hits: g.items.filter((it) => it.match).length }));
  // 当たった本だけを並べるときは、当たり方の強い順（名前 > ファイル名 > …。同じなら並び順のまま）。当たりのない棚は出さない
  if (tokens.length && lib.hitsOnly) {
    groups = groups.filter((g) => g.hits).map((g) => ({ ...g, items: g.items.filter((it) => it.match).sort((a, b) => b.match.score - a.match.score) }));
  }
  const key = JSON.stringify([today_text(), lib.raw, people.raw, tokens, lib.fuzzy, lib.hitsOnly, lib.arrange, lib.order, lib.showUnreachable, [...lib.kinds], [...lib.owners], [...lib.extras], lib.place]);
  if (key === lib.drawn) return;
  lib.drawn = key;
  if (lib.place === "archive" && !lib_in_place(items).length) {
    body.replaceChildren(el("p", { class: "empty_hint" }, "書庫は空です。本を押して出る表紙の「書庫へ」で移せます（ふだんは出さずにしまっておける。消すのは書庫からだけ）。"));
    return;
  }
  if (lib.place === "missing" && !lib_in_place(items).length) {
    body.replaceChildren(el("p", { class: "empty_hint" }, "見つからない本はありません。本を押したときにファイルがなければ、ここに移ります（ここで押して開けたら、本棚に戻ります）。"));
    return;
  }
  if (!items.length) {
    body.replaceChildren(el("p", { class: "empty_hint" }, "まだ本がありません。右上の「登録」の欄に URL かファイルの場所を貼ると登録できます。タスクに関連資料を足しても、ここに登録されます。"));
    return;
  }
  const hint = lib_missing_hint(items, tokens);
  // 1 冊も当たらないとき：棚のまま目立たせるなら、棚は残して（全部薄くなる）知らせだけを上に出す
  const none = tokens.length && !groups.some((g) => g.hits)
    ? el("p", { class: "lib_hint" }, `「${$("lib_q").value.trim()}」に当たる本はありません`) : "";
  if (!groups.length) {
    body.replaceChildren(none || el("p", { class: "empty_hint" }, "絞り込みに合う本がありません"), hint);
    return;
  }
  body.replaceChildren(none, hint, ...draw_shelves(groups, tokens));
}

/// 背表紙・表紙の下のラベル（図書館の本の請求記号のラベルに見立てて、種類を書く）
function lib_label(it) {
  return it.openable ? LIB_KIND[it.kind].tag : "🔒";
}

/// 帯の色のクラス（種類ごと）と、本ごとの明るさの差（紙の色の本が並んでも、のっぺりしないように少しだけ）
function lib_cloth(it) {
  return ` lib_cloth k_${it.kind}`;
}
function lib_tone(it) {
  return `--tone:${Math.abs(hash_text(it.key)) % 9 - 4}%`;
}

/// 本を開く（URL はふだんのブラウザ、ファイルの場所は Windows）
/// 開けたら最後に開いた日時を、見つからなければその印をサーバーが覚えるので、どちらでも読み直す
async function open_book(it) {
  if (!it.openable) {
    toast(`${it.owner}の PC のファイルなので、ここからは開けません`, "error");
    return;
  }
  try {
    await api("POST", "/open_url", { url: it.location, book: true });
  } catch {
    // 開けなかったことは api が知らせる
  }
  await refresh_library();
  const missing = lib.missing[it.location];
  if (it.archived || Boolean(it.missing_at) === Boolean(missing)) return;
  if (missing) toast("ファイルが見つかりません。「見つからない本」へ移しました", "error");
  else toast("開けたので、本棚へ戻しました");
}

/// つながっているタスクを開く（一覧タブで選ぶ）
function open_book_task(t) {
  switch_tab("list");
  if (t.peer) {
    const task = peer_ctx(t.peer)?.byId.get(t.id);
    if (task) select_peer(task);
  } else {
    select(t.id);
  }
}

function lib_task_links(it) {
  let from = 0; // 探すときは、名前を空白でつないだ文字にしている（lib_field_text）
  return it.tasks.flatMap((t, i) => {
    const marks = lib_field_marks(it, "tasks", from);
    from += t.title.length + 1;
    return [i ? "、" : "", el("a", { href: "#", class: "lib_task", onclick: (ev) => { ev.preventDefault(); ev.stopPropagation(); open_book_task(t); } }, lib_highlight(t.title, marks))];
  });
}

/// 置き場を動かすボタン：本棚の本は「書庫へ」、書庫の本は「本棚へ戻す」と「消す」。他の人の本にはない
function lib_actions(it, before = () => {}) {
  if (!it.own) return [];
  const button = (label, cls, title, fn) => el("button", {
    type: "button", class: "small_button" + cls, title, onclick: (ev) => { ev.stopPropagation(); before(); fn(); },
  }, label);
  if (!it.archived) return [button("書庫へ", "", "書庫へしまう（ふだんは出さない。書庫からいつでも戻せる）", () => archive_book(it, true))];
  return [
    button("本棚へ戻す", "", "本棚に戻す", () => archive_book(it, false)),
    button("消す", " danger", "図書館から消す（Ctrl+Z で戻せる。タスクの関連資料には影響しない）", () => delete_book(it)),
  ];
}

// 本棚の表示：まとまりごとの棚に背表紙を並べる。検索中は当たった本だけを並べる（切ると、棚の並びのまま、当たらなかった本を薄くする）
/// 背表紙の高さ：名前が収まる高さ（棚の高さまで）。短い名前は少しずつ高さを変えて、本棚らしく見せる。
/// 棚の高さ（--shelf）は引っ張っている間も変わるので、高さは CSS の min・max で決める（描き直さずに追いつく）
function lib_spine_style(it, why) {
  const text = lib_shown_title(it);
  // 縦書きの 1 文字の高さ（12.5px の字。英数字は全角の 6 割ほど）
  const len = [...text].reduce((n, ch) => n + (/[\x20-\x7e]/.test(ch) ? 0.62 : 1), 0);
  const need = Math.ceil(len * 13.2) + 20 + 38 + 6 + why * 18; // 上の余白・下のラベル・ゆとり・見つけた場所の札
  return `--why:${why}; --need:${need}px; --jit:${Math.abs(hash_text(it.key)) % 36}px`;
}

/// 登録順・最近見た順の区切り。近いほど細かく：今日・昨日・今週・先週（週は日曜から）、その前は月ごと
function lib_when(at, none) {
  if (!at) return none;
  const day = at.slice(0, 10), today = today_text(), week = sunday_of(today);
  if (day >= today) return "今日";
  if (day === add_days(today, -1)) return "昨日";
  if (day >= week) return "今週";
  if (day >= add_days(week, -7)) return "先週";
  const month = `${Number(day.slice(5, 7))}月`;
  return day.slice(0, 4) === today.slice(0, 4) ? month : `${day.slice(0, 4)}年${month}`;
}

/// 登録順・最近見た順の区間 [{ label, items }]。名前順と、見つけた本を当たり方の順に並べているときは分けない（label なしの 1 つ）
function lib_periods(items, tokens) {
  if (lib.order === "name" || (tokens.length && lib.hitsOnly)) return [{ label: null, items }];
  const out = [];
  for (const it of items) {
    const label = lib.order === "opened" ? lib_when(it.opened_at, "まだ開いていない") : lib_when(it.created_at, "登録日が不明");
    if (out[out.length - 1]?.label !== label) out.push({ label, items: [] });
    out[out.length - 1].items.push(it);
  }
  return out;
}

/// "2026-12-26T00:09:47+09:00" → "2026/12/26 00:09"
function lib_time(at) {
  return `${at.slice(0, 10).replaceAll("-", "/")} ${at.slice(11, 16)}`;
}

function draw_spine(it, tokens, pop) {
  const elsewhere = lib_found_elsewhere(it);
  const why = [...new Set(elsewhere.map((h) => LIB_WHY[h.f]))];
  return el("div", {
    class: "lib_spine" + lib_cloth(it) + (it.openable ? "" : " unreachable") + (pop && it.match ? " hit" : ""),
    style: `${lib_tone(it)}; ${lib_spine_style(it, why.length)}`,
    title: `${it.title}\n${it.location}${it.own ? "" : `\n${it.owner}の本`}${elsewhere.map((h) => `\n「${h.text.slice(h.s, h.e)}」が${LIB_WHY[h.f]}に入っています`).join("")}`,
    onclick: (ev) => show_book_cover(it, ev.currentTarget),
  }, why.length ? el("span", { class: "lib_spine_why" }, ...why.map((w) => el("span", {}, w))) : "",
  el("span", { class: "lib_spine_title" }, lib_mid(lib_shown_title(it), lib_title_marks(it, tokens))),
  el("span", { class: "lib_spine_label" }, lib_label(it)));
}

/// 1 つの区間の本。区間なら、最初に仕切り板、上に横書きの見出しと、区間の終わりまでの線を付ける。
/// 見出しの幅に入る冊数までを板とひとまとまりにして、見出しが棚からはみ出したり、板だけが段の終わりに残ったりしないようにする
function draw_period({ label, items }, tokens, pop) {
  const spines = items.map((it) => draw_spine(it, tokens, pop));
  if (label === null) return spines.map((sp) => el("div", { class: "lib_slot" }, sp));
  const text = `${label}（${items.length}）`;
  const width = 16 + [...text].reduce((n, ch) => n + (/[0-9]/.test(ch) ? 7.5 : 12.5), 0);
  const k = Math.ceil(width / 36); // 背表紙 1 冊の幅（34px）と隙間
  return [
    el("div", { class: "lib_slot lib_period", style: `min-width:${Math.ceil(width)}px` },
      el("span", { class: "lib_period_label" }, text), el("div", { class: "lib_divider" }), ...spines.slice(0, k)),
    ...spines.slice(k).map((sp) => el("div", { class: "lib_slot" }, sp)),
  ];
}

function draw_shelves(groups, tokens) {
  const pop = tokens.length && !lib.hitsOnly; // 棚の並びのまま、当たらなかった本を薄くする
  return groups.map((g) => {
    const periods = lib_periods(g.items, tokens);
    return el("div", { class: "lib_group" },
      el("h3", { class: "section_title" }, g.title, el("span", { class: "count" }, tokens.length ? `（${g.total} 冊のうち ${g.hits} 冊）` : `（${g.total}）`)),
      el("div", { class: "lib_shelf" + (pop ? " searching" : "") + (periods[0].label !== null ? " dated" : "") },
        ...periods.flatMap((p) => draw_period(p, tokens, pop)),
        el("div", { class: "lib_shelf_grip top", title: "上下に引っ張ると棚の高さが変わる（全部の棚）", onpointerdown: (ev) => drag_shelf(ev, -1) }),
        el("div", { class: "lib_shelf_grip bottom", title: "上下に引っ張ると棚の高さが変わる（全部の棚）", onpointerdown: (ev) => drag_shelf(ev, 1) })));
  });
}

/// 棚の上の縁（dir = -1：上へ引くと高くなる）か下の板（dir = 1：下へ引くと高くなる）を引っ張って、棚の高さを変える。
/// 棚が何段にも折り返しているときは、引いた分を段の数で割って、つかんだところが指についてくるようにする
function drag_shelf(ev, dir) {
  if (ev.button !== 0) return;
  ev.preventDefault();
  const grip = ev.currentTarget;
  const shelf = grip.parentElement;
  const rows = Math.max(1, new Set([...shelf.querySelectorAll(".lib_slot")].map((s) => s.offsetTop)).size);
  const startY = ev.clientY;
  const start = lib.shelfPx;
  grip.setPointerCapture(ev.pointerId);
  document.body.classList.add("lib_resizing");
  const move = (e) => {
    const h = Math.round(start + dir * (e.clientY - startY) / rows);
    lib.shelfPx = Math.min(LIB_SHELF_MAX, Math.max(LIB_SHELF_MIN, h));
    $("lib_body").style.setProperty("--shelf", `${lib.shelfPx}px`);
  };
  const end = () => {
    grip.removeEventListener("pointermove", move);
    grip.removeEventListener("pointerup", end);
    grip.removeEventListener("pointercancel", end);
    document.body.classList.remove("lib_resizing");
    save_json("library_shelf_px", lib.shelfPx);
  };
  grip.addEventListener("pointermove", move);
  grip.addEventListener("pointerup", end);
  grip.addEventListener("pointercancel", end);
}

function hash_text(s) {
  let h = 0;
  for (const ch of s) h = (Math.imul(h, 31) + ch.codePointAt(0)) | 0;
  return h;
}

// 本棚で本を押したとき：棚から抜き出して表紙を見せる。表紙を押すと開く。メモは自分の本だけ書ける
/// 開いている表紙を閉じる（開いていなければ何もしない）
let closeCover = () => {};

function show_book_cover(it, spine) {
  closeCover();
  // Esc はどこにフォーカスがあっても効くように、画面全体で受ける（閉じたら外す）
  const onKey = (ev) => {
    if (ev.key !== "Escape" || ev.isComposing) return;
    ev.preventDefault();
    ev.stopPropagation();
    close();
  };
  const close = () => {
    back.remove();
    document.removeEventListener("keydown", onKey, true);
    closeCover = () => {};
  };
  closeCover = close;
  const memo = it.own
    ? el("textarea", { class: "lib_cover_memo" + (lib_field_marks(it, "memo").length ? " found" : ""), rows: 4, placeholder: "メモ（この本について）", onchange: (ev) => save_book(it, { memo: ev.target.value }) }, it.memo)
    : it.memo ? el("pre", { class: "lib_cover_memo_text" }, lib_highlight(it.memo, lib_field_marks(it, "memo"))) : "";
  const copy = (what, text) => el("button", {
    type: "button", class: "small_button lib_copy", title: `${what}をコピー`,
    onclick: () => navigator.clipboard.writeText(text()).then(() => toast(`${what}をコピーしました`), () => toast("コピーできませんでした", "error")),
  }, "コピー");
  const where = is_local_path(it.location) ? "フルパス" : "URL";
  const cover = el("div", { class: "lib_cover" },
    el("button", {
      type: "button", style: lib_tone(it), class: "lib_cover_face" + lib_cloth(it) + (it.openable ? "" : " unreachable"),
      title: it.openable ? "押すと開く" : `${it.owner}の PC のファイルなので開けません`,
      onclick: () => { open_book(it); if (it.openable) close(); },
    },
      el("span", { class: "lib_cover_title" }, lib_highlight(lib_shown_title(it), lib_title_marks(it, lib_tokens($("lib_q").value)))),
      el("span", { class: "lib_cover_foot" },
        el("span", { class: "lib_cover_open" }, it.openable ? "押すと開く" : "開けません"),
        el("span", { class: "lib_cover_label" }, lib_label(it)))),
    el("div", { class: "lib_cover_info" },
      el("div", { class: "lib_cover_row" },
        it.own
          ? el("input", {
            type: "text", class: "lib_cover_name", value: it.title, title: "名前（空にするとファイル名・アドレスに戻る）",
            onchange: async (ev) => {
              const book = await save_book(it, { title: ev.target.value });
              ev.target.value = book.title;
              cover.querySelector(".lib_cover_title").textContent = lib_shown_title({ ...it, title: book.title });
            },
            onkeydown: (ev) => { if (ev.key === "Enter" && !ev.isComposing) ev.target.blur(); },
          })
          : el("div", { class: "lib_cover_name_text" }, it.title),
        copy("名前", () => cover.querySelector(".lib_cover_name")?.value ?? it.title)),
      el("div", { class: "lib_cover_row" },
        el("div", { class: "lib_cover_place" }, lib_highlight(it.shownLocation, lib_place_marks(it))),
        copy(where, () => it.location)),
      el("div", {}, `${LIB_KIND[it.kind].label} ・ `, lib_highlight(it.owner, lib_field_marks(it, "owner")), "の本"),
      it.missing_at ? el("div", { class: "lib_cover_missing" }, `見つかりませんでした（${lib_time(it.missing_at)}）。移動したか、名前が変わったか、消されたかもしれません。`) : "",
      el("div", { class: "lib_cover_opened" }, it.opened_at ? `最後に開いた日：${lib_time(it.opened_at)}` : "まだ開いていません"),
      it.own ? "" : el("div", { class: "lib_cover_note" },
        el("strong", {}, "編集できません（読み取り専用）"),
        el("div", {}, `${it.owner}のデータベースを読み込んで見せている本です。相手のデータを書き換えないよう、名前・メモの変更や書庫へ移すことはできません。`),
        it.openable ? "" : el("div", {}, `場所が${it.owner}の PC の中（${it.location.slice(0, 3)}…）なので、ここからは開けません。`)),
      it.tasks.length ? el("div", {}, "タスク：", ...lib_task_links(it)) : "",
      memo,
      el("div", { class: "lib_cover_buttons" },
        ...lib_actions(it, close),
        el("button", { type: "button", class: "small_button", onclick: close }, "閉じる"))));
  const back = el("div", { class: "lib_cover_back", onclick: (ev) => { if (ev.target === back) close(); } }, cover);
  document.addEventListener("keydown", onKey, true);
  document.body.append(back);
  // 背表紙の位置から、表紙をこちらに向けて真ん中へ
  const r = spine.getBoundingClientRect();
  const c = cover.getBoundingClientRect();
  cover.animate([
    { transform: `translate(${r.left - c.left}px, ${r.top - c.top}px) scale(${r.width / c.width}, ${r.height / c.height}) rotateY(75deg)`, opacity: 0.6 },
    { transform: "none", opacity: 1 },
  ], { duration: 420, easing: "cubic-bezier(.2,.8,.2,1)" });
  cover.querySelector(".lib_cover_face").focus();
}

// ---------- 登録・変える・外す ----------

async function add_book(text) {
  const location = text.trim().replace(/^"(.*)"$/, "$1");
  if (!location) return;
  const r = await api("POST", "/books", { location });
  if (!r.added && r.book.archived_at) {
    // 書庫にある本を足そうとしたら、本棚に戻す
    await api("PATCH", `/books/${r.book.id}`, { archived: false });
    toast(`「${r.book.title}」は書庫にあったので、本棚へ戻しました`);
  } else {
    toast(r.added ? `「${r.book.title}」を登録しました` : `「${r.book.title}」はもう登録してあります`);
  }
  lib.place = lib.missing[r.book.location] ? "missing" : "open";
  await refresh_library();
}

async function save_book(it, patch) {
  const book = await api("PATCH", `/books/${it.id}`, patch);
  await refresh_library();
  return book;
}

async function archive_book(it, archived) {
  await save_book(it, { archived });
  toast(archived ? `「${it.title}」を書庫へしまいました（上の「書庫」で見られます）` : `「${it.title}」を本棚へ戻しました`);
}

async function delete_book(it) {
  await api("DELETE", `/books/${it.id}`);
  toast(`「${it.title}」を消しました（Ctrl+Z で戻せます）`);
  await refresh_library();
}

async function refresh_library() {
  set_library(await api("GET", "/library"));
  lib.drawn = "";
  draw_library_bar();
  draw_library();
}

/// 図書館の検索欄に移る（図書館タブで / を押したとき）
function focus_library_search() {
  $("lib_q").focus();
  $("lib_q").select();
}

function setup_library() {
  const q = $("lib_q");
  q.addEventListener("input", () => draw_library());
  q.addEventListener("keydown", (ev) => {
    if (ev.isComposing) return;
    if (ev.key === "Enter") {
      // 探しているときは、当たった先頭の本の表紙を出す
      ev.preventDefault();
      if (lib_tokens(q.value).length) document.querySelector(lib.hitsOnly ? ".lib_spine" : ".lib_spine.hit")?.click();
    } else if (ev.key === "Escape" && q.value) {
      ev.preventDefault();
      q.value = "";
      draw_library();
    }
  });
  const add = $("lib_add");
  const submit = async () => {
    const v = add.value;
    if (!v.trim()) {
      add.focus();
      return;
    }
    add.disabled = true;
    try {
      await add_book(v);
      add.value = "";
    } catch {
      // エラーは api() が知らせる
    } finally {
      add.disabled = false;
      add.focus();
    }
  };
  add.addEventListener("keydown", (ev) => {
    if (ev.key !== "Enter" || ev.isComposing) return;
    ev.preventDefault();
    submit();
  });
  $("lib_add_button").addEventListener("click", submit);
  $("lib_clear").addEventListener("click", () => {
    for (const [set, store] of [[lib.kinds, "library_kinds"], [lib.owners, "library_owners"], [lib.extras, "library_extras"]]) {
      set.clear();
      save_json(store, []);
    }
    render_library();
  });
  $("lib_body").addEventListener("focusout", () => setTimeout(() => { if (lib.pending) draw_library(); }));
}
