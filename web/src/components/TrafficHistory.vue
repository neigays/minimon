<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { api } from '../api'
import { formatDecBytes, MODE_LABELS, periodBars, type TrafficMode, type TrafficPeriod } from '../traffic'

// 仅管理员使用：流量不对访客开放，接口也只对管理员返回。
const props = defineProps<{ nodeId: string }>()
const data = ref<{ mode: TrafficMode; quota: number | null; periods: TrafficPeriod[] } | null>(null)
let seq = 0

watch(
  () => props.nodeId,
  async (id) => {
    const mine = ++seq
    data.value = null
    try {
      const r = await api<{ mode: TrafficMode; quota: number | null; periods: TrafficPeriod[] }>('GET', `/api/admin/nodes/${id}/traffic/periods`)
      if (mine === seq) data.value = r
    } catch {
      // 辅助信息：失败时不显示，不打扰主图表
    }
  },
  { immediate: true },
)

const view = computed(() => (data.value && data.value.periods.length ? periodBars(data.value.periods, data.value.quota) : null))
</script>

<template>
  <section v-if="view && data" class="th" aria-label="流量账期历史">
    <div class="th-head">
      <h2 class="sec-title">各账期流量</h2>
      <span class="muted">{{ MODE_LABELS[data.mode] }}<template v-if="data.quota"> · 额度 {{ formatDecBytes(data.quota) }}</template> · 仅管理员可见</span>
    </div>
    <ol class="bars">
      <li v-for="b in view.bars" :key="b.key" :title="b.title">
        <span class="val">{{ b.value }}</span>
        <span class="track">
          <span v-if="view.quotaAt !== null" class="quota" :style="{ bottom: `${view.quotaAt}%` }" aria-hidden="true"></span>
          <span class="bar" :class="{ over: b.over, cur: b.current }" :style="{ height: `${b.height}%` }"></span>
        </span>
        <span class="lab">{{ b.label }}<span v-if="b.current" class="now">本期</span></span>
      </li>
    </ol>
  </section>
</template>

<style scoped>
.th { margin-top: 16px; background: var(--surface); border: 1px solid var(--line); box-shadow: var(--shadow); border-radius: var(--r); padding: 14px 16px; }
.th-head { display: flex; flex-wrap: wrap; align-items: baseline; gap: 4px 12px; margin-bottom: 10px; }
.th-head .sec-title { margin: 0; }
.th-head .muted { font-size: 12px; }
.bars { list-style: none; margin: 0; padding: 0; display: flex; gap: 8px; align-items: stretch; overflow-x: auto; }
.bars li { flex: 1 0 44px; max-width: 72px; display: grid; grid-template-rows: auto 120px auto; gap: 4px; text-align: center; min-width: 0; }
.val { font-size: 11px; color: var(--muted); font-variant-numeric: tabular-nums; white-space: nowrap; }
.track { position: relative; display: flex; align-items: flex-end; justify-content: center; border-bottom: 1px solid var(--line); }
.bar { width: 60%; min-width: 14px; background: var(--accent); border-radius: 4px 4px 0 0; }
.bar.cur { opacity: 0.55; }
.bar.over { background: var(--bad); }
.quota { position: absolute; left: 0; right: 0; border-top: 1px dashed var(--warn); }
.lab { font-size: 11px; color: var(--muted); display: grid; align-content: start; line-height: 1.3; min-height: 2.6em; font-variant-numeric: tabular-nums; }
.now { color: var(--fg); }
</style>
