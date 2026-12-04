//! `/api/admin/backups`：列出、立即创建、下载数据库快照（全部 `AdminOnly`）。

use crate::auth::AdminOnly;
use crate::backup::{self, BackupError, BackupInfo};
use crate::error::ApiError;
use crate::state::AppState;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use std::io::Read;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::sync::mpsc;

const MSG_NO_BACKUP: &str = "备份不存在";
const MSG_UNSUPPORTED: &str = "当前数据库不支持备份";
const CHUNK: usize = 64 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/admin/backups", get(list).post(create))
        .route("/api/admin/backups/{name}", get(download))
}

#[derive(Serialize)]
struct ListResp {
    keep: usize,
    backups: Vec<BackupInfo>,
}

fn io_error(e: std::io::Error) -> ApiError {
    tracing::error!(error = %e, "备份文件操作失败");
    ApiError::internal()
}

async fn list(_: AdminOnly, State(state): State<AppState>) -> Result<Json<ListResp>, ApiError> {
    let backups = match backup::dir_of(&state.db) {
        Some(dir) => tokio::task::spawn_blocking(move || backup::list(&dir))
            .await
            .map_err(|_| ApiError::internal())?
            .map_err(io_error)?,
        None => Vec::new(),
    };
    Ok(Json(ListResp {
        keep: backup::KEEP,
        backups,
    }))
}

async fn create(_: AdminOnly, State(state): State<AppState>) -> Result<Json<BackupInfo>, ApiError> {
    let db = state.db.clone();
    let made = tokio::task::spawn_blocking(move || backup::create(&db, crate::db::now_ms()))
        .await
        .map_err(|_| ApiError::internal())?;
    match made {
        Ok(b) => {
            tracing::info!(name = %b.name, size = b.size, "手动备份完成");
            Ok(Json(b))
        }
        Err(BackupError::Unsupported) => Err(ApiError::bad_request(MSG_UNSUPPORTED)),
        Err(e) => {
            tracing::error!(error = %e, "手动备份失败");
            Err(ApiError::internal())
        }
    }
}

/// 把阻塞线程读出的文件块转成响应体流。
struct Chunks(mpsc::Receiver<std::io::Result<Vec<u8>>>);

impl futures_core::Stream for Chunks {
    type Item = std::io::Result<Vec<u8>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

async fn download(
    _: AdminOnly,
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Response, ApiError> {
    // 文件名必须严格符合快照命名，杜绝任何路径成分。
    if backup::parse_name(&name).is_none() {
        return Err(ApiError::not_found(MSG_NO_BACKUP));
    }
    let dir = backup::dir_of(&state.db).ok_or_else(|| ApiError::not_found(MSG_NO_BACKUP))?;
    let path = dir.join(&name);
    let opened = tokio::task::spawn_blocking(move || {
        let f = std::fs::File::open(&path)?;
        let meta = f.metadata()?;
        Ok::<_, std::io::Error>((f, meta))
    })
    .await
    .map_err(|_| ApiError::internal())?;
    let (mut file, meta) = match opened {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found(MSG_NO_BACKUP));
        }
        Err(e) => return Err(io_error(e)),
    };
    if !meta.is_file() {
        return Err(ApiError::not_found(MSG_NO_BACKUP));
    }
    // 流式发送：不把整个库读进内存。文件已打开，期间被清理也不影响本次下载。
    let (tx, rx) = mpsc::channel(4);
    tokio::task::spawn_blocking(move || {
        loop {
            let mut buf = vec![0u8; CHUNK];
            let item = match file.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => {
                    buf.truncate(n);
                    Ok(buf)
                }
                Err(e) => Err(e),
            };
            let failed = item.is_err();
            if tx.blocking_send(item).is_err() || failed {
                return;
            }
        }
    });
    Ok((
        [
            (CONTENT_TYPE, "application/vnd.sqlite3".to_string()),
            (CONTENT_LENGTH, meta.len().to_string()),
            (
                CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
            (CACHE_CONTROL, "no-store".to_string()),
        ],
        Body::from_stream(Chunks(rx)),
    )
        .into_response())
}
