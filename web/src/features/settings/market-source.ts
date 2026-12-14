/** The Claude Code plugin marketplace, added by a GitHub owner/repo. */
export const OFFICIAL_MARKET = "anthropics/claude-plugins-official"

const CATEGORY_LABELS = new Map<string, string>([
  ["development", "开发"],
  ["productivity", "效率"],
  ["database", "数据库"],
  ["monitoring", "监控"],
  ["security", "安全"],
  ["design", "设计"],
  ["deployment", "部署"],
  ["automation", "自动化"],
  ["learning", "学习"],
  ["location", "位置"],
  ["testing", "测试"],
  ["math", "数学"],
  ["migration", "迁移"],
])

/** A marketplace category as the interface shows it: Claude Code's ids in Chinese for the Chinese interface, others as they are. */
export function categoryLabel(category: string, chinese: boolean): string {
  return chinese ? CATEGORY_LABELS.get(category.toLocaleLowerCase()) ?? category : category
}

/**
 * What the user typed as a marketplace source, as `plugin.market.add` takes it:
 * an absolute folder, a Git URL, an SSH address, or a GitHub owner/repo.
 * Undefined for anything else.
 */
export function marketSource(text: string): Record<string, string> | undefined {
  const value = text.trim()
  if (value === "") return undefined
  if (value.startsWith("/") || /^[A-Za-z]:[\\/]/.test(value)) return { path: value }
  if (value.includes("://")) return { git: value }
  const ssh = /^([^@\s/]+)@([^:\s/]+):(.+)$/.exec(value)
  if (ssh !== null) {
    const [, user, host, path] = ssh
    if (user !== undefined && host !== undefined && path !== undefined) return { git: `ssh://${user}@${host}${path.startsWith("/") ? "" : "/"}${path}` }
  }
  const repo = /^([A-Za-z0-9._-]+)\/([A-Za-z0-9._-]+?)(?:\.git)?$/.exec(value)
  if (repo !== null) {
    const [, owner, name] = repo
    if (owner !== undefined && name !== undefined) return { github: `${owner}/${name}` }
  }
  return undefined
}
