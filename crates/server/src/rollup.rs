//! 周期性降采样与保留期清理任务。

use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::db::rollup::ROLLUP_LAG_MS;
use crate::state::AppState;

const INTERVAL: Duration = Duration::from_secs(60);
const BATCH_NODES: usize = 10;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;

/// 启动时立即跑一轮（补上停机期间的数据），此后每 60 秒一轮；每轮后重算月流量；
/// 收到 shutdown 退出。
pub(crate) fn spawn(state: AppState, mut shutdown: watch::Receiver<bool>) -> JoinHandle<()> {
    let cfg = state.cfg.clone();
    let raw_ms = i64::from(cfg.retention_raw_hours) * HOUR_MS;
    let m1_ms = i64::from(cfg.retention_1m_days) * DAY_MS;
    let m15_ms = i64::from(cfg.retention_15m_days) * DAY_MS;
    let probe_raw_ms = i64::from(cfg.retention_probe_raw_hours) * HOUR_MS;
    let probe_5m_ms = i64::from(cfg.retention_probe_5m_days) * DAY_MS;
    tokio::spawn(async move {
        let mut round_no: u32 = 0;
        loop {
            if *shutdown.borrow() {
                return;
            }
            let db = state.db.clone();
            // 指标与探测两条链路互不影响：一边失败不跳过另一边的聚合与保留期清理。
            let round = tokio::task::spawn_blocking(move || {
                let now = crate::db::now_ms();
                let metrics = (|| {
                    let stats = db.rollup(now, ROLLUP_LAG_MS, BATCH_NODES)?;
                    let pruned = db.prune(now, raw_ms, m1_ms, m15_ms)?;
                    let sessions = db.prune_sessions(now)?;
                    Ok::<_, crate::db::DbError>((stats, pruned, sessions))
                })();
                let probes = (|| {
                    let rolled = db.rollup_probes(now, ROLLUP_LAG_MS, BATCH_NODES)?;
                    let pruned = db.prune_probes(now, probe_raw_ms, probe_5m_ms)?;
                    Ok::<_, crate::db::DbError>((rolled, pruned))
                })();
                let alerts = db.prune_alerts(now);
                (metrics, probes, alerts)
            })
            .await;
            match round {
                Ok((metrics, probes, alerts)) => {
                    match metrics {
                        Ok((stats, pruned, sessions)) => tracing::debug!(
                            m1 = stats.m1,
                            m15 = stats.m15,
                            pruned,
                            sessions,
                            "rollup 完成"
                        ),
                        Err(e) => tracing::error!(error = %e, "rollup 失败"),
                    }
                    match probes {
                        Ok((rolled, pruned)) => {
                            tracing::debug!(rolled, pruned, "探测 rollup 完成")
                        }
                        Err(e) => tracing::error!(error = %e, "探测 rollup 失败"),
                    }
                    match alerts {
                        Ok(pruned) => tracing::debug!(pruned, "告警事件与标记清理完成"),
                        Err(e) => tracing::error!(error = %e, "告警事件与标记清理失败"),
                    }
                }
                Err(e) => tracing::error!(error = %e, "rollup 任务异常"),
            }
            // 无论本轮 rollup 成败都重算（raw 尾巴仍在增长）。
            tokio::select! {
                _ = state.recompute_traffic(None) => {}
                _ = shutdown.wait_for(|v| *v) => return,
            }
            // 在线率：启动后第一轮算一次，此后每隔几轮重算。
            if round_no.is_multiple_of(crate::uptime::REFRESH_EVERY) {
                tokio::select! {
                    _ = state.recompute_uptime() => {}
                    _ = shutdown.wait_for(|v| *v) => return,
                }
            }
            round_no = round_no.wrapping_add(1);
            tokio::select! {
                _ = state.archive_traffic() => {}
                _ = shutdown.wait_for(|v| *v) => return,
            }
            tokio::select! {
                _ = tokio::time::sleep(INTERVAL) => {}
                _ = shutdown.wait_for(|v| *v) => return,
            }
        }
    })
}
