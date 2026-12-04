"use strict";
// 異常を知らせる。ヘッダーのタブの右に出す。
// - アプリ（my_todo.exe）と通信できない：赤い帯。5 秒ごとに確かめ、つながり直したら消して読み直す
// - 要確認の一覧：期限切れ・開始遅れ・次の予定を過ぎた・順番が逆（依存関係）・工数の記録漏れ（今週の過ぎた平日）
//   他の人の作業の遅れは一覧に出さない（自分の作業に影響するときは「順番が逆」で出る）

const alerts = {
  offline: false,
  build: null, // この画面を開いたときのアプリの版
  outdated: false, // アプリが新しくなったのに画面が古いまま
  open: false,
  todayOpen: false,
};

// ---------- 通信切れ ----------
/// 通信切れの印を付ける・消す。つながり直したときの読み直しは、5 秒ごとの確認からだけ行う
/// （操作の途中の api() から読み直すと、読み直しが二重に走るため）
function set_offline(off, { reload: doReload = true } = {}) {
  if (alerts.offline === off) return;
  alerts.offline = off;
  $("conn_alert").hidden = !off;
  if (!off) {
    toast("アプリと再びつながりました");
    if (doReload) reload();
  }
}

async function check_connection() {
  try {
    const res = await fetch("/api/about", { cache: "no-store", signal: AbortSignal.timeout(3000) });
    set_offline(!res.ok);
    // 日付が変わったら読み直す（期限切れなどの判定はサーバーが今日の日付で出すため）
    if (res.ok && state.board.today && state.board.today !== today_text()) reload();
    if (res.ok) {
      const about = await res.json();
      // 開いたときと版が違えば、画面が古い（アプリを新しくして起動し直した）
      if (alerts.build === null) alerts.build = about.build;
      else if (about.build !== alerts.build && !alerts.outdated) {
        alerts.outdated = true;
        $("outdated_alert").hidden = false;
      }
    }
  } catch {
    set_offline(true);
  }
}

// ---------- 要確認の一覧 ----------
/// 要確認の一覧。判定はサーバー（/board の alerts）で済んでいるので、id をタスクに直すだけ
function collect_alerts() {
  const a = state.board.alerts;
  const tasks = (ids) => ids.map((id) => state.byId.get(id)).filter(Boolean);
  return {
    overdue: tasks(a.overdue),
    late_start: tasks(a.late_start),
    next_overdue: tasks(a.next_overdue),
    // 自分のタスクどうしと、他の人のタスクとのつながり（自分のメモ）。どちらも自分のタスクの行として出す
    broken: [
      ...a.broken_dependencies.map((d) => ({ pre: state.byId.get(d.pre_id), post: state.byId.get(d.post_id) })).filter((d) => d.pre && d.post)
        .map(({ pre, post }) => ({ t: post, note: `「${pre.title}」が ${short_date(info(pre).dep_dates.end)} まで` })),
      ...broken_peer_links().map((l) => ({ t: state.byId.get(l.own_id), note: peer_link_broken_note(l) })).filter((x) => x.t),
    ],
    no_estimate: tasks(a.no_estimate),
    too_heavy: tasks(a.too_heavy),
    overload: a.overloaded_periods.map((p) => ({ ...p, tasks: tasks(p.task_ids) })),
    unrecorded: state.board.unrecorded_days,
  };
}

function render_alerts() {
  const g = collect_alerts();
  // 見積もりなしは数が多くなりがちで、ほかの警告を埋もれさせるので、ボタンの数には入れない（一覧の最後に出す）
  const main = g.overdue.length + g.late_start.length + g.next_overdue.length + g.broken.length +
    g.too_heavy.length + g.overload.length + g.unrecorded.length;
  const total = main + g.no_estimate.length;
  const btn = $("alert_button");
  btn.hidden = total === 0;
  btn.classList.toggle("quiet", main === 0);
  btn.textContent = main ? `⚠ 要確認 ${main}` : `見積もりなし ${g.no_estimate.length}`;
  btn.title = [
    g.overdue.length && `期限切れ ${g.overdue.length}`,
    g.late_start.length && `開始遅れ ${g.late_start.length}`,
    g.next_overdue.length && `次の予定を過ぎた ${g.next_overdue.length}`,
    g.broken.length && `順番が逆 ${g.broken.length}`,
    g.too_heavy.length && `期間に収まらない ${g.too_heavy.length}`,
    g.overload.length && `詰め込みすぎの期間 ${g.overload.length}`,
    g.no_estimate.length && `見積もりなし ${g.no_estimate.length}`,
    g.unrecorded.length && `工数の記録漏れ ${g.unrecorded.length} 日`,
  ].filter(Boolean).join("\n");
  if (total === 0) toggle_alert_panel(false);
  if (alerts.open) draw_alert_panel(g);
  render_today();
}

function toggle_alert_panel(open = !alerts.open) {
  if (open) toggle_today_panel(false);
  alerts.open = open;
  $("alert_panel").hidden = !open;
  if (open) draw_alert_panel(collect_alerts());
}

function draw_alert_panel(g) {
  const section = (title, hint, items) => items.length
    ? el("div", { class: "alert_group" },
      el("div", { class: "alert_title" }, `${title}（${items.length}）`, el("span", { class: "alert_hint" }, hint)),
      el("ul", {}, ...items))
    : null;
  const task_item = (t, note) => el("li", {},
    el("button", {
      type: "button",
      onclick: () => {
        toggle_alert_panel(false);
        select(t.id);
      },
    }, el("span", { class: "name" }, t.title), el("span", { class: "note" }, note)));
  const parts = [
    section("期限切れ", "終了予定日を過ぎた未完了", g.overdue.map((t) => task_item(t, `〜${short_date(t.planned_end)}`))),
    section("開始遅れ", "開始予定日を過ぎても未着手", g.late_start.map((t) => task_item(t, `${short_date(t.planned_start)} 開始予定`))),
    section("次の予定を過ぎた", "", g.next_overdue.map((t) => task_item(t, `▶ ${short_date(t.next_action_date)} ${t.next_action || ""}`))),
    section("順番が逆", "先のタスクが終わる前に、後のタスクを始める予定になっている", g.broken.map(({ t, note }) => task_item(t, note))),
    section("期間に収まらない", "見積もりが「期間の平日 × 1 日の時間」を超えている", g.too_heavy.map((t) => {
      const l = info(t).load;
      return task_item(t, `${fmt_hours(l.estimate_min)} を平日 ${l.weekdays} 日で`);
    })),
    section("詰め込みすぎの期間", "その期間に収めるタスクの残りの見積もりが、平日 × 1 日の時間に入らない", g.overload.map((p) => el("li", {},
      el("button", {
        type: "button",
        title: p.tasks.map((t) => t.title).join("\n"),
        onclick: () => {
          toggle_alert_panel(false);
          switch_tab("gantt");
          gantt.start = monday_of(add_days(p.start, -7));
          render_gantt();
        },
      }, el("span", { class: "name" }, `${short_date(p.start)}〜${short_date(p.end)}`),
        el("span", { class: "note" }, `${fmt_hours(p.total_min)} ／ 入るのは ${fmt_hours(p.capacity_min)}（${p.tasks.length} 件）`))))),
    section("工数の記録漏れ", "今週の過ぎた平日（使い始めた日から）で勤務時間が未記録", g.unrecorded.map((d) => el("li", {},
      el("button", {
        type: "button",
        onclick: () => {
          toggle_alert_panel(false);
          switch_tab("work");
          set_work_date(d);
        },
      }, el("span", { class: "name" }, short_date(d)), el("span", { class: "note" }, "工数記録を開く"))))),
    section("見積もりなし", "自分の未完了のタスク（「その他」も含む。見積もる癖をつけるため）", g.no_estimate.map((t) => task_item(t,
      t.planned_end ? `〜${short_date(t.planned_end)}` : t.planned_start ? `${short_date(t.planned_start)}〜`
        : path_titles(t).length ? path_titles(t).join(" › ") : t.is_inbox ? "「その他」" : ""))),
  ].filter(Boolean);
  $("alert_panel").replaceChildren(...parts);
}

// ---------- 今日すること ----------
/// 今日することの一覧（自分の未完了のタスク）。1 つのタスクは最初に当てはまった欄にだけ出す。
/// 過ぎてしまったもの（期限切れなど）は「要確認」に出すので、ここには出さない
function collect_today() {
  const l = state.board.today_list;
  const tasks = (ids) => ids.map((id) => state.byId.get(id)).filter(Boolean);
  return { end: tasks(l.end), next: tasks(l.next_action), start: tasks(l.start), during: tasks(l.during) };
}

function render_today() {
  const g = collect_today();
  const total = g.end.length + g.next.length + g.start.length + g.during.length;
  const btn = $("today_button");
  btn.hidden = total === 0;
  btn.textContent = `📅 今日すること ${total}`;
  btn.title = [
    g.end.length && `今日まで ${g.end.length}`,
    g.next.length && `今日の次の予定 ${g.next.length}`,
    g.start.length && `今日から ${g.start.length}`,
    g.during.length && `期間中 ${g.during.length}`,
  ].filter(Boolean).join("\n");
  if (total === 0) toggle_today_panel(false);
  if (alerts.todayOpen) draw_today_panel(g);
}

function toggle_today_panel(open = !alerts.todayOpen) {
  if (open) toggle_alert_panel(false);
  alerts.todayOpen = open;
  const panel = $("today_panel");
  panel.hidden = !open;
  // 一覧は「今日すること」のボタンの下に出す
  if (open) panel.style.left = `${$("today_button").offsetLeft}px`;
  if (open) draw_today_panel(collect_today());
}

function draw_today_panel(g) {
  const section = (title, hint, items) => items.length
    ? el("div", { class: "alert_group" },
      el("div", { class: "alert_title" }, `${title}（${items.length}）`, el("span", { class: "alert_hint" }, hint)),
      el("ul", {}, ...items))
    : null;
  const progress = (t) => {
    const pct = info(t).progress.percent;
    return pct > 0 || t.progress != null ? ` ${pct}%` : "";
  };
  const item = (t, note) => el("li", {},
    el("button", {
      type: "button",
      onclick: () => {
        toggle_today_panel(false);
        select(t.id);
      },
    }, el("span", { class: "name" }, t.title), el("span", { class: "note" }, note + progress(t))));
  $("today_panel").replaceChildren(...[
    section("今日まで", "終了予定日が今日", g.end.map((t) => item(t, t.planned_start ? `${short_date(t.planned_start)}〜` : ""))),
    section("今日の次の予定", "", g.next.map((t) => item(t, `▶ ${t.next_action || ""}`))),
    section("今日から", "開始予定日が今日", g.start.map((t) => item(t, t.planned_end ? `〜${short_date(t.planned_end)}` : ""))),
    section("期間中", "予定の期間が今日にかかっている（子を持つタスクは除く）", g.during.map((t) => item(t, `〜${short_date(t.planned_end)}`))),
  ].filter(Boolean));
}

function setup_alerts() {
  $("today_button").addEventListener("click", (ev) => {
    ev.stopPropagation();
    toggle_today_panel();
  });
  $("today_panel").addEventListener("click", (ev) => ev.stopPropagation());
  document.addEventListener("click", () => { if (alerts.todayOpen) toggle_today_panel(false); });
  $("alert_button").addEventListener("click", (ev) => {
    ev.stopPropagation();
    toggle_alert_panel();
  });
  $("alert_panel").addEventListener("click", (ev) => ev.stopPropagation());
  document.addEventListener("click", () => { if (alerts.open) toggle_alert_panel(false); });
  $("outdated_alert").addEventListener("click", () => location.reload());
  check_connection();
  setInterval(check_connection, 5000);
}
