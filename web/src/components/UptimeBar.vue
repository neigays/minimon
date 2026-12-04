<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { api } from '../api'
import { uptimeLevel, uptimeText } from '../status'

const props = defineProps<{ nodeId: string }>()
type Day = { date: string; pct: number | null }
const data = ref<{ pct: number | null; days: Day[] } | null>(null)
let seq = 0

watch(
  () => props.nodeId,
  async (id) => {
    const mine = ++seq
    data.value = null
    try {
      const r = await api<{ pct: number | null; days: Day[] }>('GET', `/api/nodes/${id}/uptime`)
      if (mine === seq) data.value = r
    } catch {
      // 辅助信息：失败时不显示
    }
  },
  { immediate: true },
)

const cells = computed(() =>
  (data.value?.days ?? []).map((d) => {
    const [, m, day] = d.date.split('-').map(Number)
    const label = `${m}月${day}日`
    return { key: d.date, level: uptimeLevel(d.pct), title: d.pct === null ? `${label}：无数据` : `${label}：在线 ${uptimeText(d.pct)}` }
  }),
)
</script>

<template>
  <section v-if="data && data.days.length && data.pct !== null" class="up" aria-label="最近 30 天在线率">
    <div class="up-head">
      <span class="muted">最近 30 天在线率</span>
      <b :class="uptimeLevel(data.pct)">{{ uptimeText(data.pct) }}</b>
    </div>
    <ol class="cells">
      <li v-for="c in cells" :key="c.key" :class="c.level" :title="c.title"><span class="sr">{{ c.title }}</span></li>
    </ol>
    <div class="legend muted"><span>30 天前</span><span>今天</span></div>
  </section>
</template>

<style scoped>
.up { margin-bottom: 14px; background: var(--surface); border: 1px solid var(--line); box-shadow: var(--shadow); border-radius: var(--r); padding: 12px 16px; }
.up-head { display: flex; align-items: baseline; justify-content: space-between; gap: 12px; margin-bottom: 8px; font-size: 13px; }
.up-head b { font-variant-numeric: tabular-nums; font-size: 15px; }
.up-head b.ok { color: var(--ok); }
.up-head b.warn { color: var(--warn); }
.up-head b.bad { color: var(--bad); }
.cells { list-style: none; margin: 0; padding: 0; display: flex; gap: 2px; height: 26px; }
.cells li { flex: 1; min-width: 0; border-radius: 2px; background: var(--surface-2); border: 1px solid var(--line); box-sizing: border-box; }
.cells li.ok { background: var(--ok); border-color: transparent; }
.cells li.warn { background: var(--warn); border-color: transparent; }
.cells li.bad { background: var(--bad); border-color: transparent; }
.sr { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
.legend { display: flex; justify-content: space-between; font-size: 11px; margin-top: 4px; }
</style>
