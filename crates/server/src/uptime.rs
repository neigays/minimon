//! 在线率：由 15 分钟聚合桶的样本数推算最近 [`DAYS`] 天（全局时区的自然日）每天的在线比例。
//!
//! 不依赖上报间隔的配置值（agent 可以各自覆盖）：以节点相邻三天内样本最多的桶作为「整桶在线」
//! 的基准，桶的在线比例 = 样本数 / 基准；达到基准的 [`FULL_RATIO`] 即算整桶在线（容忍上报抖动）。
//! 因此不到半分钟的闪断看不出来。结果缓存在内存里，每 [`REFRESH_EVERY`] 轮 rollup 重算一次。

use crate::db::Db;
use crate::period::Tz;
use crate::state::AppState;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;

pub const DAYS: usize = 30;
const BUCKET_MS: i64 = 900_000;
const FULL_RATIO: f64 = 0.97;
/// 最近这段时间的桶可能还没聚合出来，不计入应在线时长。
const SETTLE_MS: i64 = 3 * 60_000;
/// rollup 每分钟一轮；在线率每 5 轮重算一次。
pub(crate) const REFRESH_EVERY: u32 = 5;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DayUptime {
    /// 全局时区的本地日期 `YYYY-MM-DD`。
    pub date: String,
    /// 当天在线百分比（0–100，两位小数）；节点当时还不存在或当天尚无可统计的时段为 None。
    pub pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Uptime {
    /// 整个窗口的在线百分比；没有可统计的时段为 None。
    pub pct: Option<f64>,
    /// 从早到晚共 [`DAYS`] 天，最后一天是今天。
    pub days: Vec<DayUptime>,
}

/// 一个自然日 `[start, end)`。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Day {
    date: String,
    start: i64,
    end: i64,
}

/// 以今天结尾的 [`DAYS`] 个本地自然日，从早到晚。
pub(crate) fn day_ranges(tz: &Tz, now_ms: i64) -> Vec<Day> {
    let Ok(ts) = jiff::Timestamp::from_millisecond(now_ms) else {
        return Vec::new();
    };
    let today = tz.to_datetime(ts).date();
    let mut out = Vec::with_capacity(DAYS);
    for back in (0..DAYS as i64).rev() {
        let Ok(d) = today.checked_sub(jiff::Span::new().days(back)) else {
            continue;
        };
        let Ok(next) = d.checked_add(jiff::Span::new().days(1)) else {
            continue;
        };
        let (Ok(s), Ok(e)) = (
            tz.to_timestamp(d.at(0, 0, 0, 0)),
            tz.to_timestamp(next.at(0, 0, 0, 0)),
        ) else {
            continue;
        };
        out.push(Day {
            date: d.to_string(),
            start: s.as_millisecond(),
            end: e.as_millisecond(),
        });
    }
    out
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// `buckets`：`(桶起点, 样本数)`，按时间升序；`from_ms`：从何时起应当在线（节点创建或首次上报）；
/// `cutoff_ms`：统计到何时为止。
pub(crate) fn compute(
    days: &[Day],
    buckets: &[(i64, i64)],
    from_ms: i64,
    cutoff_ms: i64,
) -> Uptime {
    let n = days.len();
    let day_of = |ts: i64| days.iter().position(|d| ts >= d.start && ts < d.end);
    let mut max = vec![0i64; n];
    for &(ts, samples) in buckets {
        if let Some(i) = day_of(ts) {
            max[i] = max[i].max(samples);
        }
    }
    let base = |i: usize| {
        let lo = i.saturating_sub(1);
        let hi = (i + 1).min(n.saturating_sub(1));
        max[lo..=hi].iter().copied().max().unwrap_or(0)
    };
    let mut online = vec![0f64; n];
    for &(ts, samples) in buckets {
        let Some(i) = day_of(ts) else { continue };
        // 只统计应在线时段内的桶，避免与分母不一致
        if ts + BUCKET_MS <= from_ms || ts >= cutoff_ms {
            continue;
        }
        let b = base(i);
        if b <= 0 || samples <= 0 {
            continue;
        }
        let frac = samples as f64 / b as f64;
        online[i] += BUCKET_MS as f64 * if frac >= FULL_RATIO { 1.0 } else { frac };
    }
    let (mut sum_on, mut sum_exp) = (0f64, 0f64);
    let out = days
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let expected = (d.end.min(cutoff_ms) - d.start.max(from_ms)).max(0) as f64;
            let pct = (expected > 0.0).then(|| {
                let on = online[i].min(expected);
                sum_on += on;
                sum_exp += expected;
                round2(on / expected * 100.0)
            });
            DayUptime {
                date: d.date.clone(),
                pct,
            }
        })
        .collect();
    Uptime {
        pct: (sum_exp > 0.0).then(|| round2(sum_on / sum_exp * 100.0)),
        days: out,
    }
}

/// 计算一个节点的在线率（阻塞）。
fn node_uptime(
    db: &Db,
    node_id: i64,
    created_ms: i64,
    days: &[Day],
    now_ms: i64,
) -> Option<Uptime> {
    let (first, last) = (days.first()?, days.last()?);
    let buckets = match db.bucket_samples_15m(node_id, first.start, last.end) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(node_id, error = %e, "读取在线率数据失败");
            return None;
        }
    };
    let cutoff = (now_ms - SETTLE_MS).div_euclid(BUCKET_MS) * BUCKET_MS;
    // 窗口内创建的节点：从首次有数据的桶之后算起（创建后到装好 agent 之间不算离线，
    // 首个桶通常不满，也不计入）。
    let from = if created_ms > first.start {
        buckets.first().map_or(cutoff, |b| b.0 + BUCKET_MS)
    } else {
        first.start
    };
    Some(compute(days, &buckets, from, cutoff))
}

impl AppState {
    /// 缓存中的在线率。
    pub fn uptime(&self, node_id: i64) -> Option<Arc<Uptime>> {
        self.uptime_cache()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&node_id)
            .cloned()
    }

    /// 重算全部节点的在线率；整体百分比有变化时通知 live 会话重新同步。
    pub async fn recompute_uptime(&self) {
        let nodes = self.nodes();
        let db = self.db.clone();
        let tz = self.timezone();
        let now = crate::db::now_ms();
        let computed = tokio::task::spawn_blocking(move || {
            let days = day_ranges(&tz, now);
            nodes
                .iter()
                .filter_map(|n| {
                    Some((
                        n.id,
                        Arc::new(node_uptime(&db, n.id, n.created_ms, &days, now)?),
                    ))
                })
                .collect::<HashMap<_, _>>()
        })
        .await;
        let computed = match computed {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(error = %e, "在线率计算任务异常");
                return;
            }
        };
        let changed = {
            let mut cache = self
                .uptime_cache()
                .write()
                .unwrap_or_else(|e| e.into_inner());
            // 只比较对外可见的整体百分比（缺失视同 None）：没有数据的节点不触发重新同步。
            let changed = computed
                .iter()
                .any(|(id, u)| cache.get(id).and_then(|old| old.pct) != u.pct);
            *cache = computed;
            changed
        };
        if changed {
            self.publish_resync();
        }
    }
}

/// `GET /api/nodes/{id}/uptime`：最近 30 天每天的在线率（访客可见，隐藏节点除外）。
pub async fn get(
    axum::extract::State(state): axum::extract::State<AppState>,
    viewer: crate::auth::Viewer,
    id: Result<axum::extract::Path<i64>, axum::extract::rejection::PathRejection>,
) -> Result<axum::Json<Uptime>, crate::error::ApiError> {
    use crate::error::ApiError;
    const MSG: &str = "节点不存在或未公开";
    crate::live::gate(&state, &viewer)?;
    let axum::extract::Path(id) = id.map_err(|_| ApiError::not_found(MSG))?;
    let admin = matches!(viewer, crate::auth::Viewer::Admin { .. });
    if !state
        .nodes()
        .iter()
        .any(|n| n.id == id && (admin || !n.hidden))
    {
        return Err(ApiError::not_found(MSG));
    }
    let u = state.uptime(id).map(|u| (*u).clone()).unwrap_or(Uptime {
        pct: None,
        days: Vec::new(),
    });
    Ok(axum::Json(u))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY_MS: i64 = 86_400_000;

    fn ms(s: &str) -> i64 {
        s.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    fn sh() -> Tz {
        crate::period::parse_tz("Asia/Shanghai").unwrap()
    }

    /// 两天：`[0, 1d)`、`[1d, 2d)`。
    fn two_days() -> Vec<Day> {
        (0..2)
            .map(|i| Day {
                date: format!("d{i}"),
                start: i * DAY_MS,
                end: (i + 1) * DAY_MS,
            })
            .collect()
    }

    fn full(range: std::ops::Range<i64>, samples: i64) -> Vec<(i64, i64)> {
        range.map(|i| (i * BUCKET_MS, samples)).collect()
    }

    #[test]
    fn day_ranges_are_local_days_ending_today() {
        let d = day_ranges(&sh(), ms("2026-12-04T03:00:00Z"));
        assert_eq!(d.len(), DAYS);
        let last = d.last().unwrap();
        assert_eq!(last.date, "2026-12-04");
        assert_eq!(last.start, ms("2026-12-03T16:00:00Z"));
        assert_eq!(last.end, ms("2026-12-04T16:00:00Z"));
        assert_eq!(d[0].date, "2026-11-05");
        assert!(d.windows(2).all(|w| w[0].end == w[1].start));
    }

    #[test]
    fn always_online_is_100_even_with_jitter() {
        let mut b = full(0..192, 300);
        b[5].1 = 295; // 抖动少几个样本
        b[9].1 = 301;
        let u = compute(&two_days(), &b, 0, 2 * DAY_MS);
        assert_eq!(u.pct, Some(100.0));
        assert_eq!(u.days[0].pct, Some(100.0));
    }

    #[test]
    fn missing_and_partial_buckets_reduce_uptime() {
        // 第一天：缺 24 个桶（6 小时），另有一个桶只有一半样本
        let mut b = full(0..192, 300);
        b[30].1 = 150;
        b.retain(|&(ts, _)| !(40 * BUCKET_MS..64 * BUCKET_MS).contains(&ts));
        let u = compute(&two_days(), &b, 0, 2 * DAY_MS);
        assert_eq!(u.days[0].pct, Some(round2((96.0 - 24.5) / 96.0 * 100.0)));
        assert_eq!(u.days[1].pct, Some(100.0));
        assert_eq!(u.pct, Some(round2((192.0 - 24.5) / 192.0 * 100.0)));
    }

    #[test]
    fn interval_does_not_matter_and_whole_day_offline_is_zero() {
        // 上报间隔 10 秒（每桶 90 个样本）；第二天整天离线
        let u = compute(&two_days(), &full(0..96, 90), 0, 2 * DAY_MS);
        assert_eq!(u.days[0].pct, Some(100.0));
        assert_eq!(u.days[1].pct, Some(0.0));
        assert_eq!(u.pct, Some(50.0));
    }

    #[test]
    fn before_creation_and_after_cutoff_are_not_counted() {
        // 第二天 06:00 才创建并上线，统计到第二天 12:00
        let from = DAY_MS + 24 * BUCKET_MS;
        let cutoff = DAY_MS + 48 * BUCKET_MS;
        let u = compute(&two_days(), &full(120..192, 300), from, cutoff);
        assert_eq!(u.days[0].pct, None);
        assert_eq!(u.days[1].pct, Some(100.0));
        assert_eq!(u.pct, Some(100.0));
        // 完全没有可统计时段
        let none = compute(&two_days(), &[], 2 * DAY_MS, 2 * DAY_MS);
        assert_eq!(none.pct, None);
        assert!(none.days.iter().all(|d| d.pct.is_none()));
    }

    #[test]
    fn node_uptime_reads_db_and_skips_time_before_first_report() {
        let db = Db::open_in_memory().unwrap();
        let id = db.add_node("t").unwrap().0.id;
        let now = ms("2026-12-04T04:10:00Z"); // 上海 12:10
        let days = day_ranges(&sh(), now);
        let today = days.last().unwrap().start;
        // 今天 01:45（本地）起有数据（首个桶不计），到 12:00 为止计 40 个桶，其中缺 4 个
        db.write(|c| {
            for i in 7..48 {
                if (20..24).contains(&i) {
                    continue;
                }
                c.execute(
                    "INSERT INTO metrics_15m (node_id, ts_ms, samples) VALUES (?1, ?2, 300)",
                    rusqlite::params![id, today + i * BUCKET_MS],
                )?;
            }
            Ok(())
        })
        .unwrap();
        // 节点今天 00:30 创建：从首个有数据的桶之后（02:00）算起
        let u = node_uptime(&db, id, today + 2 * BUCKET_MS, &days, now).unwrap();
        assert_eq!(u.days.len(), DAYS);
        assert!(u.days[..DAYS - 1].iter().all(|d| d.pct.is_none()));
        assert_eq!(u.days[DAYS - 1].pct, Some(90.0));
        assert_eq!(u.pct, Some(90.0));
        // 老节点（窗口之前创建）：整个窗口都应在线
        let old = node_uptime(&db, id, 0, &days, now).unwrap();
        assert_eq!(old.days[0].pct, Some(0.0));
        assert!(old.pct.unwrap() < 2.0);
    }
}
