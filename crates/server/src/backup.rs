//! 数据库快照：每天自动导出一份到 `<数据目录>/backups/`，只保留最近 [`KEEP`] 份；
//! 管理员可立即备份、列出与下载。
//!
//! 快照是完整数据库（含 SendKey、节点凭据哈希、管理员密码哈希），只对管理员开放；
//! 文件名严格校验，下载接口不接受任何路径成分。

use crate::db::Db;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// 保留的快照份数（自动与手动合计）。
pub const KEEP: usize = 7;
/// 最新快照早于这个时长就自动再做一份。
const MAX_AGE_MS: i64 = 24 * 3_600_000;
/// 启动后首次检查的延迟，之后每 [`CHECK`] 检查一次。
const FIRST_DELAY: Duration = Duration::from_secs(60);
const CHECK: Duration = Duration::from_secs(600);

const PREFIX: &str = "minimon-";
const SUFFIX: &str = ".db";
const PART: &str = ".part";

/// 串行化创建与清理。
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("内存数据库不支持备份")]
    Unsupported,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Db(#[from] crate::db::DbError),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BackupInfo {
    pub name: String,
    pub size: u64,
    pub created_ms: i64,
}

/// 快照目录：库文件旁的 `backups/`；内存库没有。
pub fn dir_of(db: &Db) -> Option<PathBuf> {
    Some(db.path()?.parent()?.join("backups"))
}

/// `minimon-<UTC 年月日>-<时分秒>.db`。
pub(crate) fn file_name(now_ms: i64) -> String {
    let ts = Timestamp::from_millisecond(now_ms).unwrap_or(Timestamp::UNIX_EPOCH);
    let t = TimeZone::UTC.to_datetime(ts);
    format!(
        "{PREFIX}{:04}{:02}{:02}-{:02}{:02}{:02}{SUFFIX}",
        t.year(),
        t.month(),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// 严格解析快照文件名，返回其时间（UTC 毫秒）；其余一律 None。
pub(crate) fn parse_name(name: &str) -> Option<i64> {
    let core = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
    let b = core.as_bytes();
    if b.len() != 15 || b[8] != b'-' {
        return None;
    }
    if !b
        .iter()
        .enumerate()
        .all(|(i, c)| i == 8 || c.is_ascii_digit())
    {
        return None;
    }
    let n = |r: std::ops::Range<usize>| core[r].parse::<i16>().ok();
    let date = jiff::civil::Date::new(n(0..4)?, n(4..6)? as i8, n(6..8)? as i8).ok()?;
    let time =
        jiff::civil::Time::new(n(9..11)? as i8, n(11..13)? as i8, n(13..15)? as i8, 0).ok()?;
    let dt = date.to_datetime(time);
    Some(TimeZone::UTC.to_timestamp(dt).ok()?.as_millisecond())
}

/// 目录里的快照，新的在前；目录不存在视为空。
pub fn list(dir: &Path) -> std::io::Result<Vec<BackupInfo>> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in rd {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(created_ms) = parse_name(&name) else {
            continue;
        };
        let meta = entry.metadata()?;
        if meta.is_file() {
            out.push(BackupInfo {
                name,
                size: meta.len(),
                created_ms,
            });
        }
    }
    out.sort_by(|a, b| b.name.cmp(&a.name));
    Ok(out)
}

/// 只保留最近 `keep` 份，并清掉上次中断留下的半成品。
fn prune(dir: &Path, keep: usize) -> std::io::Result<()> {
    for old in list(dir)?.into_iter().skip(keep) {
        std::fs::remove_file(dir.join(&old.name))?;
        tracing::info!(name = %old.name, "已删除旧备份");
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(|n| {
            n.strip_suffix(PART)
                .is_some_and(|n| parse_name(n).is_some())
        }) {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn restrict(_: &Path, _: u32) -> std::io::Result<()> {
    Ok(())
}

/// 立即做一份快照（阻塞）；同一秒内重复调用返回已有的那份。随后清理旧快照。
pub fn create(db: &Db, now_ms: i64) -> Result<BackupInfo, BackupError> {
    let dir = dir_of(db).ok_or(BackupError::Unsupported)?;
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(&dir)?;
    restrict(&dir, 0o700)?;
    let name = file_name(now_ms);
    let dest = dir.join(&name);
    if !dest.exists() {
        // 先写临时文件再改名：下载与列表永远看不到半成品。
        let part = dir.join(format!("{name}{PART}"));
        let _ = std::fs::remove_file(&part);
        db.snapshot_to(&part)?;
        restrict(&part, 0o600)?;
        std::fs::rename(&part, &dest)?;
    }
    let size = std::fs::metadata(&dest)?.len();
    prune(&dir, KEEP)?;
    Ok(BackupInfo {
        name,
        size,
        created_ms: parse_name(&file_name(now_ms)).unwrap_or(now_ms),
    })
}

/// 最新快照是否已过期（没有快照也算）。
fn due(dir: &Path, now_ms: i64) -> bool {
    match list(dir) {
        Ok(l) => l
            .first()
            .is_none_or(|b| now_ms.saturating_sub(b.created_ms) >= MAX_AGE_MS),
        Err(e) => {
            tracing::warn!(error = %e, "读取备份目录失败");
            false
        }
    }
}

/// 自动备份任务：启动 1 分钟后开始，每 10 分钟检查一次，最新快照超过 24 小时就再做一份。
pub(crate) fn spawn(db: std::sync::Arc<Db>, mut shutdown: watch::Receiver<bool>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let Some(dir) = dir_of(&db) else { return };
        let mut wait = FIRST_DELAY;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = shutdown.wait_for(|v| *v) => return,
            }
            wait = CHECK;
            let (db, dir) = (db.clone(), dir.clone());
            let done = tokio::task::spawn_blocking(move || {
                let now = crate::db::now_ms();
                due(&dir, now).then(|| create(&db, now))
            })
            .await;
            match done {
                Ok(Some(Ok(b))) => tracing::info!(name = %b.name, size = b.size, "自动备份完成"),
                Ok(Some(Err(e))) => tracing::error!(error = %e, "自动备份失败"),
                Ok(None) => {}
                Err(e) => tracing::error!(error = %e, "自动备份任务异常"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_796_083_200_000; // 2026-12-01T00:00:00Z

    #[test]
    fn name_round_trips_and_rejects_everything_else() {
        let name = file_name(T0 + 3_723_000);
        assert_eq!(name, "minimon-20261201-010203.db");
        assert_eq!(parse_name(&name), Some(T0 + 3_723_000));
        for bad in [
            "",
            "minimon.db",
            "minimon-20261201-010203.db.part",
            "minimon-20261201-010203.db/",
            "../minimon-20261201-010203.db",
            "minimon-2026120a-010203.db",
            "minimon-20261301-010203.db",
            "minimon-20261201-250203.db",
            "minimon-20261201_010203.db",
            "minimon-+0261201-010203.db",
        ] {
            assert_eq!(parse_name(bad), None, "{bad}");
        }
    }

    fn file_db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("m.db")).unwrap();
        (dir, db)
    }

    #[test]
    fn create_writes_openable_snapshot_and_keeps_latest() {
        let (dir, db) = file_db();
        db.ensure_admin("admin", Some("pw-for-test")).unwrap();
        let bdir = dir.path().join("backups");
        std::fs::create_dir_all(&bdir).unwrap();
        std::fs::write(bdir.join("notes.txt"), b"x").unwrap();
        std::fs::write(bdir.join("minimon-20200101-000000.db.part"), b"x").unwrap();
        let mut last = None;
        for i in 0..(KEEP as i64 + 2) {
            last = Some(create(&db, T0 + i * 1000).unwrap());
        }
        let l = list(&bdir).unwrap();
        assert_eq!(l.len(), KEEP);
        assert_eq!(l.first(), last.as_ref());
        assert_eq!(l.last().unwrap().name, file_name(T0 + 2000));
        assert!(bdir.join("notes.txt").exists(), "其它文件不动");
        assert!(!bdir.join("minimon-20200101-000000.db.part").exists());
        // 快照是可独立打开的完整库
        let snap = rusqlite::Connection::open(bdir.join(&l[0].name)).unwrap();
        let n: i64 = snap
            .query_row("SELECT count(*) FROM admin", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        // 同一秒重复调用不报错
        assert_eq!(create(&db, T0 + 8000).unwrap(), last.unwrap());
    }

    #[test]
    fn due_when_missing_or_older_than_a_day() {
        let (dir, db) = file_db();
        let bdir = dir.path().join("backups");
        assert!(due(&bdir, T0));
        create(&db, T0).unwrap();
        assert!(!due(&bdir, T0 + MAX_AGE_MS - 1));
        assert!(due(&bdir, T0 + MAX_AGE_MS));
    }

    #[test]
    fn memory_db_is_unsupported() {
        let db = Db::open_in_memory().unwrap();
        assert!(matches!(create(&db, T0), Err(BackupError::Unsupported)));
    }
}
