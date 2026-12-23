//! MCP サーバー（`my_todo mcp`）。標準入出力で JSON-RPC 2.0 を 1 行 1 メッセージでやり取りする。
//!
//! 画面と同じサービス層を呼び、変更はすべて undo_service::record で包む。
//! そのため AI が行った変更も、画面の Ctrl+Z で元に戻せる。
//! 標準出力は JSON-RPC 専用。ログは標準エラーへ出す。
//!
//! 読むツールを土台にし、書くツールはその一部だけを扱う（読めるものは書けるものより多い）。
//! 判定（期限切れ・遅れ・負荷など）は analysis_service にまとめ、画面と同じ結果を返す。

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};

use crate::error::AppResult;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::model::{
    MoveTarget, NewTask, Placement, Task, TaskCategory, TaskKind, TaskPatch, TaskStatus,
};
use crate::service::analysis_service::{self, Pace, Tree};
use crate::service::review_service::{self, ReviewInput, ReviewReason};
use crate::service::work_service::{self, Allocation, SaveDay, SettingsPatch};
use crate::service::{
    ServiceError, agenda_service, link_service, task_service, template_service, undo_service,
};

/// 対応する MCP のプロトコルの版（新しい順）。クライアントが求めた版に対応していればそれを返す
const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "個人の工数管理アプリ my_todo のタスクを扱う。\
タスクは木構造で、最上位は「タスク」（線表に載る）と「その他」（線表に出さないタスクの置き場。思いついたことの書き留め・期間を決めない改善や Q&A など）に分かれる。\
日付はすべて YYYY-MM-DD、時間はすべて時間（hours）。工数は 1 日の勤務時間をタスクごとの割合で 0.5 時間刻みに振り分けて記録する。\
変更は画面の Ctrl+Z（または undo ツール）で元に戻せる。\
まず get_overview で全体（今日すること・要確認・遅れ）をつかみ、詳しくは get_task・list_tasks で掘る。\
「今日やること」は get_today（画面の「今日すること」）か get_schedule（今週・来週まで）、\
気になる点は get_alerts（画面の「要確認」）、工数の振り返りは get_work_summary と list_reviews。\
思いついた ToDo は add_todo（既定で「その他」に入る）を使う。";

pub fn run(conn: &Connection) -> AppResult<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle_message(conn, &msg),
            Err(e) => Some(error_response(
                Value::Null,
                -32700,
                &format!("JSON として読めません: {e}"),
            )),
        };
        if let Some(resp) = response {
            writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// 1 メッセージを処理する。通知（id なし）には応答しない
pub fn handle_message(conn: &Connection, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let id = id?; // 通知（notifications/initialized など）
    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => Ok(call_tool(conn, &params)),
        _ => Err((-32601, format!("未対応のメソッドです: {method}"))),
    };
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err((code, m)) => error_response(id, code, &m),
    })
}

fn initialize(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let version = PROTOCOL_VERSIONS
        .iter()
        .find(|v| **v == requested)
        .unwrap_or(&PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "my_todo", "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}

// ---------- ツールの定義 ----------
fn date_prop(desc: &str) -> Value {
    json!({ "type": ["string", "null"], "description": format!("{desc}（YYYY-MM-DD。null で取り消し）") })
}

fn base_date_prop() -> Value {
    json!({ "type": "string", "description": "基準日（YYYY-MM-DD）。省略で今日" })
}

str_enum! {
    /// 公開するツール。定義（tools/list）と実行（tools/call）の両方がこの enum の網羅的な match なので、
    /// ツールを足したときに片方を書き忘れるとコンパイルエラーになる
    pub enum Tool {
        // 読む
        GetOverview => "get_overview",
        GetToday => "get_today",
        GetSchedule => "get_schedule",
        GetAlerts => "get_alerts",
        ListTasks => "list_tasks",
        GetTask => "get_task",
        ListDependencies => "list_dependencies",
        GetWorkDay => "get_work_day",
        GetWorkSummary => "get_work_summary",
        ListReviews => "list_reviews",
        GetSettings => "get_settings",
        ListTags => "list_tags",
        ListTemplates => "list_templates",
        // 書く
        AddTodo => "add_todo",
        UpdateTask => "update_task",
        MoveTask => "move_task",
        DeleteTask => "delete_task",
        AddDependency => "add_dependency",
        RemoveDependency => "remove_dependency",
        AddLink => "add_link",
        RenameLink => "rename_link",
        RemoveLink => "remove_link",
        LogWorkDay => "log_work_day",
        SaveReview => "save_review",
        UpdateSettings => "update_settings",
        ApplyTemplate => "apply_template",
        Undo => "undo",
        Redo => "redo",
    }
}

str_enum! {
    /// タスクごとの知らせの種類（list_tasks の絞り込みと、各タスクの alerts に出る）
    pub enum AlertKind {
        /// 終了予定日を過ぎても完了していない
        Overdue => "overdue",
        /// 開始予定日を過ぎても未着手
        LateStart => "late_start",
        /// 次にやる日を過ぎている
        NextOverdue => "next_overdue",
        /// 見積もりがない
        NoEstimate => "no_estimate",
        /// 1 件だけで期間に収まらない
        TooHeavy => "too_heavy",
        /// 依存関係の順番が逆
        BrokenDependency => "broken_dependency",
        /// イナズマ線で遅れ
        Behind => "behind",
    }
}

fn str_list(items: &[&'static str]) -> Value {
    json!(items)
}

/// タスクの項目（追加・更新で共通）
fn task_fields() -> serde_json::Map<String, Value> {
    let statuses: Vec<&str> = TaskStatus::ALL.iter().map(|s| s.as_str()).collect();
    let kinds: Vec<&str> = TaskKind::ALL.iter().map(|s| s.as_str()).collect();
    let categories: Vec<&str> = TaskCategory::ALL.iter().map(|s| s.as_str()).collect();
    let v = json!({
        "title": { "type": "string", "description": "タイトル" },
        "status": { "type": "string", "enum": statuses, "description": "todo=未着手 / doing=作業中 / done=完了" },
        "note": { "type": ["string", "null"], "description": "メモ（null か空文字で消す）" },
        "planned_start": date_prop("開始予定日"),
        "planned_end": date_prop("終了予定日"),
        "next_action": { "type": ["string", "null"], "description": "次にやること（例：課長にレビュー依頼）" },
        "next_action_date": date_prop("次にやる日"),
        "tags": { "type": "array", "items": { "type": "string" }, "description": "タグ（指定した一覧で置き換える）" },
        "estimate_hours": { "type": ["number", "null"], "description": "見積もり（時間）" },
        "progress": { "type": ["integer", "null"], "minimum": 0, "maximum": 100, "description": "進捗（何 % 終わったか。0〜100。工数の消化率とは別）" },
        "kind": { "type": "string", "enum": kinds, "description": "self=自分の作業 / external=他の人の作業（線表に置くだけ）" },
        "category": { "type": "string", "enum": categories, "description": "種類：task=タスク（既定） / improvement=改善（すでにあるものを良くする・直す） / qa=Q&A（問い合わせへの対応）。子を作ると親の種類を引き継ぐ" },
    });
    as_object(v)
}

fn as_object(v: Value) -> serde_json::Map<String, Value> {
    match v {
        Value::Object(m) => m,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => {
            serde_json::Map::new()
        }
    }
}

fn add_props() -> serde_json::Map<String, Value> {
    let mut m = task_fields();
    m.remove("status");
    m.insert(
        "parent_id".into(),
        json!({ "type": "integer", "description": "親タスクの id。指定するとその子になる" }),
    );
    m.insert("to_tasks".into(), json!({ "type": "boolean", "description": "true なら「その他」ではなくタスク（線表）の最上位に入れる。既定 false" }));
    m
}

fn update_props() -> serde_json::Map<String, Value> {
    let mut m = task_fields();
    m.insert(
        "id".into(),
        json!({ "type": "integer", "description": "タスクの id" }),
    );
    m
}

fn dependency_props() -> Value {
    json!({ "type": "object", "properties": {
        "pre_id": { "type": "integer", "description": "先に終わらせるタスクの id" },
        "post_id": { "type": "integer", "description": "後のタスクの id（pre が終わってから始める）" }
    }, "required": ["pre_id", "post_id"] })
}

fn range_props(desc: &str) -> Value {
    json!({ "type": "object", "properties": {
        "from": { "type": "string", "description": format!("{desc}の始め（YYYY-MM-DD）。省略で 30 日前") },
        "to": { "type": "string", "description": format!("{desc}の終わり（YYYY-MM-DD）。省略で今日") }
    } })
}

fn settings_props() -> Value {
    json!({ "type": "object", "properties": {
        "hours_per_day": { "type": "number", "description": "1D（1 人日）の時間" },
        "default_work_hours": { "type": "number", "description": "新しい日の勤務時間の初期値" },
        "load_heavy_from_hours": { "type": "number", "description": "線表のバーの太さの区切り：見積もりがこれ以上なら「太い」" },
        "load_medium_from_hours": { "type": "number", "description": "これ以上なら「普通」、より小さいと「細い」（太い > 普通 で指定）" }
    } })
}

impl Tool {
    /// tools/list に出す定義
    fn definition(self) -> Value {
        let read = json!({ "readOnlyHint": true });
        let empty = json!({ "type": "object", "properties": {} });
        let (title, description, schema, annotations): (&str, &str, Value, Value) = match self {
            Tool::GetOverview => (
                "全体の様子",
                "今の全体像をまとめて返す：今日すること・要確認の件数と中身・遅れているタスク・作業中のタスク・今週の工数の記録漏れ。最初に呼ぶとよい。",
                json!({ "type": "object", "properties": { "date": base_date_prop() } }),
                read,
            ),
            Tool::GetToday => (
                "今日すること",
                "画面の「今日すること」と同じ：今日が終了予定日・次にやる日・開始予定日のタスクと、期間の途中のタスク（子のないものだけ）。他の人の作業と完了は除く。",
                json!({ "type": "object", "properties": { "date": base_date_prop() } }),
                read,
            ),
            Tool::GetSchedule => (
                "今日・今週の予定",
                "期限切れ・今日・今週（日曜まで）・来週の予定を返す。次の予定の日付・終了予定日・作業中のタスクから組み立てる。",
                json!({ "type": "object", "properties": { "date": base_date_prop() } }),
                read,
            ),
            Tool::GetAlerts => (
                "要確認",
                "画面の「要確認」と同じ：期限切れ・開始遅れ・次の予定の過ぎたもの・順番が逆の依存関係・見積もりなし・期間に収まらない・詰め込みすぎの期間・今週の工数の記録漏れ。加えてイナズマ線で遅れているタスク。",
                json!({ "type": "object", "properties": { "date": base_date_prop() } }),
                read,
            ),
            Tool::ListTasks => (
                "タスクの一覧",
                "タスクを絞り込んで一覧する（画面と同じ順：線表 → 「その他」、木の順）。既定では完了を除く。各タスクに進捗・遅れ/進み・知らせ・依存先が付く。",
                json!({ "type": "object", "properties": {
                    "query": { "type": "string", "description": "タイトル・メモ・次の予定・タグ・Jira キーに含まれる語（空白区切りですべて含む）" },
                    "status": { "type": "array", "items": { "type": "string", "enum": ["todo", "doing", "done"] }, "description": "状態で絞る" },
                    "tag": { "type": "string", "description": "このタグが自分か祖先に付いているもの" },
                    "section": { "type": "string", "enum": ["all", "tasks", "inbox"], "description": "tasks=線表 / inbox=「その他」。既定 all" },
                    "kind": { "type": "string", "enum": ["self", "external"], "description": "self=自分の作業 / external=他の人の作業" },
                    "category": { "type": "string", "enum": ["task", "improvement", "qa"], "description": "種類で絞る" },
                    "parent_id": { "type": "integer", "description": "このタスクの子孫だけ" },
                    "leaf_only": { "type": "boolean", "description": "子のないタスクだけ" },
                    "alert": { "type": "string", "enum": str_list(&AlertKind::ALL.iter().map(|a| a.as_str()).collect::<Vec<_>>()), "description": "この知らせがあるものだけ" },
                    "pace": { "type": "string", "enum": ["behind", "on_track", "ahead"], "description": "イナズマ線の判定で絞る" },
                    "from": { "type": "string", "description": "期間（バーの範囲）がこの日以降にかかるもの（YYYY-MM-DD）" },
                    "to": { "type": "string", "description": "期間がこの日以前にかかるもの（YYYY-MM-DD）" },
                    "completed_from": { "type": "string", "description": "この日以降に完了したもの" },
                    "completed_to": { "type": "string", "description": "この日以前に完了したもの" },
                    "include_done": { "type": "boolean", "description": "完了も含める。既定 false（status・completed_* を指定したときは無視）" },
                    "detail": { "type": "boolean", "description": "メモ・関連資料・変更日時なども付ける。既定 false" },
                    "limit": { "type": "integer", "description": "最大件数。既定 100" },
                    "date": base_date_prop()
                } }),
                read,
            ),
            Tool::GetTask => (
                "タスクの詳細",
                "1 件のタスクのすべて：メモ・関連資料・依存関係（前後のタスクと順番が逆か）・進捗（子からの計算を含む）・イナズマ線の判定・負荷（見積もりと期間の平日）・知らせ・振り返り・日ごとの工数・子タスク・変更履歴。",
                json!({ "type": "object", "properties": {
                    "id": { "type": "integer", "description": "タスクの id" },
                    "descendants": { "type": "boolean", "description": "子だけでなく子孫すべてを木の順で付ける。既定 false" },
                    "date": base_date_prop()
                }, "required": ["id"] }),
                read,
            ),
            Tool::ListDependencies => (
                "依存関係の一覧",
                "すべての依存関係（先に終わらせるタスク → 後のタスク）と、順番が逆になっているか。",
                json!({ "type": "object", "properties": {
                    "broken_only": { "type": "boolean", "description": "順番が逆のものだけ" },
                    "include_done": { "type": "boolean", "description": "完了したタスクを含むものも出す。既定 false" }
                } }),
                read,
            ),
            Tool::GetWorkDay => (
                "その日の工数",
                "その日の勤務時間・タスクごとの振り分け・その日に関わったタスク（振り分けの候補）を返す。",
                json!({ "type": "object", "properties": {
                    "date": { "type": "string", "description": "YYYY-MM-DD。省略で今日" }
                } }),
                read,
            ),
            Tool::GetWorkSummary => (
                "期間の工数のまとめ",
                "期間の日ごとの勤務時間、タスクごと・最上位のタスクごと・種類（タスク・改善・Q&A）ごと・タグごとの合計、平日で勤務時間を記録していない日。task_id を指定するとそのタスク（子孫を含む）の日ごとの工数。",
                {
                    let mut s = range_props("期間");
                    s["properties"]["task_id"] =
                        json!({ "type": "integer", "description": "このタスクと子孫だけ" });
                    s
                },
                read,
            ),
            Tool::ListReviews => (
                "振り返りの一覧",
                "期間内に完了した自分のタスクの、最初の見積もり・今の見積もり・実績・内訳（子ごと）・ずれの理由・自由記述。新しい順。",
                range_props("完了日"),
                read,
            ),
            Tool::GetSettings => (
                "設定",
                "1D の時間・勤務時間の初期値・バーの太さの区切り。振り返りの理由の候補も返す。",
                empty,
                read,
            ),
            Tool::ListTags => ("タグの一覧", "使われているタグと件数。", empty, read),
            Tool::ListTemplates => (
                "テンプレートの一覧",
                "保存されたテンプレート（タスクの木の型）と、項目数・期間（日数）。中身も返す。日付は基準日から何日目か（offset）で入っている。",
                empty,
                read,
            ),
            Tool::AddTodo => (
                "ToDo を追加",
                "タスクを追加する。必須はタイトルだけ。既定では「その他」に入る。",
                json!({ "type": "object", "properties": add_props(), "required": ["title"] }),
                json!({}),
            ),
            Tool::UpdateTask => (
                "タスクを更新",
                "タスクの項目を更新する。指定した項目だけ変わる。完了にするには status を done にする。完了したタスクは日程・見積もり・進捗を変えられない（未完了に戻すと変えられる）。",
                json!({ "type": "object", "properties": update_props(), "required": ["id"] }),
                json!({}),
            ),
            Tool::MoveTask => (
                "タスクを移動",
                "親の付け替えと並べ替え。parent_id を指定するとその子に、省略すると to で指定した最上位へ移す。",
                json!({ "type": "object", "properties": {
                    "id": { "type": "integer" },
                    "parent_id": { "type": "integer", "description": "新しい親の id" },
                    "to": { "type": "string", "enum": ["tasks", "inbox"], "description": "parent_id を省略したときの移動先。既定 tasks" },
                    "index": { "type": "integer", "description": "兄弟の中での位置（0 始まり）。省略で末尾" }
                }, "required": ["id"] }),
                json!({}),
            ),
            Tool::DeleteTask => (
                "タスクを削除",
                "タスクを子孫ごと削除する。undo で元に戻せる。",
                json!({ "type": "object", "properties": { "id": { "type": "integer" } }, "required": ["id"] }),
                json!({ "destructiveHint": true }),
            ),
            Tool::AddDependency => (
                "依存関係を足す",
                "pre（先に終わらせるタスク）が終わってから post を始める、というつながりを足す。輪になるつなぎ方はできない。",
                dependency_props(),
                json!({}),
            ),
            Tool::RemoveDependency => (
                "依存関係を外す",
                "pre → post のつながりを外す。",
                dependency_props(),
                json!({}),
            ),
            Tool::AddLink => (
                "関連資料を足す",
                "タスクに関連資料（http/https の URL か、C:\\… や \\\\サーバー\\… のファイルの場所）を付ける。title を省略すると URL・ファイル名から名前を作る。図書館になければ図書館にも入る。",
                json!({ "type": "object", "properties": {
                    "task_id": { "type": "integer" },
                    "url": { "type": "string" },
                    "title": { "type": "string", "description": "表示名" }
                }, "required": ["task_id", "url"] }),
                json!({}),
            ),
            Tool::RenameLink => (
                "関連資料の名前を変える",
                "関連資料の表示名を変える（id は get_task の links にある）。",
                json!({ "type": "object", "properties": {
                    "id": { "type": "integer", "description": "関連資料の id" },
                    "title": { "type": "string" }
                }, "required": ["id", "title"] }),
                json!({}),
            ),
            Tool::RemoveLink => (
                "関連資料を外す",
                "関連資料を外す（id は get_task の links にある）。",
                json!({ "type": "object", "properties": {
                    "id": { "type": "integer", "description": "関連資料の id" }
                }, "required": ["id"] }),
                json!({}),
            ),
            Tool::LogWorkDay => (
                "工数を記録",
                "その日の勤務時間（残業込みの実際の時間）と、タスクごとの割合を保存する。勤務時間を割合で 0.5 時間刻みに振り分け、合計は勤務時間に一致する。その日の振り分けはこの内容で置き換わる。例：10 時間を A:3, B:1 → A 7.5h, B 2.5h。",
                json!({ "type": "object", "properties": {
                    "date": { "type": "string", "description": "YYYY-MM-DD。省略で今日" },
                    "worked_hours": { "type": "number", "description": "勤務時間（0.5 時間刻み）" },
                    "allocations": { "type": "array", "description": "タスクごとの割合", "items": {
                        "type": "object",
                        "properties": { "task_id": { "type": "integer" }, "weight": { "type": "number", "description": "割合（0 以上。比で効く）" } },
                        "required": ["task_id", "weight"]
                    } }
                }, "required": ["worked_hours", "allocations"] }),
                json!({}),
            ),
            Tool::SaveReview => (
                "振り返りを書く",
                "完了したタスクの、見積もりと実績のずれの理由（候補から複数）と自由記述を保存する。指定した内容で置き換わる。両方空なら消す。",
                json!({ "type": "object", "properties": {
                    "task_id": { "type": "integer" },
                    "reasons": { "type": "array", "items": { "type": "string", "enum": str_list(&ReviewReason::ALL.iter().map(|r| r.as_str()).collect::<Vec<_>>()) },
                        "description": "as_estimated=見積もりどおり / easier=想定より簡単 / investigation=調査・確認に時間 / spec_change=仕様変更 / rework=手戻り / interruption=割り込み・待ち / missed=作業が見積もりから漏れていた" },
                    "note": { "type": ["string", "null"], "description": "自由記述" }
                }, "required": ["task_id"] }),
                json!({}),
            ),
            Tool::UpdateSettings => (
                "設定を変える",
                "指定した項目だけ変わる。",
                settings_props(),
                json!({}),
            ),
            Tool::ApplyTemplate => (
                "テンプレートから作る",
                "テンプレートからタスク（子を含む）を作る。日付は start_date を基準日として、保存したときと同じ間隔でずらす。状態は未着手。undo で元に戻せる。",
                json!({ "type": "object", "properties": {
                    "template_id": { "type": "integer" },
                    "start_date": { "type": "string", "description": "基準日（YYYY-MM-DD）。省略で今日" },
                    "parent_id": { "type": "integer", "description": "この親の子として作る" },
                    "to": { "type": "string", "enum": ["tasks", "inbox"], "description": "parent_id を省略したときの置き場所。既定 tasks（線表の最上位の末尾）" }
                }, "required": ["template_id"] }),
                json!({}),
            ),
            Tool::Undo => (
                "元に戻す",
                "直前の変更（画面・AI どちらの変更でも）を元に戻す。",
                empty,
                json!({}),
            ),
            Tool::Redo => ("やり直し", "元に戻した変更をやり直す。", empty, json!({})),
        };
        let mut v = json!({
            "name": self.as_str(),
            "title": title,
            "description": description,
            "inputSchema": schema,
        });
        if annotations.as_object().is_some_and(|m| !m.is_empty()) {
            v["annotations"] = annotations;
        }
        v
    }
}

fn tool_definitions() -> Value {
    Value::Array(Tool::ALL.iter().map(|t| t.definition()).collect())
}

// ---------- ツールの実行 ----------
fn call_tool(conn: &Connection, params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match run_tool(conn, name, &args) {
        Ok(value) => {
            // MCP の仕様で structuredContent はオブジェクトでないといけない。
            // 配列などを返すツールを足しても弾かれないよう、オブジェクト以外は包む
            let value = if value.is_object() {
                value
            } else {
                json!({ "result": value })
            };
            json!({
            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&value).unwrap_or_default() }],
            "structuredContent": value,
            "isError": false,
            })
        }
        // ツールの失敗は JSON-RPC のエラーではなく isError で返す（AI が読んで直せるように）
        Err(message) => json!({
            "content": [{ "type": "text", "text": message }],
            "isError": true,
        }),
    }
}

type ToolResult = std::result::Result<Value, String>;

fn svc<T>(r: std::result::Result<T, ServiceError>) -> std::result::Result<T, String> {
    r.map_err(|e| e.to_string())
}

fn to_json<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

fn arg_i64(args: &Value, key: &str) -> std::result::Result<i64, String> {
    args.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("{key} を整数で指定してください"))
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn arg_bool(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn arg_date(args: &Value) -> std::result::Result<String, String> {
    arg_named_date(args, "date")
}

/// 日付の引数（省略・空なら今日）。形を確かめる
fn arg_named_date(args: &Value, key: &str) -> std::result::Result<String, String> {
    match arg_str(args, key) {
        Some(d) => svc(crate::service::parse_date(d)).map(|_| d.to_string()),
        None => Ok(crate::service::today().to_string()),
    }
}

/// 省略できる日付の引数（形を確かめる）
fn arg_opt_date(args: &Value, key: &str) -> std::result::Result<Option<String>, String> {
    arg_str(args, key)
        .map(|d| svc(crate::service::parse_date(d)).map(|_| d.to_string()))
        .transpose()
}

/// 期間の引数（from 省略で to の 30 日前、to 省略で今日）
fn arg_range(args: &Value) -> std::result::Result<(String, String), String> {
    let to = arg_named_date(args, "to")?;
    let from = match arg_opt_date(args, "from")? {
        Some(f) => f,
        None => {
            let d = svc(crate::service::parse_date(&to))?;
            d.checked_sub(jiff::Span::new().days(30))
                .map(|x| x.to_string())
                .unwrap_or(to.clone())
        }
    };
    if from > to {
        return Err(format!("from（{from}）が to（{to}）より後です"));
    }
    Ok((from, to))
}

fn arg_hours_min(args: &Value, key: &str) -> std::result::Result<Option<i64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .map(|h| Some((h * 60.0).round() as i64))
            .ok_or_else(|| format!("{key} は数値（時間）で指定してください")),
    }
}

fn run_tool(conn: &Connection, name: &str, args: &Value) -> ToolResult {
    let tool = Tool::parse(name).ok_or_else(|| format!("未対応のツールです: {name}"))?;
    match tool {
        Tool::GetOverview => {
            let today = arg_date(args)?;
            let ctx = Ctx::load(conn, &today)?;
            let ix = ctx.index();
            let tasks = &ctx.tasks;
            let alerts = ix.alerts(conn)?;
            let behind: Vec<Value> = tree_order(tasks)
                .into_iter()
                .filter(|t| {
                    t.kind == TaskKind::Own && ix.tree.pace(t, &today) == Some(Pace::Behind)
                })
                .map(|t| ix.brief(t))
                .collect();
            let doing: Vec<Value> = tree_order(tasks)
                .into_iter()
                .filter(|t| t.status == TaskStatus::Doing && t.kind == TaskKind::Own)
                .map(|t| ix.brief(t))
                .collect();
            let count = |s: TaskStatus| tasks.iter().filter(|t| t.status == s).count();
            Ok(json!({
                "date": today,
                "counts": {
                    "todo": count(TaskStatus::Todo),
                    "doing": count(TaskStatus::Doing),
                    "done": count(TaskStatus::Done),
                    "inbox": tasks.iter().filter(|t| ix.root(t).is_inbox && t.status != TaskStatus::Done).count(),
                },
                "today": ix.today(),
                "alerts": alerts,
                "behind": behind,
                "doing": doing,
            }))
        }
        Tool::GetToday => {
            let today = arg_date(args)?;
            let ctx = Ctx::load(conn, &today)?;
            Ok(ctx.index().today())
        }
        Tool::GetSchedule => {
            let date = arg_date(args)?;
            let today = svc(crate::service::parse_date(&date))?;
            let agenda = svc(agenda_service::agenda(conn, today))?;
            Ok(to_json(&agenda))
        }
        Tool::GetAlerts => {
            let today = arg_date(args)?;
            let ctx = Ctx::load(conn, &today)?;
            let ix = ctx.index();
            let mut v = ix.alerts(conn)?;
            v["behind"] = json!(
                tree_order(&ctx.tasks)
                    .into_iter()
                    .filter(|t| t.kind == TaskKind::Own
                        && ix.tree.pace(t, &today) == Some(Pace::Behind))
                    .map(|t| ix.brief(t))
                    .collect::<Vec<_>>()
            );
            Ok(v)
        }
        Tool::ListTasks => list_tasks(conn, args),
        Tool::GetTask => get_task(conn, args),
        Tool::ListDependencies => {
            let today = crate::service::today().to_string();
            let ctx = Ctx::load(conn, &today)?;
            let ix = ctx.index();
            let broken_only = arg_bool(args, "broken_only");
            let include_done = arg_bool(args, "include_done");
            let list: Vec<Value> = ix
                .tree
                .dependencies(&ctx.tasks)
                .into_iter()
                .filter(|d| !broken_only || d.broken)
                .filter(|d| {
                    include_done
                        || [d.pre_id, d.post_id].iter().all(|id| {
                            ix.tree
                                .by_id
                                .get(id)
                                .is_some_and(|t| t.status != TaskStatus::Done)
                        })
                })
                .map(|d| {
                    json!({
                        "pre": ix.brief_id(d.pre_id),
                        "post": ix.brief_id(d.post_id),
                        "broken": d.broken,
                    })
                })
                .collect();
            Ok(json!({ "total": list.len(), "dependencies": list }))
        }
        Tool::GetWorkDay => {
            let date = arg_date(args)?;
            work_day_result(conn, &date)
        }
        Tool::GetWorkSummary => work_summary(conn, args),
        Tool::ListReviews => {
            let (from, to) = arg_range(args)?;
            let items = svc(review_service::list(conn, &from, &to))?;
            Ok(json!({ "from": from, "to": to, "reviews": minutes_to_hours(to_json(&items)) }))
        }
        Tool::GetSettings => settings_result(conn),
        Tool::ListTags => Ok(json!({ "tags": svc(task_service::list_tags(conn))? })),
        Tool::ListTemplates => {
            let list = svc(template_service::list_templates(conn))?;
            let templates = list
                .iter()
                .map(|t| svc(template_service::get_template(conn, t.id)))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(json!({ "templates": minutes_to_hours(to_json(&templates)) }))
        }
        Tool::AddTodo => {
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let label = format!("AI:「{}」の追加", title.trim());
            let parent_id = args.get("parent_id").and_then(Value::as_i64);
            let to_tasks = arg_bool(args, "to_tasks");
            let patch = patch_from_args(args)?;
            let task = svc(undo_service::record_for(
                conn,
                &label,
                |t: &Task| Some(t.id),
                |c| {
                    let t = task_service::create_task(
                        c,
                        NewTask {
                            title,
                            parent_id,
                            note: None,
                            inbox: Some(!to_tasks),
                        },
                    )?;
                    task_service::update_task(c, t.id, patch)
                },
            ))?;
            task_result(conn, task.id)
        }
        Tool::UpdateTask => {
            let id = arg_i64(args, "id")?;
            let current = svc(task_service::get_task(conn, id))?;
            let patch = patch_from_args(args)?;
            let label = format!("AI:「{}」の変更", current.title);
            svc(undo_service::record_for(
                conn,
                &label,
                |_| Some(id),
                |c| task_service::update_task(c, id, patch),
            ))?;
            task_result(conn, id)
        }
        Tool::MoveTask => {
            let id = arg_i64(args, "id")?;
            let current = svc(task_service::get_task(conn, id))?;
            let target = MoveTarget {
                parent_id: args.get("parent_id").and_then(Value::as_i64),
                inbox: arg_str(args, "to") == Some("inbox"),
                index: args
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|i| i as usize),
            };
            let label = format!("AI:「{}」の移動", current.title);
            svc(undo_service::record_for(
                conn,
                &label,
                |_| Some(id),
                |c| task_service::move_task(c, id, target),
            ))?;
            task_result(conn, id)
        }
        Tool::DeleteTask => {
            let id = arg_i64(args, "id")?;
            let current = svc(task_service::get_task(conn, id))?;
            let label = format!("AI:「{}」の削除", current.title);
            svc(undo_service::record(conn, &label, |c| {
                task_service::delete_task(c, id)
            }))?;
            Ok(
                json!({ "deleted": id, "title": current.title, "hint": "undo ツールか画面の Ctrl+Z で元に戻せます" }),
            )
        }
        Tool::AddDependency | Tool::RemoveDependency => {
            let pre = arg_i64(args, "pre_id")?;
            let post = arg_i64(args, "post_id")?;
            let pre_title = svc(task_service::get_task(conn, pre))?.title;
            let post_title = svc(task_service::get_task(conn, post))?.title;
            let adding = tool == Tool::AddDependency;
            let verb = if adding { "追加" } else { "削除" };
            let label = format!("AI:「{pre_title}」→「{post_title}」のつながりを{verb}");
            svc(undo_service::record(conn, &label, |c| {
                if adding {
                    task_service::add_dependency(c, pre, post)
                } else {
                    task_service::remove_dependency(c, pre, post)
                }
            }))?;
            task_result(conn, post)
        }
        Tool::AddLink => {
            let task_id = arg_i64(args, "task_id")?;
            let url = arg_str(args, "url").ok_or("url を指定してください")?;
            let title = arg_str(args, "title").unwrap_or("");
            let task = svc(task_service::get_task(conn, task_id))?;
            let label = format!("AI:「{}」に関連資料を追加", task.title);
            svc(undo_service::record_for(
                conn,
                &label,
                |_| Some(task_id),
                |c| link_service::add_link(c, task_id, url, title),
            ))?;
            task_result(conn, task_id)
        }
        Tool::RenameLink => {
            let id = arg_i64(args, "id")?;
            let title = arg_str(args, "title").ok_or("title を指定してください")?;
            let link = svc(undo_service::record(
                conn,
                "AI:関連資料の名前を変更",
                |c| link_service::rename_link(c, id, title),
            ))?;
            Ok(json!({ "link": link }))
        }
        Tool::RemoveLink => {
            let id = arg_i64(args, "id")?;
            let task_id = svc(undo_service::record(
                conn,
                "AI:関連資料を削除",
                |c| link_service::delete_link(c, id),
            ))?;
            task_result(conn, task_id)
        }
        Tool::LogWorkDay => {
            let date = arg_date(args)?;
            let hours = args
                .get("worked_hours")
                .and_then(Value::as_f64)
                .ok_or("worked_hours を数値で指定してください")?;
            let allocations: Vec<Allocation> = args
                .get("allocations")
                .and_then(Value::as_array)
                .ok_or("allocations を配列で指定してください")?
                .iter()
                .map(|a| {
                    Ok(Allocation {
                        task_id: a
                            .get("task_id")
                            .and_then(Value::as_i64)
                            .ok_or("allocations の task_id がありません")?,
                        weight: a
                            .get("weight")
                            .and_then(Value::as_f64)
                            .ok_or("allocations の weight がありません")?,
                    })
                })
                .collect::<std::result::Result<_, &str>>()?;
            let input = SaveDay {
                worked_min: (hours * 60.0).round() as i64,
                allocations,
            };
            let label = format!("AI:{date} の工数");
            svc(undo_service::record(conn, &label, |c| {
                work_service::save_day(c, &date, input)
            }))?;
            work_day_result(conn, &date)
        }
        Tool::SaveReview => {
            let task_id = arg_i64(args, "task_id")?;
            let reasons: Vec<ReviewReason> = match args.get("reasons") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("reasons が正しくありません: {e}"))?,
            };
            let note = arg_str(args, "note").map(String::from);
            let task = svc(task_service::get_task(conn, task_id))?;
            let label = format!("AI:「{}」の振り返り", task.title);
            svc(undo_service::record(conn, &label, |c| {
                review_service::save(c, task_id, ReviewInput { reasons, note })
            }))?;
            task_result(conn, task_id)
        }
        Tool::UpdateSettings => {
            let patch = SettingsPatch {
                minutes_per_day: arg_hours_min(args, "hours_per_day")?,
                default_work_min: arg_hours_min(args, "default_work_hours")?,
                load_heavy_from_min: arg_hours_min(args, "load_heavy_from_hours")?,
                load_medium_from_min: arg_hours_min(args, "load_medium_from_hours")?,
            };
            svc(undo_service::record(conn, "AI:設定の変更", |c| {
                work_service::update_settings(c, patch)
            }))?;
            settings_result(conn)
        }
        Tool::ApplyTemplate => {
            let id = arg_i64(args, "template_id")?;
            let date = arg_named_date(args, "start_date")?;
            let placement = Placement::Into {
                parent_id: args.get("parent_id").and_then(Value::as_i64),
                inbox: arg_str(args, "to") == Some("inbox"),
            };
            let name = svc(template_service::get_template(conn, id))?.summary.name;
            let label = format!("AI:テンプレート『{name}』から作成");
            let created = svc(undo_service::record(conn, &label, |c| {
                template_service::apply_template(c, id, &date, placement)
            }))?;
            Ok(
                json!({ "template": name, "start_date": date, "created": created, "hint": "undo ツールか画面の Ctrl+Z で元に戻せます" }),
            )
        }
        Tool::Undo => Ok(json!({ "undone": svc(undo_service::undo(conn))? })),
        Tool::Redo => Ok(json!({ "redone": svc(undo_service::redo(conn))? })),
    }
}

/// 引数から TaskPatch を作る（見積もりは時間 → 分）
fn patch_from_args(args: &Value) -> std::result::Result<TaskPatch, String> {
    let mut obj = args.as_object().cloned().unwrap_or_default();
    for k in ["id", "parent_id", "to_tasks"] {
        obj.remove(k);
    }
    if let Some(h) = obj.remove("estimate_hours") {
        // null は「見積もりを消す」、数値は時間 → 分
        let min = if h.is_null() {
            Value::Null
        } else {
            let hours = h
                .as_f64()
                .ok_or("estimate_hours は数値で指定してください")?;
            json!((hours * 60.0).round() as i64)
        };
        obj.insert("estimate_min".into(), min);
    }
    serde_json::from_value(Value::Object(obj)).map_err(|e| format!("引数が正しくありません: {e}"))
}

/// 書いたあとに返すタスクの姿（get_task の詳細から履歴・工数を除いたもの）
fn task_result(conn: &Connection, id: i64) -> ToolResult {
    let today = crate::service::today().to_string();
    let ctx = Ctx::load(conn, &today)?;
    let ix = ctx.index();
    let t = ix
        .tree
        .by_id
        .get(&id)
        .copied()
        .ok_or_else(|| format!("タスクが見つかりません: {id}"))?;
    Ok(ix.summary(t, true))
}

fn get_task(conn: &Connection, args: &Value) -> ToolResult {
    let id = arg_i64(args, "id")?;
    let today = arg_date(args)?;
    let ctx = Ctx::load(conn, &today)?;
    let ix = ctx.index();
    let t = ix
        .tree
        .by_id
        .get(&id)
        .copied()
        .ok_or_else(|| format!("タスクが見つかりません: {id}"))?;
    let mut v = ix.summary(t, true);
    let dep = |other: i64, pre: &Task, post: &Task| {
        let mut b = ix.brief_id(other);
        b["broken"] = json!(ix.tree.dependency_broken(pre, post));
        b
    };
    v["depends_on"] = json!(
        t.depends_on
            .iter()
            .filter_map(|p| ix.tree.by_id.get(p).map(|pre| dep(*p, pre, t)))
            .collect::<Vec<_>>()
    );
    v["dependents"] = json!(
        ctx.tasks
            .iter()
            .filter(|x| x.depends_on.contains(&id))
            .map(|post| dep(post.id, t, post))
            .collect::<Vec<_>>()
    );
    v["load"] = match ix.tree.load(t) {
        Some(l) => json!({
            "estimate_hours": hours(l.estimate_min),
            "start": l.start,
            "end": l.end,
            "weekdays": l.weekdays,
            "capacity_hours": hours(l.weekdays * ctx.day_min),
            "too_heavy": ix.tree.too_heavy(t, ctx.day_min),
        }),
        None => Value::Null,
    };
    v["subtree_actual_hours"] = json!(hours(ix.tree.subtree_actual(t)));
    v["review"] = match svc(review_service::get_review(conn, id))? {
        Some((reasons, note)) => json!({ "reasons": reasons, "note": note }),
        None => Value::Null,
    };
    let entries = svc(work_service::list_entries(
        conn,
        "0001-01-01",
        "9999-12-31",
        Some(id),
    ))?;
    v["work_entries"] = json!(
        entries
            .iter()
            .map(|e| json!({ "date": e.date, "hours": hours(e.minutes) }))
            .collect::<Vec<_>>()
    );
    let kids: Vec<Value> = if arg_bool(args, "descendants") {
        tree_order(&ctx.tasks)
            .into_iter()
            .filter(|x| ix.ancestors(x).any(|a| a.id == id))
            .map(|x| {
                let mut s = ix.summary(x, false);
                s["parent_id"] = json!(x.parent_id);
                s
            })
            .collect()
    } else {
        ix.tree
            .children(id)
            .iter()
            .map(|x| ix.summary(x, false))
            .collect()
    };
    v["children"] = json!(kids);
    v["history"] = to_json(&svc(task_service::list_events(conn, id))?);
    Ok(v)
}

fn settings_result(conn: &Connection) -> ToolResult {
    let s = svc(work_service::get_settings(conn))?;
    Ok(json!({
        "hours_per_day": hours(s.minutes_per_day),
        "default_work_hours": hours(s.default_work_min),
        "load_heavy_from_hours": hours(s.load_heavy_from_min),
        "load_medium_from_hours": hours(s.load_medium_from_min),
        "review_reasons": ReviewReason::ALL.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
    }))
}

fn work_day_result(conn: &Connection, date: &str) -> ToolResult {
    let day = svc(work_service::get_day(conn, date))?;
    let settings = svc(work_service::get_settings(conn))?;
    let tasks = svc(task_service::list_tasks(conn))?;
    let tree = Tree::new(&tasks);
    let title = |id: i64| {
        tree.by_id
            .get(&id)
            .map(|t| path_title(&tree, t))
            .unwrap_or_default()
    };
    Ok(json!({
        "date": day.date,
        "worked_hours": day.worked_min.map(hours),
        "allocated_hours": hours(day.allocated_min),
        "hours_per_day": hours(settings.minutes_per_day),
        "entries": day.entries.iter().map(|e| json!({
            "task_id": e.task_id, "task": title(e.task_id), "weight": e.weight, "hours": hours(e.minutes)
        })).collect::<Vec<_>>(),
        "suggestions": day.suggestions.iter().map(|s| json!({
            "task_id": s.task_id, "task": title(s.task_id), "reason": s.reason, "on_gantt": s.on_gantt
        })).collect::<Vec<_>>(),
    }))
}

fn work_summary(conn: &Connection, args: &Value) -> ToolResult {
    let (from, to) = arg_range(args)?;
    let filter = args.get("task_id").and_then(Value::as_i64);
    let tasks = svc(task_service::list_tasks(conn))?;
    let tree = Tree::new(&tasks);
    if let Some(id) = filter
        && !tree.by_id.contains_key(&id)
    {
        return Err(format!("タスクが見つかりません: {id}"));
    }
    let in_scope = |task_id: i64| match filter {
        None => true,
        Some(f) => {
            task_id == f
                || tree
                    .by_id
                    .get(&task_id)
                    .is_some_and(|t| ancestors(&tree, t).any(|a| a.id == f))
        }
    };
    let entries: Vec<_> = svc(work_service::list_entries(conn, &from, &to, None))?
        .into_iter()
        .filter(|e| in_scope(e.task_id))
        .collect();
    let days = svc(work_service::list_days(conn, &from, &to))?;

    let mut by_task: HashMap<i64, i64> = HashMap::new();
    let mut by_root: HashMap<i64, i64> = HashMap::new();
    let mut by_tag: HashMap<String, i64> = HashMap::new();
    let mut by_date: HashMap<&str, i64> = HashMap::new();
    let mut by_category: HashMap<TaskCategory, i64> = HashMap::new();
    for e in &entries {
        *by_task.entry(e.task_id).or_default() += e.minutes;
        *by_date.entry(e.date.as_str()).or_default() += e.minutes;
        if let Some(t) = tree.by_id.get(&e.task_id) {
            *by_category.entry(t.category).or_default() += e.minutes;
            *by_root.entry(root(&tree, t).id).or_default() += e.minutes;
            // タグは自分と祖先に付いたものをまとめて 1 回ずつ数える
            let mut tags: HashSet<String> = HashSet::new();
            for x in std::iter::once(*t).chain(ancestors(&tree, t)) {
                tags.extend(x.tags.iter().cloned());
            }
            for tag in tags {
                *by_tag.entry(tag).or_default() += e.minutes;
            }
        }
    }
    let ranked = |m: &HashMap<i64, i64>| {
        let mut v: Vec<(i64, i64)> = m.iter().map(|(k, v)| (*k, *v)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v.into_iter()
            .map(|(id, min)| {
                let t = tree.by_id.get(&id);
                json!({
                    "task_id": id,
                    "task": t.map(|t| path_title(&tree, t)).unwrap_or_default(),
                    "status": t.map(|t| t.status),
                    "estimate_hours": t.and_then(|t| tree.estimate(t)).map(hours),
                    "hours": hours(min),
                })
            })
            .collect::<Vec<_>>()
    };
    let mut tags: Vec<(String, i64)> = by_tag.into_iter().collect();
    tags.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let recorded: Vec<String> = days.iter().map(|d| d.date.clone()).collect();
    let total: i64 = entries.iter().map(|e| e.minutes).sum();
    let mut out = json!({
        "from": from,
        "to": to,
        "allocated_hours": hours(total),
        "by_task": ranked(&by_task),
        "by_top_task": ranked(&by_root),
        "by_category": TaskCategory::ALL.iter().map(|c| json!({
            "category": c, "hours": hours(by_category.get(c).copied().unwrap_or(0))
        })).collect::<Vec<_>>(),
        "by_tag": tags.iter().map(|(n, m)| json!({ "tag": n, "hours": hours(*m) })).collect::<Vec<_>>(),
    });
    if filter.is_some() {
        let mut dates: Vec<(&str, i64)> = by_date.into_iter().collect();
        dates.sort();
        out["days"] = json!(
            dates
                .iter()
                .map(|(d, m)| json!({ "date": d, "hours": hours(*m) }))
                .collect::<Vec<_>>()
        );
    } else {
        out["worked_hours"] = json!(hours(days.iter().map(|d| d.worked_min).sum()));
        out["days"] = json!(days.iter().map(|d| json!({
            "date": d.date, "worked_hours": hours(d.worked_min), "allocated_hours": hours(d.allocated_min)
        })).collect::<Vec<_>>());
        let last = std::cmp::min(to.clone(), crate::service::today().to_string());
        out["unrecorded_weekdays"] = json!(analysis_service::unrecorded_weekdays(
            &from, &last, &recorded
        ));
    }
    Ok(out)
}

fn hours(min: i64) -> f64 {
    (min as f64 / 60.0 * 100.0).round() / 100.0
}

/// 「…_min」の数値を「…_hours」の時間に直す（入れ子もすべて）。AI には時間で見せる
fn minutes_to_hours(v: Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.into_iter()
                .map(|(k, v)| match (k.strip_suffix("_min"), v.as_i64()) {
                    (Some(base), Some(n)) => (format!("{base}_hours"), json!(hours(n))),
                    (Some(base), None) if v.is_null() => (format!("{base}_hours"), Value::Null),
                    (Some(_) | None, _) => (k, minutes_to_hours(v)),
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.into_iter().map(minutes_to_hours).collect()),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => v,
    }
}

fn list_tasks(conn: &Connection, args: &Value) -> ToolResult {
    let today = arg_date(args)?;
    let ctx = Ctx::load(conn, &today)?;
    let ix = ctx.index();
    let statuses: Vec<String> = args
        .get("status")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let include_done = arg_bool(args, "include_done");
    let tag = arg_str(args, "tag").map(str::to_lowercase);
    let section = arg_str(args, "section").unwrap_or("all");
    let kind = match arg_str(args, "kind") {
        Some(k) => Some(TaskKind::parse(k).ok_or_else(|| format!("kind が正しくありません: {k}"))?),
        None => None,
    };
    let category = match arg_str(args, "category") {
        Some(c) => Some(
            TaskCategory::parse(c).ok_or_else(|| format!("category が正しくありません: {c}"))?,
        ),
        None => None,
    };
    let alert = match arg_str(args, "alert") {
        Some(a) => {
            Some(AlertKind::parse(a).ok_or_else(|| format!("alert が正しくありません: {a}"))?)
        }
        None => None,
    };
    let pace = arg_str(args, "pace");
    let parent_id = args.get("parent_id").and_then(Value::as_i64);
    let leaf_only = arg_bool(args, "leaf_only");
    let from = arg_opt_date(args, "from")?;
    let to = arg_opt_date(args, "to")?;
    let completed_from = arg_opt_date(args, "completed_from")?;
    let completed_to = arg_opt_date(args, "completed_to")?;
    let by_completion = completed_from.is_some() || completed_to.is_some();
    let detail = arg_bool(args, "detail");
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
    let words: Vec<String> = arg_str(args, "query")
        .unwrap_or("")
        .to_lowercase()
        .split_whitespace()
        .map(String::from)
        .collect();

    let mut out = Vec::new();
    let mut total = 0;
    for t in tree_order(&ctx.tasks) {
        if !statuses.is_empty() {
            if !statuses.iter().any(|s| s == t.status.as_str()) {
                continue;
            }
        } else if !include_done && !by_completion && t.status == TaskStatus::Done {
            continue;
        }
        if section != "all" && (section == "inbox") != ix.root(t).is_inbox {
            continue;
        }
        if kind.is_some_and(|k| k != t.kind) {
            continue;
        }
        if category.is_some_and(|c| c != t.category) {
            continue;
        }
        if leaf_only && !ix.tree.children(t.id).is_empty() {
            continue;
        }
        if let Some(p) = parent_id
            && (t.id == p || !ix.ancestors(t).any(|a| a.id == p))
        {
            continue;
        }
        if let Some(tag) = &tag {
            let has = std::iter::once(t)
                .chain(ix.ancestors(t))
                .any(|x| x.tags.iter().any(|n| n.to_lowercase() == *tag));
            if !has {
                continue;
            }
        }
        if let Some(a) = alert
            && !ix.task_alerts(t).contains(&a)
        {
            continue;
        }
        if let Some(p) = pace
            && ix.tree.pace(t, &today).map(pace_str) != Some(p)
        {
            continue;
        }
        if from.is_some() || to.is_some() {
            let s = Tree::span_of(t);
            let (Some(start), Some(end)) = (s.start.clone().or(s.end.clone()), s.end.or(s.start))
            else {
                continue;
            };
            if from.as_ref().is_some_and(|f| end < *f) || to.as_ref().is_some_and(|x| start > *x) {
                continue;
            }
        }
        if by_completion {
            let Some(done) = t
                .completed_at
                .as_ref()
                .map(|c| c.chars().take(10).collect::<String>())
            else {
                continue;
            };
            if t.status != TaskStatus::Done
                || completed_from.as_ref().is_some_and(|f| done < *f)
                || completed_to.as_ref().is_some_and(|x| done > *x)
            {
                continue;
            }
        }
        if !words.is_empty() {
            let hay = [
                Some(t.title.as_str()),
                t.note.as_deref(),
                t.next_action.as_deref(),
                t.jira_key.as_deref(),
            ]
            .into_iter()
            .flatten()
            .chain(t.tags.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join("\n")
            .to_lowercase();
            if !words.iter().all(|w| hay.contains(w)) {
                continue;
            }
        }
        total += 1;
        if out.len() < limit {
            out.push(ix.summary(t, detail));
        }
    }
    Ok(json!({ "total": total, "tasks": out }))
}

fn pace_str(p: Pace) -> &'static str {
    match p {
        Pace::Behind => "behind",
        Pace::OnTrack => "on_track",
        Pace::Ahead => "ahead",
    }
}

/// 画面と同じ見え方の順に並べる：線表のタスク → 「その他」のタスク。それぞれ木の順（親のすぐ後にその子）
fn tree_order(tasks: &[Task]) -> Vec<&Task> {
    let mut children: HashMap<Option<i64>, Vec<&Task>> = HashMap::new();
    for t in tasks {
        children.entry(t.parent_id).or_default().push(t);
    }
    for list in children.values_mut() {
        list.sort_by_key(|t| (t.sort_order, t.id));
    }
    fn walk<'a>(
        t: &'a Task,
        children: &HashMap<Option<i64>, Vec<&'a Task>>,
        out: &mut Vec<&'a Task>,
    ) {
        out.push(t);
        for c in children.get(&Some(t.id)).into_iter().flatten() {
            walk(c, children, out);
        }
    }
    let mut out = Vec::with_capacity(tasks.len());
    let roots = children.get(&None).cloned().unwrap_or_default();
    // 線表（is_inbox = false）を先に、「その他」を後に
    for inbox in [false, true] {
        for t in roots.iter().filter(|t| t.is_inbox == inbox) {
            walk(t, &children, &mut out);
        }
    }
    out
}

fn ancestors<'a, 't>(tree: &'t Tree<'a>, t: &'a Task) -> impl Iterator<Item = &'a Task> + 't {
    let mut cur = t.parent_id.and_then(|p| tree.by_id.get(&p).copied());
    std::iter::from_fn(move || {
        let x = cur?;
        cur = x.parent_id.and_then(|p| tree.by_id.get(&p).copied());
        Some(x)
    })
}

fn root<'a>(tree: &Tree<'a>, t: &'a Task) -> &'a Task {
    ancestors(tree, t).last().unwrap_or(t)
}

/// "親 › 子 › 自分"
fn path_title<'a>(tree: &Tree<'a>, t: &'a Task) -> String {
    let mut names: Vec<&str> = ancestors(tree, t).map(|a| a.title.as_str()).collect();
    names.reverse();
    names.push(&t.title);
    names.join(" › ")
}

/// 判定に使う材料（タスクの一覧・今日・1D）
struct Ctx {
    tasks: Vec<Task>,
    today: String,
    day_min: i64,
}

impl Ctx {
    fn load(conn: &Connection, today: &str) -> std::result::Result<Self, String> {
        Ok(Ctx {
            tasks: svc(task_service::list_tasks(conn))?,
            today: today.to_string(),
            day_min: svc(work_service::get_settings(conn))?.minutes_per_day,
        })
    }

    fn index(&self) -> TaskIndex<'_> {
        let tree = Tree::new(&self.tasks);
        let broken: HashSet<i64> = tree
            .dependencies(&self.tasks)
            .into_iter()
            .filter(|d| d.broken)
            .flat_map(|d| [d.pre_id, d.post_id])
            .collect();
        TaskIndex {
            tree,
            ctx: self,
            broken,
        }
    }
}

/// 親をたどったり、判定を付けて AI に見せる形にまとめたりするための索引
struct TaskIndex<'a> {
    tree: Tree<'a>,
    ctx: &'a Ctx,
    /// 順番が逆の依存関係にかかわるタスク
    broken: HashSet<i64>,
}

impl<'a> TaskIndex<'a> {
    fn ancestors(&self, t: &'a Task) -> impl Iterator<Item = &'a Task> + '_ {
        ancestors(&self.tree, t)
    }

    fn root(&self, t: &'a Task) -> &'a Task {
        root(&self.tree, t)
    }

    fn path_title(&self, t: &'a Task) -> String {
        path_title(&self.tree, t)
    }

    /// そのタスクの知らせ（画面の「要確認」に出る理由。他の人の作業には出さない）
    fn task_alerts(&self, t: &'a Task) -> Vec<AlertKind> {
        if t.kind == TaskKind::External {
            return Vec::new();
        }
        let a = Tree::alerts_of(t, &self.ctx.today);
        let flags = [
            (AlertKind::Overdue, a.overdue),
            (AlertKind::LateStart, a.late_start),
            (AlertKind::NextOverdue, a.next_overdue),
            (AlertKind::NoEstimate, self.tree.needs_estimate(t)),
            (
                AlertKind::TooHeavy,
                self.tree.too_heavy(t, self.ctx.day_min),
            ),
            (AlertKind::BrokenDependency, self.broken.contains(&t.id)),
            (
                AlertKind::Behind,
                self.tree.pace(t, &self.ctx.today) == Some(Pace::Behind),
            ),
        ];
        flags
            .into_iter()
            .filter(|(_, on)| *on)
            .map(|(k, _)| k)
            .collect()
    }

    /// 一覧に並べるときの短い姿
    fn brief(&self, t: &'a Task) -> Value {
        json!({
            "id": t.id,
            "title": self.path_title(t),
            "status": t.status,
            "planned_start": t.planned_start,
            "planned_end": t.planned_end,
            "next_action": t.next_action,
            "next_action_date": t.next_action_date,
        })
    }

    fn brief_id(&self, id: i64) -> Value {
        match self.tree.by_id.get(&id) {
            Some(t) => self.brief(t),
            None => json!({ "id": id }),
        }
    }

    fn briefs(&self, ids: &[i64]) -> Vec<Value> {
        ids.iter().map(|id| self.brief_id(*id)).collect()
    }

    fn today(&self) -> Value {
        let l = self.tree.today_list(&self.ctx.tasks, &self.ctx.today);
        json!({
            "date": l.date,
            "end": self.briefs(&l.end),
            "next_action": self.briefs(&l.next_action),
            "start": self.briefs(&l.start),
            "during": self.briefs(&l.during),
        })
    }

    /// 画面の「要確認」（今週の工数の記録漏れを含む）
    fn alerts(&self, conn: &Connection) -> ToolResult {
        let today = &self.ctx.today;
        let a = self.tree.alerts(&self.ctx.tasks, self.ctx.day_min, today);
        let unrecorded = svc(analysis_service::unrecorded_this_week(conn, today))?;
        Ok(json!({
            "date": today,
            "counts": {
                "overdue": a.overdue.len(),
                "late_start": a.late_start.len(),
                "next_overdue": a.next_overdue.len(),
                "broken_dependencies": a.broken_dependencies.len(),
                "no_estimate": a.no_estimate.len(),
                "too_heavy": a.too_heavy.len(),
                "overloaded_periods": a.overloaded_periods.len(),
                "unrecorded_days": unrecorded.len(),
            },
            "overdue": self.briefs(&a.overdue),
            "late_start": self.briefs(&a.late_start),
            "next_overdue": self.briefs(&a.next_overdue),
            "broken_dependencies": a.broken_dependencies.iter().map(|d| json!({
                "pre": self.brief_id(d.pre_id), "post": self.brief_id(d.post_id)
            })).collect::<Vec<_>>(),
            "no_estimate": self.briefs(&a.no_estimate),
            "too_heavy": a.too_heavy.iter().map(|id| {
                let mut b = self.brief_id(*id);
                if let Some(l) = self.tree.by_id.get(id).and_then(|t| self.tree.load(t)) {
                    b["estimate_hours"] = json!(hours(l.estimate_min));
                    b["capacity_hours"] = json!(hours(l.weekdays * self.ctx.day_min));
                }
                b
            }).collect::<Vec<_>>(),
            "overloaded_periods": a.overloaded_periods.iter().map(|p| json!({
                "start": p.start, "end": p.end,
                "remaining_hours": hours(p.total_min), "capacity_hours": hours(p.capacity_min),
                "tasks": self.briefs(&p.task_ids),
            })).collect::<Vec<_>>(),
            "unrecorded_days": unrecorded,
        }))
    }

    fn summary(&self, t: &'a Task, detail: bool) -> Value {
        let mut parents: Vec<&str> = self.ancestors(t).map(|a| a.title.as_str()).collect();
        parents.reverse();
        let progress = self.tree.progress(t);
        let est = self.tree.estimate(t);
        let mut v = json!({
            "id": t.id,
            "title": t.title,
            "path": parents.join(" › "),
            "section": if self.root(t).is_inbox { "inbox" } else { "tasks" },
            "kind": t.kind,
            "category": t.category,
            "status": t.status,
            "tags": t.tags,
            "planned_start": t.planned_start,
            "planned_end": t.planned_end,
            "next_action": t.next_action,
            "next_action_date": t.next_action_date,
            "estimate_hours": t.estimate_min.map(hours),
            "actual_hours": hours(t.actual_min),
            "progress": t.progress,
            "progress_percent": progress.percent,
            "pace": self.tree.pace(t, &self.ctx.today).map(pace_str),
            "alerts": self.task_alerts(t).iter().map(|a| a.as_str()).collect::<Vec<_>>(),
            "depends_on": t.depends_on,
            "jira_key": t.jira_key,
            "children": self.tree.children(t.id).len(),
            "completed_at": t.completed_at,
        });
        if progress.computed {
            v["progress_from_children"] = json!(true);
        }
        if t.estimate_min.is_none() && est.is_some() {
            v["estimate_from_children_hours"] = json!(est.map(hours));
        }
        if detail {
            v["note"] = json!(t.note);
            v["parent_id"] = json!(t.parent_id);
            v["links"] = json!(t.links);
            v["started_at"] = json!(t.started_at);
            v["created_at"] = json!(t.created_at);
            v["updated_at"] = json!(t.updated_at);
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn call(conn: &Connection, id: i64, method: &str, params: Value) -> Value {
        handle_message(
            conn,
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        )
        .unwrap()
    }

    fn tool(conn: &Connection, name: &str, args: Value) -> Value {
        call(
            conn,
            1,
            "tools/call",
            json!({ "name": name, "arguments": args }),
        )["result"]
            .clone()
    }

    #[test]
    fn initialize_negotiates_version_and_ignores_notifications() {
        let conn = db::open_in_memory().unwrap();
        let r = call(
            &conn,
            1,
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {} }),
        );
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        let r = call(
            &conn,
            2,
            "initialize",
            json!({ "protocolVersion": "1999-01-01" }),
        );
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
        assert!(
            handle_message(
                &conn,
                &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
            )
            .is_none()
        );
        assert_eq!(call(&conn, 3, "nope", json!({}))["error"]["code"], -32601);
    }

    #[test]
    fn tools_list_has_valid_schemas() {
        let conn = db::open_in_memory().unwrap();
        let r = call(&conn, 1, "tools/list", json!({}));
        let tools = r["result"]["tools"].as_array().unwrap();
        assert!(tools.len() >= 10);
        for t in tools {
            assert!(t["name"].is_string() && t["description"].is_string());
            assert_eq!(t["inputSchema"]["type"], "object");
        }
    }

    #[test]
    fn add_update_list_and_undo() {
        let conn = db::open_in_memory().unwrap();
        let r = tool(
            &conn,
            "add_todo",
            json!({ "title": "資料を読む", "next_action_date": "2026-11-21", "tags": ["勉強"], "estimate_hours": 2 }),
        );
        assert_eq!(r["isError"], false);
        let t = &r["structuredContent"];
        let id = t["id"].as_i64().unwrap();
        assert_eq!(t["section"], "inbox");
        assert_eq!(t["estimate_hours"], 2.0);
        assert_eq!(t["tags"], json!(["勉強"]));

        let r = tool(
            &conn,
            "update_task",
            json!({ "id": id, "status": "done", "next_action_date": null }),
        );
        assert_eq!(r["structuredContent"]["status"], "done");
        assert!(r["structuredContent"]["next_action_date"].is_null());

        let r = tool(&conn, "list_tasks", json!({}));
        assert_eq!(r["structuredContent"]["total"], 0); // 完了は既定で除く
        let r = tool(
            &conn,
            "list_tasks",
            json!({ "include_done": true, "query": "資料" }),
        );
        assert_eq!(r["structuredContent"]["total"], 1);

        // 画面と同じ元に戻すで戻る
        let r = tool(&conn, "undo", json!({}));
        assert_eq!(r["structuredContent"]["undone"], "AI:「資料を読む」の変更");
        assert_eq!(
            task_service::get_task(&conn, id).unwrap().status,
            TaskStatus::Todo
        );
    }

    /// MCP の仕様：structuredContent は必ずオブジェクト（全ツールで確かめる）
    #[test]
    fn structured_content_is_always_an_object() {
        let conn = db::open_in_memory().unwrap();
        let id = tool(&conn, "add_todo", json!({ "title": "a", "tags": ["x"] }))["structuredContent"]["id"]
            .as_i64()
            .unwrap();
        let tpl = template_service::save_template(&conn, "型", &[id])
            .unwrap()
            .id;
        let b = tool(&conn, "add_todo", json!({ "title": "b2" }))["structuredContent"]["id"]
            .as_i64()
            .unwrap();
        let link = link_service::add_link(&conn, id, "https://example.com/a", "a")
            .unwrap()
            .id;
        let link2 = link_service::add_link(&conn, id, "https://example.com/b", "b")
            .unwrap()
            .id;
        let args = |t: Tool| match t {
            Tool::GetTask | Tool::UpdateTask | Tool::MoveTask | Tool::DeleteTask => {
                json!({ "id": id })
            }
            Tool::AddTodo => json!({ "title": "b" }),
            Tool::ApplyTemplate => json!({ "template_id": tpl, "start_date": "2026-12-01" }),
            Tool::LogWorkDay => {
                json!({ "date": "2026-11-20", "worked_hours": 8, "allocations": [] })
            }
            Tool::AddDependency | Tool::RemoveDependency => json!({ "pre_id": b, "post_id": id }),
            Tool::AddLink => json!({ "task_id": id, "url": "https://example.com/c" }),
            Tool::RenameLink => json!({ "id": link, "title": "名前" }),
            Tool::RemoveLink => json!({ "id": link2 }),
            Tool::SaveReview => json!({ "task_id": id, "reasons": ["rework"], "note": "x" }),
            Tool::UpdateSettings => json!({ "hours_per_day": 7.5 }),
            Tool::GetWorkSummary => json!({ "from": "2026-11-01", "to": "2026-11-30" }),
            Tool::GetOverview
            | Tool::GetToday
            | Tool::GetSchedule
            | Tool::GetAlerts
            | Tool::ListTasks
            | Tool::ListDependencies
            | Tool::GetWorkDay
            | Tool::ListReviews
            | Tool::GetSettings
            | Tool::ListTags
            | Tool::ListTemplates
            | Tool::Undo
            | Tool::Redo => json!({}),
        };
        // 削除は最後に（ほかのツールが id を使うので）
        let mut tools: Vec<Tool> = Tool::ALL
            .iter()
            .copied()
            .filter(|t| *t != Tool::DeleteTask)
            .collect();
        tools.push(Tool::DeleteTask);
        for t in tools {
            let r = tool(&conn, t.as_str(), args(t));
            assert_eq!(r["isError"], false, "{}: {r}", t.as_str());
            assert!(
                r["structuredContent"].is_object(),
                "{} の structuredContent がオブジェクトでない: {r}",
                t.as_str()
            );
        }
        let tags = tool(&conn, "list_tags", json!({}));
        assert!(tags["structuredContent"]["tags"].is_array());
    }

    /// 一覧は画面と同じ順（線表 → 「その他」、木の順）
    #[test]
    fn list_tasks_follows_screen_order() {
        let conn = db::open_in_memory().unwrap();
        let add = |args: Value| {
            tool(&conn, "add_todo", args)["structuredContent"]["id"]
                .as_i64()
                .unwrap()
        };
        add(json!({ "title": "その他1" }));
        let p = add(json!({ "title": "線表1", "to_tasks": true }));
        add(json!({ "title": "その他2" }));
        add(json!({ "title": "線表1の子", "parent_id": p }));
        add(json!({ "title": "線表2", "to_tasks": true }));
        let r = tool(&conn, "list_tasks", json!({}));
        let titles: Vec<&str> = r["structuredContent"]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["title"].as_str().unwrap())
            .collect();
        assert_eq!(
            titles,
            ["線表1", "線表1の子", "線表2", "その他1", "その他2"]
        );
    }

    #[test]
    fn errors_come_back_as_tool_errors() {
        let conn = db::open_in_memory().unwrap();
        let r = tool(&conn, "update_task", json!({ "id": 999, "title": "x" }));
        assert_eq!(r["isError"], true);
        let r = tool(
            &conn,
            "add_todo",
            json!({ "title": "a", "planned_end": "11/30" }),
        );
        assert_eq!(r["isError"], true);
        // 失敗した追加は残らない
        assert!(task_service::list_tasks(&conn).unwrap().is_empty());
    }

    #[test]
    fn schedule_and_work_day() {
        let conn = db::open_in_memory().unwrap();
        let a = tool(
            &conn,
            "add_todo",
            json!({ "title": "A", "to_tasks": true, "next_action_date": "2026-11-21" }),
        );
        let a = a["structuredContent"]["id"].as_i64().unwrap();
        let b = tool(&conn, "add_todo", json!({ "title": "B", "parent_id": a }))["structuredContent"]["id"].as_i64().unwrap();
        let r = tool(&conn, "get_schedule", json!({ "date": "2026-11-21" }));
        assert_eq!(r["structuredContent"]["today_items"][0]["title"], "A");

        let r = tool(
            &conn,
            "log_work_day",
            json!({ "date": "2026-11-20", "worked_hours": 10,
            "allocations": [{ "task_id": a, "weight": 3 }, { "task_id": b, "weight": 1 }] }),
        );
        let e = &r["structuredContent"]["entries"];
        assert_eq!(e[0]["hours"], 7.5);
        assert_eq!(e[1]["hours"], 2.5);
        assert_eq!(e[1]["task"], "A › B");
    }

    /// 読むツールは、書いたもの（依存関係・関連資料・振り返り・設定）をすべて見せる
    #[test]
    fn reads_cover_everything_written() {
        let conn = db::open_in_memory().unwrap();
        let add = |args: Value| {
            tool(&conn, "add_todo", args)["structuredContent"]["id"]
                .as_i64()
                .unwrap()
        };
        let a = add(
            json!({ "title": "A", "to_tasks": true, "planned_start": "2026-12-01", "planned_end": "2026-12-03", "estimate_hours": 4 }),
        );
        let b = add(
            json!({ "title": "B", "to_tasks": true, "planned_start": "2026-12-02", "planned_end": "2026-12-04" }),
        );
        let r = tool(
            &conn,
            "add_dependency",
            json!({ "pre_id": a, "post_id": b }),
        );
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(r["structuredContent"]["depends_on"], json!([a]));
        tool(
            &conn,
            "add_link",
            json!({ "task_id": a, "url": "https://example.com/spec", "title": "仕様" }),
        );
        tool(&conn, "update_settings", json!({ "hours_per_day": 7.5 }));

        let r = tool(&conn, "get_task", json!({ "id": b, "date": "2026-12-03" }));
        let t = &r["structuredContent"];
        assert_eq!(t["depends_on"][0]["id"], a);
        assert_eq!(t["depends_on"][0]["broken"], true); // A が終わる前に B が始まる
        assert!(
            t["alerts"]
                .as_array()
                .unwrap()
                .contains(&json!("broken_dependency"))
        );
        assert!(
            t["alerts"]
                .as_array()
                .unwrap()
                .contains(&json!("no_estimate"))
        );
        let r = tool(&conn, "get_task", json!({ "id": a, "date": "2026-12-03" }));
        let t = &r["structuredContent"];
        assert_eq!(t["links"][0]["title"], "仕様");
        assert_eq!(t["dependents"][0]["id"], b);
        assert_eq!(t["load"]["weekdays"], 3);
        assert_eq!(t["load"]["capacity_hours"], 22.5);
        assert_eq!(t["pace"], "behind"); // 3 日目で 0%

        let r = tool(&conn, "get_alerts", json!({ "date": "2026-12-03" }));
        let al = &r["structuredContent"];
        assert_eq!(al["counts"]["broken_dependencies"], 1);
        assert_eq!(al["no_estimate"][0]["id"], b);
        assert_eq!(al["behind"][0]["id"], a);
        let r = tool(
            &conn,
            "list_tasks",
            json!({ "alert": "no_estimate", "date": "2026-12-03" }),
        );
        assert_eq!(r["structuredContent"]["total"], 1);
        let r = tool(
            &conn,
            "list_tasks",
            json!({ "from": "2026-12-04", "to": "2026-12-10" }),
        );
        assert_eq!(r["structuredContent"]["tasks"][0]["id"], b);
        assert_eq!(r["structuredContent"]["total"], 1);
        let r = tool(&conn, "get_today", json!({ "date": "2026-12-03" }));
        assert_eq!(r["structuredContent"]["end"][0]["id"], a);
        assert_eq!(r["structuredContent"]["during"][0]["id"], b);
        let r = tool(&conn, "list_dependencies", json!({ "broken_only": true }));
        assert_eq!(r["structuredContent"]["total"], 1);
        let r = tool(&conn, "get_settings", json!({}));
        assert_eq!(r["structuredContent"]["hours_per_day"], 7.5);

        // 振り返り：完了して書くと get_task と list_reviews に出る
        tool(&conn, "update_task", json!({ "id": a, "status": "done" }));
        tool(
            &conn,
            "save_review",
            json!({ "task_id": a, "reasons": ["rework"], "note": "やり直し" }),
        );
        let r = tool(&conn, "get_task", json!({ "id": a }));
        assert_eq!(
            r["structuredContent"]["review"]["reasons"],
            json!(["rework"])
        );
        let today = crate::service::today().to_string();
        let r = tool(
            &conn,
            "list_reviews",
            json!({ "from": "2000-01-01", "to": today }),
        );
        let rv = &r["structuredContent"]["reviews"][0];
        assert_eq!(rv["note"], "やり直し");
        assert_eq!(rv["estimate_hours"], 4.0);
        let r = tool(&conn, "get_overview", json!({}));
        assert_eq!(r["structuredContent"]["counts"]["done"], 1);
    }

    #[test]
    fn work_summary_groups_by_task_and_tag() {
        let conn = db::open_in_memory().unwrap();
        let p = tool(
            &conn,
            "add_todo",
            json!({ "title": "P", "to_tasks": true, "tags": ["開発"] }),
        )["structuredContent"]["id"]
            .as_i64()
            .unwrap();
        let c = tool(&conn, "add_todo", json!({ "title": "C", "parent_id": p }))["structuredContent"]["id"].as_i64().unwrap();
        let o =
            tool(&conn, "add_todo", json!({ "title": "O", "to_tasks": true }))["structuredContent"]
                ["id"]
                .as_i64()
                .unwrap();
        // 2026-11-30（月）と 12-01（火）だけ記録。12-02（水）は記録漏れ
        tool(
            &conn,
            "log_work_day",
            json!({ "date": "2026-11-30", "worked_hours": 8,
            "allocations": [{ "task_id": c, "weight": 1 }, { "task_id": o, "weight": 1 }] }),
        );
        tool(
            &conn,
            "log_work_day",
            json!({ "date": "2026-12-01", "worked_hours": 6,
            "allocations": [{ "task_id": p, "weight": 1 }] }),
        );
        let r = tool(
            &conn,
            "get_work_summary",
            json!({ "from": "2026-11-30", "to": "2026-12-02" }),
        );
        let s = &r["structuredContent"];
        assert_eq!(s["worked_hours"], 14.0);
        assert_eq!(s["by_top_task"][0]["task_id"], p);
        assert_eq!(s["by_top_task"][0]["hours"], 10.0);
        assert_eq!(s["by_tag"][0], json!({ "tag": "開発", "hours": 10.0 }));
        assert_eq!(s["by_task"][0]["task"], "P");
        assert_eq!(s["unrecorded_weekdays"], json!(["2026-12-02"]));
        let r = tool(
            &conn,
            "get_work_summary",
            json!({ "from": "2026-11-30", "to": "2026-12-02", "task_id": p }),
        );
        let s = &r["structuredContent"];
        assert_eq!(s["allocated_hours"], 10.0);
        assert_eq!(
            s["days"],
            json!([{ "date": "2026-11-30", "hours": 4.0 }, { "date": "2026-12-01", "hours": 6.0 }])
        );
        // 種類ごとの合計：P と C を Q&A にすると、その分が Q&A に入る
        tool(&conn, "update_task", json!({ "id": p, "category": "qa" }));
        tool(&conn, "update_task", json!({ "id": c, "category": "qa" }));
        let r = tool(
            &conn,
            "get_work_summary",
            json!({ "from": "2026-11-30", "to": "2026-12-02" }),
        );
        let cats = &r["structuredContent"]["by_category"];
        assert_eq!(cats[0], json!({ "category": "task", "hours": 4.0 }));
        assert_eq!(cats[2], json!({ "category": "qa", "hours": 10.0 }));
        let r = tool(&conn, "list_tasks", json!({ "category": "qa" }));
        assert_eq!(r["structuredContent"]["total"], 2);
        assert_eq!(r["structuredContent"]["tasks"][0]["category"], "qa");
        let r = tool(
            &conn,
            "get_work_summary",
            json!({ "from": "2026-12-02", "to": "2026-11-30" }),
        );
        assert_eq!(r["isError"], true);
    }
}
