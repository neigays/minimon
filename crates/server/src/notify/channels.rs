//! 其它通知渠道：通用 Webhook、Telegram、Bark。
//!
//! Webhook 地址、Bot Token、Bark 设备 Key 都是密钥：不进日志，错误文本里替换为 `***`。

use super::serverchan::http_client;
use super::{BoxFuture, Notifier, NotifyError, truncate_chars};
use reqwest::Url;
use serde_json::{Value, json};

const BODY_SNIPPET_CHARS: usize = 100;
const MAX_URL_CHARS: usize = 2000;
/// Telegram 单条消息上限 4096 字符，留出余量。
const TELEGRAM_MAX_CHARS: usize = 4000;
const TELEGRAM_API: &str = "https://api.telegram.org";

/// 规范化 Webhook 地址：必须是带主机名的 http(s) 地址。
pub fn normalize_webhook_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.chars().count() > MAX_URL_CHARS {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|h| !h.is_empty()))
        .then(|| url.to_string())
}

/// 规范化 Bark 地址：接受 App 里复制的 `https://api.day.app/<Key>/…`，只保留到 Key。
pub fn normalize_bark_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str().filter(|h| !h.is_empty())?;
    let key = url.path_segments()?.find(|s| !s.is_empty())?;
    if key == "push" || !key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{host}{port}/{key}", url.scheme()))
}

/// Bot Token 形如 `123456:ABC-DEF…`。
pub fn valid_telegram_token(t: &str) -> bool {
    let Some((id, secret)) = t.split_once(':') else {
        return false;
    };
    !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_digit())
        && secret.len() >= 30
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Chat ID：数字（群组为负数）或 `@频道名`。
pub fn valid_telegram_chat(c: &str) -> bool {
    if let Some(name) = c.strip_prefix('@') {
        return name.len() >= 4 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    let digits = c.strip_prefix('-').unwrap_or(c);
    !digits.is_empty() && digits.len() <= 20 && digits.bytes().all(|b| b.is_ascii_digit())
}

fn redact(secrets: &[String], s: &str) -> String {
    secrets
        .iter()
        .filter(|k| !k.is_empty())
        .fold(s.to_string(), |acc, k| acc.replace(k.as_str(), "***"))
}

/// POST JSON，返回 (HTTP 状态码, 响应体)；网络错误文本不含地址与密钥。
async fn post_json(
    client: &reqwest::Client,
    url: &str,
    payload: &Value,
    secrets: &[String],
) -> Result<(u16, String), NotifyError> {
    let resp = client
        .post(url)
        .json(payload)
        .send()
        .await
        .map_err(|e| NotifyError::Http(redact(secrets, &e.without_url().to_string())))?;
    let status = resp.status().as_u16();
    let text = resp
        .text()
        .await
        .map_err(|e| NotifyError::Http(redact(secrets, &e.without_url().to_string())))?;
    Ok((status, text))
}

fn http_failure(status: u16, text: &str, secrets: &[String]) -> NotifyError {
    let mut snippet = redact(secrets, text.trim());
    truncate_chars(&mut snippet, BODY_SNIPPET_CHARS);
    NotifyError::Response(format!("推送服务返回 HTTP {status}：{snippet}"))
}

fn plain_text(title: &str, body: &str) -> String {
    if body.is_empty() {
        title.to_string()
    } else {
        format!("{title}\n\n{body}")
    }
}

// ---------------------------------------------------------------- Webhook

/// 通用 Webhook：POST 一段 JSON。除 `title` / `body` / `tags` 外，同时带上企业微信、钉钉
/// （`msgtype` + `text.content`）与飞书（`msg_type` + `content.text`）机器人能识别的字段。
pub struct Webhook {
    client: reqwest::Client,
    url: String,
    secrets: Vec<String>,
}

impl Webhook {
    pub fn new(url: &str) -> Result<Self, NotifyError> {
        let url =
            normalize_webhook_url(url).ok_or(NotifyError::Config("Webhook 地址格式不正确"))?;
        Ok(Self {
            client: http_client()?,
            secrets: vec![url.clone()],
            url,
        })
    }
}

pub(crate) fn webhook_payload(title: &str, body: &str, tags: &str) -> Value {
    let text = plain_text(title, body);
    let tags: Vec<&str> = tags.split('|').filter(|t| !t.is_empty()).collect();
    json!({
        "title": title,
        "body": body,
        "tags": tags,
        "msgtype": "text",
        "text": { "content": text },
        "msg_type": "text",
        "content": { "text": text },
    })
}

/// 2xx 才算成功；响应是 JSON 且带数字 `errcode` / `code` / `StatusCode` 时，0（或 200）才算成功。
pub(crate) fn webhook_result(
    status: u16,
    text: &str,
    secrets: &[String],
) -> Result<(), NotifyError> {
    if !(200..300).contains(&status) {
        return Err(http_failure(status, text, secrets));
    }
    let Ok(Value::Object(v)) = serde_json::from_str::<Value>(text) else {
        return Ok(());
    };
    let code = ["errcode", "code", "StatusCode"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_i64));
    match code {
        None | Some(0) | Some(200) => Ok(()),
        Some(code) => Err(NotifyError::Api {
            code,
            message: redact(
                secrets,
                ["errmsg", "msg", "message", "StatusMessage"]
                    .iter()
                    .find_map(|k| v.get(*k).and_then(Value::as_str))
                    .unwrap_or("未知错误"),
            ),
        }),
    }
}

impl Notifier for Webhook {
    fn send<'a>(
        &'a self,
        title: &'a str,
        body: &'a str,
        tags: &'a str,
    ) -> BoxFuture<'a, Result<(), NotifyError>> {
        Box::pin(async move {
            let payload = webhook_payload(title, body, tags);
            let (status, text) =
                post_json(&self.client, &self.url, &payload, &self.secrets).await?;
            webhook_result(status, &text, &self.secrets)
        })
    }
}

// ---------------------------------------------------------------- Telegram

/// Telegram Bot：`POST https://api.telegram.org/bot<token>/sendMessage`，纯文本。
pub struct Telegram {
    client: reqwest::Client,
    url: String,
    chat: String,
    secrets: Vec<String>,
}

impl Telegram {
    pub fn new(token: &str, chat: &str) -> Result<Self, NotifyError> {
        Self::with_base(TELEGRAM_API, token, chat)
    }

    /// `base` 可换成自建的 Bot API 反代（测试也用它指向本地）。
    pub fn with_base(base: &str, token: &str, chat: &str) -> Result<Self, NotifyError> {
        if !valid_telegram_token(token) {
            return Err(NotifyError::Config("Telegram Bot Token 格式不正确"));
        }
        if !valid_telegram_chat(chat) {
            return Err(NotifyError::Config("Telegram Chat ID 格式不正确"));
        }
        Ok(Self {
            client: http_client()?,
            url: format!("{}/bot{token}/sendMessage", base.trim_end_matches('/')),
            chat: chat.to_string(),
            secrets: vec![token.to_string()],
        })
    }
}

impl Notifier for Telegram {
    fn send<'a>(
        &'a self,
        title: &'a str,
        body: &'a str,
        _tags: &'a str,
    ) -> BoxFuture<'a, Result<(), NotifyError>> {
        Box::pin(async move {
            let mut text = plain_text(title, body);
            truncate_chars(&mut text, TELEGRAM_MAX_CHARS);
            let payload = json!({
                "chat_id": self.chat,
                "text": text,
                "disable_web_page_preview": true,
            });
            let (status, resp) =
                post_json(&self.client, &self.url, &payload, &self.secrets).await?;
            let Ok(v) = serde_json::from_str::<Value>(&resp) else {
                return Err(http_failure(status, &resp, &self.secrets));
            };
            if v.get("ok").and_then(Value::as_bool) == Some(true) {
                return Ok(());
            }
            Err(NotifyError::Api {
                code: v
                    .get("error_code")
                    .and_then(Value::as_i64)
                    .unwrap_or(i64::from(status)),
                message: redact(
                    &self.secrets,
                    v.get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("未知错误"),
                ),
            })
        })
    }
}

// ---------------------------------------------------------------- Bark

/// Bark：`POST <服务器>/push`，JSON 里带 `device_key`。
pub struct Bark {
    client: reqwest::Client,
    url: String,
    key: String,
    secrets: Vec<String>,
}

impl Bark {
    pub fn new(url: &str) -> Result<Self, NotifyError> {
        let norm = normalize_bark_url(url).ok_or(NotifyError::Config("Bark 地址格式不正确"))?;
        let (base, key) = norm
            .rsplit_once('/')
            .ok_or(NotifyError::Config("Bark 地址格式不正确"))?;
        Ok(Self {
            client: http_client()?,
            url: format!("{base}/push"),
            key: key.to_string(),
            secrets: vec![key.to_string()],
        })
    }
}

impl Notifier for Bark {
    fn send<'a>(
        &'a self,
        title: &'a str,
        body: &'a str,
        _tags: &'a str,
    ) -> BoxFuture<'a, Result<(), NotifyError>> {
        Box::pin(async move {
            let payload = json!({
                "device_key": self.key,
                "title": title,
                // Bark 要求正文非空
                "body": if body.is_empty() { title } else { body },
                "group": "minimon",
            });
            let (status, resp) =
                post_json(&self.client, &self.url, &payload, &self.secrets).await?;
            let Ok(v) = serde_json::from_str::<Value>(&resp) else {
                return Err(http_failure(status, &resp, &self.secrets));
            };
            match v.get("code").and_then(Value::as_i64) {
                Some(200) => Ok(()),
                code => Err(NotifyError::Api {
                    code: code.unwrap_or(i64::from(status)),
                    message: redact(
                        &self.secrets,
                        v.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("未知错误"),
                    ),
                }),
            }
        })
    }
}
