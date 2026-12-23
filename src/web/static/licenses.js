"use strict";
// ライセンスタブ。上に my_todo 自体のライセンス（リポジトリの LICENSE-MIT・LICENSE-APACHE をそのまま）、
// 商標の注記、その下に使っているソフトウェアと、その著作権の表示・ライセンスの文を出す。
// 使っているソフトウェアの部分は cargo-about で作って exe に埋め込んだ licenses.html（ひな形は about.hbs。作り方は about.toml の先頭）

const SOURCE_URL = "https://github.com/YoshizawaShogo/my_todo";
let licensesParts = null; // { html, mit, apache }

function render_licenses() {
  const body = $("licenses_body");
  if (licensesParts === null) {
    body.replaceChildren(el("p", { class: "empty_hint" }, "読み込んでいます…"));
    const text = (path) => fetch(path).then((r) => { if (!r.ok) throw new Error(path); return r.text(); });
    Promise.all([text("/licenses.html"), text("/LICENSE-MIT"), text("/LICENSE-APACHE")])
      .then(([html, mit, apache]) => { licensesParts = { html, mit, apache }; render_licenses(); })
      .catch(() => body.replaceChildren(el("p", { class: "empty_hint warn" }, "ライセンスの一覧を読み込めませんでした")));
    return;
  }
  if (body.dataset.drawn) return; // 中身は変わらないので一度だけ入れる（開いた本文を閉じないように）
  body.dataset.drawn = "1";
  const own = (title, file, textBody) => el("details", { class: "license_own" },
    el("summary", {}, `${title}（${file}）`),
    el("pre", { class: "license_text" }, textBody));
  const rest = el("div");
  // アプリに埋め込んだ自分のファイルなので、そのまま HTML として入れる（クレートの名前などは cargo-about が escape 済み）
  rest.innerHTML = licensesParts.html;
  body.replaceChildren(
    el("h2", {}, "ライセンス"),
    el("section", { class: "license_block" },
      el("h3", {}, "my_todo のライセンス"),
      el("p", {}, "my_todo は、MIT License と Apache License 2.0 のどちらかを選んで使えます（MIT OR Apache-2.0）。"),
      el("p", {}, "ソースコード：",
        el("a", { href: SOURCE_URL, target: "_blank", rel: "noopener noreferrer" }, SOURCE_URL)),
      own("MIT License", "LICENSE-MIT", licensesParts.mit),
      own("Apache License 2.0", "LICENSE-APACHE", licensesParts.apache)),
    // 画面に名前を文字で出している製品の商標（ロゴ・製品のアイコンは使わない）
    el("section", { class: "license_block" },
      el("h3", {}, "商標"),
      el("p", {}, "Microsoft、Excel、PowerPoint、Windows、Word は、Microsoft グループの商標です。Jira は、Atlassian の商標です。そのほかの製品名も、それぞれの会社の商標です。"),
      el("p", {}, "my_todo は、これらの会社が作ったものでも、提携・公認を受けたものでもありません。")),
    rest);
}
