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

/// my_todo 専用のブラウザが終わった（窓を閉じた）ときは、読み直しを待たずにすぐ終わる
const EXIT_AFTER_WINDOW_CLOSE: std::time::Duration = std::time::Duration::from_secs(3);

/// 画面からの最後の要求と、画面が閉じられた時刻
pub struct Activity {
    last_seen: Mutex<std::time::Instant>,
    closed_at: Mutex<Option<std::time::Instant>>,
    /// my_todo 専用のブラウザが終わった（窓を閉じた）
    window_gone: std::sync::atomic::AtomicBool,
}

impl Activity {
    fn new() -> Self {
        Activity {
            last_seen: Mutex::new(std::time::Instant::now()),
            closed_at: Mutex::new(None),
            window_gone: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn seen(&self) {
        *self.last_seen.lock().unwrap_or_else(|e| e.into_inner()) = std::time::Instant::now();
    }

    /// 画面が閉じられた（ページの pagehide で届く）
    pub fn closed(&self) {
        *self.closed_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    }

    /// my_todo 専用の窓が閉じられた（そのブラウザが終わった）
    #[cfg_attr(not(windows), allow(dead_code))]
    fn window_closed(&self) {
        self.window_gone
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.closed();
    }

    /// 画面が閉じられたあと、決めた時間だれもつながってこなかったか
    fn should_exit(&self) -> bool {
        let closed = *self.closed_at.lock().unwrap_or_else(|e| e.into_inner());
        let last = *self.last_seen.lock().unwrap_or_else(|e| e.into_inner());
        let wait = if self.window_gone.load(std::sync::atomic::Ordering::SeqCst) {
            EXIT_AFTER_WINDOW_CLOSE
        } else {
            EXIT_AFTER_CLOSE
        };
        closed.is_some_and(|c| last <= c && c.elapsed() >= wait)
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
            // すでにこのアプリが起動しているなら、その窓を手前に出して終わる（2 回目のダブルクリック）。
            // 窓がなければ（閉じたばかり・--no_open で起動した）開く
            if is_my_todo_running(&url).await {
                println!("my_todo: すでに起動しています。{url} の窓を出します");
                if open_browser && !focus_app_window() {
                    // 窓に my_todo の印を付け終わるまで待ってから終わる
                    match open_app_window(&url, None) {
                        Some(pid) => {
                            let _ =
                                tokio::task::spawn_blocking(move || adopt_first_window(pid)).await;
                        }
                        // ブラウザを開くコマンドが終わるのを少し待つ（すぐ終了すると開かないことがある）
                        None => tokio::time::sleep(std::time::Duration::from_secs(2)).await,
                    }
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
    let activity = state.activity.clone();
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
        let _ = open_app_window(&url, Some(activity));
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

/// 起動したばかりのブラウザがこれより早く終わったら、窓を閉じたのではなく、
/// すでに動いている同じブラウザに開くのを任せて終わっただけとみなす
#[cfg(windows)]
const HANDED_OFF_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

/// 前に閉じたときの窓の大きさと場所（ブラウザの単位のまま。最大化していたら、その前の大きさ）
#[cfg(any(windows, test))]
#[derive(Debug, PartialEq)]
struct SavedWindow {
    left: i64,
    top: i64,
    width: i64,
    height: i64,
    maximized: bool,
}

/// ブラウザの設定（JSON）から、my_todo の窓の記録を読む。
/// Chromium は閉じたときに記録するが、名前（127.0.0.1_/）の点を区切りとして入れ子に書いてしまい、
/// 開くときに自分では見つけられない。なので、こちらで読んで開くときに渡す
#[cfg(any(windows, test))]
fn saved_window(preferences: &str) -> Option<SavedWindow> {
    let all: serde_json::Value = serde_json::from_str(preferences).ok()?;
    let apps = all.pointer("/browser/app_window_placement")?;
    let saved = apps
        .get("127.0.0.1_/")
        .or_else(|| apps.pointer("/127/0/0/1_~1"))?;
    let n = |key: &str| saved.get(key)?.as_i64();
    let (left, top) = (n("left")?, n("top")?);
    let window = SavedWindow {
        left,
        top,
        width: n("right")? - left,
        height: n("bottom")? - top,
        maximized: saved.get("maximized")?.as_bool()?,
    };
    (window.width >= 200 && window.height >= 150).then_some(window)
}

/// 既定のブラウザの my_todo 専用の窓で開く（Windows）。--app で、タブもアドレス欄もない my_todo を見るためだけの窓にする。
/// 画面の中のリンクはこの窓では開かず、ふだんの既定のブラウザで開く（open_external。ログインの情報はそちらにあるため）。
/// 既定のブラウザが Chrome・Edge など（Chromium 系）なら、ふだんの窓と混ざらないよう、設定・履歴・ログインの置き場所
/// （プロファイル）を my_todo 専用にし、その窓に my_todo の印を付けて、タスクバーでは my_todo として並べる（win::adopt_windows_of）。
/// そのブラウザが終わったら（窓を閉じたら）`activity` に知らせて、アプリもすぐ終わる。
/// 戻り値は起動したブラウザのプロセス番号。Chromium 系でなければ（Firefox など）、ふつうに既定のブラウザで開く
#[cfg(windows)]
fn open_app_window(url: &str, activity: Option<Arc<Activity>>) -> Option<u32> {
    let Some((browser, profile)) = default_chromium_browser() else {
        open_url(url);
        return None;
    };
    let saved = std::fs::read_to_string(profile.join("Default").join("Preferences"))
        .ok()
        .and_then(|text| saved_window(&text));
    // 前に閉じたときの大きさと場所で開く。記録がなければ（最初の 1 回）最大化する。
    // 最大化は大きさと一緒に渡すと効かないので、開いてから win::settle_window がする
    let size = match &saved {
        Some(w) => vec![
            format!("--window-position={},{}", w.left, w.top),
            format!("--window-size={},{}", w.width, w.height),
        ],
        None => vec!["--start-maximized".to_string()],
    };
    let spawned = Command::new(browser)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(["--no-first-run", "--no-default-browser-check"])
        .args(size)
        .arg(format!("--app={url}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(_) => {
            open_url(url);
            return None;
        }
    };
    let pid = child.id();
    if let Some(w) = saved {
        std::thread::spawn(move || crate::win::settle_window(pid, w.maximized));
    }
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    // 窓に印を付ける。あとから開いた窓（タブを引き出したときなど）にも付けるので、ブラウザが動いている間は見回る
    let watching = running.clone();
    std::thread::spawn(move || {
        while watching.load(std::sync::atomic::Ordering::SeqCst) {
            crate::win::adopt_windows_of(pid);
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    });
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let _ = child.wait();
        running.store(false, std::sync::atomic::Ordering::SeqCst);
        if let Some(a) = activity
            && started.elapsed() >= HANDED_OFF_WITHIN
        {
            a.window_closed();
        }
    });
    Some(pid)
}

#[cfg(not(windows))]
fn open_app_window(url: &str, _activity: Option<Arc<Activity>>) -> Option<u32> {
    open_url(url);
    None
}

/// 2 回目の起動でブラウザを開いたとき、exe が終わる前に、その窓に my_todo の印を付けておく（最大 15 秒待つ）
#[cfg(windows)]
fn adopt_first_window(pid: u32) {
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(15) {
        if crate::win::adopt_windows_of(pid) > 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

#[cfg(not(windows))]
fn adopt_first_window(_pid: u32) {}

/// すでに開いている my_todo の窓を手前に出す。なければ false
#[cfg(windows)]
fn focus_app_window() -> bool {
    crate::win::focus_app_window()
}

#[cfg(not(windows))]
fn focus_app_window() -> bool {
    false
}

/// 既定のブラウザ（http を開くもの）が Chromium 系なら、その exe と my_todo 専用のプロファイルの置き場所
/// （%LOCALAPPDATA%\my_todo\browser\chrome など、ブラウザごと）
#[cfg(windows)]
fn default_chromium_browser() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let prog_id = reg_value(
        r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\http\UserChoice",
        Some("ProgId"),
    )?;
    // 例："C:\Program Files\Google\Chrome\Application\chrome.exe" --single-argument %1
    let command = reg_value(&format!(r"HKCR\{prog_id}\shell\open\command"), None)?;
    let exe = command.strip_prefix('"')?.split('"').next()?;
    let exe = std::path::PathBuf::from(exe);
    let name = exe.file_stem()?.to_str()?.to_lowercase();
    if !CHROMIUM_BROWSERS.contains(&name.as_str()) || !exe.is_file() {
        return None;
    }
    let profile = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join("my_todo")
        .join("browser")
        .join(name);
    Some((exe, profile))
}

/// プロファイルの置き場所（--user-data-dir）を指定できる、Chromium 系のブラウザ
#[cfg(windows)]
const CHROMIUM_BROWSERS: &[&str] = &["chrome", "msedge", "brave", "vivaldi", "chromium"];

/// レジストリの値（文字列）を reg.exe で読む。`name` が None なら既定の値
#[cfg(windows)]
fn reg_value(key: &str, name: Option<&str>) -> Option<String> {
    let mut cmd = Command::new("reg.exe");
    cmd.args(["query", key]);
    match name {
        Some(n) => cmd.args(["/v", n]),
        None => cmd.arg("/ve"),
    };
    // 窓のないアプリから呼ぶので、黒い窓が一瞬出ないようにする（CREATE_NO_WINDOW）
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let out = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // 値の行：「    ProgId    REG_SZ    ChromeHTML」
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.split_once("REG_SZ").map(|(_, v)| v.trim().to_string()))
        .filter(|v| !v.is_empty())
}

/// 資料・リンクを開けなかったわけ
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum OpenError {
    /// 置き場にはつながるのに、そのファイル・フォルダがない（移動・改名・削除）
    NotFound,
    /// サーバーやドライブにつながらない（ファイルがないとは限らない）
    NotConnected,
    Other(String),
}

impl OpenError {
    pub fn message(self) -> String {
        match self {
            Self::NotFound => {
                "ファイルが見つかりません（移動したか、名前が変わったかもしれません）".into()
            }
            Self::NotConnected => {
                "置き場につながりません（ネットワークや VPN を確かめてください）".into()
            }
            Self::Other(m) => m,
        }
    }
}

/// 画面の中のリンク（関連資料・Jira など）を、ふだんの既定のブラウザで開く。ファイルの場所なら、Windows がそのファイルを開く。
/// my_todo 専用の窓のプロファイルにはログインの情報がないので、そこでは開かない。
/// `url` は呼ぶ側で整えた URL かファイルの場所（normalize_url を通したもの）
pub fn open_external(url: &str) -> Result<(), OpenError> {
    #[cfg(windows)]
    {
        crate::win::shell_open(url)
    }
    #[cfg(not(windows))]
    {
        #[cfg(all(unix, not(target_os = "macos")))]
        let can = !crate::service::link_service::is_local_path(url) || is_wsl();
        #[cfg(target_os = "macos")]
        let can = !crate::service::link_service::is_local_path(url);
        if !can {
            return Err(OpenError::Other(
                "この環境では Windows のファイルの場所は開けません".into(),
            ));
        }
        let mut cmd = external_command(url);
        std::thread::spawn(move || {
            let _ = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
        Ok(())
    }
}

/// WSL では、cmd の start は & などを命令の区切りとして読むので使わず、URL をそのまま渡せる方法で開く
#[cfg(not(windows))]
fn external_command(url: &str) -> Command {
    #[cfg(all(unix, not(target_os = "macos")))]
    if !is_wsl() {
        return browser_command(url);
    }
    #[cfg(target_os = "macos")]
    return browser_command(url);
    #[allow(unreachable_code)]
    {
        let mut cmd = Command::new("rundll32.exe");
        cmd.args(["url.dll,FileProtocolHandler", url]);
        #[cfg(unix)]
        if std::path::Path::new("/mnt/c").is_dir() {
            cmd.current_dir("/mnt/c");
        }
        cmd
    }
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
        "library.js",
        "text/javascript",
        include_str!("static/library.js"),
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
    use super::{SavedWindow, saved_window};

    #[test]
    fn host_must_be_local_and_same_port() {
        assert!(is_local_host("127.0.0.1:8765", 8765));
        assert!(is_local_host("localhost:8765", 8765));
        assert!(!is_local_host("localhost:3000", 8765));
        assert!(!is_local_host("localhost", 8765));
        assert!(!is_local_host("evil.example.com:8765", 8765));
        assert!(!is_local_host("127.0.0.1.evil.example.com:8765", 8765));
    }

    #[test]
    fn saved_window_is_read_from_nested_or_plain_key() {
        let place = r#"{"left":200,"top":120,"right":1300,"bottom":880,"maximized":true}"#;
        let want = Some(SavedWindow {
            left: 200,
            top: 120,
            width: 1100,
            height: 760,
            maximized: true,
        });
        let of = |apps: String| {
            saved_window(&format!(
                r#"{{"browser":{{"app_window_placement":{apps}}}}}"#
            ))
        };
        // Chromium が点で入れ子にした形と、直ったときの形
        assert_eq!(
            of(format!(r#"{{"127":{{"0":{{"0":{{"1_/":{place}}}}}}}}}"#)),
            want
        );
        assert_eq!(of(format!(r#"{{"127.0.0.1_/":{place}}}"#)), want);
        // 記録がない・こわれている・小さすぎるときは使わない
        assert_eq!(of("{}".into()), None);
        assert_eq!(saved_window("こわれた"), None);
        assert_eq!(
            of(
                r#"{"127.0.0.1_/":{"left":0,"top":0,"right":50,"bottom":20,"maximized":false}}"#
                    .into()
            ),
            None
        );
    }
}
