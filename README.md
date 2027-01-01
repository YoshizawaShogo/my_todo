# my_todo

自分の工数を自分のために管理する、Rust 製のローカル Web アプリ。タスクを線表で並べ、1 日の工数を記録し、必要なら Jira と同期する。データは手元の SQLite ファイル 1 つに入る。

操作の説明はアプリの「ヘルプ」タブにある。仕様と構成は [docs/design.md](docs/design.md)、なぜそう作ったかは [docs/design_intent.md](docs/design_intent.md)。

## ダウンロード

[Releases](https://github.com/YoshizawaShogo/my_todo/releases) の `my_todo.exe` を、好きなフォルダに置いてダブルクリックで使う。exe は GitHub Actions がこのリポジトリのソースから作っている。

ダウンロードしたものが同じファイルかは、PowerShell で SHA-256 を出して、Releases に書いてある値と見比べる。

```
Get-FileHash my_todo.exe
```

[GitHub CLI](https://cli.github.com/) があれば、このリポジトリで作られた exe だという証明書も確かめられる。

```
gh attestation verify my_todo.exe --repo YoshizawaShogo/my_todo
```

新しい版を配るときは、`Cargo.toml` の `version` を上げてコミットし、同じ番号のタグ（`v0.1.0` など）を push する。

## 起動

```
cargo run --release
```

`http://127.0.0.1:8765/` で待ち受け、画面が自動で開く（Windows では既定のブラウザの my_todo 専用の窓。タスクバーでは my_todo として並ぶ）。127.0.0.1 以外からは接続できない。画面を閉じると自動で終わる。

| オプション | 説明 |
| --- | --- |
| `--db <PATH>` | データベースファイル（既定：前回開いたファイル、なければ実行ファイルと同じ場所の `my_todo.db`） |
| `--port <PORT>` | 待ち受けポート（既定：8765） |
| `--no_open` | 起動時に画面を開かない |
| `--keep_running` | 画面を閉じても終了しない |

`my_todo mcp` で MCP サーバーとして動く（設定例はヘルプタブ）。

## Windows 向けビルド

単一の `my_todo.exe` になる。好きなフォルダに置いてダブルクリックで使う。

```
rustup target add x86_64-pc-windows-gnu
sudo apt install mingw-w64
cargo build --release --target x86_64-pc-windows-gnu
```

Windows 上なら `cargo build --release`。

## 確認

```
cargo test
cargo clippy --all-targets
cargo deny check
```

## ライセンス

MIT または Apache-2.0 のどちらか（[LICENSE-MIT](LICENSE-MIT)・[LICENSE-APACHE](LICENSE-APACHE)）。
