//! 合并发送队列：窗口内合并、读渠道配置、各渠道并行发送并各自重试、写回 `sent` 状态。

use super::{MakeNotifier, NotifyError, Target, merge};
use crate::alert::engine::Notice;
use crate::alert::model::SendStatus;
use crate::db::Db;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

struct Batch {
    ids: Vec<i64>,
    notices: Vec<Notice>,
}

#[derive(Clone)]
pub struct NotifyQueue {
    tx: mpsc::UnboundedSender<Batch>,
}

impl NotifyQueue {
    /// `window`：首批到达后等待合并的时长；`retry`：失败后两次重试前的等待。
    pub fn spawn(
        db: Arc<Db>,
        shutdown: watch::Receiver<bool>,
        window: Duration,
        retry: [Duration; 2],
        make: MakeNotifier,
    ) -> (NotifyQueue, JoinHandle<()>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = tokio::spawn(run(db, shutdown, window, retry, make, rx));
        (NotifyQueue { tx }, handle)
    }

    /// 非阻塞入队；队列已停止时静默丢弃。
    pub fn enqueue(&self, event_ids: Vec<i64>, notices: Vec<Notice>) {
        if event_ids.is_empty() && notices.is_empty() {
            return;
        }
        let _ = self.tx.send(Batch {
            ids: event_ids,
            notices,
        });
    }
}

async fn run(
    db: Arc<Db>,
    mut shutdown: watch::Receiver<bool>,
    window: Duration,
    retry: [Duration; 2],
    make: MakeNotifier,
    mut rx: mpsc::UnboundedReceiver<Batch>,
) {
    loop {
        let first = tokio::select! {
            b = rx.recv() => match b { Some(b) => b, None => return },
            _ = shutdown.wait_for(|v| *v) => return,
        };
        let mut ids = first.ids;
        let mut notices = first.notices;
        let deadline = tokio::time::Instant::now() + window;
        let mut stopped = false;
        loop {
            tokio::select! {
                b = rx.recv() => match b {
                    Some(b) => { ids.extend(b.ids); notices.extend(b.notices); }
                    None => break,
                },
                _ = tokio::time::sleep_until(deadline) => break,
                _ = shutdown.wait_for(|v| *v) => { stopped = true; break; }
            }
        }
        if stopped {
            drop_pending(&mut rx, ids.len());
            return;
        }
        let n = ids.len();
        tokio::select! {
            _ = deliver(&db, &make, retry, ids, notices) => {}
            _ = shutdown.wait_for(|v| *v) => {
                drop_pending(&mut rx, n);
                return;
            }
        }
    }
}

fn drop_pending(rx: &mut mpsc::UnboundedReceiver<Batch>, mut count: usize) {
    while let Ok(b) = rx.try_recv() {
        count += b.ids.len();
    }
    tracing::warn!(count, "停机时丢弃未发送的通知");
}

async fn deliver(
    db: &Arc<Db>,
    make: &MakeNotifier,
    retry: [Duration; 2],
    ids: Vec<i64>,
    notices: Vec<Notice>,
) {
    let d = db.clone();
    let loaded = match tokio::task::spawn_blocking(move || super::load_targets(&d)).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "通知配置无效");
            return mark(db, ids, SendStatus::Failed).await;
        }
        Err(_) => {
            tracing::error!("读取通知配置失败");
            return mark(db, ids, SendStatus::Failed).await;
        }
    };
    let (targets, global) = loaded;
    if targets.is_empty() {
        return mark(db, ids, SendStatus::Skipped).await;
    }
    let tags = super::tags_for(&global, &notices);
    let (title, body) = merge(&notices);
    // 各渠道并行发送、各自重试；本函数被取消（停机）时 JoinSet 随之中止全部任务。
    let mut set = tokio::task::JoinSet::new();
    for target in targets {
        let (make, title, body, tags) = (make.clone(), title.clone(), body.clone(), tags.clone());
        set.spawn(async move {
            let kind = target.kind();
            (
                kind,
                send_with_retry(&make, &target, &title, &body, &tags, retry).await,
            )
        });
    }
    // 任一渠道失败即记为失败：让管理员在历史里看得到。
    let mut status = SendStatus::Ok;
    while let Some(done) = set.join_next().await {
        match done {
            Ok((_, Ok(()))) => {}
            Ok((kind, Err(e))) => {
                tracing::warn!(channel = kind.label(), error = %e, count = ids.len(), "通知发送失败");
                status = SendStatus::Failed;
            }
            Err(_) => {
                tracing::error!("通知发送任务异常");
                status = SendStatus::Failed;
            }
        }
    }
    mark(db, ids, status).await;
}

async fn send_with_retry(
    make: &MakeNotifier,
    target: &Target,
    title: &str,
    body: &str,
    tags: &str,
    retry: [Duration; 2],
) -> Result<(), NotifyError> {
    let notifier = make(target)?;
    let mut res = notifier.send(title, body, tags).await;
    for wait in retry {
        if res.is_ok() {
            break;
        }
        tokio::time::sleep(wait).await;
        res = notifier.send(title, body, tags).await;
    }
    // 兜底：错误文本里不留密钥
    res.map_err(|e| match e {
        NotifyError::Http(m) => NotifyError::Http(scrub(target, m)),
        NotifyError::Response(m) => NotifyError::Response(scrub(target, m)),
        NotifyError::Api { code, message } => NotifyError::Api {
            code,
            message: scrub(target, message),
        },
        other => other,
    })
}

fn scrub(target: &Target, mut msg: String) -> String {
    for k in target.secrets() {
        if !k.is_empty() {
            msg = msg.replace(k, "***");
        }
    }
    msg
}

async fn mark(db: &Arc<Db>, ids: Vec<i64>, status: SendStatus) {
    if ids.is_empty() {
        return;
    }
    let d = db.clone();
    match tokio::task::spawn_blocking(move || d.set_events_sent(&ids, status)).await {
        Ok(Ok(())) => {}
        _ => tracing::error!("写回通知状态失败"),
    }
}
