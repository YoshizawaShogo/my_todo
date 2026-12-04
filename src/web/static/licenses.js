"use strict";
// ライセンスタブ。このアプリが使っているソフトウェアと、その著作権の表示・ライセンスの文を出す。
// 中身は cargo-about で作って exe に埋め込んだ licenses.html（ひな形は about.hbs。作り方は about.toml の先頭）

let licensesHtml = null;

function render_licenses() {
  const body = $("licenses_body");
  if (licensesHtml === null) {
    body.replaceChildren(el("p", { class: "empty_hint" }, "読み込んでいます…"));
    fetch("/licenses.html").then((r) => r.text()).then((t) => { licensesHtml = t; render_licenses(); })
      .catch(() => body.replaceChildren(el("p", { class: "empty_hint warn" }, "ライセンスの一覧を読み込めませんでした")));
    return;
  }
  if (body.dataset.drawn) return; // 中身は変わらないので一度だけ入れる（開いた本文を閉じないように）
  body.dataset.drawn = "1";
  // アプリに埋め込んだ自分のファイルなので、そのまま HTML として入れる（クレートの名前などは cargo-about が escape 済み）
  body.innerHTML = `<h2>ライセンス</h2>${licensesHtml}`;
}
