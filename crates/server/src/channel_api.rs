//! `/api/admin/notify-channels`：Webhook、Telegram、Bark 的配置（全部 `AdminOnly`）。
//!
//! 密钥只进不出：响应里只有是否已配置与不含密钥的提示（主机名、末 4 位）。

use crate::admin::blocking;
use crate::auth::{AdminOnly, AppJson};
use crate::db::Db;
use crate::error::ApiError;
use crate::notify::{
    KEY_BARK_URL, KEY_TELEGRAM_CHAT, KEY_TELEGRAM_TOKEN, KEY_WEBHOOK_URL, normalize_bark_url,
    normalize_webhook_url, valid_telegram_chat, valid_telegram_token,
};
use crate::state::AppState;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/admin/notify-channels", get(view).put(put))
}

#[derive(Serialize, Default)]
struct ChannelsView {
    webhook_set: bool,
    /// Webhook 的主机名。
    webhook_host: Option<String>,
    telegram_set: bool,
    telegram_token_tail: Option<String>,
    /// Chat ID 不是密钥，原样返回。
    telegram_chat: Option<String>,
    bark_set: bool,
    /// Bark 服务器的主机名。
    bark_host: Option<String>,
    bark_key_tail: Option<String>,
}

fn tail4(s: &str) -> String {
    let n = s.chars().count().saturating_sub(4);
    s.chars().skip(n).collect()
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    // 去掉可能的 user:pass@
    Some(authority.rsplit('@').next()?.to_string()).filter(|h| !h.is_empty())
}

fn load(db: &Db) -> Result<ChannelsView, crate::db::DbError> {
    let get = |k: &str| Ok::<_, crate::db::DbError>(db.get_setting(k)?.filter(|v| !v.is_empty()));
    let webhook = get(KEY_WEBHOOK_URL)?;
    let token = get(KEY_TELEGRAM_TOKEN)?;
    let chat = get(KEY_TELEGRAM_CHAT)?;
    let bark = get(KEY_BARK_URL)?;
    Ok(ChannelsView {
        webhook_set: webhook.is_some(),
        webhook_host: webhook.as_deref().and_then(host_of),
        telegram_set: token.is_some() && chat.is_some(),
        telegram_token_tail: token.as_deref().map(tail4),
        telegram_chat: chat,
        bark_set: bark.is_some(),
        bark_host: bark.as_deref().and_then(host_of),
        bark_key_tail: bark
            .as_deref()
            .and_then(|u| u.rsplit('/').next())
            .map(tail4),
    })
}

async fn view(_: AdminOnly, State(state): State<AppState>) -> Result<Json<ChannelsView>, ApiError> {
    let db = state.db.clone();
    Ok(Json(blocking(move || load(&db)).await?))
}

/// 每个字段：不给 = 不改；空串 = 清除；否则校验后保存。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutReq {
    webhook_url: Option<String>,
    telegram_token: Option<String>,
    telegram_chat: Option<String>,
    bark_url: Option<String>,
}

/// 规范化一个字段：空串原样（表示清除），否则交给 `check`。
fn field(
    raw: Option<&str>,
    check: impl Fn(&str) -> Option<String>,
    msg: &'static str,
) -> Result<Option<String>, ApiError> {
    match raw.map(str::trim) {
        None => Ok(None),
        Some("") => Ok(Some(String::new())),
        Some(v) => check(v).map(Some).ok_or_else(|| ApiError::bad_request(msg)),
    }
}

async fn put(
    _: AdminOnly,
    State(state): State<AppState>,
    AppJson(req): AppJson<PutReq>,
) -> Result<Json<ChannelsView>, ApiError> {
    let webhook = field(
        req.webhook_url.as_deref(),
        normalize_webhook_url,
        "Webhook 地址需为 http:// 或 https:// 开头的完整地址",
    )?;
    let token = field(
        req.telegram_token.as_deref(),
        |t| valid_telegram_token(t).then(|| t.to_string()),
        "Telegram Bot Token 格式不正确（形如 123456:ABC…）",
    )?;
    let chat = field(
        req.telegram_chat.as_deref(),
        |c| valid_telegram_chat(c).then(|| c.to_string()),
        "Telegram Chat ID 需为数字，或 @ 开头的频道名",
    )?;
    let bark = field(
        req.bark_url.as_deref(),
        normalize_bark_url,
        "Bark 地址格式不正确（形如 https://api.day.app/你的Key）",
    )?;
    let pairs = [
        (KEY_WEBHOOK_URL, webhook),
        (KEY_TELEGRAM_TOKEN, token),
        (KEY_TELEGRAM_CHAT, chat),
        (KEY_BARK_URL, bark),
    ];
    if pairs.iter().all(|(_, v)| v.is_none()) {
        return Err(ApiError::bad_request("没有要修改的设置"));
    }
    let db = state.db.clone();
    let out = blocking(move || {
        db.set_settings(
            &pairs
                .iter()
                .filter_map(|(k, v)| Some((*k, v.as_deref()?)))
                .collect::<Vec<_>>(),
        )?;
        load(&db)
    })
    .await?;
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_tail() {
        assert_eq!(
            host_of("https://open.feishu.cn/open-apis/bot/v2/hook/secret").as_deref(),
            Some("open.feishu.cn")
        );
        assert_eq!(
            host_of("http://u:p@10.0.0.2:8080/x").as_deref(),
            Some("10.0.0.2:8080")
        );
        assert_eq!(host_of("nonsense"), None);
        assert_eq!(tail4("abcdefgh"), "efgh");
        assert_eq!(tail4("ab"), "ab");
    }
}
