use super::*;
use crate::alert::model::{EventKind, NewEvent, SendStatus};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;

fn notice(title: &str, body: &str) -> Notice {
    Notice {
        node_id: None,
        node_name: None,
        kind: EventKind::Firing,
        tag: tag::FIRING,
        title: title.into(),
        body: body.into(),
    }
}

fn tagged(t: &'static str) -> Notice {
    Notice {
        tag: t,
        ..notice("T", "B")
    }
}

/// 极简 HTTP/1.1 mock：应答固定 JSON，并把每个请求（头+体）送入通道。
async fn mock(resp: &'static str) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
    mock_with("200 OK", "application/json", resp).await
}

/// 可指定状态行与 content-type 的 mock。
async fn mock_with(
    status: &'static str,
    ctype: &'static str,
    resp: &'static str,
) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/send/sctp1tkey.send", l.local_addr().unwrap());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = s.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(h) = text.find("\r\n\r\n") {
                        let len = text[..h]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= h + 4 + len {
                            break;
                        }
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&buf).to_string());
                let out = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    resp.len(),
                    resp
                );
                let _ = s.write_all(out.as_bytes()).await;
            });
        }
    });
    (url, rx)
}

fn form_value(req: &str, name: &str) -> String {
    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
    for kv in body.split('&') {
        if let Some(v) = kv.strip_prefix(&format!("{name}=")) {
            let bytes = v.replace('+', " ");
            let b = bytes.as_bytes();
            let mut out = Vec::new();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'%' && i + 2 < b.len() {
                    let h = std::str::from_utf8(&b[i + 1..i + 3]).unwrap();
                    out.push(u8::from_str_radix(h, 16).unwrap());
                    i += 3;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            return String::from_utf8(out).unwrap();
        }
    }
    String::new()
}

#[test]
fn parse_uid_cases() {
    assert_eq!(parse_uid("sctp123tAbC"), Some("123"));
    assert_eq!(parse_uid("SCT123"), None);
    assert_eq!(parse_uid("sctpxt"), None);
    assert_eq!(parse_uid(""), None);
}

#[test]
fn new_builds_client_without_global_provider() {
    assert!(ServerChan::new("sctp1tabc").is_ok());
}

#[test]
fn bad_sendkey_is_config_error() {
    let Err(e) = ServerChan::new("abcdef") else {
        panic!("应当失败");
    };
    assert!(matches!(e, NotifyError::Config(_)));
    assert!(!e.to_string().contains("abcdef"));
}

#[tokio::test]
async fn serverchan_posts_form_and_checks_code() {
    let (url, mut rx) = mock(r#"{"code":0}"#).await;
    let sc = ServerChan::with_endpoint(url).unwrap();
    sc.send("hi", "body", "").await.unwrap();
    let req = rx.recv().await.unwrap();
    assert!(req.starts_with("POST "));
    assert!(req.contains("title=") && req.contains("desp="));

    let (url, _rx) = mock(r#"{"code":40001,"message":"bad"}"#).await;
    let sc = ServerChan::with_endpoint(url).unwrap();
    match sc.send("hi", "b", "").await {
        Err(NotifyError::Api { code: 40001, .. }) => {}
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn title_truncated_to_32_chars() {
    let (url, mut rx) = mock(r#"{"code":0}"#).await;
    let sc = ServerChan::with_endpoint(url).unwrap();
    sc.send(&"汉".repeat(40), "b", "").await.unwrap();
    let req = rx.recv().await.unwrap();
    assert_eq!(form_value(&req, "title").chars().count(), 32);
}

#[tokio::test]
async fn http_error_hides_sendkey() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let sc = ServerChan::with_endpoint(format!("http://127.0.0.1:{port}/send/sctp9tSECRET.send"))
        .unwrap();
    let e = sc.send("t", "b", "").await.unwrap_err();
    assert!(!e.to_string().contains("SECRET"), "{e}");
    assert!(!format!("{e:?}").contains("SECRET"));
}

#[test]
fn normalize_sendkey_cases() {
    for raw in [
        " sctp123tAbc-1 ",
        "sctp123tAbc-1.send",
        "https://123.push.ft07.com/send/sctp123tAbc-1.send?title=x",
    ] {
        assert_eq!(
            normalize_sendkey(raw).as_deref(),
            Some("sctp123tAbc-1"),
            "{raw}"
        );
    }
    for raw in ["sct123", "sctp123tA.b", "", "sctp123t"] {
        assert_eq!(normalize_sendkey(raw), None, "{raw}");
    }
}

#[tokio::test]
async fn non_json_error_redacts_key() {
    let (url, _rx) = mock_with(
        "400 Bad Request",
        "text/plain",
        "bad sctp9t_key-1 Invalid URL",
    )
    .await;
    let sc = ServerChan::with_endpoint(url)
        .unwrap()
        .redacting("sctp9t_key-1");
    let e = sc.send("t", "b", "").await.unwrap_err().to_string();
    assert!(e.starts_with("推送服务返回 HTTP 400："), "{e}");
    assert!(e.contains("Invalid URL"), "{e}");
    assert!(!e.contains("sctp9t_key-1"), "{e}");
}

#[tokio::test]
async fn api_error_reads_error_field() {
    let (url, _rx) = mock(r#"{"error":"sendkey not found","code":10003}"#).await;
    let sc = ServerChan::with_endpoint(url).unwrap();
    match sc.send("t", "b", "").await {
        Err(NotifyError::Api {
            code: 10003,
            message,
        }) => assert_eq!(message, "sendkey not found"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn serverchan_sends_tags_field() {
    let (url, mut rx) = mock(r#"{"code":0}"#).await;
    let sc = ServerChan::with_endpoint(url.clone()).unwrap();
    sc.send("t", "b", "离线|minimon").await.unwrap();
    let req = rx.recv().await.unwrap();
    assert_eq!(form_value(&req, "tags"), "离线|minimon");
    sc.send("t", "b", "").await.unwrap();
    let req = rx.recv().await.unwrap();
    assert!(!req.contains("tags="), "{req}");
}

#[test]
fn tags_for_merges_in_order() {
    let ns = [
        tagged(tag::TRAFFIC),
        tagged(tag::OFFLINE),
        tagged(tag::TRAFFIC),
    ];
    assert_eq!(tags_for("minimon|离线", &ns), "minimon|离线|流量");
    assert_eq!(tags_for("", &[tagged(tag::TEST)]), "测试");
}

#[test]
fn push_tags_blank_means_none() {
    assert_eq!(normalize_push_tags(" | |"), Ok(String::new()));
    assert_eq!(normalize_push_tags(" a | b |a"), Ok("a|b".into()));
    assert!(normalize_push_tags("a|b|c|d|e|f").is_err());
    assert!(normalize_push_tags(&"x".repeat(17)).is_err());
    assert!(normalize_push_tags(&"汉".repeat(16)).is_ok());
}

#[tokio::test]
async fn stored_key_with_suffix_still_sends() {
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.set_sendkey(Some("sctp1tAbc.send")).unwrap();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let s2 = seen.clone();
    let make: MakeNotifier = Arc::new(move |t| {
        if let Target::ServerChan(k) = t {
            s2.lock().unwrap().push(k.to_string());
        }
        Ok(Box::new(Counting {
            calls: Arc::new(AtomicUsize::new(0)),
            titles: Arc::new(Mutex::new(Vec::new())),
            ok: true,
        }) as Box<dyn Notifier>)
    });
    send_test(&db, &make, ChannelKind::ServerChan)
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["sctp1tAbc".to_string()]);
}

#[test]
fn merge_formats() {
    let one = notice("T", "B");
    assert_eq!(merge(std::slice::from_ref(&one)), ("T".into(), "B".into()));
    let three = vec![one.clone(), one.clone(), one.clone()];
    let (t, b) = merge(&three);
    assert_eq!(t, "minimon：3 条告警");
    assert!(b.contains("### T\nB"));
    let many: Vec<_> = (0..25).map(|_| notice("T", &"字".repeat(500))).collect();
    let (_, b) = merge(&many);
    assert!(b.chars().count() <= 4000);
    let small: Vec<_> = (0..25).map(|_| notice("T", "b")).collect();
    let (_, b) = merge(&small);
    assert!(b.contains("…另有 5 条"));
    assert_eq!(b.matches("### ").count(), 20);
}

struct Counting {
    calls: Arc<AtomicUsize>,
    titles: Arc<Mutex<Vec<String>>>,
    ok: bool,
}

impl Notifier for Counting {
    fn send<'a>(
        &'a self,
        title: &'a str,
        _b: &'a str,
        _tags: &'a str,
    ) -> BoxFuture<'a, Result<(), NotifyError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.titles.lock().unwrap().push(title.to_string());
        let ok = self.ok;
        Box::pin(async move {
            if ok {
                Ok(())
            } else {
                Err(NotifyError::Http("boom".into()))
            }
        })
    }
}

struct Harness {
    db: Arc<Db>,
    calls: Arc<AtomicUsize>,
    titles: Arc<Mutex<Vec<String>>>,
    queue: NotifyQueue,
    _tx: watch::Sender<bool>,
}

fn harness(key: Option<&str>, ok: bool) -> Harness {
    let db = Arc::new(Db::open_in_memory().unwrap());
    if let Some(k) = key {
        db.set_sendkey(Some(k)).unwrap();
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let titles = Arc::new(Mutex::new(Vec::new()));
    let (c, t) = (calls.clone(), titles.clone());
    let make: MakeNotifier = Arc::new(move |_| {
        Ok(Box::new(Counting {
            calls: c.clone(),
            titles: t.clone(),
            ok,
        }) as Box<dyn Notifier>)
    });
    let (tx, rx) = watch::channel(false);
    let (queue, _h) = NotifyQueue::spawn(
        db.clone(),
        rx,
        Duration::from_secs(10),
        [Duration::from_secs(5), Duration::from_secs(30)],
        make,
    );
    Harness {
        db,
        calls,
        titles,
        queue,
        _tx: tx,
    }
}

fn add_event(db: &Db, title: &str) -> i64 {
    db.insert_alert_events(&[NewEvent {
        ts_ms: 1,
        node_id: None,
        node_name: None,
        kind: EventKind::Firing,
        title: title.into(),
        body: "b".into(),
        sent: SendStatus::Pending,
    }])
    .unwrap()[0]
}

async fn wait_settled(db: &Arc<Db>) -> Vec<SendStatus> {
    for _ in 0..200 {
        let d = db.clone();
        let evs = tokio::task::spawn_blocking(move || d.list_alert_events(None, 100).unwrap())
            .await
            .unwrap();
        if evs.iter().all(|e| e.sent != SendStatus::Pending) {
            return evs.iter().map(|e| e.sent).collect();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    panic!("事件状态未落定");
}

#[tokio::test(start_paused = true)]
async fn queue_merges_within_window() {
    let h = harness(Some("sctp1tk"), true);
    let a = add_event(&h.db, "A");
    h.queue.enqueue(vec![a], vec![notice("A", "b")]);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let b = add_event(&h.db, "B");
    h.queue.enqueue(vec![b], vec![notice("B", "b")]);
    let st = wait_settled(&h.db).await;
    assert_eq!(st, vec![SendStatus::Ok, SendStatus::Ok]);
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);
    assert!(h.titles.lock().unwrap()[0].contains("2 条"));
}

#[tokio::test(start_paused = true)]
async fn queue_without_sendkey_marks_skipped() {
    let h = harness(None, true);
    let a = add_event(&h.db, "A");
    h.queue.enqueue(vec![a], vec![notice("A", "b")]);
    assert_eq!(wait_settled(&h.db).await, vec![SendStatus::Skipped]);
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn queue_retries_then_failed() {
    let h = harness(Some("sctp1tk"), false);
    let a = add_event(&h.db, "A");
    h.queue.enqueue(vec![a], vec![notice("A", "b")]);
    assert_eq!(wait_settled(&h.db).await, vec![SendStatus::Failed]);
    assert_eq!(h.calls.load(Ordering::SeqCst), 3);
}

#[tokio::test(start_paused = true)]
async fn queue_exits_on_shutdown_dropping_pending() {
    let db = Arc::new(Db::open_in_memory().unwrap());
    let make: MakeNotifier = Arc::new(|_| Err(NotifyError::Config("x")));
    let (tx, rx) = watch::channel(false);
    let (q, h) = NotifyQueue::spawn(
        db.clone(),
        rx,
        Duration::from_secs(10),
        [Duration::from_secs(5), Duration::from_secs(30)],
        make,
    );
    let a = add_event(&db, "A");
    q.enqueue(vec![a], vec![notice("A", "b")]);
    tokio::time::sleep(Duration::from_secs(1)).await;
    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), h)
        .await
        .unwrap()
        .unwrap();
    let evs = db.list_alert_events(None, 10).unwrap();
    assert_eq!(evs[0].sent, SendStatus::Pending);
}

// ---------------------------------------------------------------- Webhook / Telegram / Bark

fn json_body(req: &str) -> serde_json::Value {
    serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap_or("")).unwrap()
}

/// mock 的地址形如 `http://127.0.0.1:port/send/sctp1tkey.send`，取出 `http://127.0.0.1:port`。
fn origin(url: &str) -> String {
    url.split("/send/").next().unwrap().to_string()
}

const TG_TOKEN: &str = "123456:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

#[test]
fn channel_input_validation() {
    assert_eq!(
        normalize_webhook_url(" https://example.com/hook?k=v ").as_deref(),
        Some("https://example.com/hook?k=v")
    );
    for bad in [
        "",
        "example.com/hook",
        "ftp://example.com/x",
        "https://",
        "javascript:alert(1)",
    ] {
        assert_eq!(normalize_webhook_url(bad), None, "{bad}");
    }
    assert_eq!(
        normalize_webhook_url(&format!("https://e.com/{}", "a".repeat(2000))),
        None
    );

    // Bark：App 里复制的地址带示例正文，只保留到 Key
    assert_eq!(
        normalize_bark_url("https://api.day.app/AbC123xyz/这里改成你自己的推送内容").as_deref(),
        Some("https://api.day.app/AbC123xyz")
    );
    assert_eq!(
        normalize_bark_url("http://10.0.0.2:8080/Key9/").as_deref(),
        Some("http://10.0.0.2:8080/Key9")
    );
    for bad in [
        "https://api.day.app",
        "https://api.day.app/",
        "https://api.day.app/push",
        "api.day.app/Key",
        "https://api.day.app/a-b",
    ] {
        assert_eq!(normalize_bark_url(bad), None, "{bad}");
    }

    assert!(valid_telegram_token(TG_TOKEN));
    for bad in [
        "",
        "123456",
        "abc:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "123456:short",
        "123456:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAA/AAAA",
    ] {
        assert!(!valid_telegram_token(bad), "{bad}");
    }
    for ok in ["123456789", "-1001234567890", "@my_channel"] {
        assert!(valid_telegram_chat(ok), "{ok}");
    }
    for bad in ["", "-", "@ab", "12a", "@bad-name", "1 2"] {
        assert!(!valid_telegram_chat(bad), "{bad}");
    }
}

#[tokio::test]
async fn webhook_posts_json_with_bot_compatible_fields() {
    let (url, mut rx) = mock(r#"{"errcode":0,"errmsg":"ok"}"#).await;
    let hook = Webhook::new(&format!("{}/hook/secret-path", origin(&url))).unwrap();
    hook.send("标题", "正文", "生产|离线").await.unwrap();
    let req = rx.recv().await.unwrap();
    assert!(req.starts_with("POST /hook/secret-path "), "{req}");
    assert!(
        req.to_ascii_lowercase()
            .contains("content-type: application/json")
    );
    let v = json_body(&req);
    assert_eq!(v["title"], "标题");
    assert_eq!(v["body"], "正文");
    assert_eq!(v["tags"], serde_json::json!(["生产", "离线"]));
    // 企业微信 / 钉钉与飞书机器人各自识别的字段
    assert_eq!(v["msgtype"], "text");
    assert_eq!(v["text"]["content"], "标题\n\n正文");
    assert_eq!(v["msg_type"], "text");
    assert_eq!(v["content"]["text"], "标题\n\n正文");
}

#[tokio::test]
async fn webhook_success_and_failure_rules() {
    // 非 JSON 的 2xx、没有状态码字段的 JSON、code 200 都算成功
    for body in [
        "ok",
        r#"{"result":"queued"}"#,
        r#"{"code":200}"#,
        r#"{"StatusCode":0}"#,
    ] {
        let (url, _rx) = mock(body).await;
        Webhook::new(&url)
            .unwrap()
            .send("t", "b", "")
            .await
            .unwrap();
    }
    // 机器人返回 200 但带错误码
    let (url, _rx) = mock(r#"{"errcode":93000,"errmsg":"invalid webhook url"}"#).await;
    match Webhook::new(&url).unwrap().send("t", "b", "").await {
        Err(NotifyError::Api {
            code: 93000,
            message,
        }) => assert_eq!(message, "invalid webhook url"),
        other => panic!("{other:?}"),
    }
    // 非 2xx：报状态码，回显里不带出地址
    let (url, _rx) = mock_with("403 Forbidden", "text/plain", "denied").await;
    let e = Webhook::new(&url)
        .unwrap()
        .send("t", "b", "")
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "推送服务返回 HTTP 403：denied");
}

#[tokio::test]
async fn webhook_errors_never_contain_the_url() {
    // 连接被拒：错误文本里不出现地址
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    let url = format!("http://{addr}/hook/very-secret-token");
    let e = Webhook::new(&url)
        .unwrap()
        .send("t", "b", "")
        .await
        .unwrap_err();
    let msg = e.to_string();
    assert!(
        !msg.contains("very-secret-token") && !msg.contains(&addr.to_string()),
        "{msg}"
    );
}

#[tokio::test]
async fn telegram_sends_plain_text_and_reads_ok_flag() {
    let (url, mut rx) = mock(r#"{"ok":true,"result":{}}"#).await;
    let tg = Telegram::with_base(&origin(&url), TG_TOKEN, "-100123").unwrap();
    tg.send("标题", "正文", "忽略").await.unwrap();
    let req = rx.recv().await.unwrap();
    assert!(
        req.starts_with(&format!("POST /bot{TG_TOKEN}/sendMessage ")),
        "{req}"
    );
    let v = json_body(&req);
    assert_eq!(v["chat_id"], "-100123");
    assert_eq!(v["text"], "标题\n\n正文");
    assert!(v.get("parse_mode").is_none(), "纯文本，不解析 Markdown");

    // 超长正文截断到 4000 字符以内
    let (url, mut rx) = mock(r#"{"ok":true}"#).await;
    let tg = Telegram::with_base(&origin(&url), TG_TOKEN, "1").unwrap();
    tg.send("t", &"汉".repeat(5000), "").await.unwrap();
    let v = json_body(&rx.recv().await.unwrap());
    assert_eq!(v["text"].as_str().unwrap().chars().count(), 4000);
}

#[tokio::test]
async fn telegram_error_is_readable_and_hides_token() {
    let body: &'static str = Box::leak(
        format!(r#"{{"ok":false,"error_code":401,"description":"Unauthorized: bot{TG_TOKEN}"}}"#)
            .into_boxed_str(),
    );
    let (url, _rx) = mock_with("401 Unauthorized", "application/json", body).await;
    let tg = Telegram::with_base(&origin(&url), TG_TOKEN, "1").unwrap();
    match tg.send("t", "b", "").await {
        Err(NotifyError::Api { code: 401, message }) => {
            assert_eq!(message, "Unauthorized: bot***");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        Telegram::new("bad", "1"),
        Err(NotifyError::Config(_))
    ));
    assert!(matches!(
        Telegram::new(TG_TOKEN, "bad chat"),
        Err(NotifyError::Config(_))
    ));
}

#[tokio::test]
async fn bark_posts_device_key_to_push() {
    let (url, mut rx) = mock(r#"{"code":200,"message":"success"}"#).await;
    let bark = Bark::new(&format!("{}/DevKey123/示例", origin(&url))).unwrap();
    bark.send("标题", "", "").await.unwrap();
    let req = rx.recv().await.unwrap();
    assert!(req.starts_with("POST /push "), "{req}");
    let v = json_body(&req);
    assert_eq!(v["device_key"], "DevKey123");
    assert_eq!(v["title"], "标题");
    assert_eq!(v["body"], "标题", "正文为空时用标题顶上");
    assert_eq!(v["group"], "minimon");

    let (url, _rx) = mock_with(
        "400 Bad Request",
        "application/json",
        r#"{"code":400,"message":"failed to get device token: DevKey123"}"#,
    )
    .await;
    let bark = Bark::new(&format!("{}/DevKey123", origin(&url))).unwrap();
    match bark.send("t", "b", "").await {
        Err(NotifyError::Api { code: 400, message }) => {
            assert_eq!(message, "failed to get device token: ***");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn load_targets_collects_configured_channels_only() {
    let db = Db::open_in_memory().unwrap();
    assert!(load_targets(&db).unwrap().0.is_empty());
    // Telegram 只填了一半：不算已配置
    db.set_setting(KEY_TELEGRAM_TOKEN, TG_TOKEN).unwrap();
    assert!(load_targets(&db).unwrap().0.is_empty());
    db.set_setting(KEY_TELEGRAM_CHAT, "42").unwrap();
    db.set_setting(KEY_WEBHOOK_URL, "https://e.com/h").unwrap();
    db.set_setting(KEY_BARK_URL, "").unwrap();
    db.set_sendkey(Some("sctp1tAbc.send")).unwrap();
    let kinds: Vec<_> = load_targets(&db)
        .unwrap()
        .0
        .iter()
        .map(Target::kind)
        .collect();
    assert_eq!(
        kinds,
        vec![
            ChannelKind::ServerChan,
            ChannelKind::Webhook,
            ChannelKind::Telegram
        ]
    );
    // Debug 输出不带密钥
    let dbg = format!("{:?}", load_targets(&db).unwrap().0);
    assert!(
        !dbg.contains("AAAA") && !dbg.contains("e.com") && !dbg.contains("sctp1tAbc"),
        "{dbg}"
    );
}

/// 多渠道队列：按渠道决定成败，记录每个渠道被调用的次数。
fn multi_harness(fail: &'static [ChannelKind]) -> (Harness, Arc<Mutex<Vec<ChannelKind>>>) {
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.set_sendkey(Some("sctp1tk")).unwrap();
    db.set_setting(KEY_WEBHOOK_URL, "https://e.com/h").unwrap();
    db.set_setting(KEY_BARK_URL, "https://api.day.app/Key1")
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let titles = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (c, t, s) = (calls.clone(), titles.clone(), seen.clone());
    let make: MakeNotifier = Arc::new(move |target| {
        s.lock().unwrap().push(target.kind());
        Ok(Box::new(Counting {
            calls: c.clone(),
            titles: t.clone(),
            ok: !fail.contains(&target.kind()),
        }) as Box<dyn Notifier>)
    });
    let (tx, rx) = watch::channel(false);
    let (queue, _h) = NotifyQueue::spawn(
        db.clone(),
        rx,
        Duration::from_secs(10),
        [Duration::from_secs(5), Duration::from_secs(30)],
        make,
    );
    (
        Harness {
            db,
            calls,
            titles,
            queue,
            _tx: tx,
        },
        seen,
    )
}

#[tokio::test(start_paused = true)]
async fn queue_sends_to_every_configured_channel() {
    let (h, seen) = multi_harness(&[]);
    let a = add_event(&h.db, "A");
    h.queue.enqueue(vec![a], vec![notice("A", "b")]);
    assert_eq!(wait_settled(&h.db).await, vec![SendStatus::Ok]);
    assert_eq!(h.calls.load(Ordering::SeqCst), 3, "三个渠道各发一次");
    let mut kinds = seen.lock().unwrap().clone();
    kinds.sort_by_key(|k| k.label());
    assert_eq!(kinds.len(), 3);
    assert!(kinds.contains(&ChannelKind::ServerChan));
    assert!(kinds.contains(&ChannelKind::Webhook));
    assert!(kinds.contains(&ChannelKind::Bark));
}

#[tokio::test(start_paused = true)]
async fn one_failing_channel_marks_failed_but_others_still_send() {
    let (h, _seen) = multi_harness(&[ChannelKind::Webhook]);
    let a = add_event(&h.db, "A");
    h.queue.enqueue(vec![a], vec![notice("A", "b")]);
    assert_eq!(wait_settled(&h.db).await, vec![SendStatus::Failed]);
    // 成功的两个渠道各 1 次，失败的渠道首发加 2 次重试
    assert_eq!(h.calls.load(Ordering::SeqCst), 2 + 3);
}
