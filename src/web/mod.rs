//! 127.0.0.1 だけで待ち受ける HTTP サーバー。画面（静的ファイル）と REST API を配信する。

mod api;

use std::net::{Ipv4Addr, SocketAddr};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use crate::error::{AppError, AppResult};
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rusqlite::Connection;

#[derive(Clone)]
pub struct AppState {
    /// 開いているデータベース。画面から別のファイルに切り替えられる
    pub conn: Arc<Mutex<Connection>>,
    /// 開いているデータベースの場所
    pub db_path: Arc<Mutex<std::path::PathBuf>>,
    /// Jira に送信中か（送信中はデータベースを切り替えない。送信の記録が別の DB に入らないように）
    pub jira_sending: Arc<std::sync::atomic::AtomicBool>,
    /// 待ち受けているポート（Host・Origin の確認に使う）
    pub port: u16,
    /// 画面が開いているか（画面を閉じたら自動で終わるため）
    pub activity: Arc<Activity>,
    /// 他の人のファイルを読んだ結果（ファイルの更新日時と大きさが変わるまで使い回す）
    pub peer_cache: Arc<Mutex<std::collections::HashMap<std::path::PathBuf, api::PeerCache>>>,
}

/// 画面を閉じてから、この時間だれも（別のタブ・読み直した画面も）つながってこなければ終わる。
/// 隠れているタブは定期の確認が 1 分に 1 回まで落とされるので、それより長くする
const EXIT_AFTER_CLOSE: std::time::Duration = std::time::Duration::from_secs(75);

/// 画面からの最後の要求と、画面が閉じられた時刻
pub struct Activity {
    last_seen: Mutex<std::time::Instant>,
    closed_at: Mutex<Option<std::time::Instant>>,
}

impl Activity {
    fn new() -> Self {
        Activity {
            last_seen: Mutex::new(std::time::Instant::now()),
            closed_at: Mutex::new(None),
        }
    }

    fn seen(&self) {
        *self.last_seen.lock().unwrap_or_else(|e| e.into_inner()) = std::time::Instant::now();
    }

    /// 画面が閉じられた（ページの pagehide で届く）
    pub fn closed(&self) {
        *self.closed_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    }

    /// 画面が閉じられたあと、決めた時間だれもつながってこなかったか
    fn should_exit(&self) -> bool {
        let closed = *self.closed_at.lock().unwrap_or_else(|e| e.into_inner());
        let last = *self.last_seen.lock().unwrap_or_else(|e| e.into_inner());
        closed.is_some_and(|c| last <= c && c.elapsed() >= EXIT_AFTER_CLOSE)
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index_html))
        .route("/{file}", get(static_file))
        .nest("/api", api::router())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            check_host_and_origin,
        ))
        .with_state(state)
}

/// 127.0.0.1 で待ち受けていても、ブラウザで開いた他のサイトから要求が届くことがある
/// （フォームでの POST や、DNS リバインディング）。Host が 127.0.0.1 か localhost の要求だけを受け付け、
/// Origin が付いているならこのアプリの画面からの要求だけを受け付ける
async fn check_host_and_origin(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let allowed = {
        let headers = req.headers();
        let header_str = |name| headers.get(name).and_then(|v| v.to_str().ok());
        let host_ok = header_str(header::HOST).is_some_and(|h| is_local_host(h, state.port));
        let origin_ok = match header_str(header::ORIGIN) {
            None => true,
            Some(origin) => origin
                .strip_prefix("http://")
                .is_some_and(|h| is_local_host(h, state.port)),
        };
        host_ok && origin_ok
    };
    if allowed {
        // 画面からの要求（閉じた知らせ以外）があれば、まだ開いている
        if req.uri().path().starts_with("/api/") && req.uri().path() != "/api/bye" {
            state.activity.seen();
        }
        next.run(req).await
    } else {
        (
            StatusCode::FORBIDDEN,
            "このアプリの画面からの要求だけを受け付けます",
        )
            .into_response()
    }
}

/// "127.0.0.1:8765" や "localhost:8765" か。ポートも自分のものに限る
/// （同じ PC の別のポートで動いているほかのアプリのページから、この API を呼ばせないため）
fn is_local_host(host: &str, port: u16) -> bool {
    let Some((name, p)) = host.rsplit_once(':') else {
        return false;
    };
    matches!(name, "127.0.0.1" | "localhost") && p.parse::<u16>() == Ok(port)
}

pub async fn serve(
    conn: Connection,
    db_path: std::path::PathBuf,
    port: u16,
    open_browser: bool,
    keep_running: bool,
) -> AppResult<()> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let url = format!("http://{addr}/");
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            // すでにこのアプリが起動しているなら、それをブラウザで開いて終わる（2 回目のダブルクリック）
            if is_my_todo_running(&url).await {
                println!("my_todo: すでに起動しています。ブラウザで {url} を開きます");
                if open_browser {
                    open_url(&url);
                    // ブラウザを開くコマンドが終わるのを少し待つ（すぐ終了すると開かないことがある）
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                return Ok(());
            }
            return Err(AppError::io(
                format!(
                    "{addr} で待ち受けできません（ほかのアプリがポート {port} を使っているかもしれません。--port で別の番号を指定できます）"
                ),
                e,
            ));
        }
    };
    let state = AppState {
        conn: Arc::new(Mutex::new(conn)),
        db_path: Arc::new(Mutex::new(crate::config::normalize(&db_path))),
        jira_sending: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        port,
        activity: Arc::new(Activity::new()),
        peer_cache: Arc::default(),
    };
    // 画面を閉じたら終わる（--keep_running のときは終わらない）。Jira に送信中は待つ
    let watch = state.clone();
    let closed_for_good = async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            if !keep_running
                && watch.activity.should_exit()
                && !watch.jira_sending.load(std::sync::atomic::Ordering::SeqCst)
            {
                println!("my_todo: 画面が閉じられたので終了します");
                return;
            }
        }
    };
    // 先に要求を受け付け始め、ブラウザから実際に開けるようになってから案内する
    let server = tokio::spawn(async move {
        axum::serve(listener, router(state))
            .with_graceful_shutdown(async {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    () = closed_for_good => {}
                }
            })
            .await
    });
    wait_until_reachable(&url).await;
    println!(
        "my_todo {}（版 {}）: {url} で起動しました（Ctrl+C で終了）",
        env!("CARGO_PKG_VERSION"),
        build_id()
    );
    if open_browser {
        open_url(&url);
    }
    server.await??;
    Ok(())
}

/// そのポートで動いているのがこのアプリか（/api/about が my_todo の形で返るか）
async fn is_my_todo_running(url: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .no_proxy()
        .build()
    else {
        return false;
    };
    match client.get(format!("{url}api/about")).send().await {
        Ok(res) => res
            .json::<serde_json::Value>()
            .await
            .is_ok_and(|v| v.get("version").is_some() && v.get("db_path").is_some()),
        Err(_) => false,
    }
}

/// WSL では、Windows 側のブラウザから WSL 内のサーバーへの中継が、待ち受けを始めてから
/// 0.3〜1 秒ほど遅れて始まる。その前にブラウザを開くと「ページがありません」になるので、
/// Windows 側の curl.exe で実際につながるまで待つ（最大 10 秒）。WSL 以外では待たない
async fn wait_until_reachable(url: &str) {
    #[cfg(all(unix, not(target_os = "macos")))]
    if is_wsl() {
        let url = url.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            let started = std::time::Instant::now();
            while started.elapsed() < std::time::Duration::from_secs(10) {
                let ok = Command::new("curl.exe")
                    .args(["-s", "-o", "NUL", "--max-time", "1", &url])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                match ok {
                    Ok(s) if s.success() => return,
                    Ok(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
                    // curl.exe が使えない環境では、中継が始まるくらいの時間だけ待つ
                    Err(_) => {
                        std::thread::sleep(std::time::Duration::from_millis(1500));
                        return;
                    }
                }
            }
        })
        .await;
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = url;
}

/// 既定のブラウザで開く。開けなければ URL を案内する。
/// 開くコマンドの出力は捨て、終了を待つのは別スレッドで行う。
fn open_url(url: &str) {
    let url = url.to_string();
    std::thread::spawn(move || {
        let ok = browser_command(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            println!("my_todo: ブラウザで {url} を開いてください");
        }
    });
}

#[cfg(windows)]
fn browser_command(url: &str) -> Command {
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", "start", "", url]);
    cmd
}

#[cfg(target_os = "macos")]
fn browser_command(url: &str) -> Command {
    let mut cmd = Command::new("open");
    cmd.arg(url);
    cmd
}

#[cfg(all(unix, not(target_os = "macos")))]
fn browser_command(url: &str) -> Command {
    if is_wsl() {
        // WSL では Windows 側の既定ブラウザで開く。
        // Linux 側のディレクトリのままだと cmd.exe が警告を出すので、C: に移ってから実行する
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/C", "start", "", url]);
        if std::path::Path::new("/mnt/c").is_dir() {
            cmd.current_dir("/mnt/c");
        }
        cmd
    } else {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(url);
        cmd
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn is_wsl() -> bool {
    std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .is_ok_and(|r| r.to_lowercase().contains("microsoft"))
}

/// 画面のファイル。すべて .exe に埋め込む
const STATIC_FILES: &[(&str, &str, &str)] = &[
    (
        "alerts.js",
        "text/javascript",
        include_str!("static/alerts.js"),
    ),
    ("app.js", "text/javascript", include_str!("static/app.js")),
    (
        "people.js",
        "text/javascript",
        include_str!("static/people.js"),
    ),
    (
        "clipboard.js",
        "text/javascript",
        include_str!("static/clipboard.js"),
    ),
    (
        "templates.js",
        "text/javascript",
        include_str!("static/templates.js"),
    ),
    (
        "database.js",
        "text/javascript",
        include_str!("static/database.js"),
    ),
    (
        "datepicker.js",
        "text/javascript",
        include_str!("static/datepicker.js"),
    ),
    (
        "gantt.js",
        "text/javascript",
        include_str!("static/gantt.js"),
    ),
    ("help.js", "text/javascript", include_str!("static/help.js")),
    (
        "history.js",
        "text/javascript",
        include_str!("static/history.js"),
    ),
    (
        "licenses.js",
        "text/javascript",
        include_str!("static/licenses.js"),
    ),
    // my_todo 自体のライセンス（リポジトリのものをそのまま。ライセンスタブに出す）
    (
        "LICENSE-MIT",
        "text/plain; charset=utf-8",
        include_str!("../../LICENSE-MIT"),
    ),
    (
        "LICENSE-APACHE",
        "text/plain; charset=utf-8",
        include_str!("../../LICENSE-APACHE"),
    ),
    // 使っているソフトウェアのライセンス（cargo-about で作る。about.toml を参照）
    (
        "licenses.html",
        "text/html; charset=utf-8",
        include_str!("static/licenses.html"),
    ),
    ("jira.js", "text/javascript", include_str!("static/jira.js")),
    ("list.js", "text/javascript", include_str!("static/list.js")),
    ("work.js", "text/javascript", include_str!("static/work.js")),
    (
        "review.js",
        "text/javascript",
        include_str!("static/review.js"),
    ),
    ("style.css", "text/css", include_str!("static/style.css")),
    (
        "favicon.svg",
        "image/svg+xml",
        include_str!("static/favicon.svg"),
    ),
];

/// 版の印。.exe に埋め込んだ画面のファイルとバージョンから計算するハッシュ（16 進 8 桁）。
/// 画面が変われば変わり、同じ版なら起動し直しても変わらない。画面が古い版のままか見分けるのに使う。
/// （ビルドスクリプトを使わずに、実行時に 1 回だけ計算する）
pub fn build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        // FNV-1a（64 ビット）。暗号ではなく、変わったかどうかを見分けるためだけ
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |bytes: &[u8]| {
            for b in bytes {
                h ^= u64::from(*b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        feed(env!("CARGO_PKG_VERSION").as_bytes());
        feed(INDEX_HTML.as_bytes());
        for (name, _, body) in STATIC_FILES {
            feed(name.as_bytes());
            feed(body.as_bytes());
        }
        format!("{:08x}", h >> 32)
    })
}

async fn index_html() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            // 古い画面をブラウザに覚えさせない（アプリを新しくしたら必ず新しい画面になるように）
            (header::CACHE_CONTROL, "no-store"),
        ],
        INDEX_HTML,
    )
}

const INDEX_HTML: &str = include_str!("static/index.html");

async fn static_file(Path(file): Path<String>) -> Response {
    match STATIC_FILES.iter().find(|(name, _, _)| *name == file) {
        Some((_, mime, body)) => (
            [
                (header::CONTENT_TYPE, format!("{mime}; charset=utf-8")),
                (header::CACHE_CONTROL, "no-store".to_string()),
            ],
            *body,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::is_local_host;

    #[test]
    fn host_must_be_local_and_same_port() {
        assert!(is_local_host("127.0.0.1:8765", 8765));
        assert!(is_local_host("localhost:8765", 8765));
        assert!(!is_local_host("localhost:3000", 8765));
        assert!(!is_local_host("localhost", 8765));
        assert!(!is_local_host("evil.example.com:8765", 8765));
        assert!(!is_local_host("127.0.0.1.evil.example.com:8765", 8765));
    }
}
