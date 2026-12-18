<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Ban, CircleCheck, CircleX, GitBranch, LoaderCircle, Square } from "lucide-vue-next"
import { useChatStore, type SessionMember } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { usePanesStore } from "../../../stores/panes"
import { formatElapsedSeconds } from "../../session/transcript/timeline-time"
import MemberConversation from "./MemberConversation.vue"
import { memberStatus, memberTask } from "./member-state"
import { useMemberStop } from "./stop-members"

/** The work a Session handed to team members: unfinished first, each opening the member's own transcript; while some work, a stop for them all. */
const props = defineProps<{ sessionId: string }>()
const { t, locale } = useI18n()
const chat = useChatStore()
const connection = useConnectionStore()
const panes = usePanesStore()

const members = computed(() => chat.views[props.sessionId]?.members ?? [])
const { working, stoppable, stopping, stoppingIds, stopAll, stopOne } = useMemberStop(() => props.sessionId)
const openedMembers = new Set<string>()
function openMemberActivity(memberSessionId: string): void {
  const existing = chat.views[memberSessionId]
  if (existing !== undefined && existing.status !== "failed") return
  if (existing !== undefined) openedMembers.delete(memberSessionId)
  if (openedMembers.has(memberSessionId)) return
  openedMembers.add(memberSessionId)
  try {
    chat.open(memberSessionId)
  } catch {
    openedMembers.delete(memberSessionId)
  }
}

function openWorkingMembers(): void {
  for (const member of working.value) {
    if (member.sessionId !== undefined) openMemberActivity(member.sessionId)
  }
}

watch(working, openWorkingMembers, { immediate: true })
watch(() => connection.phase, (phase) => {
  if (phase !== "connected") return
  for (const member of working.value) {
    if (member.sessionId === undefined) continue
    const view = chat.views[member.sessionId]
    if (view === undefined || view.status === "failed") {
      openedMembers.delete(member.sessionId)
      openMemberActivity(member.sessionId)
    }
  }
})
watch(() => props.sessionId, () => {
  openedMembers.clear()
  openWorkingMembers()
})
const selected = computed(() => members.value.find((member) => member.requestId === panes.activeMember[props.sessionId]))
const now = ref(Date.now())
let ticker: ReturnType<typeof setInterval> | undefined
let active = true
function startTicker(): void {
  if (!active || ticker !== undefined || !members.value.some((member) => member.finish === undefined)) return
  ticker = setInterval(() => { now.value = Date.now() }, 1000)
}
function stopTicker(): void {
  if (ticker === undefined) return
  clearInterval(ticker)
  ticker = undefined
}
watch(() => members.value.some((member) => member.finish === undefined), (running) => {
  stopTicker()
  now.value = Date.now()
  if (running) startTicker()
}, { immediate: true })
onMounted(() => { active = true; startTicker() })
onActivated(() => { active = true; startTicker() })
onDeactivated(() => { active = false; stopTicker() })
onBeforeUnmount(() => { active = false; stopTicker() })

function elapsed(member: SessionMember): string {
  return formatElapsedSeconds((member.finish?.at ?? now.value) - member.startedAt, locale.value)
}

function clipLine(text: string, max = 120): string {
  const line = text.replace(/\s+/g, " ").trim()
  if (line === "") return ""
  const characters = [...line]
  return characters.length <= max ? line : `${characters.slice(0, max).join("").trimEnd()}…`
}

/** What the member is doing now, or the first line of its result once finished. */
function activityOf(member: SessionMember): string | undefined {
  if (member.finish !== undefined) {
    const first = member.finish.text.split("\n").map((line) => line.trim()).find((line) => line !== "") ?? ""
    const summary = clipLine(first)
    return summary === "" ? undefined : summary
  }
  if (member.sessionId === undefined) return undefined
  const view = chat.views[member.sessionId]
  if (view === undefined) return undefined
  if (view.status === "loading") return t("members.starting")
  const rows = view.rows
  for (let index = rows.length - 1; index >= 0; index--) {
    const row = rows[index]!
    if (row.kind === "tool" && row.pending) return t("members.activity.tool", { name: row.name })
    if (row.kind === "thinking" && row.streaming) return t("members.activity.thinking")
  }
  let toolSteps = 0
  for (const row of rows) if (row.kind === "tool") toolSteps++
  if (toolSteps > 0) return t("members.activity.steps", { count: toolSteps }, toolSteps)
  if (view.running) return t("members.activity.working")
  return undefined
}

const activities = computed(() => new Map(members.value.map((member) => [member.requestId, activityOf(member)])))

function stopMember(member: SessionMember): void {
  if (member.sessionId === undefined) return
  void stopOne(member.sessionId)
}
</script>

<template>
  <MemberConversation v-if="selected" :key="selected.requestId" :member="selected" @back="panes.openMember(sessionId, undefined)" />
  <div v-else-if="members.length" class="member-pane">
    <header v-if="working.length" class="member-summary">
      <span>{{ t("members.runningCount", { count: working.length }, working.length) }}</span>
      <button type="button" class="ui-button" data-size="xs" data-variant="ghost" :disabled="stopping || !stoppable.length" :title="t('members.stopAllHint')" @click="stopAll">
        <Square aria-hidden="true" />{{ t("members.stopAll") }}
      </button>
    </header>
    <ul class="member-list" :aria-label="t('members.title')">
      <li v-for="member in members" :key="member.requestId">
        <div class="member-item">
          <button type="button" class="member-row" @click="panes.openMember(sessionId, member.requestId)">
            <LoaderCircle v-if="memberStatus(member) === 'running'" :size="14" class="is-spinning member-icon" data-status="running" aria-hidden="true" />
            <CircleCheck v-else-if="memberStatus(member) === 'completed'" :size="14" class="member-icon" aria-hidden="true" />
            <CircleX v-else-if="memberStatus(member) === 'failed'" :size="14" class="member-icon" data-status="failed" aria-hidden="true" />
            <Ban v-else :size="14" class="member-icon" aria-hidden="true" />
            <span class="member-main">
              <span class="member-task">{{ memberTask(member) || t("members.member") }}</span>
              <span v-if="activities.get(member.requestId)" class="member-activity">{{ activities.get(member.requestId) }}</span>
            </span>
            <GitBranch v-if="member.worktree" :size="13" class="member-worktree" role="img" :aria-label="t('members.worktree')" v-tooltip="t('members.worktreeHint')" />
            <span class="member-meta">{{ t(`members.status.${memberStatus(member)}`) }} · {{ elapsed(member) }}</span>
          </button>
          <button
            v-if="member.finish === undefined && member.sessionId !== undefined"
            type="button"
            class="ui-icon-button member-stop"
            data-variant="ghost"
            data-size="sm"
            :disabled="stopping || stoppingIds.has(member.sessionId)"
            :aria-label="t('members.stop')"
            v-tooltip="t('members.stop')"
            @click.stop="stopMember(member)"
          >
            <LoaderCircle v-if="stoppingIds.has(member.sessionId)" :size="14" class="is-spinning" aria-hidden="true" />
            <Square v-else aria-hidden="true" />
          </button>
        </div>
      </li>
    </ul>
  </div>
  <p v-else class="members-empty">{{ t("members.empty") }}</p>
</template>

<style scoped>
.member-pane { display: flex; min-height: 0; flex: 1; flex-direction: column; }
.member-summary { display: flex; flex: none; align-items: center; justify-content: space-between; gap: var(--space-2); padding: var(--space-2) var(--space-2) 0 var(--space-4); color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.member-list { display: flex; min-height: 0; flex: 1; flex-direction: column; gap: 2px; margin: 0; padding: var(--space-2); overflow-y: auto; list-style: none; }
.member-item { display: flex; min-width: 0; align-items: center; border-radius: var(--control-md-radius); }
.member-row { display: flex; min-width: 0; flex: 1 1 auto; align-items: center; gap: var(--space-2); padding: var(--space-2); border: 0; border-radius: var(--control-md-radius); background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-sm); text-align: left; cursor: pointer; }
.member-row:hover { background: var(--hover); }
.member-row:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.member-icon { flex: none; color: var(--muted-foreground); }
.member-icon[data-status="running"] { color: var(--primary); }
.member-icon[data-status="failed"] { color: var(--danger); }
.member-main { display: flex; min-width: 0; flex: 1; flex-direction: column; gap: 1px; }
.member-task { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.member-activity { min-width: 0; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.member-worktree { flex: none; color: var(--muted-foreground); }
.member-meta { flex: none; color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.member-stop { flex: none; margin-right: var(--space-1); }
.members-empty { margin: 0; padding: var(--space-6) var(--space-4); color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
</style>
