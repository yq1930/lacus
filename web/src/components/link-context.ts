import type { ComputedRef, InjectionKey } from "vue"

/**
 * Where a Session's Markdown links lead: a relative path resolves against `base`
 * (the Session's working directory, or the folder of the file a link is in),
 * and with `filePane` a file of the Session's workspace opens in the detail
 * panel's file view. `fromFile` marks a file's own content, whose web pictures
 * load as they would in any Markdown viewer; a reply's wait for the user.
 */
export type LinkContext = { sessionId: string; base: string; filePane: boolean; fromFile?: boolean }

export const LINK_CONTEXT: InjectionKey<ComputedRef<LinkContext | undefined>> = Symbol("link-context")
