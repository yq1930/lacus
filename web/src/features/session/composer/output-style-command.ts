import { useI18n } from "vue-i18n"
import { useSettingsText } from "../../../i18n/settings-general"
import { OWN_STYLE_PREFIX, readOutputStyleSettings, readOwnOutputStylesSettings, type OwnOutputStyle } from "../../../rpc/general-settings"
import { useConnectionStore } from "../../../stores/connection"
import { useToastStore } from "../../../stores/toast"
import { builtInStyles } from "../../settings/output-styles"

/** A style `/output-style` can choose: the value the setting stores and its name as shown. */
export type NamedStyle = { value: string; name: string }

/**
 * The style `words` name: a built-in one by its code (`default` for the default) or its name in
 * either language, or one of the user's own by its name, letter case aside; undefined when none is.
 */
export function styleNamed(words: string, own: readonly OwnOutputStyle[], shown: (english: string, chinese: string) => string): NamedStyle | undefined {
  const wanted = words.trim().toLocaleLowerCase()
  const english = builtInStyles((text) => text)
  const chinese = builtInStyles((_, text) => text)
  const index = english.findIndex((style, at) => [style.value || "default", style.name, chinese[at]?.name ?? ""].some((name) => name.toLocaleLowerCase() === wanted))
  if (index >= 0) {
    const style = builtInStyles(shown)[index]
    if (style) return { value: style.value, name: style.name }
  }
  const mine = own.find((style) => style.name.toLocaleLowerCase() === wanted)
  return mine ? { value: `${OWN_STYLE_PREFIX}${mine.name}`, name: mine.name } : undefined
}

/**
 * `/output-style <style>`, as Claude Code's: chooses the style Sessions started afterwards write in,
 * from the `output-style` and `output-styles` settings, and says so in a notice. False when nothing
 * was chosen, so the composer gives the words back.
 */
export function useOutputStyleCommand() {
  const { t } = useI18n()
  const s = useSettingsText()
  const connection = useConnectionStore()
  const toast = useToastStore()

  async function choose(words: string): Promise<boolean> {
    try {
      const [choice, own] = await Promise.all([
        connection.client.call("settings.view", { source: "output-style", scope: "user" }, readOutputStyleSettings),
        connection.client.call("settings.view", { source: "output-styles", scope: "user" }, readOwnOutputStylesSettings),
      ])
      const style = styleNamed(words, own.styles, s)
      if (style === undefined) {
        const names = [...builtInStyles(s).map((option) => option.name), ...own.styles.map((option) => option.name)]
        toast.push({ tone: "danger", title: t("composer.outputStyle.unknown", { name: words.trim() }), description: t("composer.outputStyle.choices", { names: names.join(s(", ", "、")) }) })
        return false
      }
      if (choice.style !== style.value) await connection.client.call("settings.edit", { source: "output-style", scope: "user", expectedRevision: choice.revision, document: style.value ? { style: style.value } : {}, clear: [] }, readOutputStyleSettings)
      toast.push({ tone: "success", title: t("composer.outputStyle.set", { name: style.name }), description: t("composer.outputStyle.applies") })
      return true
    } catch (cause) {
      toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
      return false
    }
  }

  return { choose }
}
