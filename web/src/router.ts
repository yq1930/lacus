import { createRouter, createWebHistory } from "vue-router"
import ChatPage from "./features/session/ChatPage.vue"
import NewSessionPage from "./features/session/NewSessionPage.vue"
import RootRedirect from "./views/RootRedirect.vue"
import NotFoundView from "./views/NotFoundView.vue"
import { hideTooltip } from "./components/tooltip"
import { useUiStore } from "./stores/ui"

export const router = createRouter({
  history: createWebHistory(),
  routes: [
    { path: "/", name: "root", component: RootRedirect },
    { path: "/chat/new", name: "chat-new", component: NewSessionPage },
    { path: "/chat/:sessionId", name: "chat-session", component: ChatPage, props: (route) => ({ sessionId: route.params.sessionId, message: route.query.message }) },
    { path: "/schedules", name: "schedules", component: () => import("./features/schedules/SchedulesPage.vue") },
    { path: "/stats", name: "stats", component: () => import("./features/stats/StatsPage.vue") },
    { path: "/workflows", name: "workflows", component: () => import("./features/workflows/WorkflowsPage.vue") },
    { path: "/sessions", name: "sessions", component: () => import("./features/sessions/SessionsPage.vue") },
    {
      path: "/settings", component: () => import("./features/settings/SettingsPage.vue"), children: [
        { path: "", name: "settings-index", component: { render: () => null } },
        { path: "account", name: "settings-account", component: () => import("./features/settings/AccountSettings.vue") },
        { path: "appearance", name: "settings-appearance", component: () => import("./features/settings/PreferencesPage.vue"), props: { page: "appearance" } },
        { path: "general", name: "settings-general", component: () => import("./features/settings/PreferencesPage.vue"), props: { page: "general" } },
        { path: "notifications", name: "settings-notifications", component: () => import("./features/settings/NotificationSettings.vue") },
        { path: "agent", name: "settings-agent", component: () => import("./features/settings/AgentSettings.vue") },
        { path: "agents", name: "settings-agents", component: () => import("./features/settings/SubagentSettings.vue") },
        { path: "styles", name: "settings-styles", component: () => import("./features/settings/StyleSettings.vue") },
        { path: "providers", name: "settings-providers", component: () => import("./features/settings/ProviderSettings.vue") },
        { path: "providers/new", name: "settings-provider-new", component: () => import("./features/settings/ProviderAddPage.vue") },
        { path: "providers/new/custom", name: "settings-provider-custom", component: () => import("./features/settings/ProviderAddPage.vue") },
        { path: "providers/:providerId", name: "settings-provider-detail", component: () => import("./features/settings/ProviderDetailPage.vue") },
        { path: "modality", name: "settings-modality", component: () => import("./features/settings/ModalitySettings.vue") },
        { path: "memory", name: "settings-memory", component: () => import("./features/settings/MemorySettings.vue") },
        { path: "mcp/:serverId?", name: "settings-mcp", component: () => import("./features/settings/McpSettings.vue") },
        { path: "hooks", name: "settings-hooks", component: () => import("./features/settings/HookSettings.vue") },
        { path: "plugins/:pluginId?", name: "settings-plugins", component: () => import("./features/settings/PluginSettings.vue") },
        { path: "skills/:skillId?", name: "settings-skills", component: () => import("./features/settings/SkillSettings.vue") },
        { path: "web", name: "settings-web", component: () => import("./features/settings/WebSearchSettings.vue") },
        { path: "computer", name: "settings-computer", component: () => import("./features/settings/ComputerSettings.vue") },
        { path: "gitlab", name: "settings-gitlab", component: () => import("./features/settings/GitLabSettings.vue") },
        { path: "permissions/:page?", name: "settings-permissions", component: () => import("./features/settings/PermissionsSettings.vue") },
        { path: "archived", name: "settings-archived", component: () => import("./features/settings/ArchivedSettings.vue") },
        { path: "storage", name: "settings-storage", component: () => import("./features/settings/StorageSettings.vue") },
        { path: "diagnostics", name: "settings-diagnostics", component: () => import("./features/settings/DiagnosticsSettings.vue") },
      ],
    },
    // The desktop app's quick entry window: AppRoot draws the box there instead of the workspace.
    { path: "/quick", name: "quick", component: { render: () => null } },
    { path: "/:pathMatch(.*)*", name: "not-found", component: NotFoundView },
  ],
})

router.afterEach((to) => {
  hideTooltip()
  const ui = useUiStore()
  const sessionId = to.name === "chat-session" && typeof to.params.sessionId === "string" ? to.params.sessionId : undefined
  ui.viewSession(sessionId)
  if (sessionId !== undefined) ui.lastSessionId = sessionId
})
