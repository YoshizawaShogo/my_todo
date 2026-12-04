"use strict";
// 線表に表示する人。自分の表のほかに、他の人のデータベースを読むだけで並べる。
// 相手のファイルはサーバーがメモリに読み込んで判定まで済ませ、画面は表示するだけ（操作はできない）。
// 相手の「その他」は線表には出さず、一覧タブにだけ出す（線表に載せていない Q&A なども横断して拾えるように）。

const PEOPLE_POLL_MS = 30 * 1000; // 相手のファイルが変わったかを確かめる間隔（変わっていなければサーバーは読み直さない）

const people = {
  list: [], // [{name, path, ok, error?, saved_at?, board?}]
  // 表示するか（このブラウザに保存）。peers は場所ごと。新しく足した人は表示する
  shown: { self: true, external: true, peers: {}, ...load_json("gantt_people", {}) },
  collapsed: new Set(), // 畳んだ行（"場所#id"。人の見出しは "場所#"）
  timer: null,
  loading: false,
  dragPath: null, // 線表で並べ替えのためにつかんでいる人（場所）
  raw: "", // 前回の応答（変わっていなければ描き直さない）
  loaded: false, // 一度でも読み込んだか（読む前に、他の人のタグでの絞り込みを外してしまわないように）
  ctx: new Map(), // 場所 → { name, byId, pinfo, kids, deps }（読めた人だけ）
};

function peer_ctx(path) {
  return people.ctx.get(path);
}

function peer_key(sel) {
  return `${sel.path}#${sel.id}`;
}

/// 他の人のタスクを選ぶ（自分のタスクの選択は外す。番号が重なるので同時には選ばない）
function select_peer(t) {
  if (state.selectedDep) clear_dep_selection();
  state.selected = new Set();
  state.selectedId = null;
  state.anchorId = null;
  state.peerSel = { path: t.peer, id: t.id };
  apply_selection_classes();
  render_detail();
}

function peer_selected(t) {
  return Boolean(state.peerSel && state.peerSel.path === t.peer && state.peerSel.id === t.id);
}

function selected_peer_task() {
  const s = state.peerSel;
  if (!s) return null;
  const p = people.list.find((x) => x.path === s.path);
  return p && p.ok && peer_shown(p) ? peer_ctx(s.path)?.byId.get(s.id) ?? null : null;
}

/// 一覧タブの表に並べる他の人のタスク（表示している人だけ。相手の担当が他の人のものは出さない）
function shown_peer_tasks() {
  return people.list.filter((p) => p.ok && peer_shown(p)).flatMap((p) => p.board.tasks.filter((t) => t.kind !== "external"));
}

function peer_name(path) {
  return people.list.find((p) => p.path === path)?.name ?? "";
}

function save_people_shown() {
  save_json("gantt_people", people.shown);
}

function peer_shown(p) {
  return people.shown.peers[p.path] !== false;
}

/// 自分の表の行を隠すか（「自分」「他の人の担当」のチェックを外したとき）
function people_hides(t) {
  return t.kind === "external" ? !people.shown.external : !people.shown.self;
}

function setup_people() {
  const panel = $("people_panel");
  $("people_button").addEventListener("click", (ev) => {
    ev.stopPropagation();
    panel.hidden = !panel.hidden;
    if (!panel.hidden) render_people_panel();
  });
  panel.addEventListener("click", (ev) => ev.stopPropagation());
  document.addEventListener("click", () => { panel.hidden = true; });
  load_peers();
  people.timer = setInterval(() => {
    if (document.visibilityState === "visible" && people.list.length) load_peers();
  }, PEOPLE_POLL_MS);
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible" && people.list.length) load_peers();
  });
}

/// 他の人のファイルを読み直す（変わっていないものはサーバーが前の結果を返す）
async function load_peers() {
  if (people.loading) return;
  people.loading = true;
  try {
    const r = await api("GET", `/peers?today=${today_text()}`);
    const raw = JSON.stringify(r.peers);
    if (raw !== people.raw) {
      people.raw = raw;
      people.list = r.peers;
      // 他の人のタスクには peer（相手のファイルの場所）を付け、自分のタスクと取り違えないようにする
      people.ctx = new Map();
      for (const p of people.list) {
        if (!p.ok) continue;
        p.board.tasks = p.board.tasks.map((t) => ({ ...t, peer: p.path }));
        people.ctx.set(p.path, {
          name: p.name,
          byId: new Map(p.board.tasks.map((t) => [t.id, t])),
          pinfo: new Map(p.board.info.map((i) => [i.id, i])),
          kids: peer_tree(p.board),
          deps: p.board.dependencies,
        });
      }
      people.loaded = true;
      prune_tag_filters();
      render_people_button();
      render_peer_errors();
      if (!$("people_panel").hidden) render_people_panel();
      // 他の人のタスクとのつながり（自分のメモ）の状態は /board が読んだ結果から決めるので、読み直す
      await reload();
    }
  } catch {
    // エラーは api() が知らせる
  } finally {
    people.loading = false;
  }
}

/// 表示している人を短く言う（「自分＋2 人」）。「他の人の担当」は自分の表の一部なので数に入れない
function shown_people_label() {
  const others = people.list.filter(peer_shown).length;
  const parts = [people.shown.self ? "自分" : "", others ? `${people.shown.self ? "＋" : ""}${others} 人` : ""].join("");
  return parts || "なし";
}

function render_people_button() {
  $("people_button").textContent = `表示する人：${shown_people_label()} ▾`;
  $("people_button").title = "線表に表示する人を選ぶ・他の人のファイルを足す\n" +
    [people.shown.self && "自分", people.shown.external && "他の人の担当（自分の表に書いたもの）", ...people.list.filter(peer_shown).map((p) => p.name)].filter(Boolean).join("・");
}

/// 読めなかった人のファイルを、画面の上に赤い帯で出す（表示している人だけ）
function render_peer_errors() {
  const bad = people.list.filter((p) => !p.ok && peer_shown(p));
  $("peer_errors").hidden = !bad.length;
  $("peer_errors").replaceChildren(...bad.map((p) =>
    el("div", { class: "peer_error", title: p.path }, `${p.name} のファイルを読めません：${p.error}`)));
}

async function save_peers(list) {
  try {
    await api("PUT", "/peers", list.map((p) => ({ name: p.name, path: p.path })));
  } catch {
    // 断られたら（名前が重なったなど）、入れた名前を元に戻して見せる。足そうとした場所・名前の欄は残す
    const keep = [...document.querySelectorAll("#people_panel .people_add input")].map((x) => x.value);
    render_people_panel();
    document.querySelectorAll("#people_panel .people_add input").forEach((x, i) => { x.value = keep[i] ?? ""; });
    return false;
  }
  await load_peers();
  render_people_panel();
  return true;
}

/// 他の人の並び（線表で自分の下に並ぶ順）を変える。from 番目の人を、to 番目の位置に移す
function move_peer(from, to) {
  if (from === to || from < 0 || to < 0 || from >= people.list.length || to >= people.list.length) return;
  const list = [...people.list];
  const [p] = list.splice(from, 1);
  list.splice(to, 0, p);
  save_peers(list);
}

function render_people_panel() {
  const check = (checked, onchange) => el("input", { type: "checkbox", checked, onchange });
  const set = (fn) => (ev) => { fn(ev.target.checked); set_people_changed(); };
  const rows = [
    el("label", { class: "people_row" }, check(people.shown.self, set((v) => { people.shown.self = v; })), "自分"),
    el("label", { class: "people_row", title: "自分の表で「担当：他の人」にしたタスク" },
      check(people.shown.external, set((v) => { people.shown.external = v; })), "他の人の担当（自分の表に書いたもの）"),
  ];
  people.list.forEach((p, i) => {
    const name = el("input", {
      type: "text",
      class: "people_name",
      value: p.name,
      title: "表示する名前（変えたら Enter）",
      onchange: (ev) => save_peers(people.list.map((q) => q === p ? { ...q, name: ev.target.value } : q)),
    });
    rows.push(el("div", { class: "people_row" },
      check(peer_shown(p), set((v) => { people.shown.peers[p.path] = v; })),
      name,
      el("span", { class: "people_state" + (p.ok ? "" : " bad"), title: p.path },
        p.ok ? (p.saved_at ? `${fmt(p.saved_at)} 保存` : "") : "読めません"),
      // 並び替え：線表の見出し（名前）をドラッグしても入れ替えられる
      el("button", { type: "button", class: "icon_button", title: "上へ（線表で上に並べる）", disabled: i === 0, onclick: () => move_peer(i, i - 1) }, "▲"),
      el("button", { type: "button", class: "icon_button", title: "下へ（線表で下に並べる）", disabled: i === people.list.length - 1, onclick: () => move_peer(i, i + 1) }, "▼"),
      el("button", {
        type: "button",
        class: "icon_button",
        title: "一覧から外す（相手のファイルには何もしません）",
        onclick: () => {
          if (!confirm(`${p.name} を一覧から外しますか？（相手のファイルには何もしません）`)) return;
          delete people.shown.peers[p.path];
          save_people_shown();
          save_peers(people.list.filter((q) => q !== p));
        },
      }, "×")));
  });
  const pathInput = el("input", { type: "text", class: "people_path", placeholder: "相手のファイルの場所（例 \\\\server\\share\\tanaka\\my_todo.db）" });
  const nameInput = el("input", { type: "text", class: "people_name", placeholder: "名前（空ならファイル名）" });
  const add = async () => {
    const path = pathInput.value.trim();
    if (!path) return;
    if (await save_peers([...people.list, { name: nameInput.value.trim(), path }])) toast("追加しました");
  };
  pathInput.addEventListener("keydown", (ev) => { if (ev.key === "Enter" && !ev.isComposing) add(); });
  nameInput.addEventListener("keydown", (ev) => { if (ev.key === "Enter" && !ev.isComposing) add(); });
  $("people_panel").replaceChildren(
    el("div", { class: "load_panel_title" }, "線表に表示する人"),
    ...rows,
    el("div", { class: "people_add_title" }, "他の人のファイルを足す（読むだけ）"),
    el("div", { class: "people_add" },
      pathInput,
      ...(dbs.info?.can_pick ? [el("button", {
        type: "button",
        class: "small_button",
        title: "ファイルを開く画面で選ぶ",
        onclick: async () => {
          toast("ファイルを選ぶ画面を開きました（見当たらなければタスクバーを確認してください）");
          const r = await api("POST", "/databases/pick");
          if (r.path) pathInput.value = r.path;
        },
      }, "📂 選ぶ…")] : []),
      nameInput,
      el("button", { type: "button", class: "small_button primary", onclick: add }, "追加")),
    el("div", { class: "people_foot" },
      el("button", { type: "button", class: "small_button", onclick: () => load_peers().then(() => toast("読み直しました")) }, "今すぐ読み直す"),
      el("span", { class: "load_hint" }, "相手が保存すると 30 秒ほどで自動で読み直します。相手の「その他」は線表には出さず、一覧タブにだけ出します")));
}

// ---------- 他の人のタスクとのつながり（自分のメモ） ----------
// 自分のデータベースにだけ入れる。相手のファイルは変わらず、相手の画面にも出ない。状態（見つかるか・順番が逆か）はサーバーが決める
const PEER_LINK_STATE_NOTE = {
  missing: "見つかりません（相手が消した・作り直した）",
  unreadable: "相手のファイルを読めていません",
  not_listed: "「表示する人」から外した人のタスクです",
};

function all_peer_links() {
  return state.board.peer_links || [];
}

/// 自分のタスクについたつながり。ownSide が "post" なら相手が先（先に終わらせるタスク）、"pre" なら相手が後
function own_peer_links(ownId, ownSide) {
  return all_peer_links().filter((l) => l.own_id === ownId && l.own_side === ownSide);
}

function peer_task_links(path, id) {
  return all_peer_links().filter((l) => l.peer_path === path && l.peer_task_id === id);
}

/// 「要確認」の「順番が逆」に出すもの（表示していない人の分も、自分の予定に響くので出す）
function broken_peer_links() {
  return all_peer_links().filter((l) => l.state === "ok" && l.broken);
}

function peer_link_task(l) {
  return l.state === "ok" ? peer_ctx(l.peer_path)?.byId.get(l.peer_task_id) ?? null : null;
}

function peer_link_broken_note(l) {
  const d = peer_ctx(l.peer_path)?.pinfo.get(l.peer_task_id)?.dep_dates;
  const who = `${peer_name(l.peer_path)}「${l.peer_title}」`;
  return l.own_side === "post"
    ? `${who}が ${d?.end ? short_date(d.end) : "?"} まで`
    : `後に${who}が ${d?.start ? short_date(d.start) : "?"} から`;
}

/// 自分のタスクの詳細に並べる 1 件（相手の名前つき。押すと相手のタスクを出す・× で外す）
function peer_link_item(l) {
  const other = peer_link_task(l);
  const name = peer_name(l.peer_path) || "（外した人）";
  const label = `${name}：${l.peer_title}` + (l.broken ? "（順番が逆）" : "");
  return el("li", { class: (l.broken ? "broken " : "") + "peer_link", title: "他の人のタスクとのつながり（自分のメモ。相手のファイルは変わらない）" },
    other
      ? el("a", { href: "#", class: "link_title", title: "クリックでそのタスクを選ぶ", onclick: (ev) => { ev.preventDefault(); select_peer(other); } }, label)
      : el("span", { class: "link_title muted" }, label),
    PEER_LINK_STATE_NOTE[l.state] ? el("span", { class: "peer_link_state" }, PEER_LINK_STATE_NOTE[l.state]) : "",
    el("button", { type: "button", class: "icon_button danger", title: "このつながりを外す（自分のメモから消すだけ）", onclick: () => remove_peer_dependency(l) }, "×"));
}

/// 詳細の入力欄の候補に出す他の人のタスク（表示している人の、未完了で相手が自分でやるもの）
function peer_dep_candidates() {
  return shown_peer_tasks().filter((t) => t.status !== "done");
}

function peer_option_label(t) {
  const ctx = peer_ctx(t.peer);
  const path = [];
  for (let cur = t.parent_id === null ? null : ctx?.byId.get(t.parent_id); cur; cur = cur.parent_id === null ? null : ctx.byId.get(cur.parent_id)) path.unshift(cur.title);
  return `［${ctx?.name ?? ""}］` + [...path, t.title].join(" › ");
}

/// 線表に、自分のタスクと他の人のタスクのつながりの矢印を描く（見つかったもので、両方の行が出ているときだけ）
function draw_peer_link_arrows(layer, rowsEl, ctx) {
  const ownY = new Map(), peerY = new Map();
  let half = 15;
  for (const r of rowsEl.querySelectorAll(".gantt_row[data-task_id]")) { ownY.set(Number(r.dataset.task_id), r.offsetTop + r.offsetHeight / 2); half = r.offsetHeight / 2; }
  for (const r of rowsEl.querySelectorAll(".gantt_row[data-peer_key]")) peerY.set(r.dataset.peer_key, r.offsetTop + r.offsetHeight / 2);
  for (const l of all_peer_links()) {
    if (l.state !== "ok") continue;
    const own = state.byId.get(l.own_id);
    const pc = peer_ctx(l.peer_path);
    const yo = ownY.get(l.own_id), yp = peerY.get(`${l.peer_path}#${l.peer_task_id}`);
    if (!own || !pc || yo === undefined || yp === undefined) continue;
    const od = info(own).dep_dates, pd = pc.pinfo.get(l.peer_task_id)?.dep_dates;
    const [a, b, y1, y2] = l.own_side === "pre" ? [od, pd, yo, yp] : [pd, od, yp, yo];
    if (!a?.end || !b?.start) continue;
    const x1 = ctx.x_of(a.end) + GANTT_DAY_W;
    const x2 = ctx.x_of(b.start);
    const back = x2 - ARROW_LEN < x1 - Math.max(12, GANTT_DAY_W);
    const cls = l.broken ? " broken" : "";
    const group = svg("g", { class: "dep peer_link_dep" + cls });
    group.append(
      svg("path", { d: curve_path(x1, y1, x2 - ARROW_LEN, y2, back, half), class: "dep_line" + cls }),
      arrow_head(x2, y2, "dep_head" + cls));
    const title = svg("title");
    const [preT, postT] = l.own_side === "pre" ? [own.title, `${pc.name}「${l.peer_title}」`] : [`${pc.name}「${l.peer_title}」`, own.title];
    title.textContent = `「${preT}」が終わってから「${postT}」（自分のメモ）` + (l.broken ? "\n順番が逆です" : "") + "\nクリックで自分のタスクを右に出す（そこで外せる）";
    group.append(title);
    group.addEventListener("pointerdown", (ev) => ev.stopPropagation());
    group.addEventListener("click", (ev) => { ev.stopPropagation(); select(own.id); });
    layer.append(group);
  }
}

// ---------- 線表に他の人の行を足す ----------
/// 相手の木（親の id → 子の並び）。最上位は "root"（線表）と "inbox"（その他）に分ける
function peer_tree(board) {
  const kids = new Map();
  const ids = new Set(board.tasks.map((t) => t.id));
  for (const t of board.tasks) {
    const key = t.parent_id !== null && ids.has(t.parent_id) ? t.parent_id : t.is_inbox ? "inbox" : "root";
    if (!kids.has(key)) kids.set(key, []);
    kids.get(key).push(t);
  }
  for (const list of kids.values()) list.sort((a, b) => a.sort_order - b.sort_order || a.id - b.id);
  return kids;
}

/// 線表の絞り込み（キーワード・タグ・完了を隠す）を相手の行にも当てる。他の人の担当は相手の分ではないので出さない
function peer_visible_set(board, kids) {
  const byId = new Map(board.tasks.map((t) => [t.id, t]));
  const f = gantt.filter;
  const words = f.text.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const tags_of = (t) => {
    const out = [];
    for (let x = t; x; x = x.parent_id === null ? null : byId.get(x.parent_id)) out.push(...x.tags);
    return out;
  };
  const matches = (t) => {
    if (t.kind === "external") return false;
    if (f.hideDone && t.status === "done") return false;
    if (f.categories?.length && !f.categories.includes(t.category)) return false;
    if (f.tags.length && !f.tags.some((n) => tags_of(t).some((x) => same_tag(x, n)))) return false;
    if (words.length) {
      const hay = [t.title, t.note, t.next_action, ...t.tags].filter(Boolean).join("\n").toLowerCase();
      if (!words.every((w) => hay.includes(w))) return false;
    }
    return true;
  };
  const shown = new Set();
  const walk = (t) => {
    let child = false;
    for (const c of kids.get(t.id) || []) child = walk(c) || child;
    const show = matches(t) || child;
    if (show) shown.add(t.id);
    return show;
  };
  (kids.get("root") || []).forEach(walk);
  return shown;
}

/// 他の人の行を足し、矢印を引くための情報（人ごとの判定と依存関係）を返す
function append_peer_rows(rowsEl, ctx) {
  const drawn = [];
  for (const p of people.list) {
    if (!p.ok || !peer_shown(p)) continue;
    const board = p.board;
    const pinfo = new Map(board.info.map((i) => [i.id, i]));
    const kids = peer_tree(board);
    const shown = peer_visible_set(board, kids);
    drawn.push({ path: p.path, pinfo, deps: board.dependencies, byId: new Map(board.tasks.map((t) => [t.id, t])) });
    const headKey = `${p.path}#`;
    const closed = people.collapsed.has(headKey);
    const header = el("div", { class: "gantt_row peer_header" },
      el("div", { class: "gantt_name" },
        el("span", { class: "twisty", onclick: () => { toggle_in_set(people.collapsed, headKey); render_gantt(); } }, closed ? "▸" : "▾"),
        el("span", { class: "peer_name", title: "ドラッグしてほかの人の見出しに落とすと、並びを入れ替える" }, p.name),
        el("span", { class: "peer_saved", title: p.path }, `読むだけ${p.saved_at ? `・${fmt(p.saved_at)} 保存` : ""}`)),
      el("div", { class: "gantt_track", style: `width:${ctx.width}px` }));
    attach_peer_reorder(header, p.path);
    rowsEl.append(header);
    if (closed) continue;
    const walk = (t, depth) => {
      if (!shown.has(t.id)) return;
      const children = (kids.get(t.id) || []).filter((c) => shown.has(c.id));
      const key = `${p.path}#${t.id}`;
      rowsEl.append(peer_row(t, depth, children.length > 0, key, pinfo, kids, shown, ctx));
      if (!people.collapsed.has(key)) children.forEach((c) => walk(c, depth + 1));
    };
    (kids.get("root") || []).forEach((t) => walk(t, 0));
    if (!shown.size) {
      rowsEl.append(el("div", { class: "gantt_row peer_row" },
        el("div", { class: "gantt_name" }, el("span", { class: "empty_hint" }, (kids.get("root") || []).length ? "条件に合うタスクはありません" : "線表のタスクはありません")),
        el("div", { class: "gantt_track", style: `width:${ctx.width}px` })));
    }
  }
  return drawn;
}

/// 人の見出しの名前をつかんでドラッグし、ほかの人の見出しの上半分・下半分に落とすと、その前・後ろへ並びを移す
function attach_peer_reorder(header, path) {
  const handle = header.querySelector(".peer_name");
  handle.draggable = true;
  handle.addEventListener("dragstart", (ev) => {
    people.dragPath = path;
    ev.dataTransfer.effectAllowed = "move";
    ev.dataTransfer.setData("text/plain", path);
  });
  handle.addEventListener("dragend", () => {
    people.dragPath = null;
    clear_drop_marks();
  });
  const zone = (ev) => {
    const r = header.getBoundingClientRect();
    return ev.clientY < r.top + r.height / 2 ? "before" : "after";
  };
  header.addEventListener("dragover", (ev) => {
    if (!people.dragPath || people.dragPath === path) return;
    ev.preventDefault();
    ev.dataTransfer.dropEffect = "move";
    set_drop_mark(header, "drop_" + zone(ev));
  });
  header.addEventListener("drop", (ev) => {
    const from = people.list.findIndex((q) => q.path === people.dragPath);
    clear_drop_marks();
    if (from < 0 || people.dragPath === path) return;
    ev.preventDefault();
    people.dragPath = null;
    let to = people.list.findIndex((q) => q.path === path);
    if (zone(ev) === "after") to += 1;
    if (from < to) to -= 1;
    move_peer(from, to);
  });
}

/// 他の人のタスクどうしの依存関係の矢印（表示だけ。選んだり外したりはできない）。自分の矢印と同じ層に描く
function draw_peer_dependency_arrows(grid, rowsEl, ctx, drawn) {
  const layer = grid.querySelector(".dep_layer");
  if (!layer) return;
  draw_peer_link_arrows(layer, rowsEl, ctx);
  const rowY = new Map();
  let half = 15;
  for (const r of rowsEl.querySelectorAll(".gantt_row[data-peer_key]")) {
    rowY.set(r.dataset.peer_key, r.offsetTop + r.offsetHeight / 2);
    half = r.offsetHeight / 2;
  }
  for (const d of drawn) {
    for (const { pre_id, post_id, broken } of d.deps) {
      const y1 = rowY.get(`${d.path}#${pre_id}`), y2 = rowY.get(`${d.path}#${post_id}`);
      if (y1 === undefined || y2 === undefined) continue;
      const a = d.pinfo.get(pre_id)?.dep_dates, b = d.pinfo.get(post_id)?.dep_dates;
      if (!a?.end || !b?.start) continue;
      const x1 = ctx.x_of(a.end) + GANTT_DAY_W;
      const x2 = ctx.x_of(b.start);
      const back = x2 - ARROW_LEN < x1 - Math.max(12, GANTT_DAY_W);
      const cls = broken ? " broken" : "";
      const group = svg("g", { class: "dep peer_dep" + cls });
      group.append(
        svg("path", { d: curve_path(x1, y1, x2 - ARROW_LEN, y2, back, half), class: "dep_line" + cls }),
        arrow_head(x2, y2, "dep_head" + cls));
      const title = svg("title");
      title.textContent = `「${d.byId.get(pre_id)?.title}」が終わってから「${d.byId.get(post_id)?.title}」` + (broken ? "\n順番が逆です" : "");
      group.append(title);
      layer.append(group);
    }
  }
}

/// 関連資料の印。1 件ならそのまま開き、複数なら一覧を出す（開けるかどうかは、リンク先の権限に任せる）
function peer_link_mark(t) {
  if (!t.links?.length) return [];
  const n = t.links.length;
  return [el("span", {
    class: "link_mark",
    title: "関連資料：\n" + t.links.map((l) => `・${l.title}`).join("\n") + (n === 1 ? "\n（クリックで開く）" : "\n（クリックで一覧）"),
    onclick: (ev) => {
      ev.stopPropagation();
      if (n === 1) window.open(t.links[0].url, "_blank", "noopener,noreferrer");
      else show_peer_links(t, ev);
    },
  }, n === 1 ? "🔗" : `🔗${n}`)];
}

function show_peer_links(t, ev) {
  document.querySelector(".peer_links")?.remove();
  const box = el("div", { class: "load_panel peer_links", style: `position:fixed;left:${ev.clientX}px;top:${ev.clientY + 12}px;right:auto` },
    el("div", { class: "load_panel_title" }, `${t.title} の関連資料`),
    ...t.links.map((l) => el("a", { href: l.url, target: "_blank", rel: "noopener noreferrer", class: "link_title", title: l.url }, l.title)));
  box.addEventListener("click", (e) => e.stopPropagation());
  document.body.append(box);
  setTimeout(() => document.addEventListener("click", () => box.remove(), { once: true }));
}

function toggle_in_set(set, key) {
  if (set.has(key)) set.delete(key);
  else set.add(key);
}

const NO_PEER_INFO = { span: {}, alerts: {}, load_level: "unknown" };

/// 相手の 1 行（表示だけ。選んだり動かしたりはできない）
function peer_row(t, depth, hasKids, key, pinfo, kids, shown, ctx) {
  const { start, end, today, width, x_of } = ctx;
  const inf = pinfo.get(t.id) || NO_PEER_INFO;
  const done = t.status === "done";
  const row = el("div", {
    class: "gantt_row peer_row" + (done ? " done" : "") + (peer_selected(t) ? " selected" : ""),
    "data-peer_key": key,
    onclick: () => select_peer(t),
  });
  const [mark, label] = STATUS_MARK[t.status] || ["", ""];
  row.append(el("div", { class: "gantt_name", style: `padding-left:${8 + depth * 16}px` },
    el("span", {
      class: "twisty" + (hasKids ? "" : " leaf"),
      onclick: () => { toggle_in_set(people.collapsed, key); render_gantt(); },
    }, people.collapsed.has(key) ? "▸" : "▾"),
    el("span", { class: "status_mark " + t.status, title: label }, mark),
    el("span", { class: "label", title: t.title + (t.note ? `\n\n${t.note}` : "") }, t.title),
    ...category_badge(t),
    ...peer_link_mark(t),
    ...row_tags(t.tags, t.tags.map((n) => el("span", { class: "tag_chip", style: tag_style(n) }, n)))));

  const track = el("div", { class: "gantt_track", style: `width:${width}px` });
  const place = (node, s, e) => {
    if (e < start || s > end) return;
    const s2 = s < start ? start : s;
    const e2 = e > end ? end : e;
    node.style.left = `${x_of(s2) + 1}px`;
    node.style.width = `${Math.max(3, (days_between(s2, e2) + 1) * GANTT_DAY_W - 2)}px`;
    track.append(node);
  };
  const putMark = (cls, ch, d, title) => {
    if (d < start || d > end) return;
    const w = Math.max(GANTT_DAY_W, 14);
    track.append(el("span", { class: "mark " + cls, style: `left:${x_of(d) + GANTT_DAY_W / 2 - w / 2}px;width:${w}px`, title }, ch));
  };
  const span = inf.span || {};
  const overdue = inf.alerts?.overdue;
  const tip = [t.title, span.start && `開始 ${short_date(span.start)}`, span.end && `終了 ${short_date(span.end)}`,
    !done && inf.progress && `進捗 ${inf.progress.percent}%`].filter(Boolean).join("\n");
  if (span.start && span.end && span.start <= span.end) {
    const bar = el("div", { class: `bar ${t.status} load_${inf.load_level}` + (overdue ? " overdue" : inf.alerts?.late_start ? " late_start" : ""), title: tip });
    // 進捗：自分の行と同じく、こなした平日の分を濃く塗る（つまみは出さない。読むだけ）
    if (!done && inf.progress) {
      const geo = progress_geometry(t, span, ctx, inf);
      const barLeft = x_of(span.start < start ? start : span.start) + 1;
      bar.append(el("span", { class: "bar_progress", style: `width:${Math.max(0, geo.x - barLeft)}px` }));
    }
    // 端の丸：自分のタスクへドラッグすると、つながりを自分のメモとして足す（相手のファイルは変わらない）
    bar.append(dep_dot(t, "right"));
    if (!done) bar.append(dep_dot(t, "left"));
    place(bar, span.start, span.end);
  } else if (hasKids) {
    // 親は、出している子の範囲
    let lo = null, hi = null;
    const visit = (x) => {
      const s = (pinfo.get(x.id) || NO_PEER_INFO).span || {};
      for (const d of [s.start, s.end]) {
        if (!d) continue;
        if (lo === null || d < lo) lo = d;
        if (hi === null || d > hi) hi = d;
      }
      (kids.get(x.id) || []).filter((c) => shown.has(c.id)).forEach(visit);
    };
    (kids.get(t.id) || []).filter((c) => shown.has(c.id)).forEach(visit);
    if (lo) place(el("div", { class: "bar summary", title: `${t.title}\n子の範囲 ${short_date(lo)} 〜 ${short_date(hi)}` }), lo, hi);
    if (span.end) putMark(done ? "done" : overdue ? "overdue" : "", "◆", span.end, tip);
  } else if (span.end) {
    putMark(done ? "done" : overdue ? "overdue" : "", "◆", span.end, tip);
  } else if (span.start) {
    place(el("div", { class: `bar ${t.status} open_end load_${inf.load_level}`, title: tip + "\n終了予定日は未設定" }), span.start, !done && today > span.start ? today : span.start);
  }
  if (t.next_action_date && !done) {
    putMark("next", "▶", t.next_action_date, `次の予定 ${short_date(t.next_action_date)}${t.next_action ? " " + t.next_action : ""}`);
  }
  row.append(track);
  return row;
}

/// 表示する人を変えたあと（線表・一覧タブ・詳細パネルを描き直す）
function set_people_changed() {
  save_people_shown();
  render_people_button();
  render_peer_errors();
  render();
}

/// 一覧タブの条件の「人」：線表の「表示する人」と同じ設定を切り替える
function people_filter_chips() {
  const chip = (label, on, toggle, title = "") => el("button", {
    type: "button",
    class: "chip" + (on ? " active" : ""),
    title,
    onclick: () => { toggle(); set_people_changed(); },
  }, label);
  return [
    chip("自分", people.shown.self, () => { people.shown.self = !people.shown.self; }),
    chip("他の人の担当", people.shown.external, () => { people.shown.external = !people.shown.external; }, "自分の表で「担当：他の人」にしたタスク"),
    ...people.list.map((p) => chip(p.name, peer_shown(p), () => { people.shown.peers[p.path] = !peer_shown(p); }, p.ok ? p.path : `読めません：${p.error}`)),
  ];
}

// ---------- 他の人のタスクの詳細（読むだけ） ----------
/// 編集の欄は使わず、文字だけで組み立てる（入力欄がないので、誤って書き換わることがない）
function render_peer_detail(t) {
  const ctx = peer_ctx(t.peer);
  const inf = info(t);
  const done = t.status === "done";
  const row = (label, ...value) => el("div", { class: "peer_field" }, el("span", { class: "field_label" }, label), el("div", { class: "peer_value" }, ...value));
  const path = path_titles(t);
  const taskLink = (other) => el("a", {
    href: "#",
    class: "link_title",
    title: "クリックでそのタスクを選ぶ",
    onclick: (ev) => { ev.preventDefault(); select_peer(other); },
  }, other.title);
  const pre = ctx.deps.filter((d) => d.post_id === t.id).map((d) => ({ other: ctx.byId.get(d.pre_id), broken: d.broken })).filter((x) => x.other);
  const post = ctx.deps.filter((d) => d.pre_id === t.id).map((d) => ({ other: ctx.byId.get(d.post_id), broken: d.broken })).filter((x) => x.other);
  const depList = (items) => el("ul", { class: "peer_list" }, ...items.map(({ other, broken }) =>
    el("li", { class: broken ? "broken" : "" }, taskLink(other), broken ? "（順番が逆）" : "")));
  const actual = subtree_actual(t);
  const progress = inf.progress;
  const PACE_LABEL = { behind: "遅れ", on_track: "予定どおり", ahead: "進んでいる" };
  const date = (d) => (d ? short_date(d) : "");
  $("peer_detail").replaceChildren(
    el("div", { class: "peer_banner", title: t.peer }, `${ctx.name} のタスク（読むだけ）`),
    el("h3", { class: "peer_title" }, t.title),
    el("div", { class: "detail_meta" }, path.length ? `親：${path.join(" › ")}` : t.is_inbox ? "置き場所：「その他」" : "親：なし（線表のいちばん上の段）"),
    row("状態", STATUS_LABEL[t.status] + (done && t.completed_at ? `（${short_date(t.completed_at.slice(0, 10))} 完了）` : "")),
    t.category !== "task" ? row("種類", CATEGORY_LABEL[t.category] ?? t.category) : "",
    t.tags.length ? row("タグ", ...t.tags.map((n) => el("span", { class: "tag_chip", style: tag_style(n) }, n))) : "",
    row("見積もり", inf.estimate_min ? fmt_hours(inf.estimate_min) + (t.estimate_min ? "" : "（子の合計）") : "なし"),
    actual ? row("実績", fmt_hours(actual) + (actual !== t.actual_min ? "（子を含む）" : "")) : "",
    done ? "" : row("進捗", `${progress.percent}%` + (progress.computed ? "（子から計算）" : t.progress == null ? "（未入力）" : "") + (inf.pace ? `・${PACE_LABEL[inf.pace] ?? ""}` : "")),
    // 日付のない親は、子の範囲を出す（線表の ├─┤ と同じもの）
    ...(!t.planned_start && !t.planned_end && (ctx.kids.get(t.id) || []).length && inf.dep_dates?.start
      ? [row("予定", `なし（子の範囲 ${date(inf.dep_dates.start)}〜${date(inf.dep_dates.end)}）`)]
      : [row("開始予定日", date(t.planned_start) || "なし"), row("終了予定日", date(t.planned_end) || "なし")]),
    t.next_action_date || t.next_action ? row("次の予定", `${date(t.next_action_date)} ${t.next_action || ""}`.trim()) : "",
    pre.length ? row("先に終わらせるタスク", depList(pre)) : "",
    post.length ? row("このタスクの後に続くタスク", depList(post)) : "",
    ...peer_memo_rows(t, row),
    t.links?.length ? row("関連資料", el("ul", { class: "peer_list" }, ...t.links.map((l) =>
      el("li", {}, el("a", { href: l.url, target: "_blank", rel: "noopener noreferrer", class: "link_title", title: l.url }, l.title))))) : "",
    t.note ? row("メモ", el("pre", { class: "peer_note" }, t.note)) : "",
  );
}

/// 相手のタスクの詳細に出す、自分のタスクとのつながり（自分のメモ。× で外せる。相手のファイルは変わらない）
function peer_memo_rows(t, row) {
  const links = peer_task_links(t.peer, t.id);
  const item = (l) => {
    const own = state.byId.get(l.own_id);
    return el("li", { class: l.broken ? "broken" : "" },
      el("span", { class: "peer_link_dir" }, l.own_side === "pre" ? "先：" : "後："),
      own ? el("a", { href: "#", class: "link_title", title: "クリックで自分のタスクを選ぶ", onclick: (ev) => { ev.preventDefault(); select(own.id); } }, own.title) : "",
      l.broken ? "（順番が逆）" : "",
      el("button", { type: "button", class: "icon_button danger", title: "このつながりを外す（自分のメモから消すだけ）", onclick: () => remove_peer_dependency(l) }, "×"));
  };
  return [row("自分のタスクとのつながり",
    links.length ? el("ul", { class: "peer_list" }, ...links.map(item)) : el("span", { class: "muted" }, "なし（線表でバーの端の丸を自分のタスクへドラッグすると足せる）"),
    el("div", { class: "peer_memo_hint" }, "自分のメモとして自分のデータベースにだけ保存します。相手のファイルは変わらず、相手の画面にも出ません"))];
}

/// 絞り込みに並べるタグ：自分のタグを先に（使った数の多い順）、表示している他の人だけが使うタグを後に（peer: true）
function filter_tags() {
  const mine = [...state.tags].sort((a, b) => b.count - a.count || a.name.localeCompare(b.name, "ja"));
  const extra = [];
  for (const t of shown_peer_tasks()) {
    for (const n of t.tags) {
      if (mine.some((x) => same_tag(x.name, n))) continue;
      const hit = extra.find((x) => same_tag(x.name, n));
      if (hit) hit.count++;
      else extra.push({ name: n, count: 1, peer: true });
    }
  }
  extra.sort((a, b) => b.count - a.count || a.name.localeCompare(b.name, "ja"));
  return [...mine, ...extra];
}
