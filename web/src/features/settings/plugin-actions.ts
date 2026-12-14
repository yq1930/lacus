import type { PluginEntry } from "../../rpc/general-settings"

type Text = (english: string, chinese: string) => string
type Ask = (text: string, options: { confirmLabel: string; detail: string; variant?: "danger" | "primary" }) => Promise<boolean>
type Run = (method: string, params: Record<string, unknown>) => Promise<void>

/** The implementations that ship with Lacus: compiled in (`builtin`) or among its default plugins (`default`). */
export function shippedCandidate(id: string): boolean {
  return id === "builtin" || id === "default"
}

/**
 * What a plugin row's switch and menu do. `run` makes one PluginManager call;
 * running code that did not ship with Lacus, updating it and removing an
 * installation ask first.
 */
export function pluginActions(s: Text, ask: Ask, run: Run) {
  const trust = s("Plugins run code and configured commands with your user privileges.", "插件会以你的用户权限运行代码和已配置的命令。")
  async function use(plugin: PluginEntry, id: string): Promise<void> {
    if (!shippedCandidate(id) && !await ask(s(`Turn on ${plugin.name}?`, `启用「${plugin.name}」？`), { confirmLabel: s("Turn on", "启用"), detail: trust, variant: "primary" })) return
    await run("plugin.enable", { name: plugin.name, use: id })
  }
  return {
    use,
    async toggle(plugin: PluginEntry): Promise<void> {
      if (plugin.use !== undefined) return run("plugin.disable", { name: plugin.name })
      const id = plugin.candidates[0]?.id
      if (id !== undefined) await use(plugin, id)
    },
    async reload(plugin: PluginEntry): Promise<void> {
      if (plugin.use !== undefined && !shippedCandidate(plugin.use) && !await ask(s(`Reload ${plugin.name}?`, `重新加载「${plugin.name}」？`), { confirmLabel: s("Reload", "重新加载"), detail: trust, variant: "primary" })) return
      await run("plugin.reload", { name: plugin.name })
    },
    async update(id: string): Promise<void> {
      if (!await ask(s(`Update ${id}?`, `更新「${id}」？`), { confirmLabel: s("Update", "更新"), detail: s("Its source is fetched again, and the new code runs with your user privileges.", "会重新获取它的来源，新代码将以你的用户权限运行。"), variant: "primary" })) return
      await run("plugin.update", { id })
    },
    async remove(id: string): Promise<void> {
      if (!await ask(s(`Remove ${id}?`, `移除「${id}」？`), { confirmLabel: s("Remove", "移除"), detail: s("What it provides is withdrawn. Its original source is not deleted.", "它提供的内容会一并撤回，原始来源不会删除。") })) return
      await run("plugin.remove", { id })
    },
  }
}
