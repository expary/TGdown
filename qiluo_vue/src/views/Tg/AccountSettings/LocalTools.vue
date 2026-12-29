<script setup lang="ts">
import {
  computed,
  onActivated,
  onBeforeUnmount,
  onDeactivated,
  onMounted,
  ref,
  shallowRef
} from 'vue'
import { ElAlert, ElButton, ElMessageBox, ElProgress, ElSkeleton, ElTag } from 'element-plus'
import {
  getLocalStatus,
  runToolAction,
  type LocalStatus,
  type LocalTool,
  type ToolAction
} from '@/api/tglocal'
import TgPage from '@/views/Tg/components/TgPage.vue'
import VaultDashSettings from './VaultDashSettings.vue'

const status = shallowRef<LocalStatus>()
const error = ref('')
const loading = ref(false)
const sending = ref(false)
const job = computed(() => status.value?.job)
const busy = computed(() => sending.value || job.value?.busy || !!error.value)
const names = { bot_api: 'Telegram Bot API', ffmpeg: 'FFmpeg' }
const states = { running: '运行中', stopped: '未启动', occupied: '端口不可用' }
const formatSize = (bytes: number) => (bytes / 1048576).toFixed(1) + ' MiB'
const osNames = new Map([
  ['windows', 'Windows'],
  ['linux', 'Linux'],
  ['macos', 'macOS']
])
const archNames = new Map([
  ['x86_64', 'x64'],
  ['aarch64', 'ARM64']
])
const platform = computed(() => {
  if (!status.value) return '正在检测服务器系统与组件…'
  const { os, arch } = status.value
  return '服务器 · ' + (osNames.get(os) || os) + ' / ' + (archNames.get(arch) || arch)
})
const tools = computed(() => {
  const data = status.value
  if (!data) return []
  return (['bot_api', 'ffmpeg'] as LocalTool[]).map((key) => {
    const item = data[key]
    const isBot = key === 'bot_api'
    const installed = !!item.version && (isBot || !!item.probe_version)
    const partial = !isBot && !installed && !!(item.version || item.probe_version)
    return {
      ...item,
      key,
      isBot,
      installed,
      partial,
      title: names[key],
      state: installed ? '已安装' : partial ? '组件不完整' : '未检测到',
      operation: installed ? '更新' : partial ? '补全组件' : '安装',
      source: item.managed ? 'TGdown 本地目录' : '系统 PATH'
    }
  })
})
const percent = computed(() => {
  const current = job.value
  if (!current?.total) return 0
  return Math.min(100, Math.floor((100 * current.received) / current.total))
})

let active = false
let generation = 0
let timer: number | undefined
function clearTimer() {
  window.clearTimeout(timer)
  timer = undefined
}
async function load() {
  if (!active || document.hidden || sending.value || loading.value) return
  const id = ++generation
  clearTimer()
  loading.value = true
  try {
    const { data } = await getLocalStatus()
    if (id !== generation) return
    if (!data?.bot_api || !data.ffmpeg) throw new Error('无法读取本地组件状态')
    status.value = data
    error.value = ''
    if (!document.hidden && (data.job?.busy || data.bot_state === 'running')) {
      timer = window.setTimeout(load, data.job?.busy ? 900 : 10000)
    }
  } catch (e: any) {
    if (id === generation)
      error.value = e?.response?.data?.message || e?.message || '检测失败，请重试'
  } finally {
    if (id === generation) loading.value = false
  }
}
async function confirmAction(action: ToolAction, title: string, message: string) {
  if (busy.value || !active) return
  clearTimer()
  generation++
  loading.value = false
  sending.value = true
  const id = generation
  try {
    const confirmed = await ElMessageBox.confirm(message, title, {
      type: 'warning',
      confirmButtonText: '确认' + title,
      cancelButtonText: '取消',
      closeOnClickModal: false
    }).then(
      () => true,
      () => false
    )
    if (!confirmed || id !== generation) return
    await runToolAction(action)
  } catch (e: any) {
    if (id === generation)
      error.value = e?.response?.data?.message || e?.message || '提交失败，请重新检测'
  } finally {
    if (id === generation) {
      sending.value = false
      if (!error.value) void load()
    }
  }
}
function install(tool: (typeof tools.value)[number]) {
  const pkg = tool.package
  if (!pkg || !tool.can_install) return
  const label = tool.title + (tool.isBot ? '' : ' 和 FFprobe') + ' ' + pkg.version
  const text =
    '从 GitHub 的 ' +
    pkg.provider +
    ' 下载 ' +
    label +
    '（' +
    formatSize(pkg.size) +
    '）。校验通过后优先使用 TGdown 本地版本，保留系统程序。'
  void confirmAction(tool.isBot ? 'install_bot_api' : 'install_ffmpeg', tool.operation, text)
}
function toggleBot() {
  if (!status.value) return
  if (status.value.bot_state === 'running') {
    void confirmAction(
      'stop_bot_api',
      '停止',
      '只停止本应用启动的 Bot API。使用此地址的任务将无法继续发送，请先暂停相关任务。'
    )
  } else {
    void confirmAction(
      'start_bot_api',
      '启动',
      '使用「应用设置」中的 Telegram 凭据启动本地服务，仅监听 ' +
        status.value.bot_url +
        '。任务模板的发送地址保持不变。'
    )
  }
}
function visibility() {
  if (document.hidden) clearTimer()
  else void load()
}
function activate() {
  if (active) return
  active = true
  document.addEventListener('visibilitychange', visibility)
  void load()
}
function deactivate() {
  active = false
  generation++
  loading.value = sending.value = false
  clearTimer()
  document.removeEventListener('visibilitychange', visibility)
}
onMounted(activate)
onActivated(activate)
onDeactivated(deactivate)
onBeforeUnmount(deactivate)
</script>

<template>
  <TgPage title="本地设置" :description="platform" icon="vi-ep:setting">
    <template #actions>
      <ElButton :loading="loading && !job?.busy" :disabled="sending" @click="load"
        >重新检测</ElButton
      >
    </template>
    <ElAlert v-if="error" type="error" :closable="false" :title="error" show-icon />
    <VaultDashSettings />
    <ElSkeleton v-if="!status && !error" :rows="5" animated />
    <div v-if="status" class="tools">
      <section v-for="tool in tools" :key="tool.key" class="tool" :aria-label="tool.title">
        <header>
          <h2>{{ tool.title }}</h2>
          <ElTag :type="tool.installed ? 'success' : tool.partial ? 'warning' : 'info'">{{
            tool.state
          }}</ElTag>
        </header>
        <p>{{
          tool.isBot ? '在本机提供机器人发送接口。' : '用于视频处理、封面截取和媒体信息读取。'
        }}</p>
        <dl>
          <div
            ><dt>{{ tool.title }} 版本</dt><dd>{{ tool.version || '—' }}</dd></div
          >
          <div v-if="!tool.isBot"
            ><dt>FFprobe 版本</dt><dd>{{ tool.probe_version || '—' }}</dd></div
          >
          <div v-if="tool.isBot"
            ><dt>本地服务</dt
            ><dd
              ><ElTag
                :type="
                  status.bot_state === 'running'
                    ? 'success'
                    : status.bot_state === 'occupied'
                      ? 'warning'
                      : 'info'
                "
                effect="plain"
                >{{ states[status.bot_state] }}</ElTag
              ></dd
            ></div
          >
          <div
            ><dt>程序来源</dt><dd>{{ tool.installed || tool.partial ? tool.source : '—' }}</dd></div
          >
          <div v-if="tool.isBot"
            ><dt>本机地址</dt
            ><dd
              ><code>{{ status.bot_url }}</code></dd
            ></div
          >
          <div v-if="tool.package && tool.can_install"
            ><dt>可安装版本</dt
            ><dd>{{ tool.package.version }} · {{ formatSize(tool.package.size) }}</dd></div
          >
        </dl>
        <p v-if="tool.isBot && status.bot_state === 'occupied'" class="warning"
          >本机端口已占用或不可用。其他服务不会被停止。</p
        >
        <p v-else-if="tool.isBot">启动后可将本机地址填入任务模板。TGdown 重启后需手动启动。</p>
        <p v-else>安装或更新时会同时校验 FFmpeg 和 FFprobe，成功后供新启动的媒体处理使用。</p>
        <p v-if="!tool.package && !tool.installed" class="warning"
          >此平台暂无自动安装包。请将组件安装到服务器 PATH，再重新检测。</p
        >
        <p v-if="tool.package?.compat_x64 && tool.can_install" class="warning"
          >此版本使用 Windows x64 仿真，安装时将验证兼容性。</p
        >
        <div class="actions">
          <ElButton
            v-if="tool.isBot && (tool.installed || status.bot_state === 'running')"
            :type="status.bot_state === 'running' ? 'danger' : 'primary'"
            :plain="status.bot_state === 'running'"
            :disabled="busy || status.bot_state === 'occupied'"
            @click="toggleBot"
          >
            {{ status.bot_state === 'running' ? '停止' : '启动' }}
          </ElButton>
          <ElButton
            v-if="tool.package && tool.can_install"
            :type="tool.isBot && tool.installed ? 'default' : 'primary'"
            :disabled="busy || (tool.isBot && status.bot_state === 'running')"
            @click="install(tool)"
            >{{ tool.operation }}</ElButton
          >
          <span v-else-if="tool.installed" class="ready">当前版本可用</span>
        </div>
      </section>
    </div>
    <section v-if="job" class="task" aria-live="polite">
      <header
        ><h2>{{ names[job.tool] }} · 操作记录</h2
        ><ElTag :type="job.error ? 'danger' : job.busy ? 'primary' : 'success'">{{
          job.error ? '失败' : job.busy ? '进行中' : '完成'
        }}</ElTag></header
      >
      <template v-if="job.total">
        <ElProgress
          :percentage="percent"
          :status="job.error ? 'exception' : job.busy ? undefined : 'success'"
        />
        <small>{{ formatSize(job.received) }} / {{ formatSize(job.total) }}</small>
      </template>
      <ul
        ><li v-for="(line, index) in job.log" :key="index">{{ line }}</li></ul
      >
      <ElAlert v-if="job.error" :title="job.error" type="error" :closable="false" show-icon />
    </section>
  </TgPage>
</template>

<style scoped lang="less">
.tools {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 400px), 1fr));
  gap: 20px;
}
.tool,
.task {
  display: flex;
  flex-direction: column;
  min-width: 0;
  gap: 14px;
  padding: 22px;
  border: 1px solid var(--el-border-color-lighter);
  border-radius: 12px;
  overflow-wrap: anywhere;
}
.task,
.el-alert + .tools {
  margin-top: 20px;
}
header,
dl > div,
.actions {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
header {
  flex-wrap: wrap;
}
h2 {
  font-size: 16px;
  font-weight: 600;
  line-height: 24px;
}
h2,
p,
dl,
dd,
ul {
  margin: 0;
}
p,
dt,
small,
ul,
.ready {
  color: var(--el-text-color-regular);
  font-size: 13px;
  line-height: 1.65;
}
ul {
  padding-left: 18px;
}
dl > div {
  min-height: 44px;
  border-bottom: 1px solid var(--el-border-color-lighter);
}
dt {
  flex-shrink: 0;
}
dd {
  text-align: right;
  font-size: 14px;
}
code {
  user-select: all;
  font-size: 13px;
}
.warning {
  color: var(--el-color-warning);
}
.actions {
  margin-top: auto;
  justify-content: flex-start;
  min-height: 32px;
  .el-button + .el-button {
    margin-left: 0;
  }
}
@media (max-width: 600px) {
  .tool,
  .task {
    padding: 14px;
  }
  .tools {
    gap: 12px;
  }
  dl > div {
    flex-wrap: wrap;
    padding: 8px 0;
    gap: 4px;
  }
}
</style>
