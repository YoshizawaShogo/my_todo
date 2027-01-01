// Windows では窓（コンソール）を出さないアプリとして作る。画面はブラウザで開き、
// 画面を閉じると自動で終わる。エラーはダイアログで知らせる
#![cfg_attr(windows, windows_subsystem = "windows")]

#[macro_use]
mod str_enum;

mod config;
mod db;
mod error;
mod file_dialog;
mod jira;
mod link_title;
mod mcp;
mod model;
mod peer;
mod service;
mod web;

use std::path::PathBuf;

use error::{AppError, AppResult};

const USAGE: &str = "\
使い方: my_todo [serve] [オプション]

サブコマンド:
  serve            ローカル Web アプリを起動する（既定）
  mcp              MCP サーバーとして標準入出力で待ち受ける（AI から使う）

オプション:
  --db <PATH>      データベースファイル（既定: 前回開いたファイル。初めてなら実行ファイルと
                   同じ場所の my_todo.db。target/ 配下から起動したときはカレントディレクトリ）
  --port <PORT>    待ち受けポート（既定: 8765。127.0.0.1 のみ）
  --no_open        起動時に画面を開かない
  --keep_running   画面を閉じても終了しない（既定は、閉じて 1 分ほどで終了する）
  -h, --help       この説明を表示する";

#[derive(PartialEq)]
enum Mode {
    Serve,
    Mcp,
}

struct Options {
    mode: Mode,
    /// --db で指定したとき
    db_path: Option<PathBuf>,
    port: u16,
    open_browser: bool,
    keep_running: bool,
}

/// 既定は実行ファイルと同じ場所の my_todo.db。
/// ただし cargo run などで target/debug・target/release から起動したときは、
/// cargo clean でデータが消えないようにカレントディレクトリに置く。
fn default_db_path() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()));
    match exe_dir {
        Some(dir) if !is_cargo_target_dir(&dir) => dir.join("my_todo.db"),
        _ => PathBuf::from("my_todo.db"),
    }
}

fn is_cargo_target_dir(dir: &std::path::Path) -> bool {
    dir.ancestors()
        .any(|d| d.file_name().is_some_and(|n| n == "target"))
}

fn args_error(msg: &str) -> AppError {
    AppError::Args(msg.to_string())
}

fn parse_args() -> AppResult<Option<Options>> {
    let mut opts = Options {
        mode: Mode::Serve,
        db_path: None,
        port: 8765,
        open_browser: true,
        keep_running: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "serve" => opts.mode = Mode::Serve,
            "mcp" => opts.mode = Mode::Mcp,
            "--db" => {
                let v = args.next();
                opts.db_path = Some(v.ok_or_else(|| args_error("--db に値がありません"))?.into());
            }
            "--port" => {
                opts.port = args
                    .next()
                    .ok_or_else(|| args_error("--port に値がありません"))?
                    .parse()
                    .map_err(|_| args_error("--port は数値で指定してください"))?
            }
            "--no_open" => opts.open_browser = false,
            "--keep_running" => opts.keep_running = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            other => return Err(args_error(&format!("不明な引数です: {other}\n\n{USAGE}"))),
        }
    }
    Ok(Some(opts))
}

/// 開くデータベース：--db の指定 → 前回開いたファイル → 実行ファイルと同じ場所
fn resolve_db_path(opts: &Options) -> PathBuf {
    opts.db_path
        .clone()
        .or_else(|| config::Config::load().last_db())
        .unwrap_or_else(default_db_path)
}

fn main() {
    #[cfg(windows)]
    win::attach_parent_console();
    // 窓がないので、アプリ自体が終わってしまう異常（main スレッドの panic）はダイアログで知らせる。
    // 要求ごとの処理（tokio のワーカー）の panic はアプリが続くので出さない
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        if std::thread::current().name() == Some("main") {
            show_error(&format!("my_todo が異常終了しました。\n\n{info}"));
        }
    }));
    let result = tokio::runtime::Runtime::new()
        .map_err(|e| AppError::io("非同期処理の準備ができません", e))
        .and_then(|rt| rt.block_on(run()));
    if let Err(e) = result {
        eprintln!("my_todo: エラー: {e}");
        show_error(&format!("my_todo を起動できませんでした。\n\n{e}"));
        std::process::exit(1);
    }
}

/// エラーをダイアログで出す（Windows のみ）。AI（MCP）から起動されたときは、
/// 相手のプロセスを止めないよう出さずに標準エラーだけにする
fn show_error(msg: &str) {
    if std::env::args().any(|a| a == "mcp") {
        return;
    }
    #[cfg(windows)]
    win::message_box(msg);
    #[cfg(not(windows))]
    let _ = msg;
}

async fn run() -> AppResult<()> {
    let Some(opts) = parse_args()? else {
        return Ok(());
    };
    let db_path = resolve_db_path(&opts);
    let conn = db::open(&db_path)?;
    config::remember_db(&db_path);
    match opts.mode {
        // 標準出力は JSON-RPC 専用なので、案内は標準エラーへ
        Mode::Mcp => {
            eprintln!("my_todo mcp: データベース {}", db_path.display());
            tokio::task::block_in_place(|| mcp::run(&conn))
        }
        Mode::Serve => {
            println!("my_todo: データベース {}", db_path.display());
            web::serve(
                conn,
                db_path,
                opts.port,
                opts.open_browser,
                opts.keep_running,
            )
            .await
        }
    }
}

/// Windows の API を呼ぶところ（ここだけ unsafe を許す）
#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use windows_sys::Win32::Foundation::{
        GetLastError, HWND, INVALID_HANDLE_VALUE, LPARAM, WPARAM,
    };
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow};
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::Shell::PropertiesSystem::SHGetPropertyStoreForWindow;
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GW_OWNER, GetClassNameW, GetForegroundWindow, GetWindow,
        GetWindowTextLengthW, GetWindowThreadProcessId, ICON_BIG, ICON_SMALL, IMAGE_ICON, IsIconic,
        IsWindowVisible, LR_DEFAULTCOLOR, LoadImageW, MB_ICONERROR, MB_OK, MessageBoxW, SW_RESTORE,
        SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SWP_NOSIZE, SWP_NOZORDER, SendMessageW,
        SetForegroundWindow, SetWindowPos, ShowWindow, WM_SETICON,
    };
    use windows_sys::core::{GUID, PCWSTR};

    use crate::web::OpenError;

    /// 窓のないアプリなので、コマンドプロンプトから起動したときはその窓につないで文字（--help など）を出す。
    /// AI（MCP）のように標準入出力を渡されたときは、つながずにそのまま使う
    pub fn attach_parent_console() {
        // SAFETY: 引数は定数だけ。戻り値のハンドルは比べるだけで使わない
        let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        if out.is_null() || out == INVALID_HANDLE_VALUE {
            // SAFETY: 引数は定数だけ。失敗しても（親に窓がない）何もしないだけ
            unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
        }
    }

    /// タスクバーで my_todo を見分ける名前（AppUserModelID）。窓とピン留めをこれで結び付ける
    const APP_ID: &str = "my_todo.app";

    /// 画面に出ている Edge・Chrome の窓（ふつうの窓だけ。メニューや吹き出しのような、持ち主のある窓は除く）と、その窓のプロセス
    fn browser_windows() -> Vec<(HWND, u32)> {
        top_windows("Chrome_WidgetWin_1")
    }

    /// 見えている・持ち主のない・名前のある最上位の窓のうち、クラス名が `class` のもの（窓と、そのプロセスの id）
    fn top_windows(class_name: &str) -> Vec<(HWND, u32)> {
        struct Search<'a> {
            class_name: &'a str,
            found: Vec<(HWND, u32)>,
        }
        unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
            // SAFETY: lparam は下の EnumWindows に渡した &mut Search で、列挙している間は生きている
            let search = unsafe { &mut *(lparam as *mut Search) };
            let mut class = [0u16; 64];
            // SAFETY: hwnd は EnumWindows が渡した窓。class の長さを渡しているので、はみ出して書かれない
            let (visible, owned, titled, clen) = unsafe {
                (
                    IsWindowVisible(hwnd) != 0,
                    !GetWindow(hwnd, GW_OWNER).is_null(),
                    GetWindowTextLengthW(hwnd) > 0,
                    GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32),
                )
            };
            if visible
                && !owned
                && titled
                && String::from_utf16_lossy(&class[..clen.max(0) as usize]) == search.class_name
            {
                let mut pid = 0u32;
                // SAFETY: 同じ hwnd。pid は結果を受け取る場所
                unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
                search.found.push((hwnd, pid));
            }
            1 // 次の窓へ
        }
        let mut search = Search {
            class_name,
            found: Vec::new(),
        };
        // SAFETY: each は search に足すだけ。search は EnumWindows から戻るまで生きている
        unsafe { EnumWindows(Some(each), &mut search as *mut Search as LPARAM) };
        search.found
    }

    /// エクスプローラーの窓（を表す数。スレッドをまたいで比べるため）
    fn explorer_windows() -> Vec<usize> {
        top_windows("CabinetWClass")
            .into_iter()
            .map(|(h, _)| h as usize)
            .collect()
    }

    /// 窓を前に出す。Windows は、今触られていないプロセス（裏で動いているこのアプリ）が窓を前に出すのを止めるので、
    /// 今前にいる窓（押したばかりの my_todo の窓）の入力の流れに一時的につないでから出す
    fn bring_to_front(hwnd: HWND) {
        // SAFETY: hwnd は今列挙した窓（消えていても、下の関数は失敗するだけ）。つないだら必ず外す
        unsafe {
            let fg_thread = GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut());
            let me = GetCurrentThreadId();
            let attached =
                fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, 1) != 0;
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
            if attached {
                AttachThreadInput(me, fg_thread, 0);
            }
        }
    }

    /// my_todo の印を付けた窓を手前に出す。見つかれば true
    pub fn focus_app_window() -> bool {
        let Some((hwnd, _)) = browser_windows()
            .into_iter()
            .find(|(h, _)| window_app_id(*h).as_deref() == Some(APP_ID))
        else {
            return false;
        };
        // SAFETY: hwnd は今見つけた窓。最小化していれば戻してから手前に出す
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
        true
    }

    /// 前の大きさと場所で開いた窓を整える：前に最大化していたら最大化し、
    /// 外したモニターなど見えない場所に開いていたら、メインの画面に戻す
    pub fn settle_window(pid: u32, maximize: bool) {
        // 窓が出るまで待つ（10 秒まで）
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let Some((hwnd, _)) = browser_windows().into_iter().find(|(_, p)| *p == pid) else {
                continue;
            };
            // SAFETY: hwnd は今列挙した窓。閉じられていても、下の関数は失敗するだけ
            unsafe {
                if MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_null() {
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        40,
                        40,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER,
                    );
                }
                if maximize {
                    ShowWindow(hwnd, SW_SHOWMAXIMIZED);
                }
            }
            return;
        }
    }

    /// プロセス `pid`（my_todo 専用に起動したブラウザ）の窓のうち、まだ my_todo の印がないものに付ける。付けた数を返す。
    /// 印：タスクバーの見分け（AppUserModelID）と、ピン留めしたときに起動するもの（この exe）・名前・アイコン。窓のアイコンも exe のものにする。
    /// こうしないとブラウザの窓として別に並び（ピン留めした my_todo と 2 つになる）、アイコンも小さなファビコンを引き伸ばしたものになる
    pub fn adopt_windows_of(pid: u32) -> usize {
        let Ok(exe) = std::env::current_exe() else {
            return 0;
        };
        let exe = exe.display().to_string();
        let mut adopted = 0;
        for (hwnd, _) in browser_windows().into_iter().filter(|(_, p)| *p == pid) {
            if window_app_id(hwnd).as_deref() == Some(APP_ID) {
                continue;
            }
            let ok = set_window_props(
                hwnd,
                &[
                    (5, APP_ID.to_string()),
                    (2, format!("\"{exe}\"")),
                    (3, format!("{exe},-1")),
                    (4, "my_todo".to_string()),
                ],
            );
            set_window_icons(hwnd);
            adopted += usize::from(ok);
        }
        adopted
    }

    /// IPropertyStore（シェルのプロパティの読み書き）の関数表
    #[repr(C)]
    struct PropertyStoreVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut PropertyStore) -> u32,
        get_count: usize,
        get_at: usize,
        get_value: unsafe extern "system" fn(
            *mut PropertyStore,
            *const PropertyKey,
            *mut PropVariant,
        ) -> i32,
        set_value: unsafe extern "system" fn(
            *mut PropertyStore,
            *const PropertyKey,
            *const PropVariant,
        ) -> i32,
        commit: unsafe extern "system" fn(*mut PropertyStore) -> i32,
    }
    #[repr(C)]
    struct PropertyStore {
        vtbl: *const PropertyStoreVtbl,
    }
    #[repr(C)]
    struct PropertyKey {
        fmtid: GUID,
        pid: u32,
    }
    /// PROPVARIANT のうち、文字列（VT_LPWSTR）を入れる形（大きさは PROPVARIANT と同じ）
    #[repr(C)]
    struct PropVariant {
        vt: u16,
        reserved: [u16; 3],
        text: *mut u16,
        rest: usize,
    }
    const VT_LPWSTR: u16 = 31;
    /// PKEY_AppUserModel_* の組（番号は 2: 起動するコマンド、3: アイコン、4: 名前、5: ID）
    const APP_USER_MODEL: GUID = GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3);
    const IID_IPROPERTYSTORE: GUID = GUID::from_u128(0x886D8EEB_8CF2_4446_8D02_CDBA1DBDCF99);

    /// 窓のプロパティを読み書きする。終わったら手放す
    fn with_window_store<T>(hwnd: HWND, f: impl FnOnce(*mut PropertyStore) -> T) -> Option<T> {
        let mut store: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: hwnd は列挙で見つけた窓、store は結果を受け取る場所
        let hr = unsafe { SHGetPropertyStoreForWindow(hwnd, &IID_IPROPERTYSTORE, &mut store) };
        if hr < 0 || store.is_null() {
            return None;
        }
        let store = store as *mut PropertyStore;
        let value = f(store);
        // SAFETY: 上で受け取った store を、使い終わったので手放す
        unsafe { ((*(*store).vtbl).release)(store) };
        Some(value)
    }

    /// 窓の AppUserModelID（付いていなければ None）
    fn window_app_id(hwnd: HWND) -> Option<String> {
        with_window_store(hwnd, |store| {
            let key = PropertyKey {
                fmtid: APP_USER_MODEL,
                pid: 5,
            };
            let mut var = PropVariant {
                vt: 0,
                reserved: [0; 3],
                text: std::ptr::null_mut(),
                rest: 0,
            };
            // SAFETY: store は with_window_store が渡した IPropertyStore。var に結果が入る
            let hr = unsafe { ((*(*store).vtbl).get_value)(store, &key, &mut var) };
            if hr < 0 || var.vt != VT_LPWSTR || var.text.is_null() {
                return None;
            }
            // SAFETY: VT_LPWSTR なので text は 0 で終わる UTF-16 の文字列。読んだら呼び出し側の責任で手放す
            let text = unsafe {
                let mut len = 0;
                while *var.text.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(var.text, len));
                CoTaskMemFree(var.text as *const core::ffi::c_void);
                s
            };
            Some(text)
        })
        .flatten()
    }

    fn set_window_props(hwnd: HWND, props: &[(u32, String)]) -> bool {
        with_window_store(hwnd, |store| {
            let mut ok = true;
            for (pid, value) in props {
                let mut text: Vec<u16> = value.encode_utf16().chain([0]).collect();
                let key = PropertyKey {
                    fmtid: APP_USER_MODEL,
                    pid: *pid,
                };
                let var = PropVariant {
                    vt: VT_LPWSTR,
                    reserved: [0; 3],
                    text: text.as_mut_ptr(),
                    rest: 0,
                };
                // SAFETY: store は IPropertyStore。SetValue は値を写すので、text はこの呼び出しの間だけ生きていればよい
                ok &= unsafe { ((*(*store).vtbl).set_value)(store, &key, &var) } >= 0;
            }
            // SAFETY: 同じ store。書き込みを確定する
            unsafe { ((*(*store).vtbl).commit)(store) };
            ok
        })
        .unwrap_or(false)
    }

    /// 窓のアイコンを exe のアイコン（リソース番号 1）にする。大きいほうは Alt+Tab などで使う
    fn set_window_icons(hwnd: HWND) {
        // SAFETY: 自分の exe のリソースを読むだけ。アイコンは窓が使うので、プロセスが終わるまで手放さない
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            for (which, size) in [(ICON_BIG, 64), (ICON_SMALL, 32)] {
                let icon = LoadImageW(module, 1 as PCWSTR, IMAGE_ICON, size, size, LR_DEFAULTCOLOR);
                if !icon.is_null() {
                    SendMessageW(hwnd, WM_SETICON, which as WPARAM, icon as LPARAM);
                }
            }
        }
    }

    /// 置き場（C:\ や \\サーバー\共有\）につながるか。一覧を見る権限がないだけなら、つながっている
    fn root_reachable(path: &str) -> bool {
        match std::fs::metadata(crate::service::link_service::path_root(path)) {
            Ok(_) => true,
            Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
        }
    }

    /// URL・ファイルの場所を、Windows の既定のアプリ（URL なら既定のブラウザ）で開く。
    /// 文字列をそのまま渡すので、cmd のように & などで区切られることはない
    pub fn shell_open(target: &str) -> Result<(), OpenError> {
        // フォルダは、いつも動いている explorer.exe が窓を開くので、そのままだと前に出てこない（後ろに開く）。
        // 開く前の窓を覚えておき、新しく出てきたエクスプローラーの窓を前に出す
        let folder = std::path::Path::new(target).is_dir();
        let before = if folder {
            explorer_windows()
        } else {
            Vec::new()
        };
        let wide: Vec<u16> = target.encode_utf16().chain([0]).collect();
        // 操作は指定しない（エクスプローラーでダブルクリックしたときと同じ、その種類の既定の操作で開く）。
        // 開き終わるまで待つ（NOASYNC）ので、すぐ下で COM を閉じてよい
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            // Windows のエラーの窓は出さない（NO_UI）。裏で動いているこのアプリから出ると画面の後ろに回るので、
            // 失敗は呼んだ側に返して my_todo の画面の中に出す
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpFile: wide.as_ptr(),
            nShow: SW_SHOWNORMAL,
            ..Default::default()
        };
        // 開くアプリがシェルの拡張（COM）のこともあるので、Microsoft の説明どおり COM を準備してから開く
        // SAFETY: info は上で作った正しい大きさの構造体で、wide は呼んでいる間生きている。
        // COM は準備できたとき（0 以上）だけ閉じる
        let error = unsafe {
            let hr = CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
            // エラーの番号は、COM を閉じると変わることがあるので先に取る
            let error = if ShellExecuteExW(&mut info) != 0 {
                None
            } else {
                Some(GetLastError())
            };
            if hr >= 0 {
                CoUninitialize();
            }
            error
        };
        // 1223：「どのアプリで開きますか」などを閉じた。やめただけなので知らせない
        let Some(code) = error.filter(|e| *e != 1223) else {
            if folder {
                std::thread::spawn(move || {
                    // 窓が出るまで少し待つ（3 秒まで）
                    for _ in 0..30 {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        if let Some(h) =
                            explorer_windows().into_iter().find(|h| !before.contains(h))
                        {
                            bring_to_front(h as HWND);
                            return;
                        }
                    }
                });
            }
            return Ok(());
        };
        Err(match code {
            // 2・3：ファイル・フォルダがない。サーバーにつながらないときもこの番号になることがあるので、置き場から確かめる
            2 | 3 if root_reachable(target) => OpenError::NotFound,
            // 53・67・1203・1231 など：ネットワークの場所につながらない
            2 | 3 | 53 | 64 | 67 | 1203 | 1231 | 1232 => OpenError::NotConnected,
            5 => OpenError::Other("開く権限がありません".into()),
            1155 => OpenError::Other("このファイルを開くアプリが決まっていません".into()),
            n => OpenError::Other(format!("開けませんでした（エラー {n}）")),
        })
    }

    pub fn message_box(msg: &str) {
        let text: Vec<u16> = msg.encode_utf16().chain([0]).collect();
        let title: Vec<u16> = "my_todo".encode_utf16().chain([0]).collect();
        // SAFETY: どちらも 0 で終わる UTF-16 の文字列で、呼んでいる間は生きている
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            )
        };
    }
}
