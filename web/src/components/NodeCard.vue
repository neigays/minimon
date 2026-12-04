<script setup lang="ts">
import { computed } from 'vue'
import { useAuth } from '../auth'
import { formatRate, formatShort, formatUptime } from '../format'
import type { PublicNode } from '../live'
import { expireLevel, expireText, formatDecBytes, quotaPct, trafficBar } from '../traffic'
import { level, offlineFor, statusOf, uptimeLevel, uptimeText, usagePct } from '../status'
import Meter from './Meter.vue'
import ProbeRow from './ProbeRow.vue'
import StatusPill from './StatusPill.vue'
import TagList from './TagList.vue'
import Flag from './Flag.vue'
import { cardMode } from '../cardMode'

const { user } = useAuth()
const props = defineProps<{ node: PublicNode; connected: boolean; now: number }>()

const status = computed(() => statusOf(props.node, props.connected))
const off = computed(() => status.value === 'offline')
const mode = computed(() => cardMode(props.node, props.connected))
const r = computed(() => props.node.latest)
const sub = computed(() => {
  const n = props.node
  return [n.os, n.arch, n.cpu_cores ? `${n.cpu_cores} 核` : null].filter(Boolean).join(' · ') || '—'
})
const memTotal = computed(() => props.node.mem_total)
const diskTotal = computed(() => r.value?.disk_total || props.node.disk_total)
const tr = computed(() => (user.value ? (props.node.traffic ?? null) : null))
const days = computed(() => (user.value ? (props.node.expire_days ?? null) : null))
const offlineText = computed(() => {
  if (!props.connected) return '与服务器的连接已中断'
  const seen = props.node.last_seen_ms
  return seen ? `已离线 ${offlineFor(seen, props.now)}` : '已离线'
})
</script>

<template>
  <RouterLink class="card" :class="{ 'is-off': off }" :to="`/node/${node.id}`">
    <div class="card-head">
      <Flag v-if="node.region" :code="node.region" :size="13" />
      <span class="name">{{ node.name }}</span>
      <StatusPill class="pill" :status="status" />
    </div>
    <TagList v-if="node.tags?.length" class="card-tags" :tags="node.tags" />
    <div v-if="mode === 'never'" class="never">尚未连接 · 安装 agent 后显示数据</div>
    <div v-else class="sub">{{ sub }}</div>
    <template v-if="mode !== 'never' && r">
      <Meter label="CPU" :pct="r.cpu" :value="r.cpu.toFixed(0) + '%'" />
      <Meter label="内存" :pct="usagePct(r.mem_used, memTotal)" :value="memTotal ? `${formatShort(r.mem_used)} / ${formatShort(memTotal)}` : formatShort(r.mem_used)" />
      <Meter label="磁盘" :pct="usagePct(r.disk_used, diskTotal)" :value="diskTotal ? `${formatShort(r.disk_used)} / ${formatShort(diskTotal)}` : formatShort(r.disk_used)" />
      <ProbeRow v-if="mode === 'live' && node.probes?.length" :probes="node.probes" />
      <div v-if="tr || days !== null" class="adm">
        <template v-if="tr">
          <span class="tl">本月 <b class="num">{{ formatDecBytes(tr.used) }}</b><template v-if="tr.quota"> / {{ formatDecBytes(tr.quota) }}</template></span>
          <template v-if="tr.quota"><span class="tbar" role="meter" aria-label="本月流量" :aria-valuenow="Math.round(quotaPct(tr.used, tr.quota))" aria-valuemin="0" aria-valuemax="100"><i :class="level(quotaPct(tr.used, tr.quota))" :style="{ width: trafficBar(tr.used, tr.quota).width }"></i></span><span class="tpct num">{{ trafficBar(tr.used, tr.quota).label }}</span></template>
        </template>
        <span v-if="days !== null" class="exp" :class="expireLevel(days)">{{ expireText(days) }}</span>
      </div>
      <div v-if="off" class="foot">
        <span class="one">{{ offlineText }} · 显示{{ connected ? '离线' : '断线' }}前数据</span>
      </div>
      <div v-else class="foot">
        <span>↓ <b class="num">{{ formatRate(r.net_rx_rate) }}</b></span>
        <span>↑ <b class="num">{{ formatRate(r.net_tx_rate) }}</b></span>
        <span>负载 <b class="num">{{ r.load1.toFixed(2) }}</b></span>
        <span title="系统已运行时间">运行 <b>{{ formatUptime(r.uptime_secs) }}</b></span>
        <span v-if="node.uptime_30d != null" title="最近 30 天在线率">在线率 <b class="num" :class="'up-' + uptimeLevel(node.uptime_30d)">{{ uptimeText(node.uptime_30d) }}</b></span>
      </div>
    </template>
    <div v-else-if="mode === 'waiting'" class="foot">
      <span>已连接，等待首次上报…</span>
    </div>
    <div v-else-if="mode === 'stale'" class="foot">
      <span>{{ offlineText }}</span>
    </div>
  </RouterLink>
</template>

<style scoped>
.card { background: var(--surface); border: 1px solid var(--line); box-shadow: var(--shadow); border-radius: var(--r); padding: 16px 16px 14px; display: grid; gap: 10px; align-content: start; text-decoration: none; cursor: pointer; transition: border-color 0.2s; min-width: 0; }
.card:hover { border-color: var(--line-strong); }
.card-head { display: flex; align-items: center; gap: 8px; min-width: 0; }
.card-tags { margin-top: -2px; }
.name { font-size: 15px; font-weight: 650; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
.pill { margin-left: auto; }
.sub { color: var(--muted); font-size: 12px; margin-top: -6px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.never { font-size: 12px; color: var(--muted); }
.foot { display: flex; flex-wrap: wrap; gap: 4px 14px; font-size: 12px; color: var(--muted); border-top: 1px solid var(--line); padding-top: 9px; }
.foot b { color: var(--fg-2); font-weight: 500; }
.foot b.up-warn { color: var(--warn); }
.foot b.up-bad { color: var(--bad); }
.foot .one { min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.adm { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 10px; font-size: 12px; color: var(--muted); }
.adm .tl, .exp { white-space: nowrap; }
.adm .tl b { color: var(--fg-2); font-weight: 500; }
.tbar { flex: 1; min-width: 48px; height: 6px; background: var(--surface-2); border: 1px solid var(--line); border-radius: 3px; overflow: hidden; }
.tbar i { display: block; height: 100%; background: var(--ok); border-radius: 3px; }
.tpct { font-size: 12px; color: var(--fg-2); min-width: 32px; text-align: right; }
.tbar i.hi { background: var(--warn); }
.tbar i.crit { background: var(--bad); }
.exp { margin-left: auto; }
.exp.hi { color: var(--warn); font-weight: 600; }
.exp.crit { color: var(--bad); font-weight: 600; }
.card.is-off { opacity: 0.62; }
.card.is-off :deep(.bar i) { background: var(--line-strong); }
</style>
