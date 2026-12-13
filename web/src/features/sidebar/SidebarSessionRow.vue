<script setup lang="ts">
import { computed, ref } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { LoaderCircle, TriangleAlert } from "lucide-vue-next"
import { useGitStore } from "../../stores/git"
import { sessionName, useSessionsStore } from "../../stores/sessions"
import type { SessionSummary } from "../../rpc/protocol"
import SessionRowMenu from "./SessionRowMenu.vue"
import { useSessionState } from "./session-state"
import type { SessionAction } from "./session-actions"

/**
 * A Session in the sidebar: as in Claude Code desktop, its title (and `workspace` where the list
 * mixes workspaces), a warning triangle while it waits on the operator, a spinner while it runs and
 * a dot while it has news, then what can be done with it, which a right click on the row opens too.
 * A Collaboration member, listed where the sidebar shows members, is marked as one.
 */
const props = defineProps<{ session: SessionSummary; workspace?: string; activeSessionId?: string; busy?: boolean }>()
const emit = defineEmits<{ navigate: []; action: [kind: SessionAction, session: SessionSummary]; copy: [path: string] }>()
const { t } = useI18n()
const stateOf = useSessionState()
const menu = ref<InstanceType<typeof SessionRowMenu>>()
const state = computed(() => stateOf(props.session))
const name = computed(() => sessionName(props.session))
const git = useGitStore()
/** A Session in a linked worktree sits under its main repository, marked with the worktree's branch. */
const branch = computed(() => git.linkedMain(props.session.cwd) === undefined ? undefined : git.places[props.session.cwd]?.branch)
const sessions = useSessionsStore()
/** The Session that started this member, by its title, where it is known. */
const leader = computed(() => {
  const parent = props.session.parentSessionId === undefined ? undefined : sessions.byId.get(props.session.parentSessionId)
  return parent === undefined ? undefined : sessionName(parent)
})
</script>

<template>
  <li class="session-row" @contextmenu.prevent="menu?.open($event)">
    <RouterLink
      class="session-open"
      :to="{ name: 'chat-session', params: { sessionId: session.sessionId } }"
      :data-open="session.sessionId === activeSessionId ? 'true' : undefined"
      :aria-current="session.sessionId === activeSessionId ? 'page' : undefined"
      :title="session.title ?? session.preview"
      @click="emit('navigate')"
    >
      <strong>{{ name }}<span v-if="session.parentSessionId && (session.title ?? session.preview) !== undefined" class="session-member" :title="leader ? t('sidebar.memberOf', { name: leader }) : undefined">{{ t("sidebar.member") }}</span><span v-if="branch" class="session-branch">{{ branch }}</span><span v-if="workspace" class="session-workspace">{{ workspace }}</span><span v-if="state !== 'idle'" class="sr-only">, {{ t(`sidebar.state.${state}`) }}</span></strong>
      <span class="session-state" aria-hidden="true">
        <LoaderCircle v-if="state === 'running'" class="is-spinning" :size="13" />
        <TriangleAlert v-else-if="state === 'waiting'" class="session-warn" :size="13" />
        <span v-else-if="state === 'unread'" class="status-dot" data-state="unread" />
      </span>
    </RouterLink>
    <span class="session-actions"><SessionRowMenu ref="menu" :session="session" :active-session-id="activeSessionId" :busy="busy" @action="(kind, row) => emit('action', kind, row)" @copy="(path) => emit('copy', path)" /></span>
  </li>
</template>

<style scoped>
.session-row { display: flex; align-items: center; gap: 2px; }
.session-row .session-open { flex: 1; min-width: 0; }
.session-branch { margin-left: 6px; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-weight: var(--weight-regular); }
.session-member { margin-left: 6px; padding: 0 5px; border: 1px solid var(--border); border-radius: var(--radius-pill); color: var(--muted-foreground); font-size: var(--text-2xs); font-weight: var(--weight-regular); }
.session-workspace { margin-left: 6px; color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-regular); }
.session-state { display: grid; width: 14px; height: 14px; flex: none; place-items: center; color: var(--muted-foreground); }
.session-warn { color: var(--warning); }
.session-actions { flex: none; opacity: 0; transition: opacity var(--duration-hover) ease; }
.session-row:is(:hover, :focus-within) .session-actions,
.session-row:has(.session-open[data-open="true"]) .session-actions { opacity: 1; }
@media (hover: none) {
  .session-actions { opacity: 1; }
}
</style>
