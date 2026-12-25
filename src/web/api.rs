use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;

use super::AppState;
use crate::model::{
    MoveTarget, NewTask, Placement, TagCount, Task, TaskEvent, TaskPatch, TaskStatus,
};
use crate::service::agenda_service::{self, Agenda};
use crate::service::analysis_service::{self, Board, PeerSource};
use crate::service::template_service::{self, Template, TemplateSummary};
use crate::service::work_service::{self, DaySummary, SaveDay, Settings, SettingsPatch, WorkDay};
use crate::service::{
    ServiceError, library_service, link_service, peer_link_service, review_service, task_service,
    undo_service,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/tasks", get(list_tasks).post(create_task))
        .route(
            "/tasks/{id}",
            get(get_task).patch(update_task).delete(delete_task),
        )
        .route("/tasks/{id}/move", post(move_task))
        .route("/tasks/move_many", post(move_tasks))
        .route("/tasks/copy", post(copy_tasks))
        .route("/tasks/delete_many", post(delete_tasks))
        .route("/tasks/add_tag", post(add_tag))
        .route("/tags/rename", post(rename_tag))
        .route("/tasks/remove_tag", post(remove_tag))
        .route("/tasks/create_many", post(create_tasks))
        .route("/tasks/{id}/events", get(list_events))
        .route("/tasks/{id}/links", post(add_link))
        .route("/library", get(get_library))
        .route("/books", post(add_book))
        .route(
            "/books/{id}",
            axum::routing::patch(update_book).delete(delete_book),
        )
        .route(
            "/dependencies",
            post(add_dependency).delete(remove_dependency),
        )
        .route(
            "/peer_dependencies",
            post(add_peer_dependency).delete(remove_peer_dependency),
        )
        .route("/reviews", get(list_reviews))
        .route("/tasks/{id}/review", axum::routing::put(save_review))
        .route(
            "/links/{id}",
            axum::routing::patch(rename_link).delete(delete_link),
        )
        .route("/board", get(get_board))
        .route("/agenda", get(get_agenda))
        .route("/tags", get(list_tags))
        .route("/work_days", get(list_work_days))
        .route("/work_days/{date}", get(get_work_day).put(save_work_day))
        .route("/settings", get(get_settings).patch(update_settings))
        .route("/jira", get(get_jira).patch(update_jira))
        .route("/jira/test", post(test_jira))
        .route("/jira/issues/{key}", get(get_jira_issue))
        .route("/jira/draft", get(get_jira_draft))
        .route("/jira/search", get(search_jira))
        .route("/jira/import", post(import_jira))
        .route("/jira/send", post(send_jira))
        .route("/jira/fields", get(compare_jira_fields))
        .route("/jira/fields/push", post(push_jira_fields))
        .route("/jira/fields/pull", post(pull_jira_fields))
        .route("/jira/reconcile", get(reconcile_jira))
        .route("/jira/reconcile/fix", post(fix_jira_records))
        .route("/about", get(about))
        .route("/databases", get(list_databases))
        .route("/databases/open", post(open_database))
        .route("/open_url", post(open_url))
        .route("/databases/forget", post(forget_database))
        .route("/databases/pick", post(pick_database))
        .route("/templates", get(list_templates).post(save_template))
        .route(
            "/templates/{id}",
            get(get_template)
                .patch(rename_template)
                .delete(delete_template),
        )
        .route("/templates/{id}/apply", post(apply_template))
        .route("/peers", get(get_peers).put(save_peers))
        .route("/bye", post(bye))
        .route("/undo", post(undo))
        .route("/history", get(get_history))
        .route("/redo", post(redo))
}

struct ApiError(ServiceError);

impl From<ServiceError> for ApiError {
    fn from(e: ServiceError) -> Self {
        ApiError(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self.0 {
            ServiceError::NotFound(_) => StatusCode::NOT_FOUND,
            ServiceError::Invalid(_) => StatusCode::BAD_REQUEST,
            ServiceError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({ "error": self.0.to_string() }))).into_response()
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

fn with_conn<T>(
    state: &AppState,
    f: impl FnOnce(&rusqlite::Connection) -> Result<T, ServiceError>,
) -> Result<T, ApiError> {
    let conn = state.conn.lock().unwrap_or_else(|e| e.into_inner());
    Ok(f(&conn)?)
}

async fn list_tasks(State(s): State<AppState>) -> ApiResult<Vec<Task>> {
    with_conn(&s, task_service::list_tasks).map(Json)
}

async fn get_task(State(s): State<AppState>, Path(id): Path<i64>) -> ApiResult<Task> {
    with_conn(&s, |c| task_service::get_task(c, id)).map(Json)
}

// 変更系はすべて undo_service::record で包み、Ctrl+Z で元に戻せるようにする

async fn create_task(State(s): State<AppState>, Json(input): Json<NewTask>) -> ApiResult<Task> {
    let label = format!("「{}」の追加", input.title.trim());
    with_conn(&s, |c| {
        undo_service::record_for(
            c,
            &label,
            |t: &Task| Some(t.id),
            |c| task_service::create_task(c, input),
        )
    })
    .map(Json)
}

/// 何を変えたかを元に戻すときの表示用に短く言う
fn describe_patch(p: &TaskPatch) -> &'static str {
    if p.title.is_some() {
        "名前の変更"
    } else if p.status.is_some() {
        "状態の変更"
    } else if p.planned_start.is_some() || p.planned_end.is_some() {
        "日程の変更"
    } else if p.next_action.is_some() || p.next_action_date.is_some() {
        "次の予定の変更"
    } else if p.tags.is_some() {
        "タグの変更"
    } else if p.jira_key.is_some() {
        "Jira 課題の紐付け"
    } else if p.estimate_min.is_some() {
        "見積もりの変更"
    } else if p.progress.is_some() {
        "進捗の変更"
    } else if p.note.is_some() {
        "メモの変更"
    } else if p.kind.is_some() {
        "担当の変更"
    } else if p.category.is_some() {
        "種類の変更"
    } else {
        "変更"
    }
}

async fn update_task(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(patch): Json<TaskPatch>,
) -> ApiResult<Task> {
    with_conn(&s, |c| {
        let label = format!(
            "「{}」の{}",
            task_service::get_task(c, id)?.title,
            describe_patch(&patch)
        );
        undo_service::record_for(
            c,
            &label,
            |_| Some(id),
            |c| task_service::update_task(c, id, patch),
        )
    })
    .map(Json)
}

async fn move_task(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(target): Json<MoveTarget>,
) -> ApiResult<Task> {
    with_conn(&s, |c| {
        let label = format!("「{}」の移動", task_service::get_task(c, id)?.title);
        undo_service::record_for(
            c,
            &label,
            |_| Some(id),
            |c| task_service::move_task(c, id, target),
        )
    })
    .map(Json)
}

async fn delete_task(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    with_conn(&s, |c| {
        let label = format!("「{}」の削除", task_service::get_task(c, id)?.title);
        undo_service::record(c, &label, |c| task_service::delete_task(c, id))
    })?;
    Ok(StatusCode::NO_CONTENT)
}

/// 画面が閉じられた（ページの pagehide から navigator.sendBeacon で届く）。
/// しばらくだれもつながってこなければアプリを終える
async fn bye(State(s): State<AppState>) -> StatusCode {
    s.activity.closed();
    StatusCode::NO_CONTENT
}

#[derive(serde::Serialize)]
struct UndoResult {
    /// 元に戻した（やり直した）操作の名前。何もなければ null
    label: Option<String>,
}

async fn undo(State(s): State<AppState>) -> ApiResult<UndoResult> {
    with_conn(&s, undo_service::undo).map(|label| Json(UndoResult { label }))
}

async fn redo(State(s): State<AppState>) -> ApiResult<UndoResult> {
    with_conn(&s, undo_service::redo).map(|label| Json(UndoResult { label }))
}

/// 「操作履歴」タブ：元に戻せる・やり直せる操作の一覧（見るだけ）
async fn get_history(State(s): State<AppState>) -> ApiResult<Vec<undo_service::HistoryItem>> {
    with_conn(&s, undo_service::history).map(Json)
}

async fn list_events(State(s): State<AppState>, Path(id): Path<i64>) -> ApiResult<Vec<TaskEvent>> {
    with_conn(&s, |c| task_service::list_events(c, id)).map(Json)
}

#[derive(serde::Deserialize)]
struct AgendaQuery {
    /// ブラウザ側の今日（YYYY-MM-DD）。省略時はサーバーの今日
    today: Option<String>,
}

async fn get_agenda(State(s): State<AppState>, Query(q): Query<AgendaQuery>) -> ApiResult<Agenda> {
    let today = match q.today.as_deref() {
        Some(d) => crate::service::parse_date(d)?,
        None => crate::service::today(),
    };
    with_conn(&s, |c| agenda_service::agenda(c, today)).map(Json)
}

/// 画面に渡すもの一式（タスクと、期限切れ・遅れ・負荷などの判定）。判定はサーバーだけで行う
/// 自分の判定に、他の人のタスクとの依存関係（自分のメモ）の状態を添えたもの
#[derive(serde::Serialize)]
pub struct BoardView {
    #[serde(flatten)]
    board: Board,
    peer_links: Vec<analysis_service::PeerLinkView>,
}

async fn get_board(
    State(s): State<AppState>,
    Query(q): Query<AgendaQuery>,
) -> ApiResult<BoardView> {
    let today = match q.today {
        Some(d) => d,
        None => crate::service::today().to_string(),
    };
    let peers = Config::load().peers;
    let cache = s.peer_cache.clone();
    with_conn(&s, |c| {
        let board = analysis_service::board(c, &today)?;
        let links = peer_link_service::list(c)?;
        // 相手のファイルはここでは読まない（共有フォルダは遅いことがある）。/peers で読んだ結果を使う
        let cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        let peer_links = analysis_service::peer_link_views(&board.tasks, links, |path| match peers
            .iter()
            .find(|p| plain_path(&p.path) == path)
        {
            None => PeerSource::NotListed,
            Some(p) => match cache.get(&p.path) {
                Some(pc) => PeerSource::Loaded {
                    tasks: &pc.board.tasks,
                    info: &pc.board.info,
                },
                None => PeerSource::Unreadable,
            },
        });
        Ok(BoardView { board, peer_links })
    })
    .map(Json)
}

async fn list_tags(State(s): State<AppState>) -> ApiResult<Vec<TagCount>> {
    with_conn(&s, task_service::list_tags).map(Json)
}

// ---------- 工数 ----------
#[derive(serde::Deserialize)]
pub struct RangeQuery {
    from: String,
    to: String,
}

async fn list_work_days(
    State(s): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> ApiResult<Vec<DaySummary>> {
    with_conn(&s, |c| work_service::list_days(c, &q.from, &q.to)).map(Json)
}

async fn get_work_day(State(s): State<AppState>, Path(date): Path<String>) -> ApiResult<WorkDay> {
    with_conn(&s, |c| work_service::get_day(c, &date)).map(Json)
}

async fn save_work_day(
    State(s): State<AppState>,
    Path(date): Path<String>,
    Json(input): Json<SaveDay>,
) -> ApiResult<WorkDay> {
    let label = format!("{date} の工数");
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| work_service::save_day(c, &date, input))
    })
    .map(Json)
}

async fn get_settings(State(s): State<AppState>) -> ApiResult<Settings> {
    with_conn(&s, work_service::get_settings).map(Json)
}

async fn update_settings(
    State(s): State<AppState>,
    Json(patch): Json<SettingsPatch>,
) -> ApiResult<Settings> {
    with_conn(&s, |c| {
        undo_service::record(c, "設定の変更", |c| {
            work_service::update_settings(c, patch)
        })
    })
    .map(Json)
}

// ---------- Jira ----------
use crate::jira::{self, DataCenterClient, JiraApi};
use crate::service::jira_service;

/// Jira とのやり取りの失敗は 502 で、理由をそのまま返す
fn jira_error(msg: String) -> Response {
    (StatusCode::BAD_GATEWAY, Json(json!({ "error": msg }))).into_response()
}

/// Jira の通信相手。必ず「担当者が自分の課題だけ」の制限（MineOnly）を通す
fn jira_client(s: &AppState) -> Result<jira::MineOnly<DataCenterClient>, String> {
    let base = with_conn(s, jira_service::get_config)
        .map_err(|e| e.0.to_string())?
        .base_url
        .ok_or("Jira の URL が設定されていません（Jira タブの「接続」で設定）")?;
    let (token, _) = jira::load_token(Some(&base))
        .ok_or("この URL 用の PAT が設定されていません（Jira タブの「接続」で設定）")?;
    DataCenterClient::new(&base, &token).map(jira::MineOnly::new)
}

async fn get_jira(State(s): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let config = with_conn(&s, jira_service::get_config)?;
    let source = jira::load_token(config.base_url.as_deref()).map(|(_, src)| src);
    Ok(Json(
        json!({ "base_url": config.base_url, "token_source": source, "start_field": config.start_field }),
    ))
}

#[derive(serde::Deserialize)]
struct JiraConfigPatch {
    base_url: Option<String>,
    /// 開始日に使う項目（customfield_数字。空文字で同期しない）
    start_field: Option<String>,
    /// 空文字で削除。値は返さない
    token: Option<String>,
}

async fn update_jira(State(s): State<AppState>, Json(p): Json<JiraConfigPatch>) -> Response {
    if let Some(f) = &p.start_field
        && let Err(e) = with_conn(&s, |c| jira_service::set_start_field(c, f))
    {
        return e.into_response();
    }
    if let Some(url) = &p.base_url
        && let Err(e) = with_conn(&s, |c| jira_service::set_base_url(c, url))
    {
        return e.into_response();
    }
    let base_url = match with_conn(&s, jira_service::get_config) {
        Ok(c) => c.base_url,
        Err(e) => return e.into_response(),
    };
    if let Some(token) = &p.token
        && let Err(e) = jira::save_token(base_url.as_deref(), token)
    {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response();
    }
    match get_jira(State(s)).await {
        Ok(j) => j.into_response(),
        Err(e) => e.into_response(),
    }
}

async fn test_jira(State(s): State<AppState>) -> Response {
    let client = match jira_client(&s) {
        Ok(c) => c,
        Err(e) => return jira_error(e),
    };
    match client.myself().await {
        Ok(me) => Json(me).into_response(),
        Err(e) => jira_error(e),
    }
}

async fn get_jira_issue(State(s): State<AppState>, Path(key): Path<String>) -> Response {
    let key = match task_service::normalize_issue_key(Some(key)) {
        Ok(Some(k)) => k,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return ApiError(e).into_response(),
    };
    let client = match jira_client(&s) {
        Ok(c) => c,
        Err(e) => return jira_error(e),
    };
    match client.issue(&key).await {
        Ok(i) => Json(i).into_response(),
        Err(e) => jira_error(e),
    }
}

async fn get_jira_draft(
    State(s): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> ApiResult<jira_service::Draft> {
    with_conn(&s, |c| jira_service::build_draft(c, &q.from, &q.to)).map(Json)
}

/// 期日・開始日・見積もりを、アプリと Jira で比べる（担当者が自分の課題だけ）
async fn compare_jira_fields(State(s): State<AppState>) -> Response {
    let client = match jira_client(&s) {
        Ok(c) => c,
        Err(e) => return jira_error(e),
    };
    match jira::compare_fields(&client, &s.conn).await {
        Ok(r) => Json(r).into_response(),
        Err(e) => jira_error(e),
    }
}

/// 送った記録と Jira にある自分の作業記録を照合する（読むだけ）
async fn reconcile_jira(State(s): State<AppState>) -> Response {
    let client = match jira_client(&s) {
        Ok(c) => c,
        Err(e) => return jira_error(e),
    };
    match jira::reconcile(&client, &s.conn).await {
        Ok(r) => Json(r).into_response(),
        Err(e) => jira_error(e),
    }
}

#[derive(serde::Deserialize)]
struct FixRequest {
    /// 画面で確認した照合の結果（照合し直して食い違ったら何もしない）
    expected: Vec<jira::WorklogCheck>,
}

/// 照合の食い違いに合わせて送った記録を直す（Jira には書かない。送り直すのは送信の下書きから）
async fn fix_jira_records(State(s): State<AppState>, Json(q): Json<FixRequest>) -> Response {
    let client = match jira_client(&s) {
        Ok(c) => c,
        Err(e) => return jira_error(e),
    };
    match jira::fix_records(&client, &s.conn, &q.expected).await {
        Ok(n) => Json(json!({ "fixed": n })).into_response(),
        Err(e) if e == jira::RECONCILE_CHANGED => {
            (StatusCode::CONFLICT, Json(json!({ "error": e }))).into_response()
        }
        Err(e) => jira_error(e),
    }
}

#[derive(serde::Deserialize)]
struct FieldsRequest {
    /// 画面で確認した違い（比べ直して食い違ったら何もしない）
    expected: Vec<jira::FieldDiff>,
}

fn fields_result(r: Result<Vec<jira::FieldProblem>, String>) -> Response {
    match r {
        Ok(problems) => Json(json!({ "problems": problems })).into_response(),
        Err(e) if e == jira::CHANGED_SINCE_CONFIRM => {
            (StatusCode::CONFLICT, Json(json!({ "error": e }))).into_response()
        }
        Err(e) => jira_error(e),
    }
}

/// アプリの値を Jira に送る（アプリがマスター）
async fn push_jira_fields(State(s): State<AppState>, Json(q): Json<FieldsRequest>) -> Response {
    let client = match jira_client(&s) {
        Ok(c) => c,
        Err(e) => return jira_error(e),
    };
    fields_result(jira::push_fields(&client, &s.conn, &q.expected).await)
}

/// Jira の値をアプリに取り込む（Jira がマスター。Ctrl+Z で戻せる）
async fn pull_jira_fields(State(s): State<AppState>, Json(q): Json<FieldsRequest>) -> Response {
    let client = match jira_client(&s) {
        Ok(c) => c,
        Err(e) => return jira_error(e),
    };
    fields_result(jira::pull_fields(&client, &s.conn, &q.expected).await)
}

#[derive(serde::Deserialize)]
struct SendRequest {
    from: String,
    to: String,
    /// 画面で確認した送る内容（作り直した下書きと食い違ったら送らない）
    expected: Vec<jira::ExpectedLine>,
}

/// 送信中の印。送り終えたら（途中で失敗・パニックしても）必ず下ろす
struct SendingGuard(Arc<AtomicBool>);

impl Drop for SendingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

async fn send_jira(State(s): State<AppState>, Json(q): Json<SendRequest>) -> Response {
    let client = match jira_client(&s) {
        Ok(c) => c,
        Err(e) => return jira_error(e),
    };
    // 送信中の印を立てる（同時に 2 回送らない・送信中は DB を切り替えさせない）
    if s.jira_sending
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "すでに Jira に送信中です" })),
        )
            .into_response();
    }
    let guard = SendingGuard(s.jira_sending.clone());
    // 画面を閉じる・読み直すと、この要求の処理は途中で打ち切られる。送信と記録が途中で止まると
    // 二重送信のもとになるので、別のタスクで最後まで送る
    let conn = s.conn.clone();
    let task = tokio::spawn(async move {
        let _guard = guard;
        jira::send_draft(&client, &conn, &q.from, &q.to, &q.expected).await
    });
    match task.await {
        Ok(Ok(results)) => Json(results).into_response(),
        Ok(Err(e)) if e == jira::CHANGED_SINCE_CONFIRM => {
            (StatusCode::CONFLICT, Json(json!({ "error": e }))).into_response()
        }
        Ok(Err(e)) => jira_error(e),
        Err(e) => jira_error(format!("送信が途中で止まりました: {e}")),
    }
}

#[derive(serde::Deserialize)]
struct OpenUrl {
    url: String,
    /// 図書館の本として開いたか（他の人の本は自分の図書館にないので、開いた日を覚えてよいかを画面が伝える）
    #[serde(default)]
    book: bool,
}

/// 画面の中のリンク・資料を開く。URL はふだんの既定のブラウザで（my_todo の窓にはログインの情報がないため）、
/// ファイルの場所は Windows に任せて開く。プログラム・スクリプト・ショートカットは開かない（資料として開くものではない）
/// 本（関連資料として開いたものも）なら、開けたときに日時を覚える
async fn open_url(
    State(s): State<AppState>,
    Json(req): Json<OpenUrl>,
) -> Result<StatusCode, ApiError> {
    let url = link_service::normalize_url(&req.url)?;
    if link_service::is_local_path(&url) && link_service::is_executable_path(&url) {
        return Err(ApiError(ServiceError::Invalid(
            "プログラムやスクリプトのファイルは、ここからは開きません".into(),
        )));
    }
    // つながっていないサーバーの場所は待たされることがあるので、要求を受ける処理を止めない
    let target = url.clone();
    let opened = tokio::task::spawn_blocking(move || super::open_external(&target))
        .await
        .map_err(|e| ApiError(ServiceError::Invalid(e.to_string())))?;
    match opened {
        Ok(()) => {
            with_conn(&s, |c| library_service::mark_opened(c, &url, req.book))?;
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => {
            if matches!(e, super::OpenError::NotFound) {
                with_conn(&s, |c| library_service::mark_missing(c, &url, req.book))?;
            }
            Err(ApiError(ServiceError::Invalid(e.message())))
        }
    }
}

/// アプリの版と開いている DB（起動済みかの確認・新しい版の検知に使う）
async fn about(State(s): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "build": super::build_id(),
        "db_path": plain_path(&current_db(&s)),
        "windows": cfg!(windows),
    }))
}

/// Windows の絶対パスに付く \\?\ を外す（設定ファイルに貼りやすいように）
fn plain_path(p: &std::path::Path) -> String {
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").map(String::from).unwrap_or(s)
}

// ---------- データベースの切り替え ----------
use crate::config::{self, Config};

fn current_db(s: &AppState) -> std::path::PathBuf {
    s.db_path.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[derive(serde::Serialize)]
struct DbEntry {
    path: String,
    name: String,
    exists: bool,
    current: bool,
}

/// 開いているデータベースと、最近開いたデータベースの一覧
async fn list_databases(State(s): State<AppState>) -> Json<serde_json::Value> {
    let current = current_db(&s);
    let entry = |p: &std::path::Path| DbEntry {
        path: plain_path(p),
        name: p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        exists: p.is_file(),
        current: config::normalize(p) == current,
    };
    let recent: Vec<DbEntry> = Config::load().recent_dbs.iter().map(|p| entry(p)).collect();
    // can_pick：エクスプローラーの画面でファイルを選べるか（Windows だけ）
    Json(json!({ "current": entry(&current), "recent": recent, "can_pick": cfg!(windows) }))
}

/// エクスプローラーの画面（ファイルを開くダイアログ）でデータベースを選ぶ。選んだ場所を返すだけで、開くのは画面側
async fn pick_database(State(s): State<AppState>) -> Response {
    static PICKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if PICKING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "ファイルを選ぶ画面がすでに開いています（タスクバーを確認してください）" })),
        )
            .into_response();
    }
    let current = current_db(&s);
    // ダイアログは閉じるまで戻らないので、非同期の処理を止めないよう別のスレッドで出す
    let picked =
        tokio::task::spawn_blocking(move || crate::file_dialog::pick_database(Some(&current)))
            .await;
    PICKING.store(false, std::sync::atomic::Ordering::SeqCst);
    let path = picked.ok().flatten().map(|p| plain_path(&p));
    Json(json!({ "path": path })).into_response()
}

#[derive(serde::Deserialize)]
struct OpenDb {
    path: String,
    /// ファイルがなければ新しく作る
    #[serde(default)]
    create: bool,
}

/// 別のデータベースを開いて切り替える
async fn open_database(State(s): State<AppState>, Json(req): Json<OpenDb>) -> Response {
    if s.jira_sending.load(std::sync::atomic::Ordering::SeqCst) {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "Jira に送信中です。終わってから切り替えてください" })),
        )
            .into_response();
    }
    let raw = req.path.trim().trim_matches('"');
    if raw.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "ファイルの場所を入れてください" })),
        )
            .into_response();
    }
    let mut path = std::path::PathBuf::from(raw);
    // フォルダを指定されたら、その中の my_todo.db
    if path.is_dir() {
        path = path.join("my_todo.db");
    }
    if !path.is_file() && !req.create {
        // 画面側で「新しく作りますか？」と聞けるように、専用の印を付けて返す
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("ファイルがありません: {}", plain_path(&path)), "missing": true, "path": plain_path(&path) })),
        )
            .into_response();
    }
    if req.create
        && let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
        && !dir.is_dir()
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("フォルダがありません: {}", plain_path(dir)) })),
        )
            .into_response();
    }
    // 開けるか（SQLite のファイルか、マイグレーションできるか）を確かめてから差し替える
    let conn = match crate::db::open(&path) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("このファイルは開けません（my_todo のデータベースではないかもしれません）: {e}") })),
            )
                .into_response();
        }
    };
    let normalized = config::normalize(&path);
    *s.conn.lock().unwrap_or_else(|e| e.into_inner()) = conn;
    *s.db_path.lock().unwrap_or_else(|e| e.into_inner()) = normalized.clone();
    config::remember_db(&normalized);
    println!(
        "my_todo: データベースを切り替えました: {}",
        plain_path(&normalized)
    );
    list_databases(State(s)).await.into_response()
}

// ---------- 他の人のファイル（読むだけ） ----------

/// 読んだ結果。ファイルが変わらず日付も同じなら、読み直さずに返す
pub struct PeerCache {
    stamp: crate::peer::Stamp,
    today: String,
    board: Arc<crate::peer::PeerBoard>,
}

/// 他の人のファイルを読み、線表に出す分を返す。読めないものは理由を返し、ほかの人の分は続ける
async fn get_peers(
    State(s): State<AppState>,
    Query(q): Query<AgendaQuery>,
) -> Json<serde_json::Value> {
    let today = q
        .today
        .unwrap_or_else(|| crate::service::today().to_string());
    let own = current_db(&s);
    let peers = Config::load().peers;
    let cache = s.peer_cache.clone();
    // 共有フォルダのファイルは読むのに時間がかかることがあるので、非同期の処理を止めない
    let result = tokio::task::spawn_blocking(move || {
        peers
            .into_iter()
            .map(|p| {
                let base = json!({ "name": p.name, "path": plain_path(&p.path) });
                match read_peer(&cache, &p.path, &own, &today) {
                    Ok((board, st)) => json!({ "name": p.name, "path": plain_path(&p.path), "ok": true, "saved_at": st.saved_at(), "board": &*board }),
                    Err(e) => {
                        let mut v = base;
                        v["ok"] = json!(false);
                        v["error"] = json!(e.to_string());
                        v
                    }
                }
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    Json(json!({ "peers": result }))
}

fn read_peer(
    cache: &std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, PeerCache>>,
    path: &std::path::Path,
    own: &std::path::Path,
    today: &str,
) -> Result<(Arc<crate::peer::PeerBoard>, crate::peer::Stamp), crate::peer::PeerError> {
    if config::normalize(path) == own {
        return Err(crate::peer::PeerError::Own);
    }
    let st = crate::peer::stamp(path)?;
    if let Some(c) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(path)
        && c.stamp == st
        && c.today == today
    {
        return Ok((c.board.clone(), st));
    }
    let (conn, st) = crate::peer::open(path)?;
    let board = Arc::new(crate::peer::board(&conn, today)?);
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(
        path.to_path_buf(),
        PeerCache {
            stamp: st,
            today: today.to_string(),
            board: board.clone(),
        },
    );
    Ok((board, st))
}

#[derive(serde::Deserialize)]
struct PeerInput {
    name: String,
    path: String,
}

/// 他の人のファイルの一覧（名前と場所）をまとめて保存する
async fn save_peers(State(s): State<AppState>, Json(input): Json<Vec<PeerInput>>) -> Response {
    let mut peers = Vec::new();
    for p in input {
        let raw = p.path.trim().trim_matches('"');
        if raw.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "ファイルの場所を入れてください" })),
            )
                .into_response();
        }
        let mut path = std::path::PathBuf::from(raw);
        // フォルダを指定されたら、その中の my_todo.db
        if path.is_dir() {
            path = path.join("my_todo.db");
        }
        let path = config::normalize(&path);
        if path == current_db(&s) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "自分が今開いているファイルです" })),
            )
                .into_response();
        }
        if peers.iter().any(|q: &config::Peer| q.path == path) {
            continue;
        }
        // 名前がなければファイル名（拡張子なし）。どの人も my_todo.db なら、入っているフォルダの名前
        let name = match p.name.trim() {
            "" => default_peer_name(&path),
            n => n.to_string(),
        };
        // 同じ名前が 2 人いると、線表・一覧でどちらの行か見分けられない
        if peers.iter().any(|q: &config::Peer| q.name == name) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("「{name}」はもう使っています。別の名前を付けてください") })),
            )
                .into_response();
        }
        peers.push(config::Peer { name, path });
    }
    let mut c = Config::load();
    c.peers = peers;
    if let Err(e) = c.save() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("設定を保存できません: {e}") })),
        )
            .into_response();
    }
    Json(json!({ "ok": true })).into_response()
}

fn default_peer_name(path: &std::path::Path) -> String {
    let stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if stem != "my_todo" {
        return stem;
    }
    path.parent()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or(stem)
}

#[derive(serde::Deserialize)]
struct ForgetDb {
    path: String,
}

/// 最近開いたファイルの一覧から外す（ファイル自体は消さない）
async fn forget_database(
    State(s): State<AppState>,
    Json(req): Json<ForgetDb>,
) -> Json<serde_json::Value> {
    let mut c = Config::load();
    c.forget(std::path::Path::new(&req.path));
    let _ = c.save();
    list_databases(State(s)).await
}

#[derive(serde::Deserialize)]
struct JiraSearchQuery {
    jql: String,
}

/// JQL で Jira の課題を探す（紐付けの右側の一覧）
async fn search_jira(State(s): State<AppState>, Query(q): Query<JiraSearchQuery>) -> Response {
    let client = match jira_client(&s) {
        Ok(c) => c,
        Err(e) => return jira_error(e),
    };
    let start_field = with_conn(&s, jira_service::get_config)
        .ok()
        .and_then(|c| c.start_field);
    match client.search(&q.jql, 200, start_field.as_deref()).await {
        Ok(issues) => Json(issues).into_response(),
        Err(e) => jira_error(e),
    }
}

#[derive(serde::Deserialize)]
struct ImportIssue {
    key: String,
    summary: String,
    // 以下は乗り換えのための取り込みで使う（検索の結果をそのまま渡す。なければ入れない）
    #[serde(default)]
    status_category: Option<jira::StatusCategory>,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    due: Option<String>,
    #[serde(default)]
    start: Option<String>,
    #[serde(default)]
    estimate_min: Option<i64>,
}

#[derive(serde::Deserialize)]
struct JiraImport {
    issues: Vec<ImportIssue>,
}

/// Jira の課題を、課題キー付きのタスクとして取り込む（まとめて 1 回の操作。Ctrl+Z で全部戻せる）。
/// 乗り換えのため、親子（サブタスク）・期日・開始日・初期見積もり・状態も写す。
/// 親が取り込む中にあるか、すでに紐付いたタスクがあれば、その子にする。最上位は、日程があれば線表、なければ「その他」へ。
/// 過去の worklog は取り込まない（手元の実績にすると、送り直して二重になるため。乗り換えた日から手元で記録する）
async fn import_jira(
    State(s): State<AppState>,
    Json(req): Json<JiraImport>,
) -> ApiResult<Vec<Task>> {
    let label = format!("Jira から {} 件の取り込み", req.issues.len());
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| import_issues(c, req.issues))
    })
    .map(Json)
}

fn import_issues(
    c: &rusqlite::Connection,
    issues: Vec<ImportIssue>,
) -> Result<Vec<Task>, ServiceError> {
    use rusqlite::OptionalExtension;
    let linked = |c: &rusqlite::Connection, key: &str| -> Result<Option<i64>, ServiceError> {
        Ok(c.query_row(
            "SELECT task_id FROM jira_link WHERE issue_key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()?)
    };
    let mut pending = issues;
    let mut out = Vec::new();
    // 親を先に作る：親が取り込む中にまだ残っているものは後回しにする（親子が輪になっていたら、残りは最上位に置く）
    while !pending.is_empty() {
        let ready: Vec<usize> = (0..pending.len())
            .filter(|&n| {
                pending[n]
                    .parent
                    .as_ref()
                    .is_none_or(|p| !pending.iter().any(|q| &q.key == p))
            })
            .collect();
        let take: Vec<usize> = if ready.is_empty() {
            (0..pending.len()).collect()
        } else {
            ready
        };
        let mut batch = Vec::new();
        for n in take.into_iter().rev() {
            batch.push(pending.remove(n));
        }
        batch.reverse();
        for i in batch {
            // すでに紐付いている課題は取り込まない（二重に作らない）
            if linked(c, &i.key)?.is_some() {
                continue;
            }
            let parent_id = match &i.parent {
                Some(p) => linked(c, p)?,
                None => None,
            };
            let title = if i.summary.trim().is_empty() {
                i.key.clone()
            } else {
                i.summary.clone()
            };
            let has_dates = i.due.is_some() || i.start.is_some();
            let t = task_service::create_task(
                c,
                NewTask {
                    title,
                    parent_id,
                    note: None,
                    inbox: Some(parent_id.is_none() && !has_dates),
                },
            )?;
            // 開始日が期日より後なら、食い違うので開始日は入れない
            let start = match (&i.start, &i.due) {
                (Some(s), Some(d)) if s > d => None,
                (s, _) => s.clone(),
            };
            let patch = TaskPatch {
                jira_key: Some(Some(i.key.clone())),
                planned_start: start.map(Some),
                planned_end: i.due.clone().map(Some),
                estimate_min: i.estimate_min.map(Some),
                ..Default::default()
            };
            let mut t = task_service::update_task(c, t.id, patch)?;
            // 状態は日程などを入れたあとに変える（完了にすると日程を変えられなくなるため）
            let status = match i.status_category {
                Some(jira::StatusCategory::Done) => Some(TaskStatus::Done),
                Some(jira::StatusCategory::Indeterminate) => Some(TaskStatus::Doing),
                Some(jira::StatusCategory::New) | None => None,
            };
            if let Some(st) = status {
                t = task_service::update_task(
                    c,
                    t.id,
                    TaskPatch {
                        status: Some(st),
                        ..Default::default()
                    },
                )?;
            }
            out.push(t);
        }
    }
    Ok(out)
}

#[derive(serde::Deserialize)]
struct MoveMany {
    /// 画面での並び順
    ids: Vec<i64>,
    placement: Placement,
}

/// 複数のタスクをまとめて移動する（1 回の操作として元に戻せる）
async fn move_tasks(State(s): State<AppState>, Json(req): Json<MoveMany>) -> ApiResult<Vec<Task>> {
    let label = format!("{} 件の移動", req.ids.len());
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| {
            task_service::move_tasks(c, &req.ids, req.placement)
        })
    })
    .map(Json)
}

/// タスクを子孫ごと複製して貼り付ける（1 回の操作として元に戻せる）
async fn copy_tasks(State(s): State<AppState>, Json(req): Json<MoveMany>) -> ApiResult<Vec<Task>> {
    let label = format!("{} 件の貼り付け", req.ids.len());
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| {
            task_service::copy_tasks(c, &req.ids, req.placement)
        })
    })
    .map(Json)
}

#[derive(serde::Deserialize)]
struct CreateMany {
    titles: Vec<String>,
    placement: Placement,
}

/// 複数行の文字から 1 行 1 タスクで作る（ほかのアプリからの貼り付け）
async fn create_tasks(
    State(s): State<AppState>,
    Json(req): Json<CreateMany>,
) -> ApiResult<Vec<Task>> {
    let label = format!("{} 行の貼り付け", req.titles.len());
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| {
            task_service::create_tasks(c, &req.titles, req.placement)
        })
    })
    .map(Json)
}

#[derive(serde::Deserialize)]
struct AddTag {
    ids: Vec<i64>,
    tag: String,
}

#[derive(serde::Serialize)]
struct AddTagResult {
    /// タグが新しく付いた件数（すでに付いていたものは数えない）
    changed: usize,
}

/// 複数のタスクにタグを 1 つ足す（タグをタスクへドラッグしたとき。1 回の操作として元に戻せる）
async fn add_tag(State(s): State<AppState>, Json(req): Json<AddTag>) -> ApiResult<AddTagResult> {
    let label = format!("タグ「{}」を {} 件に追加", req.tag.trim(), req.ids.len());
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| task_service::add_tag(c, &req.ids, &req.tag))
    })
    .map(|changed| Json(AddTagResult { changed }))
}

/// 複数のタスクからタグを 1 つ外す（タスクのタグをゴミ箱へドラッグしたとき。1 回の操作として元に戻せる）
async fn remove_tag(State(s): State<AppState>, Json(req): Json<AddTag>) -> ApiResult<AddTagResult> {
    let label = format!("タグ「{}」を {} 件から外す", req.tag.trim(), req.ids.len());
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| {
            task_service::remove_tag(c, &req.ids, &req.tag)
        })
    })
    .map(|changed| Json(AddTagResult { changed }))
}

#[derive(serde::Deserialize)]
struct RenameTag {
    from: String,
    to: String,
}

/// タグの名前を変える（すべてのタスクで。1 回の操作として元に戻せる）
async fn rename_tag(
    State(s): State<AppState>,
    Json(req): Json<RenameTag>,
) -> ApiResult<AddTagResult> {
    let label = format!("タグ「{}」を「{}」に変更", req.from.trim(), req.to.trim());
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| {
            task_service::rename_tag(c, &req.from, &req.to)
        })
    })
    .map(|changed| Json(AddTagResult { changed }))
}

#[derive(serde::Deserialize)]
struct DeleteMany {
    ids: Vec<i64>,
}

/// 複数のタスクを子孫ごとまとめて削除する（1 回の操作として元に戻せる）
async fn delete_tasks(
    State(s): State<AppState>,
    Json(req): Json<DeleteMany>,
) -> Result<StatusCode, ApiError> {
    let label = format!("{} 件の削除", req.ids.len());
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| task_service::delete_tasks(c, &req.ids))
    })?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- 振り返り ----------

async fn list_reviews(
    State(s): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> ApiResult<Vec<review_service::ReviewItem>> {
    with_conn(&s, |c| review_service::list(c, &q.from, &q.to)).map(Json)
}

async fn save_review(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(input): Json<review_service::ReviewInput>,
) -> Result<StatusCode, ApiError> {
    with_conn(&s, |c| {
        let label = format!("「{}」の振り返り", task_service::get_task(c, id)?.title);
        undo_service::record_for(
            c,
            &label,
            |_| Some(id),
            |c| review_service::save(c, id, input),
        )
    })?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- 依存関係 ----------

#[derive(serde::Deserialize)]
struct Dependency {
    /// 先に終わらせるタスク
    pre_id: i64,
    /// 後のタスク
    post_id: i64,
}

fn dependency_label(
    c: &rusqlite::Connection,
    d: &Dependency,
    verb: &str,
) -> Result<String, ServiceError> {
    Ok(format!(
        "「{}」→「{}」のつながりを{verb}",
        task_service::get_task(c, d.pre_id)?.title,
        task_service::get_task(c, d.post_id)?.title
    ))
}

async fn add_dependency(
    State(s): State<AppState>,
    Json(d): Json<Dependency>,
) -> Result<StatusCode, ApiError> {
    with_conn(&s, |c| {
        let label = dependency_label(c, &d, "追加")?;
        undo_service::record(c, &label, |c| {
            task_service::add_dependency(c, d.pre_id, d.post_id)
        })
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_dependency(
    State(s): State<AppState>,
    Json(d): Json<Dependency>,
) -> Result<StatusCode, ApiError> {
    with_conn(&s, |c| {
        let label = dependency_label(c, &d, "削除")?;
        undo_service::record(c, &label, |c| {
            task_service::remove_dependency(c, d.pre_id, d.post_id)
        })
    })?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- 他の人のタスクとの依存関係（自分のメモ） ----------
// 相手のファイルには書かない。自分のデータベースにだけ入れ、自分の画面にだけ出す

#[derive(serde::Deserialize)]
struct PeerDependencyInput {
    own_id: i64,
    peer_path: String,
    peer_task_id: i64,
    own_side: crate::model::OwnSide,
}

fn peer_dependency_label(
    own: &str,
    peer_name: &str,
    peer: &str,
    side: crate::model::OwnSide,
    verb: &str,
) -> String {
    match side {
        crate::model::OwnSide::Pre => {
            format!("「{own}」→ {peer_name}「{peer}」のつながり（メモ）を{verb}")
        }
        crate::model::OwnSide::Post => {
            format!("{peer_name}「{peer}」→「{own}」のつながり（メモ）を{verb}")
        }
    }
}

async fn add_peer_dependency(
    State(s): State<AppState>,
    Json(d): Json<PeerDependencyInput>,
) -> Result<StatusCode, ApiError> {
    // 相手は「表示する人」に足してあり、読めたファイルにそのタスクがあるときだけ（画面から送られた番号をそのまま信じない）
    let peers = Config::load().peers;
    let p = peers
        .iter()
        .find(|p| plain_path(&p.path) == d.peer_path)
        .ok_or_else(|| ServiceError::Invalid("「表示する人」にないファイルのタスクです".into()))?;
    let (created_at, title) = {
        let cache = s.peer_cache.lock().unwrap_or_else(|e| e.into_inner());
        let pc = cache.get(&p.path).ok_or_else(|| {
            ServiceError::Invalid(format!("{} のファイルをまだ読めていません", p.name))
        })?;
        let t = pc
            .board
            .tasks
            .iter()
            .find(|t| t.id == d.peer_task_id)
            .ok_or_else(|| ServiceError::Invalid(format!("{} のタスクが見つかりません", p.name)))?;
        (t.created_at.clone(), t.title.clone())
    };
    let link = peer_link_service::PeerLink {
        own_id: d.own_id,
        peer_path: d.peer_path,
        peer_task_id: d.peer_task_id,
        peer_created_at: created_at,
        peer_title: title,
        own_side: d.own_side,
    };
    with_conn(&s, |c| {
        let own = task_service::get_task(c, link.own_id)?;
        let label =
            peer_dependency_label(&own.title, &p.name, &link.peer_title, link.own_side, "追加");
        undo_service::record_for(
            c,
            &label,
            |_| Some(link.own_id),
            |c| peer_link_service::add(c, &link),
        )
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_peer_dependency(
    State(s): State<AppState>,
    Json(d): Json<PeerDependencyInput>,
) -> Result<StatusCode, ApiError> {
    let peers = Config::load().peers;
    let name = peers
        .iter()
        .find(|p| plain_path(&p.path) == d.peer_path)
        .map(|p| p.name.clone())
        .unwrap_or_default();
    with_conn(&s, |c| {
        let own = task_service::get_task(c, d.own_id)?;
        let peer_title = peer_link_service::list(c)?
            .into_iter()
            .find(|l| {
                l.own_id == d.own_id
                    && l.peer_path == d.peer_path
                    && l.peer_task_id == d.peer_task_id
                    && l.own_side == d.own_side
            })
            .map(|l| l.peer_title)
            .unwrap_or_default();
        let label = peer_dependency_label(&own.title, &name, &peer_title, d.own_side, "削除");
        undo_service::record_for(
            c,
            &label,
            |_| Some(d.own_id),
            |c| peer_link_service::remove(c, d.own_id, &d.peer_path, d.peer_task_id, d.own_side),
        )
    })?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- 関連資料 ----------

#[derive(serde::Deserialize)]
struct NewLink {
    url: String,
    /// 省略するとリンク先のページの名前（取れなければホスト名とパス）
    title: Option<String>,
}

/// 関連資料を足す。名前はリンク先のページから取る（データベースのロックは取らずに通信する）
async fn add_link(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<NewLink>,
) -> ApiResult<Task> {
    let url = link_service::normalize_url(&req.url)?;
    let title = title_for(&url, req.title).await;
    with_conn(&s, |c| {
        let label = format!(
            "「{}」に関連資料を追加",
            task_service::get_task(c, id)?.title
        );
        undo_service::record_for(
            c,
            &label,
            |_| Some(id),
            |c| link_service::add_link(c, id, &url, &title),
        )?;
        task_service::get_task(c, id)
    })
    .map(Json)
}

/// 資料の名前：指定がなければ、URL ならリンク先のページの名前（取れなければ空で、あとで場所から決める）。
/// ファイルの場所は読みに行かない（空にして、ファイル名にする）
async fn title_for(location: &str, given: Option<String>) -> String {
    match given.filter(|t| !t.trim().is_empty()) {
        Some(t) => t,
        None if link_service::is_local_path(location) => String::new(),
        None => crate::link_title::fetch_title(location)
            .await
            .unwrap_or_default(),
    }
}

// ---------- 図書館 ----------

/// 自分の図書館（他の人の分は /peers の board.books と関連資料から画面がまとめる）
async fn get_library(State(s): State<AppState>) -> ApiResult<Library> {
    with_conn(&s, |c| {
        Ok(Library {
            books: library_service::list(c)?,
            opened: library_service::opened(c)?,
            missing: library_service::missing(c)?,
        })
    })
    .map(Json)
}

#[derive(serde::Serialize)]
struct Library {
    books: Vec<library_service::Book>,
    /// 場所 → 最後に開いた日時（他の人の本も。開いたことがなければ載らない）
    opened: std::collections::BTreeMap<String, String>,
    /// 場所 → 開こうとして見つからなかった日時（また開けたら消える）
    missing: std::collections::BTreeMap<String, String>,
}

#[derive(serde::Deserialize)]
struct NewBook {
    location: String,
    title: Option<String>,
}

#[derive(serde::Serialize)]
struct AddedBook {
    book: library_service::Book,
    /// 新しく足したか（同じ場所がすでにあれば false で、その本を返す）
    added: bool,
}

async fn add_book(State(s): State<AppState>, Json(req): Json<NewBook>) -> ApiResult<AddedBook> {
    let location = link_service::normalize_url(&req.location)?;
    let title = title_for(&location, req.title).await;
    with_conn(&s, |c| {
        if library_service::contains(c, &location)? {
            let (book, _) = library_service::add(c, &location, &title)?;
            return Ok(AddedBook { book, added: false });
        }
        let name = if title.trim().is_empty() {
            link_service::fallback_title(&location)
        } else {
            title.clone()
        };
        let label = format!("図書館に「{name}」を登録");
        let (book, added) =
            undo_service::record(c, &label, |c| library_service::add(c, &location, &title))?;
        Ok(AddedBook { book, added })
    })
    .map(Json)
}

#[derive(serde::Deserialize)]
struct BookPatch {
    title: Option<String>,
    memo: Option<String>,
    /// true で書庫へ、false で本棚へ
    archived: Option<bool>,
}

async fn update_book(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(p): Json<BookPatch>,
) -> ApiResult<library_service::Book> {
    with_conn(&s, |c| {
        let book = library_service::get(c, id)?;
        let label = match (&p.title, &p.memo, p.archived) {
            (None, None, Some(true)) => format!("「{}」を書庫へ移す", book.title),
            (None, None, Some(false)) => format!("「{}」を本棚へ戻す", book.title),
            (Some(_), None, None) => format!("本「{}」の名前", book.title),
            (None, Some(_), None) => format!("本「{}」のメモ", book.title),
            _ => format!("本「{}」の変更", book.title),
        };
        undo_service::record(c, &label, |c| {
            library_service::update(c, id, p.title.as_deref(), p.memo.as_deref(), p.archived)
        })
    })
    .map(Json)
}

async fn delete_book(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    with_conn(&s, |c| {
        let label = format!("書庫から「{}」を消す", library_service::get(c, id)?.title);
        undo_service::record(c, &label, |c| library_service::delete(c, id))
    })?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Deserialize)]
struct RenameLink {
    title: String,
}

async fn rename_link(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<RenameLink>,
) -> ApiResult<crate::model::TaskLink> {
    with_conn(&s, |c| {
        undo_service::record(c, "関連資料の名前の変更", |c| {
            link_service::rename_link(c, id, &req.title)
        })
    })
    .map(Json)
}

async fn delete_link(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    with_conn(&s, |c| {
        undo_service::record(c, "関連資料の削除", |c| {
            link_service::delete_link(c, id)
        })
    })?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- テンプレート ----------

async fn list_templates(State(s): State<AppState>) -> ApiResult<Vec<TemplateSummary>> {
    with_conn(&s, template_service::list_templates).map(Json)
}

async fn get_template(State(s): State<AppState>, Path(id): Path<i64>) -> ApiResult<Template> {
    with_conn(&s, |c| template_service::get_template(c, id)).map(Json)
}

#[derive(serde::Deserialize)]
struct SaveTemplate {
    name: String,
    ids: Vec<i64>,
}

async fn save_template(
    State(s): State<AppState>,
    Json(req): Json<SaveTemplate>,
) -> ApiResult<TemplateSummary> {
    let label = format!("テンプレート『{}』の保存", req.name.trim());
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| {
            template_service::save_template(c, &req.name, &req.ids)
        })
    })
    .map(Json)
}

#[derive(serde::Deserialize)]
struct RenameTemplate {
    name: String,
}

async fn rename_template(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<RenameTemplate>,
) -> ApiResult<TemplateSummary> {
    let label = format!("テンプレートの名前を『{}』に変更", req.name.trim());
    with_conn(&s, |c| {
        undo_service::record(c, &label, |c| {
            template_service::rename_template(c, id, &req.name)
        })
    })
    .map(Json)
}

async fn delete_template(
    State(s): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    with_conn(&s, |c| {
        let label = format!(
            "テンプレート『{}』の削除",
            template_service::get_template(c, id)?.summary.name
        );
        undo_service::record(c, &label, |c| template_service::delete_template(c, id))
    })?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Deserialize)]
struct ApplyTemplate {
    start_date: String,
    placement: Placement,
}

#[derive(serde::Serialize)]
struct Applied {
    /// 作ったタスクの数（子を含む）
    created: usize,
}

async fn apply_template(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<ApplyTemplate>,
) -> ApiResult<Applied> {
    with_conn(&s, |c| {
        let label = format!(
            "テンプレート『{}』から作成",
            template_service::get_template(c, id)?.summary.name
        );
        undo_service::record(c, &label, |c| {
            template_service::apply_template(c, id, &req.start_date, req.placement)
        })
    })
    .map(|created| Json(Applied { created }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(v: serde_json::Value) -> ImportIssue {
        serde_json::from_value(v).unwrap()
    }

    /// 乗り換えの取り込み：親子・日程・見積もり・状態を写し、紐付け済みは作らない。日程のない最上位は「その他」へ
    #[test]
    fn import_builds_tree_with_dates_and_status() {
        let c = crate::db::open_in_memory().unwrap();
        // 子を親より先に並べても、親の下に入る
        let out = import_issues(
            &c,
            vec![
                issue(json!({ "key": "ABC-2", "summary": "子", "parent": "ABC-1", "due": "2026-12-10", "start": "2026-12-01", "estimate_min": 240, "status_category": "done" })),
                issue(json!({ "key": "ABC-1", "summary": "親", "status_category": "indeterminate", "due": "2026-12-20" })),
                issue(json!({ "key": "ABC-3", "summary": "日程なし", "start": "2026-12-09", "due": "2026-12-05" })),
            ],
        )
        .unwrap();
        assert_eq!(out.len(), 3);
        let by = |k: &str| {
            out.iter()
                .find(|t| t.jira_key.as_deref() == Some(k))
                .unwrap()
                .clone()
        };
        let (p, ch, other) = (by("ABC-1"), by("ABC-2"), by("ABC-3"));
        assert_eq!(ch.parent_id, Some(p.id));
        assert!(!p.is_inbox);
        assert_eq!(p.status, TaskStatus::Doing);
        assert_eq!(ch.status, TaskStatus::Done);
        assert_eq!(ch.planned_start.as_deref(), Some("2026-12-01"));
        assert_eq!(ch.estimate_min, Some(240));
        // 開始日が期日より後なら開始日は入れない。日程（期日）があるので線表へ
        assert_eq!(other.planned_start, None);
        assert!(!other.is_inbox);
        // もう一度取り込んでも二重にならない。紐付け済みの親の下に新しい子が入る
        let again = import_issues(
            &c,
            vec![
                issue(json!({ "key": "ABC-1", "summary": "親" })),
                issue(json!({ "key": "ABC-4", "summary": "新しい子", "parent": "ABC-1" })),
                issue(json!({ "key": "ABC-5", "summary": "メモ" })),
            ],
        )
        .unwrap();
        assert_eq!(again.len(), 2);
        let find = |k: &str| {
            again
                .iter()
                .find(|t| t.jira_key.as_deref() == Some(k))
                .unwrap()
        };
        assert_eq!(find("ABC-4").parent_id, Some(p.id));
        assert!(find("ABC-5").is_inbox);
    }
}
