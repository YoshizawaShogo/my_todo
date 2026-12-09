"use strict";
// 「操作履歴」タブ：Ctrl+Z で元に戻せる操作の記録（undo_step。新しいほうから 200 件まで）を新しい順に見せる。
// 見るだけ。ここからは戻さない（戻したいときは Ctrl+Z か、もう一度同じ操作をしてもらう）。
// 1 つのタスクの操作は、押すとそのタスクを開く（消したタスクは押せない）

let historyItems = null; // 最後に読んだ一覧（描き直しのたびに読み直し、変わったときだけ描き直す）
let historyDrawn = ""; // 描いた一覧の JSON

function render_history() {
  if (historyItems !== null) draw_history();
  api("GET", "/history").then((items) => {
    historyItems = items;
    if (state.tab === "history") draw_history();
  }).catch(() => {
    if (historyItems === null) $("history_body").replaceChildren(el("p", { class: "empty_hint warn" }, "履歴を読み込めませんでした"));
  });
}

function draw_history() {
  // タスクの名前が変わったり消えたりしても押せるかが変わるので、タスクの有無も見比べる
  const key = JSON.stringify(historyItems) + "|" + historyItems.map((h) => h.task_id !== null && state.byId.has(h.task_id) ? 1 : 0).join("");
  if (key === historyDrawn) return;
  historyDrawn = key;

  const row = (h) => {
    const time = h.at ? h.at.slice(11, 16) : "";
    const canOpen = h.task_id !== null && state.byId.has(h.task_id);
    const label = canOpen
      ? el("button", { type: "button", class: "history_open", title: "このタスクを開く", onclick: () => select(h.task_id) }, h.label)
      : el("span", { class: "history_label" }, h.label);
    return el("li", { class: "history_row" + (h.undone ? " undone" : "") },
      el("span", { class: "history_time" }, time), label);
  };

  const undone = historyItems.filter((h) => h.undone);
  const done = historyItems.filter((h) => !h.undone);
  const parts = [
    el("h2", {}, "操作履歴"),
    el("p", { class: "history_hint" }, "Ctrl+Z で元に戻せる操作の記録です（新しいほうから 200 件まで）。見るだけで、ここからは戻せません。戻したいときは Ctrl+Z を押すか、もう一度同じ操作をしてください。タスクの名前を押すと、そのタスクを開きます。"),
  ];
  if (historyItems.length === 0) {
    parts.push(el("p", { class: "empty_hint" }, "まだ操作の記録はありません"));
  } else {
    if (undone.length) {
      parts.push(el("h3", {}, "取り消した操作（Ctrl+Y でやり直せる）"),
        el("ul", { class: "history_list" }, ...undone.map(row)));
    }
    parts.push(el("div", { class: "history_now" }, "いまここ"));
    // 日付ごとにまとめる（記録し始める前の操作は時刻がない）
    const today = today_text();
    let current = null;
    let list = null;
    for (const h of done) {
      const d = h.at ? h.at.slice(0, 10) : "";
      if (d !== current || list === null) {
        current = d;
        list = el("ul", { class: "history_list" });
        parts.push(el("h3", {}, d === "" ? "時刻なし（記録し始める前の操作）" : short_date(d) + (d === today ? " 今日" : "")), list);
      }
      list.append(row(h));
    }
  }
  $("history_body").replaceChildren(...parts);
}
