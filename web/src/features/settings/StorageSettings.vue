<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, useId } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { FolderOpen, GitBranch, RefreshCw } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { canChooseWorkspace as inDesktop, openWorkspacePath } from "../../desktop"
import { useSettingsText } from "../../i18n/settings-general"
import { readAck } from "../../rpc/read"
import { formatBytes, readStorageUsage, STORAGE_PARTS, type StoragePart, type StorageSession, type StorageUsage, type StorageWorktree } from "../../rpc/storage"
import { useConnectionStore } from "../../stores/connection"
import { useGitStore } from "../../stores/git"
import { useSessionsStore, workspaceName } from "../../stores/sessions"
import { useToastStore } from "../../stores/toast"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { messageFrom, reloadSettingsOnReconnect } from "./context"

/**
 * What Lacus keeps on this computer and the cleanup of what it no longer
 * needs, as Claude Code's Storage settings: the data folder by part, the
 * worktrees the workspace created, the folders of chats without one and the
 * largest sessions (docs/design/web-workspace.md §4.25).
 */
type Bilingual = readonly [string, string]
type WorktreeView = StorageWorktree & { name: string; repositoryName?: string; running: boolean; activity: number }

const DAY = 86_400_000
const CLEANUP_DAYS = [7, 30, 60, 90] as const
const PART_TEXT: Record<StoragePart, { name: Bilingual; note: Bilingual }> = {
  history: { name: ["Conversation history", "对话记录"], note: ["Every session's messages, tool results and checkpoints.", "所有会话的消息、工具结果和检查点。"] },
  files: { name: ["Session files", "会话文件"], note: ["Pasted images, attachments and the copies kept for undoing edits.", "粘贴的图片、附件，以及为撤销编辑保存的副本。"] },
  output: { name: ["Command output", "命令输出"], note: ["The full output of long commands, kept for the model to read in pages.", "长命令的完整输出，留给模型分页读取。"] },
  worktrees: { name: ["Worktrees", "工作树"], note: ["The worktrees Lacus created for new branches.", "Lacus 为新分支创建的工作树。"] },
  scratch: { name: ["Folders of chats without a folder", "无文件夹会话的目录"], note: ["Where chats started without a folder keep their files.", "不选文件夹开始的会话存放文件的地方。"] },
  logs: { name: ["Logs", "日志"], note: ["The background service's log and recorded model requests.", "后台服务的日志和录制的模型请求。"] },
  program: { name: ["Service program", "服务程序"], note: ["An older copy of the program the background service runs; the next start replaces it.", "后台服务所用程序的旧副本，下次启动时会替换。"] },
  other: { name: ["Other", "其他"], note: ["Memory, plugins, settings and the like.", "记忆、插件、设置等。"] },
}

const s = useSettingsText()
const { locale } = useI18n()
const connection = useConnectionStore()
const git = useGitStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const id = useId()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const cleanup = ref<HTMLDialogElement>()
const usage = ref<StorageUsage>()
const busy = ref(false)
const working = ref(false)
const error = ref("")
const now = ref(Date.now())
const cleanupDays = ref<number>(30)
const cleanupUncommitted = ref(false)
type WorktreeFilter = "all" | "inactive" | "dirty"
type WorktreeSort = "size" | "activity"
const worktreeFilter = ref<WorktreeFilter>("all")
const worktreeSort = ref<WorktreeSort>("size")
let loadSeq = 0
let unmounted = false
const supported = computed(() => connection.supports("storage.usage"))
const text = (value: Bilingual) => s(value[0], value[1])

async function load(): Promise<void> {
  if (busy.value || working.value || !supported.value) return
  const seq = ++loadSeq
  busy.value = true
  error.value = ""
  try {
    const found = await connection.client.call("storage.usage", {}, readStorageUsage, 60_000)
    if (seq !== loadSeq || unmounted) return
    usage.value = found
    now.value = Date.now()
  } catch (cause) { if (seq === loadSeq && !unmounted) error.value = messageFrom(cause) }
  finally { if (seq === loadSeq && !unmounted) busy.value = false }
}

const total = computed(() => usage.value === undefined ? 0 : STORAGE_PARTS.reduce((sum, part) => sum + usage.value!.parts[part], 0))
/** The parts that hold anything, largest first; the worktrees stay listed so their section has a line. */
const parts = computed(() => {
  const found = usage.value
  if (found === undefined) return []
  const sum = total.value
  return STORAGE_PARTS.filter((part) => found.parts[part] > 0 || part === "worktrees")
    .map((part) => ({ part, bytes: found.parts[part], percent: sum > 0 ? found.parts[part] / sum * 100 : 0 }))
    .sort((left, right) => right.bytes - left.bytes)
})
const segments = computed(() => parts.value.filter((row) => row.bytes > 0).map((row, index) => ({
  part: row.part,
  bytes: row.bytes,
  percent: row.percent,
  series: `var(--series-${(index % 7) + 1})`,
  name: text(PART_TEXT[row.part].name),
})))

function isRunning(session: StorageSession): boolean {
  return sessions.byId.get(session.sessionId)?.running === true
}

const worktrees = computed<WorktreeView[]>(() => (usage.value?.worktrees ?? []).map((worktree) => ({
  ...worktree,
  name: worktree.branch ?? workspaceName(worktree.path),
  ...(worktree.repository === undefined ? {} : { repositoryName: workspaceName(worktree.repository) }),
  running: worktree.sessions.some(isRunning),
  activity: Math.max(worktree.modifiedAt ?? 0, ...worktree.sessions.map((session) => session.updatedAt)),
})))
const worktreeBytes = computed(() => worktrees.value.reduce((sum, worktree) => sum + worktree.bytes, 0))
function isInactive(worktree: WorktreeView, days: number): boolean {
  return !worktree.running
    && worktree.activity > 0
    && !(usage.value?.partial === true && worktree.modifiedAt === undefined)
    && now.value - worktree.activity >= days * DAY
}
const visibleWorktrees = computed(() => {
  const list = worktrees.value.filter((worktree) => {
    if (worktreeFilter.value === "inactive") return isInactive(worktree, 30)
    if (worktreeFilter.value === "dirty") return worktree.changed !== 0
    return true
  })
  return [...list].sort((left, right) => worktreeSort.value === "size"
    ? right.bytes - left.bytes || right.activity - left.activity
    : right.activity - left.activity || right.bytes - left.bytes)
})

/** Whether removing loses work: uncommitted changes, an unreadable status, or a folder that is no longer a worktree. */
function risky(worktree: StorageWorktree): boolean {
  return worktree.repository === undefined || worktree.changed !== 0
}

const candidates = computed(() => worktrees.value.filter((worktree) => isInactive(worktree, cleanupDays.value)
  && (cleanupUncommitted.value || !risky(worktree))))
const reclaimBytes = computed(() => candidates.value.reduce((sum, worktree) => sum + worktree.bytes, 0))
const idle = computed(() => worktrees.value.filter((worktree) => isInactive(worktree, 30)).length)

const orphans = computed(() => (usage.value?.scratch ?? []).filter((folder) => folder.sessions.length === 0))
const orphanBytes = computed(() => orphans.value.reduce((sum, folder) => sum + folder.bytes, 0))
const scratchBytes = computed(() => (usage.value?.scratch ?? []).reduce((sum, folder) => sum + folder.bytes, 0))
/** How many folders of chats without a folder there are, and which of them deleted chats left. */
const scratchSummary = computed(() => {
  const count = usage.value?.scratch.length ?? 0
  const left = orphans.value.length
  const one = count === 1
  const freed = formatBytes(orphanBytes.value)
  const head = s(`${count} ${one ? "folder" : "folders"}, ${formatBytes(scratchBytes.value)}.`, `${count} 个目录，共 ${formatBytes(scratchBytes.value)}。`)
  const tail = left === 0
    ? s(`${one ? "It belongs" : "Each belongs"} to a chat; deleting a chat leaves its folder here.`, `${one ? "它属于" : "每个都属于"}一个会话；删除会话后它的目录会留在这里。`)
    : left === count
      ? s(`${one ? "It belongs to a deleted chat" : "All of them belong to deleted chats"} (${freed}).`, `${one ? "它" : "全部"}属于已删除的会话（${freed}）。`)
      : s(`${left} of them ${left === 1 ? "belongs" : "belong"} to deleted chats (${freed}).`, `其中 ${left} 个属于已删除的会话（${freed}）。`)
  return s(`${head} ${tail}`, `${head}${tail}`)
})

function ago(at: number): string {
  const diff = Math.max(0, now.value - at)
  const relative = new Intl.RelativeTimeFormat(locale.value, { numeric: "auto" })
  if (diff < 3_600_000) return relative.format(-Math.floor(diff / 60_000), "minute")
  if (diff < DAY) return relative.format(-Math.floor(diff / 3_600_000), "hour")
  return relative.format(-Math.floor(diff / DAY), "day")
}

function sessionName(session: StorageSession): string {
  return session.title || s("Untitled chat", "未命名的聊天")
}

function state(worktree: WorktreeView): { tone?: string; label: string } | undefined {
  if (worktree.running) return { tone: "success", label: s("A session is running", "有会话正在运行") }
  if (worktree.repository === undefined) return { tone: "danger", label: s("No longer a Git worktree", "已不是 Git 工作树") }
  if (worktree.changed === undefined) return { tone: "warning", label: s("Changes unknown", "改动未知") }
  if (worktree.changed > 0) return { tone: "warning", label: s(`${worktree.changed} uncommitted ${worktree.changed === 1 ? "change" : "changes"}`, `${worktree.changed} 处未提交改动`) }
  if (worktree.sessions.length > 0 && worktree.sessions.every((session) => session.archived)) return { label: s("Sessions archived", "会话已归档") }
  if (worktree.sessions.length === 0) return { label: s("No sessions", "没有会话") }
  return undefined
}

async function reveal(path: string): Promise<void> {
  try { await openWorkspacePath(path, true) }
  catch (cause) { toast.push({ tone: "danger", title: s("Could not show the folder", "无法显示文件夹"), description: messageFrom(cause) }) }
}

/** Removes the worktrees one after another, archiving the sessions still listed in them, then measures again. */
async function removeWorktrees(list: readonly WorktreeView[], discard: boolean): Promise<void> {
  if (connection.phase !== "connected" || working.value || busy.value || unmounted || list.length === 0) return
  ++loadSeq
  working.value = true
  const failures: string[] = []
  const archive: string[] = []
  let removed = 0
  let freed = 0
  let archived: { error?: string } | undefined
  try {
    for (const worktree of list) {
      if (unmounted) break
      try {
        await connection.client.call("storage.worktrees.remove", { path: worktree.path, ...(discard || worktree.repository === undefined ? { discardChanges: true } : {}) }, readAck, 150_000)
      } catch (cause) {
        failures.push(`${worktree.name}: ${messageFrom(cause)}`)
        continue
      }
      if (unmounted) break
      removed += 1
      freed += worktree.bytes
      delete git.places[worktree.path]
      sessions.forgetWorkspace(worktree.path)
      archive.push(...worktree.sessions.filter((session) => !session.archived).map((session) => session.sessionId))
    }
    if (!unmounted && archive.length > 0) archived = await sessions.setArchivedEach(archive, true)
  } finally {
    if (!unmounted) working.value = false
  }
  if (unmounted) return
  if (removed > 0) toast.push({ tone: "success", title: s(`Removed ${removed} ${removed === 1 ? "worktree" : "worktrees"}`, `已移除 ${removed} 个工作树`), description: s(`Freed ${formatBytes(freed)}. The branches are kept.`, `释放了 ${formatBytes(freed)}，分支都保留着。`) })
  if (failures.length > 0) toast.push({ tone: "danger", title: s("Some worktrees were not removed", "有工作树没能移除"), description: failures.join("\n") })
  if (archived?.error !== undefined) toast.push({ tone: "danger", title: s("Some of their sessions were not archived", "有会话没能归档"), description: archived.error })
  await load()
}

async function removeOne(worktree: WorktreeView): Promise<void> {
  if (connection.phase !== "connected" || working.value || busy.value || unmounted) return
  const ignored = s("Files Git ignores in it, such as .env files and build output, are deleted too.", "里面被 Git 忽略的文件（如 .env、构建产物）也会一起删除。")
  const archived = worktree.sessions.some((session) => !session.archived) ? s(" Its sessions are archived.", "其中的会话会被归档。") : ""
  const question = worktree.repository === undefined
    ? { title: s(`Delete the folder ${worktree.name}?`, `删除文件夹 ${worktree.name}？`), confirmLabel: s("Delete folder", "删除文件夹"), detail: s(`It is no longer a Git worktree, so everything in it is deleted and cannot be recovered.${archived}`, `它已不是 Git 工作树，里面的全部文件都会删除，且无法恢复。${archived}`) }
    : risky(worktree)
      ? { title: s(`Discard the uncommitted changes and remove ${worktree.name}?`, `丢弃未提交的改动并移除 ${worktree.name}？`), confirmLabel: s("Discard and remove", "丢弃并移除"), detail: s(`The changes cannot be recovered; the branch is kept.${archived} ${ignored}`, `这些改动无法恢复，分支会保留。${archived}${ignored}`) }
      : { title: s(`Remove the worktree ${worktree.name}?`, `移除工作树 ${worktree.name}？`), confirmLabel: s("Remove", "移除"), detail: s(`The branch and its commits are kept.${archived} ${ignored}`, `分支和提交都会保留。${archived}${ignored}`) }
  if (!await confirm.value?.open(question.title, { confirmLabel: question.confirmLabel, detail: question.detail })) return
  if (connection.phase !== "connected" || working.value || busy.value || unmounted) return
  await removeWorktrees([worktree], risky(worktree))
}

function openCleanup(): void {
  now.value = Date.now()
  cleanupUncommitted.value = false
  if (cleanup.value && !cleanup.value.open) cleanup.value.showModal()
}

async function runCleanup(): Promise<void> {
  const chosen = candidates.value
  cleanup.value?.close()
  await removeWorktrees(chosen, cleanupUncommitted.value)
}

async function removeOrphans(): Promise<void> {
  const list = orphans.value
  if (connection.phase !== "connected" || working.value || busy.value || unmounted || list.length === 0) return
  const one = list.length === 1
  const freed = orphanBytes.value
  if (!await confirm.value?.open(s(`Delete ${one ? "the folder" : `${list.length} folders`} of deleted chats?`, `删除 ${list.length} 个已删除会话留下的目录？`), { confirmLabel: s("Delete", "删除"), detail: s(`${one ? "Its chat is" : "Their chats are"} already deleted; the files in ${one ? "it" : "them"} (${formatBytes(freed)}) are deleted for good.`, `对应的会话已经删除，里面的文件（${formatBytes(freed)}）会被永久删除。`) })) return
  if (connection.phase !== "connected" || working.value || busy.value || unmounted) return
  ++loadSeq
  working.value = true
  const failures: string[] = []
  try {
    for (const folder of list) {
      if (unmounted) break
      try { await connection.client.call("storage.scratch.remove", { path: folder.path }, readAck, 60_000) }
      catch (cause) { failures.push(`${folder.path.split(/[\\/]/).pop()}: ${messageFrom(cause)}`) }
      if (unmounted) break
    }
  } finally {
    if (!unmounted) working.value = false
  }
  if (unmounted) return
  if (failures.length > 0) toast.push({ tone: "danger", title: s("Some folders were not deleted", "有目录没能删除"), description: failures.join("\n") })
  else toast.push({ tone: "success", title: s(`Deleted ${one ? "1 folder" : `${list.length} folders`}`, `已删除 ${list.length} 个目录`), description: s(`Freed ${formatBytes(freed)}.`, `释放了 ${formatBytes(freed)}。`) })
  await load()
}

reloadSettingsOnReconnect(connection, load)
onMounted(load)
onBeforeUnmount(() => {
  unmounted = true
  ++loadSeq
  cleanup.value?.close()
})
</script>

<template>
  <article class="settings-page storage-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Storage', '存储') }}</h2>
      <p>{{ s('What Lacus keeps on this computer, and the cleanup of what it no longer needs.', 'Lacus 在这台电脑上保存的数据，以及清理不再需要的部分。') }}</p>
    </header>
    <p v-if="!supported" class="settings-panel storage-note" role="status">{{ s('This service cannot report its storage. Update Lacus and reconnect.', '当前服务不支持查看存储，请更新 Lacus 后重新连接。') }}</p>
    <template v-else>
      <GeneralSettingsStatus :busy="busy" :error="error" @reload="load" />

      <section v-if="usage" class="settings-panel storage-summary" :aria-labelledby="`${id}-total`">
        <div class="storage-total">
          <div>
            <p :id="`${id}-total`" class="storage-total-figure">{{ formatBytes(total) }}</p>
            <p class="storage-total-note">{{ s('used by Lacus', 'Lacus 占用的空间') }}<template v-if="usage.disk"> · {{ s(`${formatBytes(usage.disk.available)} available of ${formatBytes(usage.disk.total)}`, `磁盘可用 ${formatBytes(usage.disk.available)}，共 ${formatBytes(usage.disk.total)}`) }}</template></p>
          </div>
          <div class="storage-total-actions">
            <button v-if="inDesktop" class="ui-button" type="button" data-size="sm" data-variant="ghost" @click="reveal(usage.home)"><FolderOpen aria-hidden="true" />{{ s('Show data folder', '显示数据目录') }}</button>
            <button class="ui-button" type="button" data-size="sm" data-variant="ghost" :disabled="busy || working" @click="load"><RefreshCw aria-hidden="true" />{{ s('Measure again', '重新测量') }}</button>
          </div>
        </div>
        <p v-if="usage.partial" class="storage-partial" role="status">{{ s('Measuring took too long, so some sizes count only part of their files.', '测量用时太长，有些大小只算了一部分文件。') }}</p>
        <div v-if="segments.length" class="storage-overview">
          <div class="storage-stack" role="img" :aria-label="s('Storage breakdown by part', '存储占用构成')">
            <span v-for="segment in segments" :key="segment.part" class="storage-stack-segment" :style="{ flex: `${segment.bytes} 1 0`, minWidth: '4px', background: segment.series }" :title="`${segment.name} · ${segment.percent.toFixed(1)}%`" />
          </div>
          <ul class="storage-stack-legend">
            <li v-for="segment in segments" :key="segment.part">
              <span class="storage-stack-dot" :style="{ background: segment.series }" aria-hidden="true" />
              <span>{{ segment.name }}</span>
              <span class="storage-stack-percent">{{ segment.percent.toFixed(1) }}%</span>
            </li>
          </ul>
        </div>
        <ul class="storage-parts">
          <li v-for="row in parts" :key="row.part" class="storage-part">
            <div class="storage-part-label">
              <strong>{{ text(PART_TEXT[row.part].name) }}</strong>
              <span>{{ text(PART_TEXT[row.part].note) }}</span>
            </div>
            <div class="ui-progress" role="progressbar" :aria-label="text(PART_TEXT[row.part].name)" :aria-valuenow="Math.round(row.percent)" aria-valuemin="0" aria-valuemax="100">
              <span :style="{ '--value': `${Math.max(row.bytes > 0 ? 1.5 : 0, row.percent)}%` }" />
            </div>
            <span class="storage-size" :title="s(`${row.bytes.toLocaleString()} bytes`, `${row.bytes.toLocaleString()} 字节`)">{{ formatBytes(row.bytes) }}</span>
          </li>
        </ul>
      </section>

      <template v-if="usage">
        <div class="storage-head">
          <h3 class="settings-section-title">{{ s('Worktrees', '工作树') }}<span v-if="worktrees.length" class="ui-badge" data-size="sm">{{ worktrees.length }}</span></h3>
          <button v-if="worktrees.length" class="ui-button" type="button" data-size="sm" data-variant="secondary" :disabled="connection.phase !== 'connected' || working || busy" @click="openCleanup">{{ s('Clean up…', '清理…') }}</button>
        </div>
        <p class="storage-help">{{ worktrees.length
          ? s(`${formatBytes(worktreeBytes)} in all${idle ? `; ${idle} with no activity for 30 days` : ''}. Removing one keeps its branch and commits, and archives its sessions.`, `共 ${formatBytes(worktreeBytes)}${idle ? `，其中 ${idle} 个已 30 天没有活动` : ''}。移除后分支和提交都保留，其中的会话会被归档。`)
          : s('Lacus has created no worktrees. Choose “Worktree” when starting a session in a Git repository to work on a new branch in one.', 'Lacus 还没有创建工作树。在 Git 仓库里新建会话时选“工作树”，会在新分支的工作树里工作。') }}</p>
        <div v-if="worktrees.length" class="storage-toolbar">
          <div class="ui-segmented" role="group" :aria-label="s('Filter worktrees', '筛选工作树')">
            <button type="button" :aria-pressed="worktreeFilter === 'all'" @click="worktreeFilter = 'all'">{{ s('All', '全部') }}</button>
            <button type="button" :aria-pressed="worktreeFilter === 'inactive'" @click="worktreeFilter = 'inactive'">{{ s('Inactive 30d+', '30 天未活动') }}</button>
            <button type="button" :aria-pressed="worktreeFilter === 'dirty'" @click="worktreeFilter = 'dirty'">{{ s('Dirty', '有未提交改动') }}</button>
          </div>
          <div class="ui-segmented" role="group" :aria-label="s('Sort worktrees', '排序工作树')">
            <button type="button" :aria-pressed="worktreeSort === 'size'" @click="worktreeSort = 'size'">{{ s('By size', '按大小') }}</button>
            <button type="button" :aria-pressed="worktreeSort === 'activity'" @click="worktreeSort = 'activity'">{{ s('By activity', '按活动') }}</button>
          </div>
        </div>
        <p v-if="worktrees.length && visibleWorktrees.length === 0" class="storage-help">{{ s('No worktree matches this filter.', '没有符合筛选条件的工作树。') }}</p>
        <ul v-if="visibleWorktrees.length" class="settings-panel storage-list">
          <li v-for="worktree in visibleWorktrees" :key="worktree.path" class="settings-item">
            <GitBranch class="storage-item-icon" aria-hidden="true" />
            <div class="settings-item-main">
              <p class="settings-item-title"><span class="storage-name" :title="worktree.path">{{ worktree.name }}</span><span v-if="state(worktree)" class="ui-badge" data-size="sm" :data-tone="state(worktree)!.tone">{{ state(worktree)!.label }}</span></p>
              <p class="settings-item-meta">{{ [worktree.repositoryName, worktree.activity ? s(`active ${ago(worktree.activity)}`, `${ago(worktree.activity)}有活动`) : undefined].filter(Boolean).join(' · ') }}</p>
              <p v-if="worktree.sessions.length" class="settings-item-meta storage-sessions">{{ worktree.sessions.map((session) => sessionName(session) + (session.archived ? s(' (archived)', '（已归档）') : '')).join(s(', ', '、')) }}</p>
            </div>
            <span class="storage-size">{{ formatBytes(worktree.bytes) }}</span>
            <div class="settings-item-actions">
              <button v-if="inDesktop" class="ui-icon-button" type="button" data-size="sm" data-variant="ghost" :aria-label="s(`Show ${worktree.name} in Finder`, `在访达中显示 ${worktree.name}`)" v-tooltip="s('Show in Finder', '在访达中显示')" @click="reveal(worktree.path)"><FolderOpen aria-hidden="true" /></button>
              <button class="ui-button" type="button" data-size="sm" :data-variant="risky(worktree) ? 'danger-ghost' : 'secondary'" :disabled="connection.phase !== 'connected' || working || busy || worktree.running" v-tooltip="worktree.running ? s('Stop its session first', '先停止其中的会话') : undefined" @click="removeOne(worktree)">{{ worktree.repository === undefined ? s('Delete', '删除') : risky(worktree) ? s('Discard and remove', '丢弃并移除') : s('Remove', '移除') }}</button>
            </div>
          </li>
        </ul>

        <template v-if="usage.scratch.length">
          <h3 class="settings-section-title">{{ s('Folders of chats without a folder', '无文件夹会话的目录') }}</h3>
          <div class="settings-panel storage-row">
            <p class="storage-row-text">{{ scratchSummary }}</p>
            <button v-if="orphans.length" class="ui-button" type="button" data-size="sm" data-variant="danger-ghost" :disabled="connection.phase !== 'connected' || working || busy" @click="removeOrphans">{{ s('Delete them', '删除这些目录') }}</button>
          </div>
        </template>

        <div class="storage-head">
          <h3 class="settings-section-title">{{ s('Largest sessions', '占用最多的会话') }}</h3>
          <RouterLink v-if="usage.sessions.archived" class="ui-button" data-size="sm" data-variant="ghost" :to="{ name: 'settings-archived' }">{{ s(`Archived chats (${usage.sessions.archived})`, `已归档的聊天（${usage.sessions.archived}）`) }}</RouterLink>
        </div>
        <p class="storage-help">{{ s(`${usage.sessions.count} ${usage.sessions.count === 1 ? 'session' : 'sessions'}, ${usage.sessions.archived} archived. The space a deleted chat's history took is reused for later ones; the database file itself does not shrink.`, `${usage.sessions.count} 个会话，其中 ${usage.sessions.archived} 个已归档。删除聊天腾出的空间会留给以后的记录使用，数据库文件本身不会变小。`) }}</p>
        <ul v-if="usage.sessions.largest.length" class="settings-panel storage-list">
          <li v-for="session in usage.sessions.largest" :key="session.sessionId" class="settings-item">
            <div class="settings-item-main">
              <p class="settings-item-title"><span class="storage-name">{{ sessionName(session) }}</span><span v-if="session.archived" class="ui-badge" data-size="sm">{{ s('Archived', '已归档') }}</span></p>
              <p class="settings-item-meta">{{ workspaceName(session.cwd) }} · {{ ago(session.updatedAt) }}</p>
            </div>
            <span class="storage-size">{{ formatBytes(session.bytes) }}</span>
            <div class="settings-item-actions">
              <RouterLink v-if="!session.archived" class="ui-button" data-size="sm" data-variant="secondary" :to="{ name: 'chat-session', params: { sessionId: session.sessionId } }">{{ s('Open', '打开') }}</RouterLink>
            </div>
          </li>
        </ul>
      </template>
    </template>

    <dialog ref="cleanup" class="ui-dialog" data-size="md" :aria-labelledby="`${id}-cleanup`" @cancel.prevent="cleanup?.close()">
      <header class="ui-dialog-header">
        <div>
          <h2 :id="`${id}-cleanup`" class="ui-dialog-title">{{ s('Clean up worktrees', '清理工作树') }}</h2>
          <p class="ui-dialog-description">{{ s('Removes the worktrees with no session or file activity for a while. Branches and commits are kept, and their sessions are archived.', '移除一段时间内会话和文件都没有活动的工作树。分支和提交都保留，其中的会话会被归档。') }}</p>
        </div>
      </header>
      <div class="storage-cleanup">
        <div class="storage-cleanup-days" role="radiogroup" :aria-label="s('No activity for', '没有活动的时长')">
          <span>{{ s('No activity for', '没有活动超过') }}</span>
          <div class="ui-segmented">
            <button v-for="days in CLEANUP_DAYS" :key="days" type="button" role="radio" :aria-checked="cleanupDays === days" @click="cleanupDays = days">{{ s(`${days} days`, `${days} 天`) }}</button>
          </div>
        </div>
        <label class="ui-choice storage-cleanup-switch">
          <button type="button" role="switch" class="ui-switch" :aria-checked="cleanupUncommitted" :aria-label="s('Also remove the ones with uncommitted changes, losing them', '也移除有未提交改动的工作树（改动会丢失）')" @click="cleanupUncommitted = !cleanupUncommitted" />
          <span>{{ s('Also remove the ones with uncommitted changes, losing them', '也移除有未提交改动的工作树（改动会丢失）') }}</span>
        </label>
        <ul v-if="candidates.length" class="storage-cleanup-list">
          <li v-for="worktree in candidates" :key="worktree.path">
            <span class="storage-name" :title="worktree.path">{{ worktree.name }}</span>
            <span class="storage-cleanup-meta">{{ [worktree.repositoryName, state(worktree)?.label].filter(Boolean).join(' · ') }}</span>
            <span class="storage-size">{{ formatBytes(worktree.bytes) }}</span>
          </li>
        </ul>
        <p v-else class="storage-cleanup-empty" role="status">{{ s('No worktree has gone that long without activity.', '没有超过这个时长没活动的工作树。') }}</p>
        <p v-if="candidates.length" class="storage-cleanup-note">
          <span class="ui-badge storage-reclaim" data-tone="primary" data-mono>{{ s(`Frees ${formatBytes(reclaimBytes)}`, `将释放 ${formatBytes(reclaimBytes)}`) }}</span>
          <span>{{ s('Files Git ignores, such as .env files and build output, are deleted too.', '被 Git 忽略的文件（如 .env、构建产物）也会一起删除。') }}</span>
        </p>
      </div>
      <footer class="ui-dialog-footer">
        <button class="ui-button" data-variant="secondary" type="button" @click="cleanup?.close()">{{ s('Cancel', '取消') }}</button>
        <button class="ui-button" data-variant="danger" type="button" :disabled="connection.phase !== 'connected' || working || busy || candidates.length === 0" @click="runCleanup">{{ s(`Remove ${candidates.length} ${candidates.length === 1 ? 'worktree' : 'worktrees'}`, `移除 ${candidates.length} 个工作树`) }}</button>
      </footer>
    </dialog>
  </article>
</template>

<style scoped>
.storage-note { margin: 0; padding: var(--space-4) var(--space-5); color: var(--muted-foreground); font-size: var(--text-md); }
.storage-summary { padding: var(--space-5); }
.storage-total { display: flex; flex-wrap: wrap; align-items: flex-end; justify-content: space-between; gap: var(--space-3); }
.storage-total p { margin: 0; }
.storage-total-figure { font-size: var(--text-title); font-weight: var(--weight-semibold); font-variant-numeric: tabular-nums; letter-spacing: -.02em; line-height: 1.1; }
.storage-total-note { margin-top: var(--space-1) !important; color: var(--muted-foreground); font-size: var(--text-md); }
.storage-total-actions { display: flex; flex-wrap: wrap; gap: var(--space-1); }
.storage-partial { margin: var(--space-3) 0 0; color: color-mix(in oklab, var(--warning) 75%, var(--foreground)); font-size: var(--text-sm); }
.storage-overview { display: grid; gap: var(--space-2); margin-top: var(--space-4); }
.storage-stack { display: flex; height: 10px; overflow: hidden; border-radius: var(--radius-pill); background: var(--muted); }
.storage-stack-segment { display: block; height: 100%; flex: 1 1 0; min-width: 4px; }
.storage-stack-legend { display: flex; flex-wrap: wrap; gap: var(--space-1) var(--space-3); margin: 0; padding: 0; list-style: none; color: var(--muted-foreground); font-size: var(--text-xs); }
.storage-stack-legend li { display: inline-flex; align-items: center; gap: 5px; }
.storage-stack-dot { width: 8px; height: 8px; flex: none; border-radius: 50%; }
.storage-stack-percent { color: var(--fg-2); font-variant-numeric: tabular-nums; }
.storage-parts { display: grid; gap: var(--space-1); margin: var(--space-4) 0 0; padding: var(--space-3) 0 0; border-top: 1px solid var(--border); list-style: none; }
.storage-part { display: grid; grid-template-columns: minmax(0, 1fr) minmax(64px, 28%) 72px; align-items: center; gap: var(--space-4); min-height: var(--space-11); }
.storage-part-label { display: grid; min-width: 0; gap: 2px; }
.storage-part-label strong { font-size: var(--text-md); font-weight: var(--weight-medium); }
.storage-part-label span { overflow: hidden; color: var(--muted-foreground); font-size: var(--text-sm); text-overflow: ellipsis; white-space: nowrap; }
.storage-part .ui-progress { width: 100%; }
.storage-size { flex: none; color: var(--fg-2); font-size: var(--text-md); font-variant-numeric: tabular-nums; text-align: end; white-space: nowrap; }
.storage-head { display: flex; align-items: center; justify-content: space-between; gap: var(--space-3); margin: var(--space-6) 0 var(--space-1); }
.storage-head > .settings-section-title { margin: 0; }
.storage-help { margin: 0 0 var(--space-3); padding-inline: var(--space-1); color: var(--muted-foreground); font-size: var(--text-sm); line-height: var(--leading-normal); }
.storage-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin: 0 0 var(--space-3); padding-inline: var(--space-1); }
.storage-toolbar .ui-segmented { height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.storage-toolbar .ui-segmented > button { height: 22px; padding: 0 var(--space-2); font-size: var(--text-xs); }
.storage-list { margin: 0 0 var(--space-4); padding: 0; list-style: none; }
.storage-item-icon { width: 16px; height: 16px; flex: none; align-self: flex-start; margin-top: 3px; color: var(--muted-foreground); }
.storage-name { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.storage-sessions { white-space: normal; }
.storage-row { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-3); padding: var(--space-4) var(--space-5); }
.storage-row-text { flex: 1 1 260px; margin: 0; color: var(--fg-2); font-size: var(--text-md); line-height: var(--leading-normal); }
.storage-cleanup { display: grid; gap: var(--space-4); margin-top: var(--space-4); }
.storage-cleanup-days { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); font-size: var(--text-md); }
.storage-cleanup-list { display: grid; max-height: 220px; margin: 0; padding: var(--space-1) var(--space-3); overflow-y: auto; border: 1px solid var(--border); border-radius: var(--radius-lg); list-style: none; }
.storage-cleanup-list li { display: grid; grid-template-columns: minmax(0, auto) minmax(0, 1fr) auto; align-items: baseline; gap: var(--space-3); padding: var(--space-2) 0; font-size: var(--text-md); }
.storage-cleanup-list li + li { border-top: 1px solid var(--border); }
.storage-cleanup-meta { overflow: hidden; color: var(--muted-foreground); font-size: var(--text-sm); text-overflow: ellipsis; white-space: nowrap; }
.storage-cleanup-switch { align-items: flex-start; color: var(--foreground); font-size: var(--text-sm); line-height: var(--leading-normal); }
.storage-cleanup-switch .ui-switch { margin-top: 1px; }
.storage-cleanup-empty, .storage-cleanup-note { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); line-height: var(--leading-normal); }
.storage-cleanup-note { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.storage-reclaim { flex: none; }
@container settings-content (max-width: 560px) {
  .storage-part { grid-template-columns: minmax(0, 1fr) 72px; }
  .storage-part .ui-progress { grid-column: 1 / -1; grid-row: 2; }
}
</style>
