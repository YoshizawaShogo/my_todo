//! 起動まわり（引数・データベースを開く・待ち受け・MCP の入出力）のエラー。
//! 表示して終わるだけだが、種類を enum で持ち、何をしようとして失敗したかを添える。
//! 画面や MCP からの操作のエラーは、別の `service::ServiceError` で扱う。

use std::fmt;
use std::path::Path;

#[derive(Debug)]
pub enum AppError {
    /// コマンドラインの引数が正しくない
    Args(String),
    /// my_todo のデータベースとして開けない（新しい版で作られた・ほかのアプリのファイル）
    NotMyTodo { path: String, reason: String },
    /// データベース（SQLite）の操作に失敗した。what は何をしようとしたか
    Db {
        what: String,
        source: rusqlite::Error,
    },
    /// ファイル・ネットワーク・標準入出力の失敗
    Io {
        what: String,
        source: std::io::Error,
    },
    /// JSON の読み書きに失敗した
    Json(serde_json::Error),
    /// 非同期のタスク（Web サーバー）が異常終了した
    Task(tokio::task::JoinError),
}

pub type AppResult<T> = Result<T, AppError>;

impl AppError {
    pub fn db(what: impl Into<String>, source: rusqlite::Error) -> Self {
        AppError::Db {
            what: what.into(),
            source,
        }
    }

    pub fn io(what: impl Into<String>, source: std::io::Error) -> Self {
        AppError::Io {
            what: what.into(),
            source,
        }
    }

    pub fn not_my_todo(path: &Path, reason: impl Into<String>) -> Self {
        AppError::NotMyTodo {
            path: path.display().to_string(),
            reason: reason.into(),
        }
    }
}

impl AppError {
    /// どのファイルで起きたかを添える（データベースの操作の失敗に、ファイルの場所を付ける）
    pub fn in_file(self, path: &Path) -> Self {
        match self {
            AppError::Db { what, source } => AppError::Db {
                what: format!("{}: {what}", path.display()),
                source,
            },
            AppError::Args(_)
            | AppError::NotMyTodo { .. }
            | AppError::Io { .. }
            | AppError::Json(_)
            | AppError::Task(_) => self,
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppError::Args(m) => write!(f, "{m}"),
            AppError::NotMyTodo { path, reason } => write!(f, "{path}: {reason}"),
            AppError::Db { what, source } => write!(f, "{what}: {source}"),
            AppError::Io { what, source } => write!(f, "{what}: {source}"),
            AppError::Json(e) => write!(f, "JSON の読み書きに失敗しました: {e}"),
            AppError::Task(e) => write!(f, "Web サーバーが異常終了しました: {e}"),
        }
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AppError::Args(_) | AppError::NotMyTodo { .. } => None,
            AppError::Db { source, .. } => Some(source),
            AppError::Io { source, .. } => Some(source),
            AppError::Json(e) => Some(e),
            AppError::Task(e) => Some(e),
        }
    }
}

/// 何をしようとしたかを添えずに `?` で上げたときの既定の説明
impl From<rusqlite::Error> for AppError {
    fn from(e: rusqlite::Error) -> Self {
        AppError::db("データベースの操作に失敗しました", e)
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError::io("入出力に失敗しました", e)
    }
}

impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self {
        AppError::Json(e)
    }
}

impl From<tokio::task::JoinError> for AppError {
    fn from(e: tokio::task::JoinError) -> Self {
        AppError::Task(e)
    }
}
