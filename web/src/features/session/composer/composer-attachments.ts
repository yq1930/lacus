import { computed, type ComputedRef } from "vue"
import { useI18n } from "vue-i18n"
import type { ImageBlock } from "../../../rpc/protocol"
import type { ComposerDraft } from "./composer-drafts"
import { carriesFiles } from "./file-drop"
import { fitImage } from "./image-fit"

/** The files the attachment button offers. */
export const FILE_ACCEPT = "image/png,image/jpeg,image/webp,image/gif,application/pdf,.pdf,.docx,.docm,.xlsx,.xlsm,.pptx,.pptm,text/*,application/json,application/javascript,application/xml,.ts,.tsx,.jsx,.vue,.rs,.go,.py,.php,.sql,.md,.yaml,.yml,.toml,.ini,.sh,.css,.scss,.jsonc,.log,.diff,.patch,.svg"

/** Pastes larger than this (bytes or lines) become Session attachments where the Session stores them. */
const PASTE_BYTES = 4 * 1024
const PASTE_LINES = 50
const MAX_PASTE = 10 * 1024 * 1024
const MAX_ATTACHMENTS = 20
const IMAGE_TYPES = new Set(["image/png", "image/jpeg", "image/webp", "image/gif"])
/** Word, Excel and PowerPoint files, which `read` gives the model as text. */
const OFFICE_FILE = /\.(docx|docm|dotx|dotm|xlsx|xlsm|xltx|xltm|pptx|pptm|potx|potm|ppsx|ppsm)$/i
/** Their older binary formats, which `read` cannot open. */
const OFFICE_LEGACY = /\.(doc|dot|xls|xlt|ppt|pot|pps)$/i
const PDF_MAGIC = [0x25, 0x50, 0x44, 0x46, 0x2d]
const ZIP_MAGIC = [0x50, 0x4b, 0x03, 0x04]
/** An OLE compound file: an encrypted Office file, or a `.doc`, `.xls` or `.ppt`. */
const OLE_MAGIC = [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]

function startsWith(head: Uint8Array, magic: number[]): boolean {
  return magic.every((byte, index) => head[index] === byte)
}

function count(target: ComposerDraft): number {
  return target.images.length + target.pastes.length + target.files.length
}

/**
 * The draft's attachments: pasted, dropped or chosen images, PDFs, Word, Excel
 * and PowerPoint files, and text files,
 * and long pastes kept aside, within the CLI's limits. `enabled` is false where a
 * draft carries no attachments; `storesPastes` is true where the Session stores
 * text attachments. A read that finishes after the draft changed still lands on
 * the draft that started it.
 */
export function useComposerAttachments(draft: ComputedRef<ComposerDraft>, options: { enabled: () => boolean; storesPastes: () => boolean }) {
  const { t } = useI18n()
  const images = computed({ get: () => draft.value.images, set: (value) => { draft.value.images = value } })
  const pastes = computed({ get: () => draft.value.pastes, set: (value) => { draft.value.pastes = value } })
  const files = computed({ get: () => draft.value.files, set: (value) => { draft.value.files = value } })
  const empty = computed(() => images.value.length === 0 && pastes.value.length === 0 && files.value.length === 0)

  async function readImage(file: File): Promise<{ url: string; block: ImageBlock }> {
    const image = await fitImage(file).catch(() => { throw new Error(t("composer.imageReadFailed")) })
    return new Promise((resolve, reject) => {
      const reader = new FileReader()
      reader.onload = () => {
        const url = String(reader.result)
        resolve({ url, block: { type: "image", source: { type: "base64", mediaType: image.type, data: url.slice(url.indexOf(",") + 1) } } })
      }
      reader.onerror = () => reject(reader.error ?? new Error(t("composer.imageReadFailed")))
      reader.readAsDataURL(image)
    })
  }

  /** A PDF's or an Office file's bytes as base64, once its first bytes show it is one. */
  async function readDocument(file: File, magic: number[]): Promise<string> {
    const head = new Uint8Array(await file.slice(0, 8).arrayBuffer())
    if (startsWith(head, OLE_MAGIC) && magic === ZIP_MAGIC) throw new Error(t("composer.officeLegacy", { name: file.name }))
    if (!startsWith(head, magic)) throw new Error(t("composer.unsupportedFile", { name: file.name }))
    return new Promise((resolve, reject) => {
      const reader = new FileReader()
      reader.onload = () => {
        const url = String(reader.result)
        resolve(url.slice(url.indexOf(",") + 1))
      }
      reader.onerror = () => reject(reader.error ?? new Error(t("composer.unsupportedFile", { name: file.name })))
      reader.readAsDataURL(file)
    })
  }

  async function addFiles(selected: File[]): Promise<void> {
    const target = draft.value
    const textAllowed = options.storesPastes()
    target.reading++
    target.error = ""
    try {
      for (const file of selected) {
        if (count(target) >= MAX_ATTACHMENTS) { target.error = t("composer.attachmentLimit"); break }
        if (file.size > MAX_PASTE) { target.error = t("composer.fileTooLarge", { name: file.name }); continue }
        try {
          if (IMAGE_TYPES.has(file.type)) {
            const image = await readImage(file)
            if (target.images.reduce((size, item) => size + item.block.source.data.length, 0) + image.block.source.data.length > MAX_PASTE) { target.error = t("composer.imagesTooLarge"); continue }
            if (count(target) < MAX_ATTACHMENTS) target.images = [...target.images, { id: ++target.nextId, ...image }]
          } else if (textAllowed && (file.type === "application/pdf" || /\.pdf$/i.test(file.name))) {
            const pdfBase64 = await readDocument(file, PDF_MAGIC)
            if (count(target) < MAX_ATTACHMENTS) target.files = [...target.files, { id: ++target.nextId, name: file.name, text: "", pdfBase64 }]
          } else if (textAllowed && OFFICE_FILE.test(file.name)) {
            const officeBase64 = await readDocument(file, ZIP_MAGIC)
            if (count(target) < MAX_ATTACHMENTS) target.files = [...target.files, { id: ++target.nextId, name: file.name, text: "", officeBase64 }]
          } else if (textAllowed && OFFICE_LEGACY.test(file.name)) {
            throw new Error(t("composer.officeLegacy", { name: file.name }))
          } else {
            if (!textAllowed || /\.(pdf|docx?|xlsx?|pptx?|zip|gz|7z|rar|exe|dmg|mp[34]|mov|wav|bin)$/i.test(file.name) || (file.type.startsWith("image/") && file.type !== "image/svg+xml")) throw new Error(t("composer.unsupportedFile", { name: file.name }))
            const bytes = await file.arrayBuffer()
            const value = new TextDecoder("utf-8", { fatal: true }).decode(bytes)
            if (value.length === 0) throw new Error(t("composer.emptyFile", { name: file.name }))
            if (value.includes("\0")) throw new Error(t("composer.unsupportedFile", { name: file.name }))
            if (new TextEncoder().encode(JSON.stringify(value)).length > 12 * 1024 * 1024) { target.error = t("composer.fileTooLarge", { name: file.name }); continue }
            if (count(target) < MAX_ATTACHMENTS) target.files = [...target.files, { id: ++target.nextId, name: file.name, text: value }]
          }
        } catch (cause) { target.error = cause instanceof TypeError ? t("composer.unsupportedFile", { name: file.name }) : cause instanceof Error ? cause.message : t("composer.imageReadFailed") }
      }
    } finally { target.reading-- }
  }

  function addPaste(value: string): void {
    const target = draft.value
    if (new TextEncoder().encode(value).length > MAX_PASTE) {
      target.error = t("composer.pasteTooLarge")
      return
    }
    if (new TextEncoder().encode(JSON.stringify(value)).length > 12 * 1024 * 1024) { target.error = t("composer.messageTooLarge"); return }
    if (count(target) >= MAX_ATTACHMENTS) { target.error = t("composer.attachmentLimit"); return }
    target.pastes = [...target.pastes, { id: ++target.nextId, text: value }]
  }

  /** Files on the clipboard become attachments; a long text paste is kept aside where the Session stores it. */
  function onPaste(event: ClipboardEvent): void {
    if (!options.enabled()) return
    const attached = [...(event.clipboardData?.files ?? [])]
    if (attached.length > 0) {
      event.preventDefault()
      void addFiles(attached)
      return
    }
    const value = event.clipboardData?.getData("text/plain") ?? ""
    if (options.storesPastes()) {
      const lines = value === "" ? 0 : (value.match(/\n/g)?.length ?? 0) + 1
      if (new TextEncoder().encode(value).length > PASTE_BYTES || lines > PASTE_LINES) {
        event.preventDefault()
        addPaste(value)
      }
    }
  }

  /** Files dropped on the composer attach; dragged text drops into the field as text. */
  function onDrop(event: DragEvent): void {
    if (!carriesFiles(event)) return
    event.preventDefault()
    if (!options.enabled()) return
    void addFiles([...(event.dataTransfer?.files ?? [])])
  }

  function choose(event: Event): void {
    const input = event.target as HTMLInputElement
    void addFiles([...(input.files ?? [])])
    input.value = ""
  }

  return {
    images, pastes, files, empty, onPaste, onDrop, choose, add: addFiles,
    removeImage: (id: number) => { images.value = images.value.filter((image) => image.id !== id) },
    removePaste: (id: number) => { pastes.value = pastes.value.filter((paste) => paste.id !== id) },
    updatePaste: (id: number, text: string) => { pastes.value = pastes.value.map((paste) => paste.id === id ? { ...paste, text } : paste) },
    removeFile: (id: number) => { files.value = files.value.filter((file) => file.id !== id) },
  }
}
