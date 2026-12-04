<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import { api, ApiError } from '../api'

// 其它通知渠道：通用 Webhook、Telegram、Bark。密钥只进不出，已配置时只显示主机名或末 4 位。
type View = {
  webhook_set: boolean
  webhook_host: string | null
  telegram_set: boolean
  telegram_token_tail: string | null
  telegram_chat: string | null
  bark_set: boolean
  bark_host: string | null
  bark_key_tail: string | null
}
type Kind = 'webhook' | 'telegram' | 'bark'
const emit = defineEmits<{ tested: [] }>()

const view = ref<View | null>(null)
const loadErr = ref('')
const busy = ref(false)
const testing = ref<Kind | null>(null)
const form = reactive({ webhook_url: '', telegram_token: '', telegram_chat: '', bark_url: '' })
const msg = reactive<Record<Kind, { ok: string; err: string }>>({
  webhook: { ok: '', err: '' },
  telegram: { ok: '', err: '' },
  bark: { ok: '', err: '' },
})
const LABEL: Record<Kind, string> = { webhook: 'Webhook', telegram: 'Telegram', bark: 'Bark' }

onMounted(async () => {
  try {
    view.value = await api<View>('GET', '/api/admin/notify-channels')
  } catch (e) {
    loadErr.value = e instanceof ApiError ? e.message : '读取通知渠道失败'
  }
})

function reset(k: Kind) {
  msg[k].ok = ''
  msg[k].err = ''
}

/** 保存一个渠道：只提交填了内容的字段；`clear` 为清除该渠道的全部字段。 */
async function save(k: Kind, clear: boolean) {
  reset(k)
  const fields: (keyof typeof form)[] = k === 'webhook' ? ['webhook_url'] : k === 'bark' ? ['bark_url'] : ['telegram_token', 'telegram_chat']
  const body: Record<string, string> = {}
  for (const f of fields) {
    const v = form[f].trim()
    if (clear) body[f] = ''
    else if (v) body[f] = v
  }
  if (!clear && Object.keys(body).length === 0) return void (msg[k].err = '请先填写再保存')
  if (!clear && k === 'telegram') {
    // 保存后两项都要有值：本次填的，或之前已保存的
    const hasToken = Boolean(body.telegram_token || view.value?.telegram_token_tail)
    const hasChat = Boolean(body.telegram_chat || view.value?.telegram_chat)
    if (!hasToken || !hasChat) return void (msg[k].err = 'Bot Token 和 Chat ID 都要填写')
  }
  if (busy.value) return
  busy.value = true
  try {
    view.value = await api<View>('PUT', '/api/admin/notify-channels', body)
    for (const f of fields) form[f] = ''
    msg[k].ok = clear ? `已清除 ${LABEL[k]}` : '已保存'
  } catch (e) {
    msg[k].err = e instanceof ApiError ? e.message : '保存失败，请重试'
  } finally {
    busy.value = false
  }
}

async function test(k: Kind) {
  if (testing.value) return
  reset(k)
  testing.value = k
  try {
    await api('POST', '/api/admin/alert-settings/test', { channel: k })
    msg[k].ok = `测试消息已通过 ${LABEL[k]} 发送，请查收`
  } catch (e) {
    msg[k].err = e instanceof ApiError ? e.message : '发送失败，请重试'
  } finally {
    testing.value = null
    emit('tested')
  }
}
</script>

<template>
  <div class="box">
    <p class="muted small lead">以下渠道可与 Server酱³ 同时启用：一条告警会发到所有已配置的渠道，任一渠道失败会在告警历史里记为发送失败。已配置时留空保存不会修改；密钥不会回显。</p>
    <div v-if="loadErr" class="err" role="alert">{{ loadErr }}</div>

    <form class="ch" novalidate @submit.prevent="save('webhook', false)">
      <div class="field">
        <label for="nc-wh">通用 Webhook 地址</label>
        <input id="nc-wh" v-model="form.webhook_url" type="password" :placeholder="view?.webhook_set ? `已配置：${view.webhook_host ?? ''}` : 'https://…'" autocomplete="off" spellcheck="false" />
      </div>
      <div class="acts">
        <button class="btn" type="submit" :disabled="busy">保存</button>
        <button class="btn ghost" type="button" :disabled="busy || !view?.webhook_set" @click="save('webhook', true)">清除</button>
        <button class="btn ghost" type="button" :disabled="testing !== null || !view?.webhook_set" @click="test('webhook')">{{ testing === 'webhook' ? '发送中…' : '发送测试' }}</button>
      </div>
    </form>
    <p class="muted small">向该地址 POST 一段 JSON（含 title、body、tags），同时带有企业微信、钉钉、飞书群机器人的文本消息字段，可直接填机器人地址。钉钉机器人不支持加签，安全设置请选「IP 地址（段）」。</p>
    <div v-if="msg.webhook.err" class="err" role="alert">{{ msg.webhook.err }}</div>
    <div v-if="msg.webhook.ok" class="ok" role="status">{{ msg.webhook.ok }}</div>

    <form class="ch" novalidate @submit.prevent="save('telegram', false)">
      <div class="field">
        <label for="nc-tgt">Telegram Bot Token</label>
        <input id="nc-tgt" v-model="form.telegram_token" type="password" :placeholder="view?.telegram_token_tail ? `••••${view.telegram_token_tail}` : '123456:ABC…'" autocomplete="off" spellcheck="false" />
      </div>
      <div class="field narrow">
        <label for="nc-tgc">Chat ID</label>
        <input id="nc-tgc" v-model="form.telegram_chat" :placeholder="view?.telegram_chat ?? '如 123456789'" autocomplete="off" spellcheck="false" />
      </div>
      <div class="acts">
        <button class="btn" type="submit" :disabled="busy">保存</button>
        <button class="btn ghost" type="button" :disabled="busy || !(view?.telegram_token_tail || view?.telegram_chat)" @click="save('telegram', true)">清除</button>
        <button class="btn ghost" type="button" :disabled="testing !== null || !view?.telegram_set" @click="test('telegram')">{{ testing === 'telegram' ? '发送中…' : '发送测试' }}</button>
      </div>
    </form>
    <p class="muted small">Token 向 @BotFather 申请；Chat ID 是你与机器人对话的数字 ID（群组为负数），或 @频道名。server 所在网络需要能访问 api.telegram.org。</p>
    <div v-if="msg.telegram.err" class="err" role="alert">{{ msg.telegram.err }}</div>
    <div v-if="msg.telegram.ok" class="ok" role="status">{{ msg.telegram.ok }}</div>

    <form class="ch" novalidate @submit.prevent="save('bark', false)">
      <div class="field">
        <label for="nc-bark">Bark 地址</label>
        <input id="nc-bark" v-model="form.bark_url" type="password" :placeholder="view?.bark_set ? `已配置：${view.bark_host ?? ''}/••••${view.bark_key_tail ?? ''}` : 'https://api.day.app/你的Key'" autocomplete="off" spellcheck="false" />
      </div>
      <div class="acts">
        <button class="btn" type="submit" :disabled="busy">保存</button>
        <button class="btn ghost" type="button" :disabled="busy || !view?.bark_set" @click="save('bark', true)">清除</button>
        <button class="btn ghost" type="button" :disabled="testing !== null || !view?.bark_set" @click="test('bark')">{{ testing === 'bark' ? '发送中…' : '发送测试' }}</button>
      </div>
    </form>
    <p class="muted small">直接粘贴 Bark App 里复制的地址即可（只会保留到 Key），自建服务器同样支持。</p>
    <div v-if="msg.bark.err" class="err" role="alert">{{ msg.bark.err }}</div>
    <div v-if="msg.bark.ok" class="ok" role="status">{{ msg.bark.ok }}</div>
  </div>
</template>

<style scoped>
.box { background: var(--surface); border: 1px solid var(--line); box-shadow: var(--shadow); border-radius: var(--r); padding: 12px 16px; display: grid; gap: 8px; margin-top: 12px; }
.lead { margin: 0 0 4px; }
.ch { display: flex; flex-wrap: wrap; gap: 8px; align-items: flex-end; margin-top: 6px; }
.ch .field { flex: 1 1 260px; min-width: 0; }
.ch .field.narrow { flex: 0 1 180px; }
.acts { display: flex; flex-wrap: wrap; gap: 8px; }
.small { font-size: 12px; margin: 0; }
.ok { color: var(--ok); font-size: 13px; }
</style>
