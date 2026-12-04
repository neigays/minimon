//! 数据库快照接口：仅管理员；创建、列出、下载；文件名严格校验。

mod common;

use common::{http, login, start};
use serde_json::Value;

#[tokio::test]
async fn backups_require_admin() {
    let f = start(|_| {}).await;
    for (m, p, body) in [
        ("GET", "/api/admin/backups", None),
        ("POST", "/api/admin/backups", Some("{}")),
        ("GET", "/api/admin/backups/minimon-20261201-000000.db", None),
    ] {
        let (code, _, _) = http(f.port, m, p, None, body).await;
        assert_eq!(code, 401, "{m} {p}");
    }
    f.stop().await;
}

#[tokio::test]
async fn create_list_download() {
    let f = start(|_| {}).await;
    let c = login(f.port).await;
    let (code, _, b) = http(f.port, "GET", "/api/admin/backups", Some(&c), None).await;
    assert_eq!(code, 200, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(v["keep"], 7);
    assert_eq!(v["backups"].as_array().unwrap().len(), 0);

    let (code, _, b) = http(f.port, "POST", "/api/admin/backups", Some(&c), Some("{}")).await;
    assert_eq!(code, 200, "{b}");
    let made: Value = serde_json::from_str(&b).unwrap();
    let name = made["name"].as_str().unwrap().to_string();
    let size = made["size"].as_u64().unwrap();
    assert!(size > 0);

    let (_, _, b) = http(f.port, "GET", "/api/admin/backups", Some(&c), None).await;
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(v["backups"][0]["name"], name.as_str());

    // 快照放在库文件旁的 backups/ 下，是可独立打开的数据库
    let path = f.db_path.parent().unwrap().join("backups").join(&name);
    assert_eq!(std::fs::metadata(&path).unwrap().len(), size);
    let snap = rusqlite::Connection::open(&path).unwrap();
    let n: i64 = snap
        .query_row("SELECT count(*) FROM admin", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);

    let url = format!("/api/admin/backups/{name}");
    let (code, h, _) = http(f.port, "GET", &url, Some(&c), None).await;
    assert_eq!(code, 200);
    assert_eq!(h["content-length"], size.to_string().as_str());
    assert_eq!(
        h["content-disposition"],
        format!("attachment; filename=\"{name}\"").as_str()
    );
    assert_eq!(h["cache-control"], "no-store");
    f.stop().await;
}

#[tokio::test]
async fn download_rejects_other_names() {
    let f = start(|_| {}).await;
    let c = login(f.port).await;
    // 库文件本身、路径穿越、不存在的快照都是 404
    for name in [
        "t.db",
        "..%2Ft.db",
        "%2E%2E%2Ft.db",
        "minimon-20261201-000000.db.part",
        "minimon-20261201-000000.db",
    ] {
        let url = format!("/api/admin/backups/{name}");
        let (code, _, b) = http(f.port, "GET", &url, Some(&c), None).await;
        assert_eq!(code, 404, "{name}: {b}");
    }
    f.stop().await;
}
