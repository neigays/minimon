//! 月流量：按账期汇总、内存缓存、每分钟（rollup 之后）与配置变更后重算。

use crate::db::{Db, Node, TrafficMode};
use crate::period::{Tz, period_bounds};
use crate::state::{AppState, LiveEvent};
use serde::Serialize;
use std::collections::HashSet;

/// 按计费口径折算已用流量。
pub fn apply_mode(mode: TrafficMode, rx: i64, tx: i64) -> i64 {
    match mode {
        TrafficMode::Rx => rx,
        TrafficMode::Tx => tx,
        TrafficMode::Sum => rx.saturating_add(tx),
        TrafficMode::Max => rx.max(tx),
    }
}

/// 本期流量用量（仅管理员可见）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrafficUsage {
    pub quota: Option<i64>,
    pub reset_day: u8,
    pub mode: TrafficMode,
    pub used: i64,
    pub rx: i64,
    pub tx: i64,
    pub period_start_ms: i64,
    pub period_end_ms: i64,
}

/// 计算单个节点的本期用量；账期无效或查库失败返回 None（并记日志，不当作 0）。
fn compute(db: &Db, n: &Node, tz: &Tz, now_ms: i64) -> Option<TrafficUsage> {
    let (start, end) = period_bounds(n.traffic_reset_day, tz, now_ms);
    if start >= end {
        tracing::warn!(node_id = n.id, "账期计算失败（起止相同），跳过流量统计");
        return None;
    }
    match db.traffic_rx_tx(n.id, start, now_ms) {
        Ok((rx, tx)) => Some(TrafficUsage {
            quota: n.traffic_quota,
            reset_day: n.traffic_reset_day,
            mode: n.traffic_mode,
            used: apply_mode(n.traffic_mode, rx, tx),
            rx,
            tx,
            period_start_ms: start,
            period_end_ms: end,
        }),
        Err(e) => {
            tracing::warn!(node_id = n.id, error = %e, "流量汇总失败");
            None
        }
    }
}

/// 账期结束后等这么久再存档，让末尾的上报先入库。
const ARCHIVE_LAG_MS: i64 = 10 * 60_000;
/// 一次最多往回补的账期数（受 15 分钟粒度的保留期限制，实际约 2 到 3 个）。
const BACKFILL_MAX: usize = 6;
/// 历史接口返回的已存档账期数上限。
pub const HISTORY_PERIODS: usize = 12;

/// 需要存档的已结束账期 `[start, end)`，新的在前。
///
/// 从上一个账期往回走，遇到以下任一情况停止：已存档（`archived_end` 之前）、
/// 早于节点创建、起点早于 `oldest_data_ms`（数据已被保留期清掉一部分，算出来会偏小）。
pub(crate) fn periods_to_archive(
    reset_day: u8,
    tz: &Tz,
    now_ms: i64,
    created_ms: i64,
    archived_end: Option<i64>,
    oldest_data_ms: i64,
) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    let (mut cur_start, cur_end) = period_bounds(reset_day, tz, now_ms);
    if cur_start >= cur_end {
        return out;
    }
    for _ in 0..BACKFILL_MAX {
        let (s, e) = period_bounds(reset_day, tz, cur_start - 1);
        if s >= e || e > cur_start {
            break;
        }
        cur_start = s;
        if now_ms < e + ARCHIVE_LAG_MS {
            continue;
        }
        if archived_end.is_some_and(|a| e <= a) || e <= created_ms || s < oldest_data_ms {
            break;
        }
        out.push((s, e));
    }
    out
}

/// 存档所有节点已结束但尚未存档的账期（阻塞）；返回写入条数。
fn archive(db: &Db, nodes: &[Node], tz: &Tz, now_ms: i64, oldest_data_ms: i64) -> usize {
    let ends = match db.traffic_period_ends() {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(error = %e, "读取流量存档失败");
            return 0;
        }
    };
    let mut written = 0;
    for n in nodes {
        let todo = periods_to_archive(
            n.traffic_reset_day,
            tz,
            now_ms,
            n.created_ms,
            ends.get(&n.id).copied(),
            oldest_data_ms,
        );
        for (start_ms, end_ms) in todo {
            let done = db
                .traffic_rx_tx(n.id, start_ms, end_ms)
                .and_then(|(rx, tx)| {
                    db.insert_traffic_period(
                        n.id,
                        &crate::db::PeriodRow {
                            start_ms,
                            end_ms,
                            rx,
                            tx,
                        },
                    )
                });
            match done {
                Ok(true) => written += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!(node_id = n.id, error = %e, "流量账期存档失败"),
            }
        }
    }
    written
}

/// 一个账期的用量（历史接口）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PeriodUsage {
    pub start_ms: i64,
    pub end_ms: i64,
    /// 账期起始日（全局时区的本地日期，`YYYY-MM-DD`）。
    pub start_date: String,
    pub rx: i64,
    pub tx: i64,
    pub used: i64,
    /// 是否为进行中的本期。
    pub current: bool,
}

fn local_date(tz: &Tz, ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|ts| tz.to_datetime(ts).date().to_string())
        .unwrap_or_default()
}

#[derive(Serialize)]
struct PeriodsResp {
    mode: TrafficMode,
    quota: Option<i64>,
    periods: Vec<PeriodUsage>,
}

pub fn routes() -> axum::Router<AppState> {
    axum::Router::new().route(
        "/api/admin/nodes/{id}/traffic/periods",
        axum::routing::get(periods),
    )
}

/// 最近 [`HISTORY_PERIODS`] 个已存档账期加进行中的本期，按时间升序；口径按节点当前设置折算。
async fn periods(
    _: crate::auth::AdminOnly,
    axum::extract::State(state): axum::extract::State<AppState>,
    crate::admin::NodeId(id): crate::admin::NodeId,
) -> Result<axum::Json<PeriodsResp>, crate::error::ApiError> {
    let nodes = state.nodes();
    let node = nodes
        .iter()
        .find(|n| n.id == id)
        .ok_or_else(|| crate::error::ApiError::not_found("节点不存在"))?;
    let (mode, quota) = (node.traffic_mode, node.traffic_quota);
    let db = state.db.clone();
    let rows = crate::admin::blocking(move || db.traffic_periods(id, HISTORY_PERIODS)).await?;
    let tz = state.timezone();
    let mut periods: Vec<PeriodUsage> = rows
        .into_iter()
        .map(|p| PeriodUsage {
            start_ms: p.start_ms,
            end_ms: p.end_ms,
            start_date: local_date(&tz, p.start_ms),
            rx: p.rx,
            tx: p.tx,
            used: apply_mode(mode, p.rx, p.tx),
            current: false,
        })
        .collect();
    if let Some(u) = state.traffic(id) {
        // 重置日改动后，本期可能与旧存档重叠：只保留在本期开始前结束的存档。
        periods.retain(|p| p.end_ms <= u.period_start_ms);
        periods.push(PeriodUsage {
            start_ms: u.period_start_ms,
            end_ms: u.period_end_ms,
            start_date: local_date(&tz, u.period_start_ms),
            rx: u.rx,
            tx: u.tx,
            used: u.used,
            current: true,
        });
    }
    Ok(axum::Json(PeriodsResp {
        mode,
        quota,
        periods,
    }))
}

impl AppState {
    /// 存档已结束的账期（每轮 rollup 之后调用；没有可存档的账期时只有一次读查询）。
    pub async fn archive_traffic(&self) {
        let nodes = self.nodes();
        let db = self.db.clone();
        let tz = self.timezone();
        let now = crate::db::now_ms();
        let oldest = now - i64::from(self.cfg.retention_15m_days) * 86_400_000;
        match tokio::task::spawn_blocking(move || archive(&db, &nodes, &tz, now, oldest)).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(periods = n, "已存档流量账期"),
            Err(e) => tracing::error!(error = %e, "流量存档任务异常"),
        }
    }

    /// 缓存中的本期用量。
    pub fn traffic(&self, node_id: i64) -> Option<TrafficUsage> {
        self.traffic_cache()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&node_id)
            .cloned()
    }

    /// 重算流量并写回缓存，随后向管理员发布 `LiveEvent::Traffic`。
    /// `only = None` 为全部节点（同时清掉已删除节点的缓存）。
    pub async fn recompute_traffic(&self, only: Option<Vec<i64>>) {
        // 串行化：节点快照在持锁后读取，后来者一定基于不早于先来者的配置。
        let _serial = self.traffic_lock().lock().await;
        let nodes = self.nodes();
        let wanted: Option<HashSet<i64>> = only.map(|v| v.into_iter().collect());
        let targets: Vec<Node> = nodes
            .iter()
            .filter(|n| wanted.as_ref().is_none_or(|w| w.contains(&n.id)))
            .cloned()
            .collect();
        let db = self.db.clone();
        let tz = self.timezone();
        let now = crate::db::now_ms();
        let computed = tokio::task::spawn_blocking(move || {
            targets
                .into_iter()
                .map(|n| (n.id, compute(&db, &n, &tz, now)))
                .collect::<Vec<_>>()
        })
        .await;
        let computed = match computed {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(error = %e, "流量重算任务异常");
                return;
            }
        };
        {
            let mut cache = self
                .traffic_cache()
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if wanted.is_none() {
                let live: HashSet<i64> = nodes.iter().map(|n| n.id).collect();
                cache.retain(|id, _| live.contains(id));
            }
            for (id, usage) in &computed {
                match usage {
                    Some(u) => {
                        cache.insert(*id, u.clone());
                    }
                    None => {
                        cache.remove(id);
                    }
                }
            }
        }
        for (node_id, usage) in computed {
            if let Some(usage) = usage {
                self.live().publish(LiveEvent::Traffic { node_id, usage });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(s: &str) -> i64 {
        s.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn archive_plan_walks_back_until_archived_created_or_truncated() {
        let tz = crate::period::parse_tz("Asia/Shanghai").unwrap();
        // 重置日 5（上海时区）：账期起点是每月 4 日 16:00Z
        let now = ms("2027-03-20T04:00:00Z");
        let (dec, jan, feb, mar) = (
            ms("2026-12-04T16:00:00Z"),
            ms("2027-01-04T16:00:00Z"),
            ms("2027-02-04T16:00:00Z"),
            ms("2027-03-04T16:00:00Z"),
        );
        let plan =
            |created, archived, oldest| periods_to_archive(5, &tz, now, created, archived, oldest);
        // 全新：补到数据保留期能完整覆盖的最早账期
        assert_eq!(plan(0, None, dec), vec![(feb, mar), (jan, feb), (dec, jan)]);
        assert_eq!(plan(0, None, dec + 1), vec![(feb, mar), (jan, feb)]);
        // 已存档到 2 月初：只补上一个账期；全部存档后为空
        assert_eq!(plan(0, Some(feb), 0), vec![(feb, mar)]);
        assert!(plan(0, Some(mar), 0).is_empty());
        // 节点在 1 月中创建：创建之前的账期不补，创建所在的账期要补
        assert_eq!(plan(jan + 1000, None, 0), vec![(feb, mar), (jan, feb)]);
        // 账期刚结束、还没过存档延迟：先不存
        let just = mar + ARCHIVE_LAG_MS - 1;
        assert!(periods_to_archive(5, &tz, just, 0, Some(feb), 0).is_empty());
        assert_eq!(
            periods_to_archive(5, &tz, just + 1, 0, Some(feb), 0),
            vec![(feb, mar)]
        );
        // 没有上限地往回补不会发生
        assert_eq!(plan(0, None, 0).len(), BACKFILL_MAX);
    }

    #[test]
    fn archive_sums_each_period_once() {
        let db = Db::open_in_memory().unwrap();
        let tz = crate::period::parse_tz("Asia/Shanghai").unwrap();
        let id = db.add_node("t").unwrap().0.id;
        let mut nodes = db.list_nodes().unwrap();
        nodes[0].created_ms = 0;
        nodes[0].traffic_reset_day = 5;
        let now = ms("2027-03-20T04:00:00Z");
        let (feb, mar) = (ms("2027-02-04T16:00:00Z"), ms("2027-03-04T16:00:00Z"));
        db.write(|c| {
            for (ts, rx, tx) in [(feb, 10, 1), (feb + 900_000, 20, 2), (mar, 400, 40)] {
                c.execute(
                    "INSERT INTO metrics_15m (node_id, ts_ms, samples, net_rx_delta, net_tx_delta) \
                     VALUES (?1, ?2, 1, ?3, ?4)",
                    rusqlite::params![id, ts, rx, tx],
                )?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(archive(&db, &nodes, &tz, now, feb), 1);
        assert_eq!(archive(&db, &nodes, &tz, now, feb), 0, "重复执行不重复写");
        assert_eq!(
            db.traffic_periods(id, 12).unwrap(),
            vec![crate::db::PeriodRow {
                start_ms: feb,
                end_ms: mar,
                rx: 30,
                tx: 3
            }]
        );
    }

    #[test]
    fn modes() {
        assert_eq!(apply_mode(TrafficMode::Max, 3, 5), 5);
        assert_eq!(apply_mode(TrafficMode::Sum, 3, 5), 8);
        assert_eq!(apply_mode(TrafficMode::Rx, 3, 5), 3);
        assert_eq!(apply_mode(TrafficMode::Tx, 3, 5), 5);
    }
}
