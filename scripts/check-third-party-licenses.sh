#!/bin/bash
# 画面の「ライセンス」に出す一覧（src/web/static/licenses.html）が、今の依存に追従しているか確認する。
# 依存を足したり更新したりしたら作り直してコミットする:
#   cargo about generate --offline --locked --fail about.hbs -o src/web/static/licenses.html
# 必要なツール: cargo install cargo-about --locked --features cli
set -euo pipefail
cd "$(dirname "$0")/.."

tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
cargo about generate --offline --locked --fail -o "$tmp" about.hbs
if ! cmp -s "$tmp" src/web/static/licenses.html; then
    echo "src/web/static/licenses.html is out of date. Regenerate it with:" >&2
    echo "  cargo about generate --offline --locked --fail about.hbs -o src/web/static/licenses.html" >&2
    exit 1
fi
