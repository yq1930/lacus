<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronDown, Circle, CircleCheck, LoaderCircle, MessageSquarePlus } from "lucide-vue-next"
import type { TranslationKey } from "../../../i18n"
import type { TodoItem } from "../../../rpc/protocol"
import { useSecretMask } from "../../../secret-mask"
import { useUiStore } from "../../../stores/ui"

/**
 * The main line's task list above the composer; it folds to its header once every
 * task is done, and the folded header names the task under way.
 */
type TodoFilter = "all" | "in_progress" | "pending" | "completed"
const props = defineProps<{ todos: TodoItem[]; sessionId?: string }>()
const { t } = useI18n()
const shown = useSecretMask()
const ui = useUiStore()
const done = computed(() => props.todos.filter((todo) => todo.status === "completed").length)
const percent = computed(() => props.todos.length === 0 ? 0 : Math.round(done.value / props.todos.length * 100))
const complete = computed(() => props.todos.length > 0 && done.value === props.todos.length)
const chosen = ref<boolean>()
const expanded = computed(() => chosen.value ?? done.value < props.todos.length)
const current = computed(() => props.todos.find((todo) => todo.status === "in_progress"))
const filter = ref<TodoFilter>("all")
const statuses = computed(() => new Set(props.todos.map((todo) => todo.status)))
const showFilter = computed(() => props.todos.length >= 5 && statuses.value.size >= 2)
const counts = computed<Record<TodoFilter, number>>(() => ({
  all: props.todos.length,
  in_progress: props.todos.filter((todo) => todo.status === "in_progress").length,
  pending: props.todos.filter((todo) => todo.status === "pending").length,
  completed: done.value,
}))
const filterOptions = computed<{ value: TodoFilter; label: string; count: number }[]>(() => {
  const labels: Record<TodoFilter, TranslationKey> = { all: "todo.all", in_progress: "todo.inProgress", pending: "todo.pending", completed: "todo.completed" }
  return (["all", "in_progress", "pending", "completed"] as const)
    .filter((value) => counts.value[value] > 0)
    .map((value) => ({ value, label: t(labels[value]), count: counts.value[value] }))
})
const shownTodos = computed(() => filter.value === "all" ? props.todos : props.todos.filter((todo) => todo.status === filter.value))
watch([() => props.todos, showFilter], () => {
  if (filter.value !== "all" && (!showFilter.value || counts.value[filter.value] === 0)) filter.value = "all"
})
watch(() => props.sessionId, () => {
  chosen.value = undefined
  filter.value = "all"
})

function askAbout(todo: TodoItem): void {
  if (props.sessionId === undefined) return
  ui.requestComposerInsert(props.sessionId, t("todo.askAiPrompt", { step: shown.value(todo.content) }))
}
</script>

<template>
  <section class="todo-panel" :aria-label="t('todo.title')">
    <button type="button" class="todo-header" :aria-expanded="expanded" @click="chosen = !expanded">
      <span class="todo-title">{{ t("todo.title") }}</span>
      <span class="todo-count">{{ done }}/{{ todos.length }}</span>
      <span class="ui-progress todo-progress" role="progressbar" :aria-label="t('todo.progress', { done, total: todos.length, percent })" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="percent" :data-tone="complete ? 'success' : undefined">
        <span :style="{ '--value': `${percent}%` }" />
      </span>
      <span class="ui-badge todo-percent" data-size="sm">{{ percent }}%</span>
      <span v-if="!expanded && current" class="todo-current">{{ shown(current.content) }}</span>
      <ChevronDown class="todo-chevron" :data-open="expanded ? '' : undefined" :size="14" aria-hidden="true" />
    </button>
    <template v-if="expanded">
      <div v-if="showFilter" class="ui-segmented todo-filter" role="group" :aria-label="t('todo.filter')">
        <button v-for="option in filterOptions" :key="option.value" type="button" :aria-pressed="filter === option.value" @click="filter = option.value">{{ option.label }}<span class="ui-badge" data-size="sm">{{ option.count }}</span></button>
      </div>
      <ol class="todo-list">
        <li v-for="(todo, index) in shownTodos" :key="`${todo.id ?? index}:${todo.content}`" class="todo-item" :data-status="todo.status">
          <CircleCheck v-if="todo.status === 'completed'" :size="14" aria-hidden="true" />
          <LoaderCircle v-else-if="todo.status === 'in_progress'" :size="14" class="is-spinning" aria-hidden="true" />
          <Circle v-else :size="14" aria-hidden="true" />
          <span class="todo-item-body">
            <span>{{ shown(todo.content) }}</span>
            <span v-if="todo.verify" class="ui-badge todo-verify" data-size="sm" data-mono :title="shown(todo.verify)">{{ shown(todo.verify) }}</span>
          </span>
          <button v-if="sessionId !== undefined" type="button" class="ui-icon-button todo-ask" data-variant="ghost" data-size="xs" :aria-label="t('todo.askAi')" v-tooltip="t('todo.askAi')" @click.stop="askAbout(todo)">
            <MessageSquarePlus aria-hidden="true" />
          </button>
        </li>
      </ol>
    </template>
  </section>
</template>

<style scoped>
.todo-panel { border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); font-size: var(--text-sm); }
.todo-header { display: flex; align-items: center; gap: var(--space-2); width: 100%; padding: var(--space-2) var(--space-3); border: 0; border-radius: var(--radius-lg); background: none; color: inherit; font: inherit; cursor: pointer; }
.todo-header:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.todo-title { font-weight: var(--weight-medium); }
.todo-count { color: var(--muted-foreground); font-variant-numeric: tabular-nums; }
.todo-progress { width: 72px; flex: none; }
.todo-progress > span { background: var(--primary); }
.todo-progress[data-tone="success"] > span { background: var(--success); }
.todo-percent { flex: none; }
.todo-current { min-width: 0; overflow: hidden; color: var(--fg-2); text-overflow: ellipsis; white-space: nowrap; }
.todo-chevron { flex: none; margin-left: auto; color: var(--muted-foreground); transition: transform var(--duration-fast, 120ms) ease; }
.todo-chevron[data-open] { transform: rotate(180deg); }
.todo-filter { margin: 0 var(--space-3) var(--space-2); height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.todo-filter > button { height: 22px; gap: 4px; padding: 0 var(--space-2); border-radius: var(--control-xs-radius); font-size: var(--text-xs); }
.todo-filter > button[aria-pressed="true"] { color: var(--primary-ink); }
.todo-list { display: grid; gap: var(--space-1); max-height: 30vh; margin: 0; padding: 0 var(--space-3) var(--space-3); overflow-y: auto; list-style: none; }
.todo-item { display: flex; align-items: flex-start; gap: var(--space-2); min-width: 0; line-height: 1.4; }
.todo-item > svg { flex: none; margin-top: 2px; color: var(--muted-foreground); }
.todo-item-body { display: flex; min-width: 0; flex: 1; flex-wrap: wrap; align-items: baseline; gap: 4px 6px; overflow-wrap: anywhere; }
.todo-verify { max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.todo-item[data-status="in_progress"] { font-weight: var(--weight-medium); }
.todo-item[data-status="in_progress"] > svg { color: var(--accent-strong); }
.todo-item[data-status="completed"] .todo-item-body > span:first-child { color: var(--muted-foreground); text-decoration: line-through; }
.todo-ask { flex: none; margin: -2px 0 -2px auto; opacity: 0; pointer-events: none; transition: opacity var(--duration-hover) ease; }
.todo-item:is(:hover, :focus-within) .todo-ask, .todo-ask:focus-visible { opacity: 1; pointer-events: auto; }
@media (hover: none) { .todo-ask { opacity: 1; pointer-events: auto; } }
@media (prefers-reduced-motion: reduce) { .todo-progress > span, .todo-ask, .todo-chevron { transition: none; } }
</style>
