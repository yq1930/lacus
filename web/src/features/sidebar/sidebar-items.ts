import type { Component } from "vue"
import { CalendarClock, Puzzle, Search } from "lucide-vue-next"
import { SIDEBAR_ITEMS, type SidebarItem } from "../../stores/ui"

/** How each sidebar shortcut is named and drawn: at the top of the sidebar, under More, and in Edit sidebar. */
export const SIDEBAR_ITEM_META: Record<SidebarItem, { label: string; icon: Component }> = {
  search: { label: "common.search", icon: Search },
  plugins: { label: "sidebar.plugins", icon: Puzzle },
  schedules: { label: "schedules.title", icon: CalendarClock },
}

/** The shortcuts this backend offers, in the sidebar's order: scheduled tasks need its schedules. */
export function offeredSidebarItems(connection: { supports(method: string): boolean }): SidebarItem[] {
  return SIDEBAR_ITEMS.filter((item) => item !== "schedules" || connection.supports("schedule.list"))
}
