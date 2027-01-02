import type { Component } from "vue"
import { Activity, Archive, Bell, BookMarked, Bot, Box, Brain, Cog, Gitlab, Globe, HardDrive, Monitor, Moon, MousePointerClick, Palette, PenLine, Plug, Settings2, ShieldCheck, SlidersHorizontal, Sun, UserCircle, Webhook, Wrench } from "lucide-vue-next"
import { quickEntryFailed } from "../../app/quick-entry"
import { canChooseWorkspace as inDesktop } from "../../desktop"
import type { TranslationKey } from "../../i18n"
import { useAppearanceStore } from "../../stores/appearance"
import { useConnectionStore } from "../../stores/connection"
import { AUTO_COMPACT_WINDOWS, QUICK_ENTRY_DEFAULT, TRANSCRIPT_VIEWS, usePreferencesStore, type TranscriptView } from "../../stores/preferences"
import { usePromptSuggestionStore } from "../../stores/prompt-suggestion"
import { editModelEfficiency } from "./model-efficiency"

/**
 * The settings pages and the browser's preferences as declarations, in the
 * shape of Claude Code's settings registry: the preference pages render their
 * rows from it, and the settings search finds pages and rows in it.
 */

/** Text in English and Chinese, as the settings pages write it. */
export type Bilingual = readonly [english: string, chinese: string]

export type SettingsPageId = "account" | "appearance" | "general" | "notifications" | "agent" | "agents" | "styles" | "providers" | "modality" | "memory" | "mcp" | "hooks" | "plugins" | "skills" | "web" | "computer" | "gitlab" | "permissions" | "archived" | "storage" | "diagnostics"

export const SETTINGS_GROUPS = ["groupApp", "groupAgent", "groupExtensions", "groupHistory"] as const

/** A settings page; `offline` ones work without the service, `keywords` help the search find it. */
export type SettingsPage = { id: SettingsPageId; group: typeof SETTINGS_GROUPS[number]; icon: Component; keywords: Bilingual; offline?: boolean }

export const SETTINGS_PAGES: readonly SettingsPage[] = [
  { id: "account", group: "groupApp", icon: UserCircle, offline: true, keywords: ["sign in sign out plan usage credits", "登录 退出 套餐 用量 额度"] },
  { id: "appearance", group: "groupApp", icon: Palette, offline: true, keywords: ["theme dark light font size language transcript", "主题 深色 浅色 字号 语言 对话视图"] },
  { id: "general", group: "groupApp", icon: Cog, offline: true, keywords: ["keep awake sleep archive pull request suggestion shortcut", "休眠 归档 PR 建议 快捷键"] },
  { id: "notifications", group: "groupApp", icon: Bell, offline: true, keywords: ["notifications push WeCom Feishu Lark DingTalk webhook bot", "通知 推送 企业微信 飞书 钉钉 群机器人 Webhook"] },
  { id: "agent", group: "groupAgent", icon: Settings2, keywords: ["default model reply language output style explanatory learning subagent member auxiliary title efficiency cost cache retention auto compact window subagent effort service tier flex priority preset economy balanced max custom intelligence boost critic verifier verification gate pre-completion context rot ceiling ultra guidance flash command shell", "默认模型 回复语言 中文 英文 回复风格 讲解 学习 子代理 成员 辅助模型 标题 效率 成本 缓存保留 自动压缩窗口 子代理强度 服务层级 省钱 均衡 极致性能 自定义 智能增幅 增幅 提智 极限超频 超频 验证门控 自检 复核 上下文防腐 防腐 认知引导 命令 shell"] },
  { id: "agents", group: "groupAgent", icon: Bot, keywords: ["subagents custom agents members delegate reviewer instructions tools model plugin claude agent files", "子代理 自定义 智能体 成员 派活 审查 说明 工具 模型 插件 Claude Code 代理文件"] },
  { id: "styles", group: "groupAgent", icon: PenLine, keywords: ["output styles reply tone format custom explanatory learning claude code", "回复风格 输出风格 语气 格式 自定义 讲解 学习 结论"] },
  { id: "providers", group: "groupAgent", icon: Brain, offline: true, keywords: ["model API key endpoint OpenAI Anthropic", "模型 密钥 接口"] },
  { id: "modality", group: "groupAgent", icon: SlidersHorizontal, keywords: ["image audio vision speech generate generation edit editing enhance enhancement upscale restore denoise sharpen background colorize understand understanding", "图片 图像 语音 视觉 图像生成 生成 图像编辑 编辑 图像增强 增强 高清放大 放大 修复 降噪 锐化 去背 上色 图像理解 理解"] },
  { id: "memory", group: "groupAgent", icon: BookMarked, keywords: ["memory remember sessions preferences", "记忆 记住 跨会话 偏好"] },
  { id: "permissions", group: "groupAgent", icon: ShieldCheck, keywords: ["allow deny rules tools sandbox", "允许 拒绝 规则 工具 沙箱"] },
  { id: "mcp", group: "groupExtensions", icon: Wrench, keywords: ["server tools", "服务器 工具"] },
  { id: "hooks", group: "groupExtensions", icon: Webhook, keywords: ["hooks commands PreToolUse PostToolUse Stop UserPromptSubmit SessionStart scripts claude code", "钩子 命令 脚本 调用工具前 工具后 回合结束 发出消息 会话开始 自动运行"] },
  { id: "plugins", group: "groupExtensions", icon: Plug, keywords: ["extension install", "扩展 安装"] },
  { id: "skills", group: "groupExtensions", icon: Box, keywords: ["skill instructions", "技能 指令"] },
  { id: "web", group: "groupExtensions", icon: Globe, keywords: ["search fetch browse", "搜索 抓取 联网"] },
  { id: "computer", group: "groupExtensions", icon: MousePointerClick, keywords: ["computer use desktop apps control accessibility screen recording mac", "电脑操作 桌面 应用 控制 辅助功能 屏幕录制"] },
  { id: "gitlab", group: "groupExtensions", icon: Gitlab, keywords: ["merge request pipeline CI token", "合并请求 流水线 令牌"] },
  { id: "archived", group: "groupHistory", icon: Archive, keywords: ["archive restore sessions", "归档 恢复 会话"] },
  { id: "storage", group: "groupHistory", icon: HardDrive, keywords: ["storage disk space size worktrees clean up free", "存储 磁盘空间 占用 大小 工作树 清理 释放"] },
  { id: "diagnostics", group: "groupHistory", icon: Activity, keywords: ["logs logging debug", "日志 调试"] },
]

export type SettingOption = { value: string | number; label: Bilingual | TranslationKey; icon?: Component }

type Base = {
  id: string
  page: "appearance" | "general"
  label: Bilingual
  description?: Bilingual
  keywords?: Bilingual
  /** Whether the row applies here; absent means always. */
  available?: () => boolean
}

/**
 * A preference row: a switch, segmented buttons, a drop-down or a recorded
 * global shortcut, read and written through the store that keeps it.
 */
export type Setting =
  | Base & { control: "switch"; get: () => boolean; set: (value: boolean) => void }
  | Base & { control: "buttons" | "select"; options: readonly SettingOption[]; get: () => string | number; set: (value: string | number) => void }
  | Base & { control: "shortcut"; fallback: string; failed: () => boolean; get: () => string; set: (value: string) => void }

const FONT_SIZES = [12, 13, 14, 15, 16, 18] as const

export const SETTINGS: readonly Setting[] = [
  {
    id: "theme", page: "appearance", control: "buttons", label: ["Theme", "主题"], keywords: ["dark light mode color", "深色 浅色 模式 配色"],
    options: [{ value: "light", label: ["Light", "浅色"], icon: Sun }, { value: "dark", label: ["Dark", "深色"], icon: Moon }, { value: "system", label: ["System", "跟随系统"], icon: Monitor }],
    get: () => useAppearanceStore().theme,
    set: (value) => { if (value === "light" || value === "dark" || value === "system") useAppearanceStore().theme = value },
  },
  {
    id: "surface", page: "appearance", control: "buttons", label: ["Canvas tone", "画布色调"],
    description: ["Studio Neutral uses warm paper & charcoal surfaces (Claude Code style) for comfortable long reading; Lake Tint adds Lacus's signature ice-blue tint.", "静谧纸感采用暖纸白与中性炭黑画布（Claude Code 风格），长时间阅读代码与 Diff 更舒适；湖水微蓝保留 Lacus 品牌冷蓝底色。"],
    keywords: ["surface canvas neutral paper warm lake tint claude", "画布 色调 纸感 中性 湖水 暖色"],
    options: [{ value: "neutral", label: ["Studio Neutral", "静谧纸感"] }, { value: "lake", label: ["Lake Tint", "湖水微蓝"] }],
    get: () => useAppearanceStore().surface,
    set: (value) => { if (value === "neutral" || value === "lake") useAppearanceStore().surface = value },
  },
  {
    id: "font-size", page: "appearance", control: "buttons", label: ["UI font size", "界面字号"], description: ["Scales the entire interface, including controls and chat text.", "缩放整个界面，包括控件和聊天文本。"], keywords: ["zoom scale text", "缩放 文字 大小"],
    options: FONT_SIZES.map((size) => ({ value: size, label: [String(size), String(size)] as const })),
    get: () => useAppearanceStore().fontSize,
    set: (value) => { if (typeof value === "number") useAppearanceStore().fontSize = value },
  },
  {
    id: "transcript-view", page: "appearance", control: "buttons", label: ["Default transcript view", "默认对话视图"],
    description: ["Normal folds the agent's work into summaries, Thinking shows its thinking, Verbose opens every step. A session's ⋯ menu changes only that session.", "标准把 Agent 的工作折叠成摘要，思考展开思考过程，详细展开每一步。会话的“⋯”菜单只改该会话。"],
    keywords: ["normal thinking verbose", "标准 思考 详细"],
    options: TRANSCRIPT_VIEWS.map((view) => ({ value: view, label: `transcript.${view}` as const })),
    get: () => usePreferencesStore().transcriptView,
    set: (value) => { if (TRANSCRIPT_VIEWS.includes(value as TranscriptView)) usePreferencesStore().transcriptView = value as TranscriptView },
  },
  {
    id: "mask-secrets", page: "appearance", control: "switch", label: ["Hide secrets in messages", "隐藏消息里的密钥"],
    description: ["Keys, tokens and passwords in messages and tool output show only their first 8 characters. Copying still gives the original.", "消息和工具输出里的密钥、令牌和密码只显示前 8 位，复制时仍是原文。"],
    keywords: ["mask secret key token password api", "打码 密钥 令牌 密码"],
    get: () => usePreferencesStore().maskSecrets,
    set: (value) => { usePreferencesStore().maskSecrets = value },
  },
  {
    id: "language", page: "appearance", control: "select", label: ["Language", "语言"], keywords: ["locale English Chinese", "界面语言 英文 中文"],
    options: [{ value: "", label: ["System default", "跟随系统"] }, { value: "en", label: ["English", "English"] }, { value: "zh-CN", label: ["简体中文", "简体中文"] }],
    get: () => useAppearanceStore().language,
    set: (value) => { if (value === "" || value === "en" || value === "zh-CN") void useAppearanceStore().selectLanguage(value) },
  },
  {
    id: "keep-awake", page: "general", control: "switch", label: ["Keep the computer awake while sessions run", "运行时防止休眠"],
    description: ["While a session runs, the computer does not sleep on its own, so long tasks can finish. The display can still turn off, and closing the lid still sleeps the computer.", "有会话运行时，电脑不会自动休眠，长任务可以跑完。显示器仍会关闭，合上笔记本盖子仍会休眠。"],
    keywords: ["sleep caffeinate", "睡眠 不休眠"],
    available: () => inDesktop,
    get: () => usePreferencesStore().keepAwake,
    set: (value) => { usePreferencesStore().keepAwake = value },
  },
  {
    id: "menu-bar", page: "general", control: "switch", label: ["Show Lacus in the menu bar", "在菜单栏显示 Lacus"],
    description: ["The menu bar shows how many sessions are in progress and marks the ones waiting on you; its menu opens any of them, even with the window closed.", "菜单栏显示进行中的会话数，有会话等你处理时会标出来；点开菜单可以直接打开会话，窗口关了也行。"],
    keywords: ["menu bar status tray icon", "菜单栏 状态栏 托盘 图标"],
    available: () => inDesktop,
    get: () => usePreferencesStore().menuBar,
    set: (value) => { usePreferencesStore().menuBar = value },
  },
  {
    id: "quick-entry", page: "general", control: "shortcut", label: ["Quick task shortcut", "快速派活快捷键"],
    description: ["Press it in any app to bring up a small box; a task typed there starts in a new session in the folder you worked in last, without leaving the app you are in.", "在任何应用里按下它会弹出一个小输入框；在里面写的任务直接在新会话里开始，默认用最近的文件夹，不用离开当前应用。"],
    keywords: ["global shortcut hotkey quick entry launcher spotlight task", "全局快捷键 热键 快速输入 派活 任务"],
    available: () => inDesktop,
    fallback: QUICK_ENTRY_DEFAULT,
    failed: () => quickEntryFailed.value,
    get: () => usePreferencesStore().quickEntry,
    set: (value) => { usePreferencesStore().quickEntry = value },
  },
  {
    id: "auto-archive", page: "general", control: "switch", label: ["Archive sessions when their pull request or merge request merges or closes", "PR 或合并请求合并、关闭后自动归档"],
    description: ["Archives the sessions on a branch once its open pull request (or GitLab merge request) merges or closes; after a merge, a worktree Lacus created is removed and its branch kept. Sessions with uncommitted changes stay.", "分支上打开的 PR（或 GitLab 合并请求）合并或关闭后，归档在该分支上工作的会话；合并后还会移除 Lacus 创建的工作树，分支保留。有未提交改动的会话不会归档。"],
    keywords: ["pull request merge request worktree", "拉取请求 合并请求 合并 工作树"],
    available: () => ["git.pr", "git.status", "session.archive"].every((method) => useConnectionStore().supports(method)),
    get: () => usePreferencesStore().autoArchive,
    set: (value) => { usePreferencesStore().autoArchive = value },
  },
  {
    id: "auto-compact", page: "general", control: "select", label: ["Auto-compact window", "自动压缩窗口"],
    description: ["New sessions compact their context early, as if the model's window were this size, keeping room for the reply. It only applies when smaller than the model's own window.", "新会话按这个大小提前压缩上下文，并给回复留出空间；比模型自己的上限小时才生效。"],
    keywords: ["compact compaction context window tokens", "压缩 上下文 窗口 token"],
    options: AUTO_COMPACT_WINDOWS.map((tokens) => ({ value: tokens, label: tokens === 0 ? ["Same as the model", "跟随模型"] as const : [`${tokens / 1000}K`, `${tokens / 1000}K`] as const })),
    available: () => useConnectionStore().supports("session.model.update"),
    get: () => usePreferencesStore().autoCompactWindow,
    set: (value) => {
      const tokens = Number(value)
      if (!AUTO_COMPACT_WINDOWS.includes(tokens)) return
      const preferences = usePreferencesStore()
      const previous = preferences.autoCompactWindow
      preferences.autoCompactWindow = tokens
      const connection = useConnectionStore()
      if (!connection.supports("settings.view") || !connection.supports("settings.edit")) return
      void editModelEfficiency({ autoCompactWindow: tokens }).catch(() => {
        if (usePreferencesStore().autoCompactWindow === tokens) usePreferencesStore().autoCompactWindow = previous
      })
    },
  },
  {
    id: "prompt-suggestion", page: "general", control: "switch", label: ["Suggest the next message", "建议下一条消息"],
    description: ["After a reply, the empty message box shows what you might send next; Tab puts it in the box. Each suggestion is one more request to the session's model.", "回复结束后，空输入框里显示你可能要发的下一条消息，按 Tab 填入。每次建议会多请求一次会话模型。"],
    keywords: ["prompt suggestion next step tab", "提示 建议 下一步 补全"],
    available: () => usePromptSuggestionStore().setting !== undefined,
    get: () => usePromptSuggestionStore().setting?.enabled === true,
    set: (value) => { void usePromptSuggestionStore().setEnabled(value) },
  },
]

/** A page or row the settings search found. */
export type SettingsHit = { page: SettingsPageId; setting?: Setting }

/**
 * The rows, then the pages, whose words hold every word of `query` in either
 * language, each in page order. `pageNames` gives each page's names; rows that
 * do not apply here are left out.
 */
export function searchSettings(query: string, pageNames: (page: SettingsPageId) => string): SettingsHit[] {
  const words = query.toLocaleLowerCase().split(/\s+/).filter((word) => word !== "")
  if (words.length === 0) return []
  const matches = (...texts: (Bilingual | string | undefined)[]): boolean => {
    const haystack = texts.flat().filter((text) => text !== undefined).join(" ").toLocaleLowerCase()
    return words.every((word) => haystack.includes(word))
  }
  const rows = SETTINGS_PAGES.flatMap((page) => SETTINGS
    .filter((setting) => setting.page === page.id && (setting.available?.() ?? true) && matches(setting.label, setting.description, setting.keywords))
    .map((setting) => ({ page: page.id, setting })))
  return [...rows, ...SETTINGS_PAGES.filter((page) => matches(pageNames(page.id), page.keywords)).map((page) => ({ page: page.id }))]
}
