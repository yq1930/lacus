import { onScopeDispose, ref, watch } from "vue"
import { defineStore } from "pinia"
import { setAppLocale, translate } from "../i18n"
import { onStoredElsewhere } from "./storage-sync"

type Theme = "light" | "dark" | "system"
type Surface = "neutral" | "lake"
type Language = "" | "en" | "zh-CN"
const key = "lacus-web.appearance.v1"

export const useAppearanceStore = defineStore("appearance", () => {
  const theme = ref<Theme>("system")
  const surface = ref<Surface>("neutral")
  const fontSize = ref(14)
  const language = ref<Language>("")
  const error = ref("")
  function restore(stored: Record<string, unknown>): void {
    if (stored.theme === "light" || stored.theme === "dark" || stored.theme === "system") theme.value = stored.theme
    if (stored.surface === "neutral" || stored.surface === "lake") surface.value = stored.surface
    if (typeof stored.fontSize === "number" && [12, 13, 14, 15, 16, 18].includes(stored.fontSize)) fontSize.value = stored.fontSize
    if (stored.language === "" || stored.language === "en" || stored.language === "zh-CN") language.value = stored.language
  }
  try {
    const value: unknown = JSON.parse(localStorage.getItem(key) ?? "null")
    if (value !== null && typeof value === "object" && !Array.isArray(value)) {
      restore(value as Record<string, unknown>)
    }
  } catch { error.value = translate("appearance.readFailed") }

  const systemDark = matchMedia("(prefers-color-scheme: dark)")
  function apply(): void {
    document.documentElement.classList.toggle("dark", theme.value === "dark" || (theme.value === "system" && systemDark.matches))
    document.documentElement.dataset.surface = surface.value
    document.documentElement.style.setProperty("--ui-font-size", String(fontSize.value))
  }
  apply()
  systemDark.addEventListener("change", apply)
  watch([theme, surface, fontSize, language], () => {
    apply()
    error.value = ""
    try {
      const stored = JSON.stringify({ theme: theme.value, surface: surface.value, fontSize: fontSize.value, language: language.value })
      if (localStorage.getItem(key) !== stored) localStorage.setItem(key, stored)
    } catch { error.value = translate("appearance.storageUnavailable") }
  }, { flush: "sync" })

  let languageSeq = 0
  const stopStored = onStoredElsewhere(key, () => {
    let stored: Record<string, unknown> | undefined
    try {
      const value: unknown = JSON.parse(localStorage.getItem(key) ?? "null")
      if (value !== null && typeof value === "object" && !Array.isArray(value)) stored = value as Record<string, unknown>
    } catch { return }
    if (stored === undefined) return
    const previousLanguage = language.value
    restore(stored)
    apply()
    if (language.value !== previousLanguage) {
      ++languageSeq
      void setAppLocale(language.value || navigator.language).catch(() => { error.value = translate("appearance.languageFailed") })
    }
  })

  async function selectLanguage(value: Language): Promise<void> {
    const seq = ++languageSeq
    try {
      await setAppLocale(value || navigator.language)
      if (seq !== languageSeq) return
      language.value = value
      error.value = ""
    } catch {
      if (seq === languageSeq) error.value = translate("appearance.languageFailed")
    }
  }
  onScopeDispose(() => {
    stopStored()
    systemDark.removeEventListener("change", apply)
  })
  return { theme, surface, fontSize, language, selectLanguage, error }
})
