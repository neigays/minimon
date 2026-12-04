import type { PublicNode } from './live'

export type Status = 'online' | 'busy' | 'offline'

export function usagePct(used: number, total: number | null | undefined): number {
  if (!total || total <= 0) return 0
  return Math.max(0, Math.min(100, (used / total) * 100))
}

export function level(p: number): '' | 'hi' | 'crit' {
  return p >= 90 ? 'crit' : p >= 75 ? 'hi' : ''
}

/** 与 server 断线时无法确认节点状态，一律按离线样式显示（沿用 M1 isLive 语义）。 */
export function statusOf(n: PublicNode, connected: boolean): Status {
  if (!connected || !n.online) return 'offline'
  const r = n.latest
  if (r) {
    const worst = Math.max(r.cpu, usagePct(r.mem_used, n.mem_total), usagePct(r.disk_used, r.disk_total))
    if (worst >= 90) return 'busy'
  }
  return 'online'
}

export function offlineFor(lastSeenMs: number, nowMs: number): string {
  const mins = Math.floor(Math.max(0, nowMs - lastSeenMs) / 60000)
  if (mins < 1) return '不到 1 分钟'
  if (mins < 60) return `${mins} 分钟`
  const hours = Math.floor(mins / 60)
  if (hours < 24) return `${hours} 小时`
  return `${Math.floor(hours / 24)} 天`
}

/** 时钟偏差文案：`secs` 为 agent − server（秒），负数表示 agent 慢。只取最大的两级单位。 */
export function skewText(secs: number): string {
  const a = Math.abs(Math.trunc(secs))
  const units: [number, string][] = [[86400, '天'], [3600, '小时'], [60, '分'], [1, '秒']]
  const parts: string[] = []
  let rest = a
  for (const [size, name] of units) {
    const n = Math.floor(rest / size)
    rest -= n * size
    if (n > 0 || (parts.length === 0 && size === 1)) parts.push(`${n} ${name}`)
    else if (parts.length > 0) break
    if (parts.length === 2) break
  }
  return `时钟${secs < 0 ? '慢' : '快'} ${parts.join(' ')}`
}

/** 在线率文本：四舍五入到两位小数后为 100 才显示「100%」，否则保留两位小数（去掉末尾的 0）。 */
export function uptimeText(pct: number): string {
  const v = Math.max(0, Math.min(100, pct))
  const r = Math.round(v * 100) / 100
  return `${r}%`
}

/** 在线率分级：≥99.5 正常，≥95 提醒，其余为差；无数据为 none。 */
export function uptimeLevel(pct: number | null | undefined): 'ok' | 'warn' | 'bad' | 'none' {
  if (pct === null || pct === undefined) return 'none'
  if (pct >= 99.5) return 'ok'
  return pct >= 95 ? 'warn' : 'bad'
}
