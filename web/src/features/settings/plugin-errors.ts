/** Plugin and marketplace error codes translated for the interface. */
import { RpcError } from "../../rpc/client"
import { messageFrom } from "./context"

const MESSAGES = new Map<string, string>([
  ["invalid_params", "插件请求无效，请检查必填项"],
  ["invalid_source", "请填写本地目录、GitHub 的 owner/repo，或以 https:// 或 ssh:// 开头的 Git 地址，并检查来源和引用"],
  ["invalid_id", "安装 ID 只能由 1–64 个小写字母、数字、下划线或连字符组成，且不能是 builtin 或 default"],
  ["invalid_manifest", "插件清单无效（lacus-plugin.json 或 .claude-plugin/plugin.json），请检查清单及其中的路径"],
  ["invalid_market", "不是插件市场：缺少 .claude-plugin/marketplace.json，或文件无效"],
  ["plugin_exists", "这个安装 ID 已存在"],
  ["market_exists", "已经添加过同名的插件市场"],
  ["plugin_not_found", "插件不存在或已停用，请刷新列表"],
  ["market_not_found", "插件市场不存在，请刷新列表"],
  ["plugin_locked", "这个插件已锁定，不能停用或替换"],
  ["not_updatable", "本地插件不能从 Git 更新，请改用重新加载"],
  ["unsupported_source", "暂不支持这个插件的来源类型"],
  ["unsupported_plugin", "这个插件里没有 Lacus 现在能运行的技能、命令、子代理、MCP 服务器、钩子、语言服务器或插件代码"],
  ["not_removable", "内置插件和默认插件不能移除"],
  ["not_reloadable", "内置插件需要重新构建，请改用替换"],
  ["name_changed", "插件名称变了，请把这个来源当作新插件安装"],
  ["path_outside_plugins", "插件目录不在受管目录内，或包含符号链接"],
  ["acquire_failed", "获取插件失败，请检查 Git 访问和文件权限"],
  ["record_unreadable", "无法读取插件配置"],
])

/** The message for a plugin or marketplace failure: the server's English text, or its Chinese translation for a known code. */
export function pluginErrorMessage(cause: unknown, s: (english: string, chinese: string) => string): string {
  if (cause instanceof RpcError) {
    const chinese = cause.appError === undefined ? undefined : MESSAGES.get(cause.appError)
    if (chinese !== undefined) return s(cause.message, chinese)
  }
  return messageFrom(cause)
}
