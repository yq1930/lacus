import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { registerHooks, stripTypeScriptTypes } from "node:module"
import test from "node:test"
import { compileScript, parse } from "vue/compiler-sfc"
import { createRenderer, nextTick } from "vue"

globalThis.Document = class {}
globalThis.ShadowRoot = class {}
globalThis.document = { activeElement: null }

registerHooks({
  resolve(specifier, context, next) {
    if (context.parentURL?.endsWith("ArchivedSettings.vue")) {
      if (specifier === "../../stores/connection") return { url: "data:text/javascript,export const useConnectionStore=()=>globalThis.archivedConnection", shortCircuit: true }
      if (specifier === "../../stores/sessions") return { url: "data:text/javascript,export const useSessionsStore=()=>globalThis.archivedSessions;export const workspaceName=(cwd)=>cwd.split('/').at(-1)", shortCircuit: true }
      if (specifier === "../session/composer/composer-drafts") return { url: "data:text/javascript,export const useComposerDrafts=()=>({discardSession(){}})", shortCircuit: true }
      if (specifier === "../../rpc/general-settings") return { url: "data:text/javascript,export const readSavedSessions=(value)=>value", shortCircuit: true }
      if (specifier === "./context") return { url: "data:text/javascript,export const messageFrom=(cause)=>String(cause);export const reloadSettingsOnReconnect=()=>{}", shortCircuit: true }
    }
    if (specifier === "vue-i18n") return { url: "data:text/javascript,export const useI18n=()=>({t:key=>key,locale:{value:'en'}})", shortCircuit: true }
    if (specifier === "vue-router") return { url: "data:text/javascript,export const RouterLink={render:()=>null}", shortCircuit: true }
    if (specifier.endsWith(".vue") && !specifier.endsWith("ArchivedSettings.vue") && !specifier.endsWith("UiSelect.vue")) return { url: "data:text/javascript,export default {render:()=>null}", shortCircuit: true }
    try { return next(specifier, context) } catch (error) {
      if (specifier.startsWith(".") && !/\.(ts|vue)$/.test(specifier)) return next(`${specifier}.ts`, context)
      throw error
    }
  },
  load(url, context, next) {
    if (url.endsWith(".ts")) return { format: "module", source: stripTypeScriptTypes(readFileSync(new URL(url), "utf8"), { mode: "transform" }), shortCircuit: true }
    if (url.endsWith("ArchivedSettings.vue") || url.endsWith("UiSelect.vue")) {
      const { descriptor } = parse(readFileSync(new URL(url), "utf8"))
      const id = url.endsWith("UiSelect.vue") ? "ui-select-test" : "settings-archived-test"
      return { format: "module", source: stripTypeScriptTypes(compileScript(descriptor, { id, inlineTemplate: true }).content, { mode: "transform" }), shortCircuit: true }
    }
    return next(url, context)
  },
})

const { default: ArchivedSettings } = await import("../src/features/settings/ArchivedSettings.vue")
const node = (type, text = "") => ({
  type, text, children: [], props: {}, parent: undefined, selectedIndex: 0, multiple: false,
  addEventListener() {}, getRootNode() { return {} },
  get options() { return this.children.filter((child) => child.type === "option") },
})
const renderer = createRenderer({
  createElement: (type) => node(type), createText: (text) => node("text", text), createComment: (text) => node("comment", text),
  patchProp: (element, key, _, value) => { element.props[key] = value },
  setText: (element, text) => { element.text = text },
  setElementText: (element, text) => { element.text = text; element.children = [] },
  parentNode: (element) => element.parent,
  nextSibling: (element) => element.parent?.children[element.parent.children.indexOf(element) + 1],
  insert(element, parent, anchor) {
    if (element.parent) element.parent.children.splice(element.parent.children.indexOf(element), 1)
    parent.children.splice(anchor ? parent.children.indexOf(anchor) : parent.children.length, 0, element)
    element.parent = parent
  },
  remove(element) {
    if (element.parent) element.parent.children.splice(element.parent.children.indexOf(element), 1)
    element.parent = undefined
  },
})
const all = (element) => [element, ...element.children.flatMap(all)]
const text = (element) => (element.type === "comment" ? "" : element.text) + element.children.map(text).join("")
const of = (root, type) => {
  if (type === "select") {
    return all(root).filter((element) => element.props.role === "combobox").map((trigger) => ({
      ...trigger,
      props: {
        ...trigger.props,
        "onUpdate:modelValue": (value) => {
          const option = all(root).find((element) => element.props.role === "option" && element.props["data-value"] === value)
          option?.props.onClick?.()
        },
      },
    }))
  }
  if (type === "option") return all(root).filter((element) => element.type === "option" || element.props.role === "option")
  return all(root).filter((element) => element.type === type)
}
const flush = async () => { for (let index = 0; index < 12; index++) { await Promise.resolve(); await nextTick() } }
const session = (sessionId, cwd, updatedAt) => ({ sessionId, cwd, updatedAt, title: sessionId, running: false, model: { providerId: "p", modelId: "m" }, createdAt: updatedAt, sequence: 1 })
const catalog = [
  session("alpha-report", "/me/alpha", 1), session("alpha-notes", "/me/alpha", 2), session("beta-plan", "/me/beta", 3), session("loose", "", 4),
]

function mount() {
  const calls = [], unarchived = []
  globalThis.archivedConnection = { supports: () => true, client: { call: async (method, params) => {
    calls.push({ method, params })
    const sessions = catalog.filter((item) => (!params.query || item.title.includes(params.query)) && (!params.cwd || item.cwd === params.cwd))
    return { sessions, nextCursor: undefined }
  } } }
  globalThis.archivedSessions = { isScratch: () => false, setArchived: async (...args) => { unarchived.push(args) } }
  const root = node("root")
  const app = renderer.createApp(ArchivedSettings)
  app.mount(root)
  return { root, app, calls, unarchived }
}

test("archived chats are grouped under their folder with a count, and the search box searches as you type", async () => {
  const { root, app, calls } = mount()
  try {
    await flush()
    assert.deepEqual(calls[0], { method: "session.catalog", params: { limit: 50, archived: true } })
    assert.deepEqual(of(root, "h3").map(text), ["alpha", "beta", "No folder"])
    assert.deepEqual(of(root, "span").filter((element) => element.props.class === "archived-count").map(text), ["2 chats", "1 chat", "1 chat"])
    assert.deepEqual(of(root, "option").map(text), ["All folders", "alpha", "beta"])
    assert.deepEqual(of(root, "time").map((element) => element.text), ["January 1, 1970, 08:00", "January 1, 1970, 08:00", "January 1, 1970, 08:00", "January 1, 1970, 08:00"])

    of(root, "input")[0].props["onUpdate:modelValue"]("report")
    await flush()
    assert.equal(calls.length, 1)
    await new Promise((resolve) => { setTimeout(resolve, 300) })
    await flush()
    assert.deepEqual(calls[1], { method: "session.catalog", params: { limit: 50, archived: true, query: "report" } })
    assert.deepEqual(of(root, "strong").map(text), ["alpha-report"])
  } finally { app.unmount() }
})

test("choosing a folder searches inside it, keeps the other folders in the menu, and Unarchive removes the chat", async () => {
  const { root, app, calls, unarchived } = mount()
  try {
    await flush()
    of(root, "select")[0].props["onUpdate:modelValue"]("/me/alpha")
    await flush()
    assert.deepEqual(calls[1], { method: "session.catalog", params: { limit: 50, archived: true, cwd: "/me/alpha" } })
    assert.deepEqual(of(root, "option").map(text), ["All folders", "alpha", "beta"])
    assert.deepEqual(of(root, "strong").map(text), ["alpha-report", "alpha-notes"])

    await of(root, "button").find((element) => text(element) === "Unarchive" && element.props.disabled === false).props.onClick()
    await flush()
    assert.deepEqual(unarchived, [["alpha-report", false]])
    assert.deepEqual(of(root, "strong").map(text), ["alpha-notes"])
  } finally { app.unmount() }
})
