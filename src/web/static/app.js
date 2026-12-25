"use strict";
// 共通部分：状態・API・木の操作・詳細パネル・元に戻す・タブ。
// 線表は gantt.js、一覧タブは list.js、工数記録タブは work.js、日付の入力は datepicker.js。

// ---------- 状態 ----------
const state = {
  tasks: [],
  byId: new Map(),
  children: new Map(), // parent_id / "root" / "inbox" -> [task]（sort_order 順）
  tags: [], // [{name, count}]
  settings: null, // {minutes_per_day, default_work_min}
  // サーバーの判定（/board）。読み込む前は空
  board: {
    today: null, info: [], dependencies: [], unrecorded_days: [],
    alerts: { overdue: [], late_start: [], next_overdue: [], broken_dependencies: [], no_estimate: [], too_heavy: [], overloaded_periods: [] },
    today_list: { end: [], next_action: [], start: [], during: [] },
  },
  info: new Map(), // id -> 判定の結果
  broken: new Set(), // 順番が逆の依存関係（"先の id-後の id"）
  selectedId: null, // 詳細パネルに出すタスク（最後にクリックしたもの）
  peerSel: null, // 選んでいる他の人のタスク {path, id}（読むだけ。選んでいる間は自分のタスクを選ばない）
  selected: new Set(), // 選んでいるタスク（Shift・Ctrl＋クリックで複数）
  anchorId: null, // Shift＋クリックの範囲の起点
  dragIds: null, // ドラッグ中のタスク（複数選択ならすべて、画面の並び順）
  dragTag: null, // 絞り込みのタグを運んでいるときのタグ名（タスクへ落とすと付ける）
  dragTagFrom: null, // タスクに付いているタグを運んでいるときの、そのタスクの id（ゴミ箱で外す）
  selectedDep: null, // 選んでいるつながり { pre, post }（矢印をクリック）
  tab: load_json("tab", "gantt"), // gantt / list
  collapsed: new Set(load_json("collapsed", [])),
  dragId: null,
};

function load_json(key, fallback) {
  try {
    const v = localStorage.getItem("my_todo." + key);
    return v === null ? fallback : JSON.parse(v);
  } catch {
    return fallback;
  }
}

function save_json(key, value) {
  try {
    localStorage.setItem("my_todo." + key, JSON.stringify(value));
  } catch {
    // 保存できなくても動作は続ける
  }
}

const $ = (id) => document.getElementById(id);

// ---------- API ----------
async function api(method, path, body) {
  let res;
  try {
    res = await fetch("/api" + path, {
      method,
      headers: body ? { "Content-Type": "application/json" } : {},
      body: body ? JSON.stringify(body) : undefined,
    });
  } catch (e) {
    // アプリ（my_todo.exe）が止まっている
    set_offline(true);
    toast("アプリと通信できません。my_todo を起動し直してください", "error");
    throw e;
  }
  set_offline(false, { reload: false });
  if (!res.ok) {
    let msg = res.statusText;
    try {
      msg = (await res.json()).error || msg;
    } catch {}
    toast(msg, "error");
    throw new Error(msg);
  }
  return res.status === 204 ? null : res.json();
}

let toastTimer;
function toast(msg, kind = "info") {
  const t = $("toast");
  t.textContent = msg;
  t.className = "toast " + kind;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), 3000);
}

let reloadCount = 0;

async function reload() {
  // タスクと判定（期限切れ・遅れ・負荷など）は /board でまとめて受け取る。判定はサーバーだけで行い、画面は表示するだけ
  const [board, tags, settings] = await Promise.all([api("GET", `/board?today=${today_text()}`), api("GET", "/tags"), api("GET", "/settings")]);
  reloadCount++;
  const tasks = board.tasks;
  state.settings = settings;
  state.tags = tags;
  state.board = board;
  state.info = new Map(board.info.map((i) => [i.id, i]));
  state.broken = new Set(board.dependencies.filter((d) => d.broken).map((d) => `${d.pre_id}-${d.post_id}`));
  state.tasks = tasks;
  state.byId = new Map(tasks.map((t) => [t.id, t]));
  state.children = new Map();
  for (const t of tasks) {
    const key = sibling_key(t);
    if (!state.children.has(key)) state.children.set(key, []);
    state.children.get(key).push(t);
  }
  for (const list of state.children.values()) list.sort((a, b) => a.sort_order - b.sort_order || a.id - b.id);
  if (state.selectedId !== null && !state.byId.has(state.selectedId)) state.selectedId = null;
  state.selected = new Set([...state.selected].filter((id) => state.byId.has(id)));
  prune_tag_filters();
  render();
}

// ---------- 木 ----------
function children_of(key) {
  return state.children.get(key) || [];
}

function sibling_key(task) {
  return task.parent_id ?? (task.is_inbox ? "inbox" : "root");
}

function parent_of(task) {
  if (task.parent_id === null) return null;
  // 他の人のタスク（peer に相手のファイルの場所が入る）は、その人の木でたどる
  return task.peer ? peer_ctx(task.peer)?.byId.get(task.parent_id) ?? null : state.byId.get(task.parent_id);
}

/// 親から順に並べた祖先のタイトル
function path_titles(task) {
  const path = [];
  for (let cur = parent_of(task); cur; cur = parent_of(cur)) path.unshift(cur.title);
  return path;
}

/// 最上位の祖先（自分が最上位なら自分）
function root_of(task) {
  let cur = task;
  while (cur.parent_id !== null) cur = parent_of(cur);
  return cur;
}

/// 自分か祖先に付いているタグ（親のタグは子にも効く）
function inherited_tags(task) {
  const tags = [];
  for (let cur = task; cur; cur = parent_of(cur)) tags.push(...cur.tags);
  return tags;
}

function is_self_or_descendant(id, maybeDescendantId) {
  for (let cur = state.byId.get(maybeDescendantId); cur; cur = parent_of(cur)) {
    if (cur.id === id) return true;
  }
  return false;
}

/// 自分と子孫の工数の合計（分）
function subtree_actual(task) {
  const kids = task.peer ? peer_ctx(task.peer)?.kids.get(task.id) || [] : children_of(task.id);
  return task.actual_min + kids.reduce((n, c) => n + subtree_actual(c), 0);
}

function count_descendants(id) {
  return children_of(id).reduce((n, c) => n + 1 + count_descendants(c.id), 0);
}

function expand(id) {
  state.collapsed.delete(id);
  save_json("collapsed", [...state.collapsed]);
}

function toggle_collapse(id) {
  if (state.collapsed.has(id)) state.collapsed.delete(id);
  else state.collapsed.add(id);
  save_json("collapsed", [...state.collapsed]);
  render();
}

// ---------- 変更 ----------
function move_target(key) {
  if (key === "inbox") return { parent_id: null, inbox: true };
  if (key === "root") return { parent_id: null, inbox: false };
  return { parent_id: key, inbox: false };
}

async function move(id, key, index) {
  await api("POST", `/tasks/${id}/move`, { ...move_target(key), index });
  await reload();
}

/// ref の前（before）か後ろ（after）へ移す
async function move_relative(id, refId, where) {
  const ref = state.byId.get(refId);
  const key = sibling_key(ref);
  const list = children_of(key).filter((t) => t.id !== id);
  const refIndex = list.findIndex((t) => t.id === refId);
  await move(id, key, where === "before" ? refIndex : refIndex + 1);
}

/// key は親の id か "root"（タスク）/ "inbox"（「その他」）
async function create(title, key) {
  const body = typeof key === "number" ? { title, parent_id: key } : { title, inbox: key !== "root" };
  const task = await api("POST", "/tasks", body);
  // 線表で絞り込み中に追加したものが条件に合わなくても、見えなくならないように出し続ける
  if (gantt_filter_active() && !gantt_matches(task)) {
    gantt.pinned.add(task.id);
    toast(`「${task.title}」は絞り込みの条件に合いませんが、追加したので表示しています（絞り込みを変えると見えなくなります）`);
  }
  return task;
}

async function update(id, patch) {
  const t = await api("PATCH", `/tasks/${id}`, patch);
  await reload();
  return t;
}

async function remove(id) {
  // 選んでいる行で、選択が 2 件以上なら選んだものをまとめて消す
  if (is_selected(id) && state.selected.size > 1) {
    await delete_tasks_confirm(visible_task_order().filter((x) => state.selected.has(x)));
    return;
  }
  const task = state.byId.get(id);
  const n = count_descendants(id);
  const msg = n > 0
    ? `🗑️「${task.title}」と子タスク ${n} 件を削除しますか？\n（削除したあとでも Ctrl+Z で元に戻せます）`
    : `🗑️「${task.title}」を削除しますか？\n（削除したあとでも Ctrl+Z で元に戻せます）`;
  if (!confirm(msg)) return;
  await api("DELETE", `/tasks/${id}`);
  if (state.selectedId === id) state.selectedId = null;
  state.selected.delete(id);
  await reload();
  toast(`🗑️「${task.title}」を削除しました（Ctrl+Z で元に戻す）`);
}

/// 複数のタスクを子孫ごとまとめて削除する（確認してから。Ctrl+Z 1 回で戻る）
async function delete_tasks_confirm(ids) {
  ids = ids.filter((id) => state.byId.has(id));
  if (!ids.length) return;
  if (ids.length === 1) return remove(ids[0]);
  // 選んだものの子孫は親と一緒に消えるので、親だけ数える
  const tops = ids.filter((id) => !ids.some((other) => other !== id && is_self_or_descendant(other, id)));
  const kids = tops.reduce((n, id) => n + count_descendants(id), 0);
  const msg = `🗑️ ${tops.length} 件のタスク${kids ? `（と子タスク ${kids} 件）` : ""}を削除しますか？\n（削除したあとでも Ctrl+Z で元に戻せます）`;
  if (!confirm(msg)) return;
  await api("POST", "/tasks/delete_many", { ids });
  state.selected = new Set();
  state.selectedId = null;
  await reload();
  toast(`🗑️ ${tops.length} 件を削除しました（Ctrl+Z で元に戻す）`);
}

// ---------- 元に戻す・やり直し ----------
let undoBusy = false;

async function undo_redo(kind) {
  if (undoBusy) return;
  undoBusy = true;
  try {
    // 書きかけのメモなどを先に保存してから戻す
    document.activeElement?.blur?.();
    const { label } = await api("POST", "/" + kind);
    await reload();
    if (label) toast(kind === "undo" ? `↩️ 元に戻しました：${label}` : `↪️ やり直しました：${label}`);
    else toast(kind === "undo" ? "元に戻せる操作はありません" : "やり直せる操作はありません");
  } finally {
    undoBusy = false;
  }
}

// ---------- 外へのリンク ----------
// 関連資料・Jira などのリンクは、ふだんの既定のブラウザで開く（アプリが開く）。
// my_todo の窓は my_todo を見るためだけのもので、ログインの情報がないので、そこでは開かない
function open_external(url) {
  api("POST", "/open_url", { url }).catch(() => {}); // 開けなかったことは api が知らせる
}

/// Windows のフルパスか（C:\… や \\サーバー\共有\…）。サーバーの link_service::is_local_path と同じ
function is_local_path(s) {
  return /^[A-Za-z]:[\\/]/.test(s) || /^(\\\\|\/\/)[^\\/]+[\\/][^\\/]+/.test(s);
}

/// 他の人の資料で開けないもの：その人の PC のドライブのパス（C:\… など）。URL とネットワークの場所は開ける扱い
function unreachable_for_others(location) {
  return /^[A-Za-z]:[\\/]/.test(location);
}

/// 資料（関連資料・図書館の本）へのリンク。ファイルの場所はアプリが Windows で開く。
/// peer（他の人の資料）でその人の PC のパスなら、押せない灰色の文字にする
function resource_link(location, text, { peer = false, title = location, cls = "link_title" } = {}) {
  if (peer && unreachable_for_others(location)) {
    return el("span", { class: cls + " unreachable", title: `${location}\n他の人の PC のファイルなので、ここからは開けません` }, text);
  }
  if (is_local_path(location)) {
    return el("a", { href: "#", class: cls + " local", title, onclick: (ev) => { ev.preventDefault(); open_external(location); } }, text);
  }
  return el("a", { href: location, target: "_blank", rel: "noopener noreferrer", class: cls, title }, text);
}

function external_link_of(ev) {
  const a = ev.target instanceof Element ? ev.target.closest("a[href]") : null;
  if (!a) return null;
  const url = new URL(a.getAttribute("href"), location.href);
  return (url.protocol === "http:" || url.protocol === "https:") && url.origin !== location.origin ? url.href : null;
}

for (const type of ["click", "auxclick"]) {
  document.addEventListener(type, (ev) => {
    if (ev.button !== 0 && ev.button !== 1) return;
    const url = external_link_of(ev);
    if (!url) return;
    ev.preventDefault();
    open_external(url);
  }, true);
}

// ---------- 描画の道具 ----------
function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (v !== false && v !== null && v !== undefined) e.setAttribute(k, v === true ? "" : v);
  }
  for (const kid of kids) if (kid !== null && kid !== undefined && kid !== false) e.append(kid);
  return e;
}

function icon_button(label, title, onclick, extraClass = "") {
  return el("button", {
    type: "button",
    class: "icon_button " + extraClass,
    title,
    onclick: (ev) => {
      ev.stopPropagation();
      onclick();
    },
  }, label);
}

function same_tag(a, b) {
  return a.toLowerCase() === b.toLowerCase();
}

/// タグ名から色相を決める（同じ名前はいつも同じ色）。FNV-1a でハッシュし、黄金角で散らす
function tag_style(name) {
  let h = 2166136261;
  for (const ch of name.toLowerCase()) {
    h ^= ch.codePointAt(0);
    h = Math.imul(h, 16777619) >>> 0;
  }
  return `--tag_h:${Math.round((h % 1000) * 137.508) % 360}`;
}

/// タグのチップ。active(name) が真のものは強調、クリックで onToggle(name)
/// タスクの行に付いているタグ。taskId を渡すと、ドラッグしてゴミ箱に入れるとそのタスクから外せる
/// （ほかのタスクの行に落とすと、そのタスクにも付く）
/// 行に並べるタグをまとめる箱。場所が足りないときはタスク名を優先して、タグの方を先に縮める（入りきらない分は隠し、
/// 端を薄くして続きがあるとわかるようにする。全部の名前は乗せると出る）
function row_tags(tags, chips) {
  return tags.length ? [el("span", { class: "row_tags", title: `タグ：${tags.join("・")}` }, ...chips)] : [];
}

/// 入りきらないタグの箱に印を付ける（端を薄くする）。描いたあとに呼ぶ
function mark_clipped_tags(root = document) {
  root.querySelectorAll(".row_tags").forEach((b) => b.classList.toggle("clipped", b.scrollWidth > b.clientWidth + 1));
}

function tag_chips(tags, active, onToggle, taskId = null) {
  return tags.map((name) => {
    const chip = el("span", {
      class: "tag_chip" + (active(name) ? " active" : ""),
      style: tag_style(name),
      title: "クリックでこのタグに絞り込む・ダブルクリックでタグの名前を変える（すべてのタスクで）" +
        (taskId === null ? "" : "・ドラッグしてゴミ箱に入れるとこのタスクから外す"),
      onclick: (ev) => {
        ev.stopPropagation();
        tag_click(name, onToggle);
      },
    }, name);
    if (taskId !== null) {
      chip.draggable = true;
      chip.addEventListener("dragstart", (ev) => {
        ev.stopPropagation(); // 行（名前）のドラッグにしない
        ev.dataTransfer.setData(TAG_DRAG_TYPE, name);
        ev.dataTransfer.effectAllowed = "copyMove";
        state.dragTag = name;
        state.dragTagFrom = taskId;
        document.body.classList.add("tag_dragging");
        const row = chip.closest("[data-task_id]");
        if (state.tab === "gantt" && row) show_trash("tag", { row: row.getBoundingClientRect(), x: ev.clientX, y: ev.clientY });
      });
      chip.addEventListener("dragend", end_tag_drag);
    }
    return chip;
  });
}

/// タグのクリック：1 回なら絞り込み、すばやく 2 回なら名前の変更。
/// 1 回目ですぐ絞り込むと行が描き直されて 2 回目が別の所に当たるので、少し待ってから絞り込む
const TAG_DBLCLICK_MS = 250;
let tagClick = { name: null, timer: 0 };
function tag_click(name, onToggle) {
  if (tagClick.name === name && tagClick.timer) {
    clearTimeout(tagClick.timer);
    tagClick = { name: null, timer: 0 };
    rename_tag(name);
    return;
  }
  clearTimeout(tagClick.timer);
  tagClick = {
    name,
    timer: setTimeout(() => {
      tagClick = { name: null, timer: 0 };
      onToggle(name);
    }, TAG_DBLCLICK_MS),
  };
}

/// タグの名前を変える（付いているすべてのタスクで。同じ名前のタグがあればまとめる）
async function rename_tag(name) {
  const to = prompt(`タグ「${name}」の新しい名前（付いているすべてのタスクで変わります。すでにある名前ならまとめます）`, name);
  if (to === null || !to.trim() || to.trim() === name) return;
  const r = await api("POST", "/tags/rename", { from: name, to });
  // 絞り込みで選んでいたら、新しい名前に置き換える
  for (const f of [gantt.filter, list.filter]) {
    if (f.tags.some((n) => same_tag(n, name))) {
      f.tags = f.tags.filter((n) => !same_tag(n, name) && !same_tag(n, to.trim()));
      f.tags.push(to.trim().replace(/^#/, ""));
    }
  }
  save_json("gantt_filter", gantt.filter);
  save_json("list_filter", list.filter);
  await reload();
  toast(`タグ「${name}」を「${to.trim()}」に変えました（${r.changed} 件。Ctrl+Z で元に戻す）`);
}

/// F2：選んでいるものの名前を変える（タグにフォーカスがあればタグ、関連資料ならその名前、それ以外は選んでいるタスク）
function rename_by_f2() {
  const focused = document.activeElement;
  const tagName = focused?.dataset?.tag_name;
  if (tagName) return rename_tag(tagName);
  if (focused?.classList?.contains("link_title")) {
    focused.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    return;
  }
  const id = state.selectedId;
  const task = id === null ? null : state.byId.get(id);
  if (!task) return;
  const label = document.querySelector(`#view_${state.tab} [data-task_id="${id}"] .label, #view_${state.tab} [data-task_id="${id}"] .title`);
  if (label) start_inline_edit(label, task);
  else {
    $("detail_title").focus();
    $("detail_title").select();
  }
}

/// 絞り込みに直接並べるタグの数（多く使われている順）。残りは「ほかのタグ」から選ぶ
const TAG_FILTER_SHOW = 8;

/// 関連資料があるタスクの印（🔗、2 件以上なら件数）。押すと 1 件ならそのリンクを開き、2 件以上なら詳細を開く
function link_mark(t) {
  if (!t.links?.length) return [];
  const n = t.links.length;
  return [el("span", {
    class: "link_mark",
    title: "関連資料：\n" + t.links.map((l) => `・${l.title}`).join("\n") + (n === 1 ? "\n（クリックで開く）" : "\n（クリックで一覧）"),
    onclick: (ev) => {
      ev.stopPropagation();
      if (n === 1) open_external(t.links[0].url);
      else show_task_links(t, ev);
    },
  }, n === 1 ? "🔗" : `🔗${n}`)];
}

/// 関連資料が 2 件以上のタスクの 🔗 を押したとき：押した所に一覧を出す（選ぶと開いて閉じる。外を押すか Esc でも閉じる）
let closeTaskLinks = () => {};
function show_task_links(t, ev) {
  closeTaskLinks();
  const box = el("div", { class: "load_panel task_links" },
    el("div", { class: "load_panel_title" }, `${t.title} の関連資料`),
    ...t.links.map((l) => resource_link(l.url, l.title, { peer: Boolean(t.peer) })));
  const outside = (e) => { if (!box.contains(e.target)) close(); };
  const esc = (e) => { if (e.key === "Escape") close(); };
  const close = () => {
    box.remove();
    document.removeEventListener("pointerdown", outside, true);
    document.removeEventListener("keydown", esc, true);
    closeTaskLinks = () => {};
  };
  closeTaskLinks = close;
  box.addEventListener("click", (e) => { if (e.target.closest("a")) close(); });
  document.body.append(box);
  // 画面の下（線表の「その他」など）や右の端で押したときは、はみ出さないよう上・左に寄せる
  const { width, height } = box.getBoundingClientRect();
  const below = ev.clientY + 12;
  box.style.left = `${Math.max(8, Math.min(ev.clientX, window.innerWidth - width - 8))}px`;
  box.style.top = `${below + height + 8 <= window.innerHeight ? below : Math.max(8, ev.clientY - height - 12)}px`;
  document.addEventListener("pointerdown", outside, true);
  document.addEventListener("keydown", esc, true);
}

function tag_filter_chip(t, selected, onToggle) {
  const on = selected.some((n) => same_tag(n, t.name));
  // 他の人だけが使うタグは絞り込みだけ（自分の DB にないので、名前の変更やドラッグで付けることはしない）
  if (t.peer) {
    return el("button", {
      type: "button",
      class: "tag_chip peer_tag" + (on ? " active" : ""),
      style: tag_style(t.name),
      title: "他の人のタスクに付いているタグ（クリックで絞り込み）",
      onclick: () => onToggle(t.name),
    }, t.name, el("span", { class: "count" }, String(t.count)));
  }
  const chip = el("button", {
    type: "button",
    class: "tag_chip" + (on ? " active" : ""),
    style: tag_style(t.name),
    draggable: "true",
    title: "クリックで絞り込み・タスクの行へドラッグでそのタグを付ける・ダブルクリック（か F2）でタグの名前を変える",
    "data-tag_name": t.name,
    onclick: () => tag_click(t.name, onToggle),
  }, t.name, el("span", { class: "count" }, String(t.count)));
  attach_tag_drag(chip, t.name);
  return chip;
}

// ---------- タグをタスクへドラッグして付ける ----------
const TAG_DRAG_TYPE = "application/x-my-todo-tag";

function attach_tag_drag(chip, name) {
  chip.addEventListener("dragstart", (ev) => {
    ev.dataTransfer.setData(TAG_DRAG_TYPE, name);
    ev.dataTransfer.effectAllowed = "copy";
    state.dragTag = name;
    document.body.classList.add("tag_dragging");
    close_tag_picker();
  });
  chip.addEventListener("dragend", end_tag_drag);
}

function end_tag_drag() {
  if (state.dragTagFrom !== null) show_trash(null);
  state.dragTagFrom = null;
  state.dragTag = null;
  document.body.classList.remove("tag_dragging");
  document.querySelectorAll(".tag_drop_target").forEach((r) => r.classList.remove("tag_drop_target"));
}

/// タグを運んでいる間は、タスクの行（線表・「その他」・詳細・工数記録）を落とし先にする。
/// 名前のドラッグ（並べ替え）の処理より先に受け取って、そちらには渡さない
function setup_tag_drop() {
  const rowAt = (ev) => (state.dragTag ? ev.target.closest?.("[data-task_id]") : null);
  const overTrash = (ev) => state.dragTagFrom !== null && ev.target instanceof Element && ev.target.closest("#gantt_trash");
  document.addEventListener("dragover", (ev) => {
    if (!state.dragTag) return;
    $("gantt_trash").classList.toggle("over", Boolean(overTrash(ev)));
    if (overTrash(ev)) {
      // ゴミ箱の上では、下に重なっている行の「ここに付ける」の枠は出さない（外すのか付けるのか迷わないように）
      document.querySelectorAll(".tag_drop_target").forEach((r) => r.classList.remove("tag_drop_target"));
      ev.preventDefault();
      ev.stopPropagation();
      ev.dataTransfer.dropEffect = "move";
      return;
    }
    const row = rowAt(ev);
    document.querySelectorAll(".tag_drop_target").forEach((r) => { if (r !== row) r.classList.remove("tag_drop_target"); });
    ev.stopPropagation();
    if (!row) return;
    ev.preventDefault();
    ev.dataTransfer.dropEffect = "copy";
    row.classList.add("tag_drop_target");
  }, true);
  document.addEventListener("drop", async (ev) => {
    if (!state.dragTag) return;
    if (overTrash(ev)) {
      // タスクに付いているタグをゴミ箱へ：そのタスクから外す（選んでいる行のタグなら、選んでいるタスクすべてから）
      ev.preventDefault();
      ev.stopPropagation();
      const tag = state.dragTag, from = state.dragTagFrom;
      end_tag_drag();
      const ids = state.selected.has(from) && state.selected.size > 1
        ? visible_task_order().filter((x) => state.selected.has(x))
        : [from];
      const r = await api("POST", "/tasks/remove_tag", { ids, tag });
      await reload();
      toast(`タグ「${tag}」を ${r.changed} 件から外しました（Ctrl+Z で元に戻す）`);
      return;
    }
    const tag = state.dragTag;
    const row = rowAt(ev);
    ev.stopPropagation();
    end_tag_drag();
    if (!row) return;
    ev.preventDefault();
    const id = Number(row.dataset.task_id);
    // 選んでいる行に落としたら、選んでいるタスクすべてに付ける
    const ids = state.selected.has(id) && state.selected.size > 1
      ? visible_task_order().filter((x) => state.selected.has(x))
      : [id];
    const r = await api("POST", "/tasks/add_tag", { ids, tag });
    await reload();
    toast(r.changed
      ? `タグ「${tag}」を ${r.changed} 件に付けました（Ctrl+Z で元に戻す）`
      : `タグ「${tag}」はもう付いています`);
  }, true);
}

/// タグの絞り込みボタン（件数付き）。よく使うタグを並べ、選んでいるタグは必ず出す。
/// 並びきらない分は「ほかのタグ」で、名前で探して選べる
/// getSelected は最新の選択（配列）を返す関数（絞り込みの条件オブジェクトは差し替わることがあるため）
/// limit：並べるタグの数（場所が足りないときは呼ぶ側が減らす。選んでいるタグはいつも並べる）
function tag_filter_buttons(getSelected, onToggle, limit = TAG_FILTER_SHOW) {
  const selected = getSelected();
  // 自分のタグが先、表示している他の人だけが使うタグが後（filter_tags の並び）
  const all = filter_tags();
  const shown = all.filter((t, i) => i < limit || selected.some((n) => same_tag(n, t.name)));
  const rest = all.length - shown.length;
  const chips = shown.map((t) => tag_filter_chip(t, selected, onToggle));
  if (all.length > limit) {
    chips.push(el("button", {
      type: "button",
      class: "chip tag_more",
      title: "すべてのタグから名前で探して選ぶ",
      onclick: (ev) => { ev.stopPropagation(); open_tag_picker(ev.currentTarget, getSelected, onToggle); },
    }, rest > 0 ? `ほかのタグ（${rest}）…` : "タグを探す…"));
  }
  return chips;
}

// ---------- タグを探して選ぶ小窓 ----------
const tagPicker = { el: null, getSelected: null, onToggle: null };

function open_tag_picker(anchor, getSelected, onToggle) {
  if (!tagPicker.el) {
    tagPicker.el = el("div", { class: "tag_picker", hidden: true });
    tagPicker.el.addEventListener("click", (ev) => ev.stopPropagation());
    document.body.append(tagPicker.el);
    document.addEventListener("click", close_tag_picker);
    document.addEventListener("keydown", (ev) => { if (ev.key === "Escape") close_tag_picker(); });
  }
  tagPicker.getSelected = getSelected;
  tagPicker.onToggle = onToggle;
  const input = el("input", { type: "search", class: "tag_picker_search", placeholder: "タグの名前で探す", autocomplete: "off" });
  const listEl = el("div", { class: "tag_picker_list" });
  input.addEventListener("input", () => draw_tag_picker_list(input, listEl));
  input.addEventListener("keydown", (ev) => {
    // Enter で、探した結果の先頭を選ぶ
    if (ev.key === "Enter" && !ev.isComposing) listEl.querySelector("button")?.click();
  });
  tagPicker.el.replaceChildren(input, listEl);
  draw_tag_picker_list(input, listEl);
  tagPicker.el.hidden = false;
  const r = anchor.getBoundingClientRect();
  tagPicker.el.style.top = `${Math.min(r.bottom + 4, window.innerHeight - 340)}px`;
  tagPicker.el.style.left = `${Math.max(16, Math.min(r.left, window.innerWidth - tagPicker.el.offsetWidth - 16))}px`;
  input.focus();
}

function draw_tag_picker_list(input, listEl) {
  const q = input.value.trim().toLowerCase().replace(/^#/, "");
  const selected = tagPicker.getSelected();
  const hits = filter_tags().filter((t) => !q || t.name.toLowerCase().includes(q));
  listEl.replaceChildren(...(hits.length
    ? hits.map((t) => {
      const chip = tag_filter_chip(t, selected, (name) => {
        tagPicker.onToggle(name);
        draw_tag_picker_list(input, listEl); // 選んだ状態を描き直す（小窓は開いたまま）
      });
      return chip;
    })
    : [el("p", { class: "empty_hint" }, "そのタグはありません")]));
}

function close_tag_picker() {
  if (tagPicker.el) tagPicker.el.hidden = true;
}

/// 絞り込みで選んでいるタグのうち、もうどのタスクにも付いていないものを外す
/// （外さないと、ボタンは消えたのに絞り込みだけ残り、タスクが全部隠れてしまう）
function prune_tag_filters() {
  // 他の人のファイルを読む前は、他の人のタグかどうか分からないので外さない
  if (!people.loaded) return;
  const tags = filter_tags();
  const exists = (n) => tags.some((t) => same_tag(t.name, n));
  const prune = (f, save) => {
    const kept = f.tags.filter(exists);
    if (kept.length !== f.tags.length) {
      f.tags = kept;
      save();
    }
  };
  prune(gantt.filter, save_gantt_filter);
  prune(list.filter, save_list_filter);
}

function toggle_in(list, name) {
  const i = list.findIndex((t) => same_tag(t, name));
  if (i >= 0) list.splice(i, 1);
  else list.push(name);
}

/// タイトルをその場で編集する
function start_inline_edit(titleEl, task, onDone) {
  if (task.status === "done") {
    toast("完了したタスクの名前は変えられません（未完了に戻すと変えられる）", "error");
    return;
  }
  const input = el("input", { class: "title_input", type: "text" });
  input.value = task.title;
  let finished = false;
  const finish = async (save) => {
    if (finished) return;
    finished = true;
    const value = input.value.trim();
    if (save && value && value !== task.title) await update(task.id, { title: value });
    else render();
    onDone?.();
  };
  input.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && !ev.isComposing) finish(true);
    if (ev.key === "Escape") finish(false);
  });
  input.addEventListener("blur", () => finish(true));
  for (const type of ["click", "mousedown", "pointerdown", "dblclick"]) input.addEventListener(type, (ev) => ev.stopPropagation());
  titleEl.replaceWith(input);
  input.focus();
  input.select();
}

// ---------- 日付 ----------
const pad2 = (n) => String(n).padStart(2, "0");

function today_text() {
  const d = new Date();
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
}

function add_days(ymd, n) {
  const [y, m, d] = ymd.split("-").map(Number);
  const dt = new Date(y, m - 1, d + n);
  return `${dt.getFullYear()}-${pad2(dt.getMonth() + 1)}-${pad2(dt.getDate())}`;
}

function days_between(a, b) {
  const [ya, ma, da] = a.split("-").map(Number);
  const [yb, mb, db] = b.split("-").map(Number);
  return Math.round((Date.UTC(yb, mb - 1, db) - Date.UTC(ya, ma - 1, da)) / 86400000);
}

function weekday_of(ymd) {
  const [y, m, d] = ymd.split("-").map(Number);
  return new Date(y, m - 1, d).getDay();
}

/// その週の月曜
function monday_of(ymd) {
  return add_days(ymd, -((weekday_of(ymd) + 6) % 7));
}

/// その週の日曜（壁のカレンダーと同じく日〜土を 1 週とするところで使う）
function sunday_of(ymd) {
  return add_days(ymd, -weekday_of(ymd));
}

/// "2026-11-25" → "11/25(水)"。今年以外は年も付ける
function short_date(ymd) {
  if (!ymd || !/^\d{4}-\d{2}-\d{2}$/.test(ymd)) return ymd ?? "";
  const [y, m, d] = ymd.split("-").map(Number);
  const prefix = y === new Date().getFullYear() ? "" : `${y}/`;
  return `${prefix}${m}/${d}(${"日月火水木金土"[weekday_of(ymd)]})`;
}

/// 日時を画面のほかの場所と同じ形で（「12/3(木) 22:09」）
function fmt(s) {
  return s ? `${short_date(s.slice(0, 10))} ${s.slice(11, 16)}` : "";
}

const STATUS_LABEL = { todo: "未着手", doing: "作業中", done: "完了" };
/// 種類（タスクは既定なので札を出さない）
const CATEGORY_LABEL = { task: "タスク", improvement: "改善", qa: "Q&A" };

// ---------- 判定 ----------
// 期限切れ・遅れ・負荷・進捗・依存関係の判定は、サーバー（src/service/analysis_service.rs）が /board で返す。
// 画面では計算せず、ここから読むだけにする（同じ判定を 2 か所に持つと、片方だけ直して食い違うため）
const NO_INFO = {
  span: { start: null, end: null }, dep_dates: { start: null, end: null }, pace_span: null,
  estimate_min: null, load: null, load_level: "unknown", too_heavy: false, needs_estimate: false,
  progress: { percent: 0, computed: false }, pace: null,
  alerts: { overdue: false, late_start: false, next_overdue: false },
};
/// そのタスクの判定の結果
function info(t) {
  if (t.peer) return peer_ctx(t.peer)?.pinfo.get(t.id) || NO_INFO;
  return state.info.get(t.id) || NO_INFO;
}

/// 1 日に使える時間（分）：工数記録の設定の「1D」
function day_capacity() {
  return minutes_per_day();
}

const STATUS_MARK = { todo: ["○", "未着手"], doing: ["◐", "作業中"], done: ["✅", "完了"] };

/// 行の先頭の状態の印（表示だけ。状態は詳細欄で変える）
function status_mark(t) {
  const [mark, label] = STATUS_MARK[t.status] || ["", ""];
  return el("span", { class: "status_mark " + t.status, title: `${label}（状態は右の詳細欄で変える）` }, mark);
}

/// 詳細パネルの進捗のバー。クリック・ドラッグで 10 % 刻みに決める（子を持つタスク・完了したタスクは表示だけ）
function render_detail_progress(task) {
  const bar = $("detail_progress");
  const { percent: pct, computed } = info(task).progress;
  const fixed = computed || task.status === "done";
  bar.classList.toggle("fixed", fixed);
  bar.classList.toggle("unset", !fixed && task.progress == null);
  bar.style.setProperty("--pct", `${pct}%`);
  bar.querySelector(".progress_text").textContent = task.status === "done" ? "100%（完了）"
    : computed ? `${pct}%（子の進捗から計算）`
    : task.progress == null ? "未入力（クリックで入れる）" : `${pct}%`;
  bar.title = task.status === "done" ? "完了したので 100%"
    : computed ? "子の進捗から計算（子の見積もりで重み付け。見積もりのない子があれば均等）"
    : "何 % 終わったか。クリックかドラッグで 10% 刻み、← → キーでも変えられる（工数の消化率とは別）";
  bar.setAttribute("aria-valuenow", String(pct));
  bar.tabIndex = fixed ? -1 : 0;
  $("detail_progress_clear").hidden = fixed || task.progress == null;
}

/// 進捗のバーの操作
function setup_detail_progress() {
  const bar = $("detail_progress");
  const editable = () => {
    const task = state.byId.get(state.selectedId);
    return task && !bar.classList.contains("fixed") ? task : null;
  };
  const at = (ev) => {
    const r = bar.getBoundingClientRect();
    return Math.max(0, Math.min(100, Math.round(((ev.clientX - r.left) / r.width) * 10) * 10));
  };
  const save = (task, pct) => {
    if (pct !== task.progress) update(task.id, { progress: pct });
    else render_detail();
  };
  bar.addEventListener("pointerdown", (ev) => {
    const task = editable();
    if (!task || ev.button !== 0) return;
    ev.preventDefault();
    bar.focus();
    bar.setPointerCapture(ev.pointerId);
    let pct = at(ev);
    const show = () => {
      bar.classList.remove("unset");
      bar.style.setProperty("--pct", `${pct}%`);
      bar.querySelector(".progress_text").textContent = `${pct}%`;
    };
    show();
    const move = (e) => { pct = at(e); show(); };
    const up = () => {
      bar.removeEventListener("pointermove", move);
      bar.removeEventListener("pointerup", up);
      bar.removeEventListener("lostpointercapture", up);
      save(task, pct);
    };
    bar.addEventListener("pointermove", move);
    bar.addEventListener("pointerup", up);
    bar.addEventListener("lostpointercapture", up);
  });
  bar.addEventListener("keydown", (ev) => {
    const task = editable();
    if (!task) return;
    const cur = task.progress ?? 0;
    const step = { ArrowRight: 10, ArrowUp: 10, ArrowLeft: -10, ArrowDown: -10 }[ev.key];
    if (step === undefined) return;
    ev.preventDefault();
    save(task, Math.max(0, Math.min(100, cur + step)));
  });
  $("detail_progress_clear").addEventListener("click", () => {
    const task = editable();
    if (task) update(task.id, { progress: null });
  });
}

/// 種類の札（改善・Q&A のときだけ。タグに埋もれないよう、タグより前に別の形で出す）
function category_badge(t) {
  return t.category && t.category !== "task"
    ? [el("span", { class: "category_badge " + t.category, title: `種類：${CATEGORY_LABEL[t.category]}` }, CATEGORY_LABEL[t.category])]
    : [];
}

/// 見積もりがないことを行に出す札
function estimate_badge(t) {
  return !t.peer && info(t).needs_estimate ? [el("span", { class: "estimate_badge", title: "見積もりがありません。右の詳細欄の「見積もり」に入れてください" }, "見積もりなし")] : [];
}

/// バーの太さの区切り（分）。線表の凡例の「太さ」から変える（既定は 太い 8h 以上・普通 2h 以上）
function load_limits() {
  return { heavy: state.settings?.load_heavy_from_min ?? 480, medium: state.settings?.load_medium_from_min ?? 120 };
}

/// 順番が逆（先のタスクが終わる予定より前に、後のタスクを始める予定）か
function dependency_broken(pre, post) {
  return state.broken.has(`${pre.id}-${post.id}`);
}

/// すべての依存関係 [{pre, post}]
function all_dependencies() {
  return state.board.dependencies
    .map((d) => ({ pre: state.byId.get(d.pre_id), post: state.byId.get(d.post_id), broken: d.broken }))
    .filter((d) => d.pre && d.post);
}

async function add_dependency(preId, postId) {
  await api("POST", "/dependencies", { pre_id: preId, post_id: postId });
  await reload();
  toast(`「${state.byId.get(preId)?.title}」→「${state.byId.get(postId)?.title}」をつなぎました（Ctrl+Z で元に戻す）`);
}

/// 他の人のタスクとのつながり（自分のメモ）。ownSide は自分のタスクが先（"pre"）か後（"post"）か
async function add_peer_dependency(ownId, peerPath, peerTaskId, ownSide) {
  await api("POST", "/peer_dependencies", { own_id: ownId, peer_path: peerPath, peer_task_id: peerTaskId, own_side: ownSide });
  toast("つながりを自分のメモとして追加しました（相手のファイルは変わりません。Ctrl+Z で元に戻す）");
  await reload();
}

async function remove_peer_dependency(l) {
  await api("DELETE", "/peer_dependencies", { own_id: l.own_id, peer_path: l.peer_path, peer_task_id: l.peer_task_id, own_side: l.own_side });
  await reload();
}

async function remove_dependency(preId, postId) {
  await api("DELETE", "/dependencies", { pre_id: preId, post_id: postId });
  await reload();
  toast("つながりを外しました（Ctrl+Z で元に戻す）");
}

// ---------- タブ ----------
function render() {
  for (const b of document.querySelectorAll(".tab")) {
    const active = b.dataset.tab === state.tab;
    b.classList.toggle("active", active);
    b.setAttribute("aria-selected", active);
  }
  for (const name of TABS) $("view_" + name).hidden = state.tab !== name;
  $("review_pane").hidden = state.tab !== "review";
  if (state.selectedDep && !dep_of_selected()) clear_dep_selection(); // 外れた・タスクが消えたつながり
  // タブの描画で例外が起きても、詳細パネル（選択の解除・消したタスクを閉じる）は必ず描き直す
  try {
    render_alerts();
    if (state.tab === "gantt") render_gantt();
    else if (state.tab === "list") render_list();
    else if (state.tab === "work") render_work();
    else if (state.tab === "review") render_review();
    else if (state.tab === "jira") render_jira();
    else if (state.tab === "history") render_history();
    else if (state.tab === "library") render_library();
    else if (state.tab === "licenses") render_licenses();
    else render_help();
    mark_cut_rows();
    mark_clipped_tags();
  } catch (e) {
    console.error(e);
    toast(`画面の描画でエラーが起きました：${e.message}`, "error");
  }
  render_detail();
}

const TABS = ["gantt", "list", "library", "work", "review", "jira", "history", "help", "licenses"];

function switch_tab(tab) {
  if (state.tab === tab) return;
  state.tab = tab;
  save_json("tab", tab);
  pendingAdd = null;
  render();
  window.scrollTo(0, 0);
}

// ---------- 連続追加 ----------
let pendingAdd = null; // { key, draft }：親の id / "root" / "inbox" と、打ちかけの文字

function begin_add(key) {
  if (state.tab !== "gantt") switch_tab("gantt");
  pendingAdd = { key, draft: "" };
  if (typeof key === "number") expand(key);
  render();
  // 表示した直後から打ち込めるように、すぐにフォーカスする
  const input = document.querySelector("[data-pending_add]");
  input?.focus();
  input?.scrollIntoView({ block: "nearest" });
}

/// 追加用の入力欄。Enter で追加して続けて入力、Esc か欄の外で終了
function add_input(pending) {
  const input = el("input", {
    class: "title_input",
    type: "text",
    placeholder: "名前を入力して Enter（続けて追加 / Esc で終了）",
    "data-pending_add": true,
  });
  // 描き直し（追加のあとの読み直し・別の画面から戻ったときの読み直し）で欄が作り直されても、
  // 打ちかけの文字を引き継ぐ
  input.value = pending.draft || "";
  input.addEventListener("input", () => { pending.draft = input.value; });
  input.addEventListener("keydown", async (ev) => {
    if (ev.key === "Escape") {
      pendingAdd = null;
      render();
    } else if (ev.key === "Enter" && !ev.isComposing) {
      const title = input.value.trim();
      if (!title) return;
      input.value = "";
      pending.draft = "";
      await create(title, pending.key);
      await reload();
      const next = document.querySelector("[data-pending_add]");
      if (next && document.activeElement !== next) {
        next.focus();
        next.setSelectionRange(next.value.length, next.value.length);
      }
    }
  });
  input.addEventListener("blur", () => {
    setTimeout(() => {
      if (pendingAdd === pending && !document.activeElement?.hasAttribute("data-pending_add")) {
        pendingAdd = null;
        render();
      }
    }, 150);
  });
  for (const type of ["click", "mousedown", "pointerdown"]) input.addEventListener(type, (ev) => ev.stopPropagation());
  requestAnimationFrame(() => input.focus());
  return input;
}

// ---------- 名前のドラッグ（並べ替え・階層変更） ----------
/// 行のどこに落とすか：上の 1/3 は前、下の 1/3 は後ろ、真ん中は子にする
function drop_zone(rowEl, ev) {
  const rect = rowEl.getBoundingClientRect();
  const y = (ev.clientY - rect.top) / rect.height;
  if (y < 1 / 3) return "before";
  if (y > 2 / 3) return "after";
  return "into";
}

let dropMark = { el: null, cls: null }; // いま印を付けている行と印（同じなら付け直さない＝ちらつかない）

function set_drop_mark(el, cls) {
  if (dropMark.el === el && dropMark.cls === cls) return;
  clear_drop_marks();
  if (el) el.classList.add(cls);
  dropMark = { el, cls };
}

function clear_drop_marks() {
  document.querySelectorAll(".drop_before, .drop_after, .drop_into").forEach((e) =>
    e.classList.remove("drop_before", "drop_after", "drop_into"));
  dropMark = { el: null, cls: null };
}

/// 開いている親の「下」に落としたときは、線が親と最初の子の間に出るので、その見た目どおり最初の子の前に入れる
function resolve_drop(task, zone) {
  if (zone !== "after" || state.collapsed.has(task.id)) return { zone, refId: task.id };
  const kids = children_of(task.id).filter((c) => state.tab !== "gantt" || gantt_visible(c));
  return kids.length ? { zone: "before", refId: kids[0].id } : { zone, refId: task.id };
}

/// ドラッグしているタスク（のどれか）の上や子孫の上には落とせない
function dragging_onto_self(targetId) {
  return (state.dragIds || [state.dragId]).some((id) => is_self_or_descendant(id, targetId));
}

/// 複数のタスクをまとめて移動する（1 回の操作として元に戻せる）
async function move_many(ids, placement) {
  await api("POST", "/tasks/move_many", { ids, placement });
  await reload();
  toast(`${ids.length} 件を移動しました（Ctrl+Z で元に戻す）`);
}

/// handle をつかんでドラッグし、rowEl の上に落とすと前後・子に移す
function attach_tree_drag(handle, rowEl, task) {
  handle.draggable = true;
  handle.addEventListener("dragstart", (ev) => {
    // 選んでいない行をつかんだら、その行を選ぶ（前に選んでいた行が選ばれたままに見えないように）
    if (!is_selected(task.id)) select(task.id);
    // 選んでいる行をつかんだら、選んでいるものをすべて（画面の並び順で）動かす
    const ids = is_selected(task.id) && state.selected.size > 1
      ? visible_task_order().filter((id) => state.selected.has(id))
      : [task.id];
    state.dragId = task.id;
    state.dragIds = ids;
    ev.dataTransfer.effectAllowed = "move";
    ev.dataTransfer.setData("text/plain", ids.join(","));
    show_trash("task", { row: handle.getBoundingClientRect(), x: ev.clientX, y: ev.clientY });
    if (ids.length > 1) {
      const ghost = el("div", { class: "drag_ghost" }, `${ids.length} 件を移動`);
      document.body.append(ghost);
      ev.dataTransfer.setDragImage(ghost, 10, 10);
      setTimeout(() => ghost.remove(), 0);
    }
  });
  handle.addEventListener("dragend", () => {
    state.dragId = null;
    state.dragIds = null;
    clear_drop_marks();
    show_trash(null);
  });
  // 行の中の名前・チェック・タグなどの間を動くたびに印を消して付け直すとちらつくので、
  // dragleave では消さず、ほかの行に移ったとき・行の外に出たとき（setup の dragover）に消す
  rowEl.addEventListener("dragover", (ev) => {
    if (state.dragId === null || dragging_onto_self(task.id)) return;
    ev.preventDefault();
    set_drop_mark(rowEl, "drop_" + drop_zone(rowEl, ev));
  });
  rowEl.addEventListener("drop", async (ev) => {
    ev.preventDefault();
    const id = state.dragId;
    const ids = state.dragIds || [id];
    clear_drop_marks();
    if (id === null || dragging_onto_self(task.id)) return;
    const { zone, refId } = resolve_drop(task, drop_zone(rowEl, ev));
    if (zone !== "into" && dragging_onto_self(refId)) return;
    if (ids.length > 1) {
      if (zone === "into") expand(task.id);
      await move_many(ids, zone === "into" ? { kind: "into", parent_id: task.id, inbox: false } : { kind: zone, ref_id: refId });
    } else if (zone === "into") {
      expand(task.id);
      await move(id, task.id, null);
    } else {
      await move_relative(id, refId, zone);
    }
  });
}

/// グループ見出し（タスク / 「その他」）に落とすと、その最上位の末尾へ
function attach_group_drop(rowEl, key) {
  rowEl.addEventListener("dragover", (ev) => {
    if (state.dragId === null) return;
    ev.preventDefault();
    set_drop_mark(rowEl, "drop_into");
  });
  rowEl.addEventListener("drop", async (ev) => {
    ev.preventDefault();
    clear_drop_marks();
    if (state.dragId === null) return;
    const ids = state.dragIds || [state.dragId];
    if (ids.length > 1) await move_many(ids, { kind: "into", parent_id: null, inbox: key === "inbox" });
    else await move(state.dragId, key, null);
  });
}

// ---------- 詳細パネル ----------
/// タスクを選ぶ。クリックで 1 件、Shift＋クリックで範囲、Ctrl（Mac は ⌘）＋クリックで足す・外す
/// つながりの選択を外す。選択を外すときは必ずここを通し、矢印の強調も戻す
/// （行のタスクを選んだときのように、線表を描き直さない経路もあるため、ここで直接戻す）
function clear_dep_selection() {
  state.selectedDep = null;
  document.querySelectorAll("#gantt .dep.selected").forEach((g) => g.classList.remove("selected"));
}

/// つながりを選ぶ（タスクの選択は外す）。右の欄に「つながり」を出す
function select_dependency(pre, post) {
  state.selectedDep = { pre, post };
  state.selected = new Set();
  state.selectedId = null;
  state.anchorId = null;
  render();
}

/// 選んでいるつながり { pre, post }（タスクの本体）。なければ null
function dep_of_selected() {
  const d = state.selectedDep;
  if (!d) return null;
  const pre = state.byId.get(d.pre), post = state.byId.get(d.post);
  return pre && post && (post.depends_on || []).includes(pre.id) ? { pre, post } : null;
}

/// 右の「つながり」の欄：先（From）と後（To）の状態と日程、関係、外すボタン
function render_dep_pane() {
  const pane = $("dep_pane");
  const dep = state.tab === "gantt" ? dep_of_selected() : null;
  pane.hidden = !dep;
  if (!dep) return;
  const { pre, post } = dep;
  const card = (t, role) => {
    const { start, end } = info(t).span;
    const a = info(t).alerts;
    const status = t.status === "done"
      ? `完了${t.completed_at ? `（${short_date(t.completed_at.slice(0, 10))}）` : ""}`
      : a.overdue ? "期限切れ" : a.late_start ? "開始遅れ" : t.status === "doing" ? "作業中" : "未着手";
    return el("div", { class: "dep_card" },
      el("div", { class: "dep_role" }, role),
      el("div", { class: "dep_task" },
        status_mark(t),
        el("a", { href: "#", class: "link_title", title: "クリックでこのタスクを選ぶ", onclick: (ev) => { ev.preventDefault(); select(t.id); } }, t.title)),
      el("div", { class: "dep_dates" }, `${start ? short_date(start) : "—"} 〜 ${end ? short_date(end) : "—"}`),
      el("div", { class: "dep_status" + (a.overdue || a.late_start ? " warn" : "") }, status));
  };
  const a = info(pre).dep_dates, b = info(post).dep_dates;
  const relation = pre.status === "done"
    ? ["ok", "先のタスクは完了しています"]
    : dependency_broken(pre, post)
      ? ["broken", `順番が逆です：先が ${short_date(a.end)} に終わる予定なのに、後は ${short_date(b.start)} に始まる予定`]
      : a.end && b.start ? ["ok", "順番どおりです"] : ["", "日程が入っていないので、順番は確かめられません"];
  const locked = post.status === "done";
  $("dep_pane_body").replaceChildren(el("div", { class: "dep_pane_body" },
    card(pre, "先（From）"),
    el("div", { class: "dep_arrow" }, "↓"),
    card(post, "後（To）"),
    el("p", { class: "dep_relation " + relation[0] }, relation[1]),
    el("button", {
      type: "button",
      class: "danger_button",
      disabled: locked,
      title: locked ? "後のタスクが完了しているので外せません（未完了に戻すと外せる）" : "Delete キーでも外せる",
      onclick: () => remove_selected_dependency(),
    }, "🗑️ このつながりを外す")));
}

async function remove_selected_dependency() {
  const dep = dep_of_selected();
  if (!dep) return;
  if (dep.post.status === "done") {
    toast("後のタスクが完了しているので外せません（未完了に戻すと外せる）", "error");
    return;
  }
  clear_dep_selection();
  await remove_dependency(dep.pre.id, dep.post.id);
}

function select(id, ev) {
  if (id !== null && state.selectedDep) clear_dep_selection();
  state.peerSel = null; // 他の人のタスクの選択は外す（自分のタスクと番号が重なるので、同時には選ばない）
  if (id === null) {
    state.selected = new Set();
    state.selectedId = null;
    state.anchorId = null;
  } else if (ev?.shiftKey && state.anchorId !== null) {
    const order = visible_task_order();
    const a = order.indexOf(state.anchorId), b = order.indexOf(id);
    state.selected = a >= 0 && b >= 0 ? new Set(order.slice(Math.min(a, b), Math.max(a, b) + 1)) : new Set([id]);
    state.selectedId = id;
  } else if (ev && (ev.ctrlKey || ev.metaKey)) {
    if (state.selected.has(id)) state.selected.delete(id);
    else state.selected.add(id);
    state.selectedId = state.selected.has(id) ? id : ([...state.selected].pop() ?? null);
    state.anchorId = id;
  } else {
    state.selected = new Set([id]);
    state.selectedId = id;
    state.anchorId = id;
  }
  apply_selection_classes();
  render_detail();
}

function is_selected(id) {
  return state.selected.has(id);
}

/// 今のタブで見えているタスクの並び順（線表 → 「その他」のように画面の上から）
function visible_task_order() {
  const ids = [...document.querySelectorAll(`#view_${state.tab} [data-task_id]`)].map((e) => Number(e.dataset.task_id));
  return ids.filter((v, i) => ids.indexOf(v) === i);
}

/// 表は作り直さずに、選択の見た目だけ変える（ダブルクリックやドラッグを妨げないため）
function apply_selection_classes() {
  document.querySelectorAll("[data-task_id].selected, [data-peer_key].selected").forEach((r) => r.classList.remove("selected"));
  if (state.peerSel) document.querySelectorAll(`[data-peer_key="${CSS.escape(peer_key(state.peerSel))}"]`).forEach((r) => r.classList.add("selected"));
  for (const id of state.selected) {
    document.querySelectorAll(`[data-task_id="${id}"]`).forEach((r) => r.classList.add("selected"));
  }
}

let renderedDetailId = null;
let historyKey = null; // 履歴を取り直すかの判定用（id と再読み込みの回数）

/// 依存関係の欄：先に終わらせるタスク（× で外す）と、このタスクの後に続くタスク
function render_detail_deps(task) {
  const item = (other, onRemove, broken, locked = false) => el("li", { class: broken ? "broken" : "" },
    el("a", { href: "#", class: "link_title", title: "クリックでそのタスクを選ぶ", onclick: (ev) => { ev.preventDefault(); select(other.id); } },
      other.title + (broken ? "（順番が逆）" : "")),
    el("button", {
      type: "button",
      class: "icon_button danger",
      disabled: locked,
      title: locked ? "完了したタスクなので外せません（状態を未完了に戻すと外せる）" : "このつながりを外す",
      onclick: onRemove,
    }, "×"));
  const pres = (task.depends_on || []).map((id) => state.byId.get(id)).filter(Boolean);
  $("detail_deps_pre").replaceChildren(...pres.map((p) => item(p, () => remove_dependency(p.id, task.id), dependency_broken(p, task), task.status === "done")));
  const posts = state.tasks.filter((t) => (t.depends_on || []).includes(task.id));
  $("detail_deps_post").replaceChildren(...(posts.length
    ? [el("span", { class: "field_label" }, "このタスクの後に続くタスク"),
      el("ul", { class: "link_list" }, ...posts.map((p) => item(p, () => remove_dependency(task.id, p.id), dependency_broken(task, p))))]
    : []));
  // 他の人のタスクとのつながり（自分のメモ）は、自分のつながりの後ろに並べる
  const peerPre = own_peer_links(task.id, "post"), peerPost = own_peer_links(task.id, "pre");
  $("detail_deps_pre").append(...peerPre.map(peer_link_item));
  if (peerPost.length && !posts.length) {
    $("detail_deps_post").append(el("span", { class: "field_label" }, "このタスクの後に続くタスク"), el("ul", { class: "link_list" }));
  }
  $("detail_deps_post").querySelector("ul")?.append(...peerPost.map(peer_link_item));
  const taken = new Set([task.id, ...pres.map((p) => p.id)]);
  // 候補はまだ終わっていないタスクだけ（完了したものも、名前を入れればつなげる）。表示している他の人のタスクも後ろに並べる
  $("dep_options").replaceChildren(...state.tasks
    .filter((t) => !taken.has(t.id) && t.status !== "done")
    .map((t) => el("option", { value: task_option_label(t) })),
  ...peer_dep_candidates().filter((t) => !peerPre.some((l) => l.peer_path === t.peer && l.peer_task_id === t.id))
    .map((t) => el("option", { value: peer_option_label(t) })));
}

/// 関連資料の一覧。名前をクリックで開く（新しいタブ）、ダブルクリックで名前を変える、× で外す
function render_detail_links(task) {
  const listEl = $("detail_links");
  // 名前の変更中は描き直さない
  if (listEl.querySelector("input")) return;
  listEl.replaceChildren(...task.links.map((l) => {
    const a = resource_link(l.url, l.title, { title: `${l.url}\n（名前は ✎・ダブルクリック・F2 で変えられる）` });
    a.addEventListener("dblclick", (ev) => {
      ev.preventDefault();
      const input = el("input", { type: "text", class: "link_rename" });
      input.value = l.title;
      let done = false;
      const finish = async (save) => {
        if (done) return;
        done = true;
        if (save && input.value.trim() !== l.title) await api("PATCH", `/links/${l.id}`, { title: input.value });
        input.remove();
        await reload();
      };
      input.addEventListener("keydown", (e) => {
        if (e.key === "Enter" && !e.isComposing) finish(true);
        if (e.key === "Escape") finish(false);
      });
      input.addEventListener("blur", () => finish(true));
      a.replaceWith(input);
      input.focus();
      input.select();
    });
    return el("li", {},
      a,
      el("button", {
        type: "button",
        class: "icon_button",
        title: "名前を変える（ダブルクリック・F2 でも）",
        onclick: () => a.dispatchEvent(new MouseEvent("dblclick", { bubbles: true })),
      }, "✎"),
      el("button", {
        type: "button",
        class: "icon_button danger",
        title: "この関連資料を外す",
        onclick: async () => {
          await api("DELETE", `/links/${l.id}`);
          await reload();
          toast(`「${l.title}」を外しました（Ctrl+Z で元に戻す）`);
        },
      }, "×"));
  }));
}

let detailMoreTab = null; // 畳める欄（日程・Jira 課題）の開閉を最後に決めたときのタブ


/// メモ欄を大きく広げる・戻す（広げても同じ textarea なので、保存の仕組みはそのまま）
// ---------- 吹き出し（表示する人・太さ・要確認・今日すること・データベース・テンプレート） ----------
// どれも同じ動きにする：開くとほかは閉じる、外をクリックすると閉じる、Esc で閉じる
const POPUPS = [
  { opener: "people_button", panel: "people_panel", close: () => { $("people_panel").hidden = true; } },
  { opener: "legend_load", panel: "load_panel", close: () => { $("load_panel").hidden = true; } },
  { opener: "legend_button", panel: "legend_panel", close: () => { $("legend_panel").hidden = true; } },
  { opener: "alert_button", panel: "alert_panel", close: () => toggle_alert_panel(false) },
  { opener: "today_button", panel: "today_panel", close: () => toggle_today_panel(false) },
  { opener: "db_button", panel: "db_panel", close: () => toggle_db_panel(false) },
  { opener: "template_button", panel: "template_panel", close: () => toggle_template_panel(false) },
];

function open_popups() {
  return POPUPS.filter((p) => $(p.panel) && !$(p.panel).hidden);
}

function close_popups(except = null) {
  for (const p of open_popups()) if (p.panel !== except) p.close();
}

function setup_popups() {
  // 開くボタンを押したら、そのボタンの処理より先に、ほかの吹き出しを閉じる
  document.addEventListener("click", (ev) => {
    const hit = POPUPS.find((p) => ev.target instanceof Element && ev.target.closest(`#${p.opener}`));
    if (hit) close_popups(hit.panel);
  }, true);
}

function set_note_expanded(on) {
  const field = $("note_field");
  if (field.classList.contains("expanded") === on) return;
  field.classList.toggle("expanded", on);
  $("note_expand").textContent = on ? "戻す" : "広げる";
  if (on) $("detail_note").focus();
}

function render_detail() {
  const panel = $("detail");
  const task = state.selectedId === null ? null : state.byId.get(state.selectedId);
  panel.querySelector(".detail_header h2").textContent = state.selected.size > 1 ? `詳細（${state.selected.size} 件選択中）` : "詳細";
  // 詳細の欄は、タスクを選べるタブでは最初から場所を取っておく（選んだときに左の配置がずれないように）
  panel.hidden = !["gantt", "list", "work"].includes(state.tab) || Boolean(state.tab === "gantt" && dep_of_selected());
  render_dep_pane();
  // 他の人のタスクは、編集の欄とは別の「読むだけ」の欄に出す（編集の処理が動く余地を作らない）
  const peerTask = selected_peer_task();
  $("peer_detail").hidden = !peerTask;
  if (peerTask) {
    $("detail_body").hidden = true;
    $("detail_empty").hidden = true;
    $("detail_close").hidden = false;
    renderedDetailId = null;
    set_note_expanded(false);
    render_peer_detail(peerTask);
    return;
  }
  $("detail_body").hidden = !task;
  $("detail_empty").hidden = Boolean(task);
  $("detail_close").hidden = !task;
  if (!task) {
    renderedDetailId = null;
    set_note_expanded(false);
    return;
  }
  // 入力中の欄は上書きしない
  const active = document.activeElement;
  const fill = (id, value) => {
    if (renderedDetailId !== task.id || active !== $(id)) $(id).value = value ?? "";
  };
  // 完了したタスクは、名前・日程・見積もり・担当を変えられない（サーバーでも止めている）
  const locked = task.status === "done";
  // 操作できない欄には、カーソルを合わせると理由が出るようにする（無効の欄は自分では反応しないので、囲みにも付ける）
  const why = locked ? "完了したタスクなので変えられません（状態を未完了に戻すと変えられる）" : "";
  for (const id of ["detail_title", "detail_planned_start", "detail_planned_end", "detail_estimate", "detail_kind",
    "detail_next_action_date", "detail_next_action", "detail_dep_input"]) {
    const input = $(id);
    input.disabled = locked;
    if (locked) input.dataset.lockedTitle = "1", input.title = why;
    else if (input.dataset.lockedTitle) { delete input.dataset.lockedTitle; input.removeAttribute("title"); }
    // 変えられない欄に「例：1d…」の薄い字が残ると入力できそうに見えるので、消しておく（戻したら元に戻す）
    if (input.placeholder && input.dataset.placeholder === undefined) input.dataset.placeholder = input.placeholder;
    if (input.dataset.placeholder !== undefined) input.placeholder = locked ? "" : input.dataset.placeholder;
    const box = input.closest(".field, .next_action, .links_box");
    if (box) box.title = why;
  }
  // 他の人の作業は見積もりを求めないので、見積もりの欄を出さない
  document.querySelector("#detail .effort_box").hidden = task.kind === "external";
  $("detail_locked").hidden = !locked;
  fill("detail_title", task.title);
  fill("detail_note", task.note);
  fill("detail_planned_start", task.planned_start);
  fill("detail_planned_end", task.planned_end);
  fill("detail_next_action_date", task.next_action_date);
  fill("detail_next_action", task.next_action);
  $("detail_status").value = task.status;
  fill("detail_jira_key", task.jira_key);
  const jiraInfo = $("detail_jira_info");
  if (task.jira_key) {
    jiraInfo.replaceChildren(jira_key_link(task.jira_key), jira.config?.base_url ? " を Jira で開く" : "（Jira の URL は Jira タブで設定）");
  } else {
    // 自分に紐付けがなくても、親の課題に工数がまとまることを知らせる
    let cur = parent_of(task);
    while (cur && !cur.jira_key) cur = parent_of(cur);
    jiraInfo.replaceChildren(cur ? `工数は親の ${cur.jira_key}（${cur.title}）に送られます` : "");
  }
  fill("detail_estimate", task.estimate_min === null ? "" : fmt_hours(task.estimate_min));
  render_detail_progress(task);
  const actual = subtree_actual(task);
  // 畳める欄（日程・Jira 課題）：タブを切り替えたときだけ開閉を決める（一覧タブでは開く、ほかでは畳む）。中身は畳んでいても見出しに要約を出す。
  // 開始・終了予定日は、線表ではバーで決めるので畳める欄に、一覧タブでは上に置く
  if (detailMoreTab !== state.tab) {
    detailMoreTab = state.tab;
    $("detail_more").open = state.tab === "list";
    (state.tab === "gantt" ? $("detail_dates_more") : $("detail_dates_main")).append($("detail_dates"));
  }
  const more = [];
  if (state.tab === "gantt" && (task.planned_start || task.planned_end)) {
    more.push(`${task.planned_start ? short_date(task.planned_start) : ""}〜${task.planned_end ? short_date(task.planned_end) : ""}`);
  }
  if (task.jira_key) more.push(task.jira_key);
  $("detail_more_label").textContent = state.tab === "gantt" ? "日程・Jira 課題" : "Jira 課題";
  $("detail_more_summary").textContent = more.length ? `：${more.join("・")}` : "";

  render_detail_links(task);
  render_detail_deps(task);
  $("detail_kind").value = task.kind || "self";
  $("detail_category").value = task.category || "task";
  $("detail_tags").replaceChildren(...task.tags.map((name) => el("span", {
    class: "tag_chip",
    style: tag_style(name),
    title: "ダブルクリックでタグの名前を変える（すべてのタスクで）",
    ondblclick: () => rename_tag(name),
  },
    name,
    el("button", {
      type: "button",
      class: "remove",
      title: "外す",
      onclick: () => update(task.id, { tags: task.tags.filter((t) => t !== name) }),
    }, "×"))));
  $("tag_options").replaceChildren(...state.tags
    .filter((t) => !task.tags.some((n) => same_tag(n, t.name)))
    .map((t) => el("option", { value: t.name })));

  // 場所だけを出す（作った日・着手・完了は「変更の履歴」に出るので、ここでは重ねない）
  const path = path_titles(task);
  // 場所と、記録した工数（結果）。記録がなければ工数の行は出さない
  const meta = [path.length ? `親：${path.join(" › ")}` : task.is_inbox ? "置き場所：「その他」" : "親：なし（線表のいちばん上の段）"];
  if (actual) {
    const est = info(task).estimate_min;
    meta.push(`記録した工数：${fmt_effort(actual)}${actual !== task.actual_min ? "（子を含む）" : ""}` +
      (est ? `・見積もりの ${Math.round((actual / est) * 100)}%` : ""));
  }
  $("detail_meta").textContent = meta.join("\n");
  renderedDetailId = task.id;

  const key = `${task.id}@${reloadCount}`;
  if (historyKey !== key) {
    historyKey = key;
    load_history(task.id, key);
  }
}

async function load_history(id, key) {
  const events = await api("GET", `/tasks/${id}/events`);
  if (historyKey !== key) return; // 取得中に別のタスクへ切り替わった
  const list = events.reverse(); // 新しい順
  $("detail_history").replaceChildren(
    ...list.map((e) => el("li", {}, el("time", {}, fmt(e.at)), describe_event(e))),
  );
  // 閉じたままでも、最後にいつ何をしたかがわかるように見出しに出す
  const last = list[0];
  $("detail_history_summary").textContent = last
    ? `変更の履歴（${list.length} 件。最後：${fmt(last.at)} ${describe_event(last)}）`
    : "変更の履歴";
}

function describe_event(e) {
  const o = e.old_value, n = e.new_value;
  const change = (label, conv = (v) => v) =>
    o === null ? `${label}を設定: ${conv(n)}`
    : n === null ? `${label}を取り消し（${conv(o)}）`
    : `${label}を変更: ${conv(o)} → ${conv(n)}`;
  switch (e.kind) {
    case "created": return "作成";
    case "title": return `タイトルを変更: ${o} → ${n}`;
    case "status": return `状態を変更: ${STATUS_LABEL[o] ?? o} → ${STATUS_LABEL[n] ?? n}`;
    case "planned_start": return change("開始予定日", short_date);
    case "planned_end": return change("終了予定日", short_date);
    case "next_action": return change("次の予定", (v) => v.replace(/^\d{4}-\d{2}-\d{2}/, short_date));
    case "tags": return change("タグ");
    case "estimate": return change("見積もり", (v) => fmt_hours(Number(v)));
    case "jira": return change("Jira 課題");
    case "category": return `種類を変更: ${CATEGORY_LABEL[o] ?? o} → ${CATEGORY_LABEL[n] ?? n}`;
    case "kind": return `担当を変更: ${o === "external" ? "他の人" : "自分"} → ${n === "external" ? "他の人" : "自分"}`;
    default: return `${e.kind}: ${o ?? ""} → ${n ?? ""}`;
  }
}

function setup_detail() {
  setup_detail_progress();
  const tagInput = $("detail_tag_input");
  const addTag = () => {
    const task = state.byId.get(state.selectedId);
    const names = tagInput.value.split(/[,、]/).map((s) => s.trim()).filter(Boolean);
    tagInput.value = "";
    if (!task || !names.length) return;
    // 既存のタグと大文字小文字だけ違うときは既存の表記に合わせる
    const fixed = names.map((n) => state.tags.find((t) => same_tag(t.name, n))?.name ?? n);
    update(task.id, { tags: [...task.tags, ...fixed] });
  };
  tagInput.addEventListener("keydown", (ev) => {
    if (ev.isComposing) return;
    if (ev.key === "Enter" || ev.key === ",") {
      ev.preventDefault();
      addTag();
    } else if (ev.key === "Backspace" && tagInput.value === "") {
      const task = state.byId.get(state.selectedId);
      if (task && task.tags.length) update(task.id, { tags: task.tags.slice(0, -1) });
    }
  });
  // 候補リストから選んだときはそのまま追加する
  tagInput.addEventListener("input", (ev) => {
    if (ev.inputType === "insertReplacementText" || ev.inputType === undefined) {
      if (state.tags.some((t) => t.name === tagInput.value)) addTag();
    }
  });
  tagInput.addEventListener("blur", addTag);
  $("detail_tag_box").addEventListener("click", () => tagInput.focus());

  $("detail_close").addEventListener("click", () => select(null));
  $("dep_close").addEventListener("click", () => { clear_dep_selection(); render_detail(); });
  $("detail_title").addEventListener("change", (ev) => {
    const v = ev.target.value.trim();
    if (v) update(state.selectedId, { title: v });
  });
  $("detail_status").addEventListener("change", (ev) => update(state.selectedId, { status: ev.target.value }));
  // 日付と次の予定は変更が確定したら保存（空にすると取り消し）
  for (const [id, field] of [
    ["detail_planned_start", "planned_start"],
    ["detail_planned_end", "planned_end"],
    ["detail_next_action_date", "next_action_date"],
    ["detail_next_action", "next_action"],
  ]) {
    $(id).addEventListener("change", (ev) => {
      const value = ev.target.value.trim();
      const task = state.byId.get(state.selectedId);
      if (task && (task[field] ?? "") !== value) {
        update(task.id, { [field]: value || null }).catch(() => {
          // 保存できなかった（開始と終了の逆転など）ときは元の値に戻す
          renderedDetailId = null;
          render_detail();
        });
      }
    });
  }
  $("detail_jira_key").addEventListener("change", (ev) => {
    const task = state.byId.get(state.selectedId);
    const v = ev.target.value.trim();
    if (task && (task.jira_key ?? "") !== v.toUpperCase()) {
      update(task.id, { jira_key: v || null }).catch(() => {
        renderedDetailId = null;
        render_detail();
      });
    }
  });
  $("detail_jira_key").addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && !ev.isComposing) ev.target.blur();
  });
  $("detail_estimate").addEventListener("change", (ev) => {
    const task = state.byId.get(state.selectedId);
    if (!task) return;
    const min = parse_effort(ev.target.value);
    if (Number.isNaN(min)) {
      toast("見積もりは 1d、4h、1.5d、30m のように入れてください", "error");
      renderedDetailId = null;
      render_detail();
      return;
    }
    if (min !== task.estimate_min) update(task.id, { estimate_min: min });
  });
  $("detail_estimate").addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && !ev.isComposing) ev.target.blur();
  });
  $("detail_next_action").addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && !ev.isComposing) ev.target.blur();
  });
  let noteTimer;
  const saveNote = () => {
    clearTimeout(noteTimer);
    noteTimer = null;
    const id = state.selectedId;
    const value = $("detail_note").value;
    if (id !== null && state.byId.has(id) && (state.byId.get(id).note || "") !== value) update(id, { note: value });
  };
  $("detail_note").addEventListener("input", () => {
    clearTimeout(noteTimer);
    noteTimer = setTimeout(saveNote, 800);
  });
  $("detail_note").addEventListener("blur", saveNote);
  $("note_expand").addEventListener("click", () => set_note_expanded(!$("note_field").classList.contains("expanded")));
  $("detail_note").addEventListener("keydown", (ev) => {
    if (ev.key === "Escape" && $("note_field").classList.contains("expanded")) {
      ev.preventDefault();
      set_note_expanded(false);
    }
  });
  // 広げたメモの外を押したら戻す。その押した操作は下のもの（タスクの行・線表のバーなど）には渡さない
  // （戻すつもりで押した所が選ばれたり、ドラッグが始まったりしないように）
  let swallowClick = false;
  document.addEventListener("pointerdown", (ev) => {
    swallowClick = false; // 前に押したまま離さずに終わった分は持ち越さない
    const field = $("note_field");
    if (!field.classList.contains("expanded") || (ev.target instanceof Node && field.contains(ev.target))) return;
    ev.preventDefault();
    ev.stopPropagation();
    swallowClick = true;
    set_note_expanded(false);
  }, true);
  document.addEventListener("click", (ev) => {
    if (!swallowClick) return;
    swallowClick = false;
    ev.preventDefault();
    ev.stopPropagation();
  }, true);
  // 関連資料：URL を貼り付けたらすぐ足す（Enter でも足せる）。名前はサーバーがリンク先のページから取る
  const linkInput = $("detail_link_input");
  const addLink = async () => {
    const url = linkInput.value.trim();
    const id = state.selectedId;
    if (!url || id === null) return;
    linkInput.disabled = true;
    try {
      await api("POST", `/tasks/${id}/links`, { url });
      linkInput.value = "";
      await reload();
    } finally {
      linkInput.disabled = false;
    }
  };
  linkInput.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && !ev.isComposing) addLink();
  });
  linkInput.addEventListener("paste", () => setTimeout(() => {
    const v = linkInput.value.trim().replace(/^"(.*)"$/, "$1");
    if (/^https?:\/\/\S+$/.test(v) || is_local_path(v)) addLink();
  }, 0));
  // 打ってすぐ再読み込み・タブを閉じたときも、メモを失わないよう送っておく（keepalive でページが閉じても届く）
  window.addEventListener("pagehide", () => {
    if (!noteTimer) return;
    clearTimeout(noteTimer);
    noteTimer = null;
    const id = state.selectedId;
    const value = $("detail_note").value;
    if (id === null || !state.byId.has(id) || (state.byId.get(id).note || "") === value) return;
    fetch(`/api/tasks/${id}`, {
      method: "PATCH",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ note: value }),
      keepalive: true,
    });
  });
  $("detail_delete").addEventListener("click", () => remove(state.selectedId));
  $("detail_kind").addEventListener("change", (ev) => { if (state.selectedId !== null) update(state.selectedId, { kind: ev.target.value }); });
  $("detail_category").addEventListener("change", (ev) => { if (state.selectedId !== null) update(state.selectedId, { category: ev.target.value }); });
  $("detail_dep_input").addEventListener("keydown", (ev) => {
    if (ev.key !== "Enter" || ev.isComposing) return;
    const label = ev.target.value.trim();
    const pre = state.tasks.find((t) => task_option_label(t) === label) || state.tasks.find((t) => t.title === label);
    const peerPre = pre ? null : peer_dep_candidates().find((t) => peer_option_label(t) === label);
    if (!pre && !peerPre) { toast("そのタスクは見つかりません", "error"); return; }
    ev.target.value = "";
    if (pre) add_dependency(pre.id, state.selectedId);
    else add_peer_dependency(state.selectedId, peerPre.peer, peerPre.id, "post");
  });
}

/// 文字を入力する欄か（チェックボックスや選択肢にフォーカスがあるときは、アプリのショートカットを効かせる）
/// ↑↓ でタスクを移るか。線表・一覧タブで、入力欄・選択肢・進捗のバーなど（↑↓ を自分で使うもの）に触っていないとき
function arrows_move_selection() {
  if (!["gantt", "list"].includes(state.tab)) return false;
  const a = document.activeElement;
  return !a || a === document.body || !a.closest("input, select, textarea, [role=slider], [contenteditable], .detail");
}

/// 画面に出ている順に、1 つ上・下のタスクを選ぶ（線表なら線表 → 他の人 → 「その他」の順）
function move_selection(step) {
  const sel = state.tab === "gantt"
    ? "#gantt .gantt_row[data-task_id], #gantt .gantt_row[data-peer_key], #inbox_list [data-task_id]"
    : "#list_table tr[data-task_id], #list_table tr[data-peer_key]";
  const rows = [...document.querySelectorAll(sel)];
  if (!rows.length) return;
  const cur = rows.findIndex((r) => state.peerSel ? r.dataset.peer_key === peer_key(state.peerSel) : Number(r.dataset.task_id) === state.selectedId);
  const next = rows[cur < 0 ? (step > 0 ? 0 : rows.length - 1) : Math.max(0, Math.min(rows.length - 1, cur + step))];
  if (next.dataset.peer_key) {
    const k = next.dataset.peer_key;
    const i = k.lastIndexOf("#");
    select_peer({ peer: k.slice(0, i), id: Number(k.slice(i + 1)) });
  } else {
    select(Number(next.dataset.task_id));
  }
  next.scrollIntoView({ block: "nearest" });
}

function is_text_entry(node) {
  if (!node) return false;
  if (node.tagName === "TEXTAREA" || node.isContentEditable) return true;
  if (node.tagName !== "INPUT") return false;
  return !["checkbox", "radio", "button", "submit", "reset", "range", "color", "file"].includes(node.type);
}

// ---------- 起動 ----------
function setup() {
  setup_date_inputs();
  if (!TABS.includes(state.tab)) state.tab = "gantt";
  for (const b of document.querySelectorAll(".tab")) b.addEventListener("click", () => switch_tab(b.dataset.tab));
  $("undo_button").addEventListener("click", () => undo_redo("undo"));
  $("redo_button").addEventListener("click", () => undo_redo("redo"));

  setup_popups();
  document.addEventListener("keydown", (ev) => {
    const typing = is_text_entry(document.activeElement);
    const mod = ev.ctrlKey || ev.metaKey;
    // 吹き出しが開いていれば、Esc はまずそれを閉じる（タスクの選択は外さない）
    if (ev.key === "Escape" && !ev.isComposing && !datepicker.input && open_popups().length) {
      close_popups();
      return;
    }
    // 入力欄の中では、文字の取り消しとしてブラウザに任せる
    // Ctrl+S：ブラウザの「名前を付けて保存」（HTML のダウンロード）を出さず、自動で保存していることを薄く知らせる。
    // 入力中でも同じ（入力した内容は欄を離れたときに保存される）
    if (mod && !ev.altKey && !ev.shiftKey && ev.key.toLowerCase() === "s") {
      ev.preventDefault();
      toast("このアプリは自動で保存しています（入力中の欄は、欄を離れると保存されます）", "faint");
      return;
    }
    if (mod && !typing && !ev.altKey) {
      const k = ev.key.toLowerCase();
      if (k === "z" && !ev.shiftKey) {
        ev.preventDefault();
        undo_redo("undo");
        return;
      }
      if (k === "y" || (k === "z" && ev.shiftKey)) {
        ev.preventDefault();
        undo_redo("redo");
        return;
      }
    }
    if (ev.key === "/" && !typing && !mod && state.tab === "library") {
      ev.preventDefault();
      focus_library_search();
    } else if (ev.key === "/" && !typing && !mod) {
      ev.preventDefault();
      begin_add("inbox");
    } else if (ev.key === "F2" && !typing && !mod) {
      ev.preventDefault();
      rename_by_f2();
    } else if (ev.key === "Delete" && !typing && !mod && state.tab === "gantt" && state.selectedDep) {
      ev.preventDefault();
      remove_selected_dependency();
    } else if (ev.key === "Escape" && !typing && state.selectedDep) {
      clear_dep_selection();
      render_detail();
    } else if (ev.key === "Delete" && !typing && !mod && state.tab === "gantt" && state.selected.size > 0) {
      ev.preventDefault();
      delete_tasks_confirm(visible_task_order().filter((id) => state.selected.has(id)));
    } else if (ev.key === "Escape" && !typing && clip.mode === "cut") {
      clear_cut();
      toast("切り取りをやめました");
    } else if (ev.key === "Escape" && !typing && (state.selectedId !== null || state.peerSel)) {
      select(null);
    } else if ((ev.key === "ArrowDown" || ev.key === "ArrowUp") && !mod && !ev.altKey && !ev.shiftKey && arrows_move_selection()) {
      ev.preventDefault();
      move_selection(ev.key === "ArrowDown" ? 1 : -1);
    }
  });

  // 開いたまま日付が変わっても表示が古くならないように、画面に戻ったら読み直す
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") reload();
  });

  setup_gantt();
  setup_list();
  setup_work();
  setup_jira();
  setup_databases();
  setup_alerts();
  setup_clipboard();
  setup_templates();
  setup_review();
  setup_people();
  setup_tag_drop();
  // 念のため：ドラッグしていないのに日付の吹き出し・ゴミ箱が残っていたら、次に押したときに片付ける
  document.addEventListener("pointerdown", () => {
    if (document.body.classList.contains("gantt_dragging")) return;
    document.querySelectorAll(".drag_label").forEach((e) => e.remove());
  }, true);
  // 落とし先（行・見出し）の外に出たら、前後の線や枠の印を消す
  document.addEventListener("dragover", (ev) => {
    if (dropMark.el && !(ev.target instanceof Element && ev.target.closest("[data-task_id], .gantt_header .gantt_name, #inbox_header, .peer_header"))) clear_drop_marks();
  });
  setup_single_tab();
  setup_library();
  // 画面を閉じたらアプリに知らせる（ほかに開いている画面がなければ、1 分ほどでアプリが終わる）
  window.addEventListener("pagehide", () => { navigator.sendBeacon("/api/bye"); });
  load_jira_config().then(() => render_detail());
  setup_detail();
  reload();
}

// ---------- 開くのは 1 つだけ ----------
// 同じブラウザで my_todo の画面がもう開いていたら、あとから開いた画面は閉じる（起動し直したとき・ブラウザが前のタブを戻したときなど）。
// 閉じられない画面（自分で開いたタブなど）は、ほかで開いていることを出して、操作できないようにする
function setup_single_tab() {
  if (!("BroadcastChannel" in window)) return;
  const channel = new BroadcastChannel("my_todo_screen");
  let duplicate = false;
  // 先に開いた画面だけが返事をする（同時に開いても、両方が閉じないように）
  const born = performance.timeOrigin;
  channel.onmessage = (ev) => {
    const m = ev.data || {};
    if (m.type === "hello" && !duplicate && born < m.born) channel.postMessage({ type: "here" });
    else if (m.type === "here" && !duplicate) {
      duplicate = true;
      channel.close();
      window.close();
      // 閉じられなかったとき
      setTimeout(() => {
        document.body.replaceChildren(el("p", { class: "duplicate_notice" },
          "my_todo はほかのタブで開いています。このタブは閉じてください。"));
      }, 300);
    }
  };
  channel.postMessage({ type: "hello", born });
}
