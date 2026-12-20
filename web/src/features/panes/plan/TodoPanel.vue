<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronDown, Circle, CircleCheck, LoaderCircle, MessageSquarePlus } from "lucide-vue-next"
import type { TodoItem } from "../../../rpc/protocol"
import { useUiStore } from "../../../stores/ui"

/**
 * The main line's task list above the composer; it folds to its header once every
 * task is done, and the folded header names the task under way.
 */
type TodoFilter = "all" | "in_progress" | "pending" | "completed"
const props = defineProps<{ todos: TodoItem[]; sessionId?: string }>()
const { t } = useI18n()
const ui = useUiStore()
const done = computed(() => props.todos.filter((todo) => todo.status === "completed").length)
const chosen = ref<boolean>()
const expanded = computed(() => chosen.value ?? done.value < props.todos.length)
const current = computed(() => props.todos.find((todo) => todo.status === "in_progress"))
const filter = ref<TodoFilter>("all")
const statuses = computed(() => new Set(props.todos.map((todo) => todo.status)))
const showFilter = computed(() => props.todos.length >= 5 && statuses.value.size >= 2)
const filterOptions = computed<{ value: TodoFilter; label: string }[]>(() => [
  { value: "all", label: t("todo.all") },
  { value: "in_progress", label: t("todo.inProgress") },
  { value: "pending", label: t("todo.pending") },
  { value: "completed", label: t("todo.completed") },
])
const shownTodos = computed(() => filter.value === "all" ? props.todos : props.todos.filter((todo) => todo.status === filter.value))
watch(() => props.todos, () => {
  if (filter.value !== "all" && !props.todos.some((todo) => todo.status === filter.value)) filter.value = "all"
})

function askAbout(todo: TodoItem): void {
  if (props.sessionId === undefined) return
  ui.requestComposerInsert(props.sessionId, t("todo.askAiPrompt", { step: todo.content }))
}
</script>

<template>
  <section class="todo-panel" :aria-label="t('todo.title')">
    <button type="button" class="todo-header" :aria-expanded="expanded" @click="chosen = !expanded">
      <span class="todo-title">{{ t("todo.title") }}</span>
      <span class="todo-count">{{ done }}/{{ todos.length }}</span>
      <span v-if="!expanded && current" class="todo-current">{{ current.content }}</span>
      <ChevronDown class="todo-chevron" :data-open="expanded ? '' : undefined" :size="14" aria-hidden="true" />
    </button>
    <template v-if="expanded">
      <div v-if="showFilter" class="ui-segmented todo-filter" role="group" :aria-label="t('todo.filter')">
        <button v-for="option in filterOptions" :key="option.value" type="button" :aria-pressed="filter === option.value" @click="filter = option.value">{{ option.label }}</button>
      </div>
      <ol class="todo-list">
        <li v-for="(todo, index) in shownTodos" :key="`${index}:${todo.content}`" class="todo-item" :data-status="todo.status">
          <CircleCheck v-if="todo.status === 'completed'" :size="14" aria-hidden="true" />
          <LoaderCircle v-else-if="todo.status === 'in_progress'" :size="14" class="is-spinning" aria-hidden="true" />
          <Circle v-else :size="14" aria-hidden="true" />
          <span>{{ todo.content }}</span>
          <button type="button" class="ui-icon-button todo-ask" data-variant="ghost" data-size="xs" :aria-label="t('todo.askAi')" v-tooltip="t('todo.askAi')" @click.stop="askAbout(todo)">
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
.todo-current { min-width: 0; overflow: hidden; color: var(--fg-2); text-overflow: ellipsis; white-space: nowrap; }
.todo-chevron { flex: none; margin-left: auto; color: var(--muted-foreground); transition: transform var(--duration-fast, 120ms) ease; }
.todo-chevron[data-open] { transform: rotate(180deg); }
.todo-filter { margin: 0 var(--space-3) var(--space-2); height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.todo-filter > button { height: 22px; gap: 4px; padding: 0 var(--space-2); border-radius: var(--control-xs-radius); font-size: var(--text-xs); }
.todo-filter > button[aria-pressed="true"] { color: var(--primary-ink); }
.todo-list { display: grid; gap: var(--space-1); max-height: 30vh; margin: 0; padding: 0 var(--space-3) var(--space-3); overflow-y: auto; list-style: none; }
.todo-item { display: flex; align-items: flex-start; gap: var(--space-2); min-width: 0; line-height: 1.4; }
.todo-item > svg { flex: none; margin-top: 2px; color: var(--muted-foreground); }
.todo-item > span { min-width: 0; flex: 1; overflow-wrap: anywhere; }
.todo-item[data-status="in_progress"] { font-weight: var(--weight-medium); }
.todo-item[data-status="in_progress"] > svg { color: var(--accent-strong); }
.todo-item[data-status="completed"] > span { color: var(--muted-foreground); text-decoration: line-through; }
.todo-ask { flex: none; margin: -2px 0 -2px auto; opacity: 0; pointer-events: none; transition: opacity var(--duration-hover) ease; }
.todo-item:is(:hover, :focus-within) .todo-ask, .todo-ask:focus-visible { opacity: 1; pointer-events: auto; }
@media (hover: none) { .todo-ask { opacity: 1; pointer-events: auto; } }
</style>
