import { computed, ref } from "vue"
import { defineStore } from "pinia"
import { arr, bool, obj, optStr, str } from "../rpc/read-core"
import { useConnectionStore } from "./connection"
import { useGitStore } from "./git"

/**
 * An environment the service keeps (`environment.*`): a folder, the name it goes by, more folders
 * that are its Sessions' workspace too, and the variables their processes get.
 */
export type Environment = { folder: string; name: string; additionalDirectories: string[]; env: Record<string, string> }

/** Whether a path is a directory, and the instruction file its Sessions read (`AGENTS.md`, or Claude Code's `CLAUDE.md` where there is none), short of the user's own. */
export type FolderFacts = { path: string; directory: boolean; instructions?: string }

function readEnvironment(value: unknown, at: string): Environment {
  const source = obj(value, at)
  const env = obj(source.env ?? {}, `${at}.env`)
  return {
    folder: str(source, "folder", at),
    name: str(source, "name", at),
    additionalDirectories: arr(source.additionalDirectories ?? [], `${at}.additionalDirectories`).map((item, index) => {
      if (typeof item !== "string") throw new Error(`${at}.additionalDirectories[${index}] must be a string`)
      return item
    }),
    env: Object.fromEntries(Object.keys(env).map((name) => [name, str(env, name, `${at}.env`)])),
  }
}

function readList(value: unknown): Environment[] {
  return arr(obj(value, "environment.list").environments, "environment.list.environments").map((item, index) => readEnvironment(item, `environment.list.environments[${index}]`))
}

function readFacts(value: unknown): FolderFacts[] {
  return arr(obj(value, "environment.inspect").folders, "environment.inspect.folders").map((item, index) => {
    const at = `environment.inspect.folders[${index}]`
    const source = obj(item, at)
    const instructions = optStr(source, "instructions", at)
    return { path: str(source, "path", at), directory: bool(source, "directory", at), ...(instructions === undefined ? {} : { instructions }) }
  })
}

export const useEnvironmentsStore = defineStore("environments", () => {
  const list = ref<Environment[]>([])
  const byFolder = computed(() => new Map(list.value.map((environment) => [environment.folder, environment])))
  let refreshing: Promise<void> | undefined
  let seq = 0

  /** Reloads the list; without the methods (an older service) there are none. */
  function refresh(): Promise<void> {
    const connection = useConnectionStore()
    if (!connection.supports("environment.list")) return Promise.resolve()
    if (refreshing !== undefined) return refreshing
    const mySeq = ++seq
    const request = connection.client.call("environment.list", {}, readList)
      .then((environments) => { if (mySeq === seq) list.value = environments })
      .catch(() => { /* the list stays as it was */ })
      .finally(() => { if (refreshing === request) refreshing = undefined })
    refreshing = request
    return refreshing
  }

  /** The environment a Session in `cwd` starts in: the folder's own, or its main worktree's. */
  function forWorkspace(cwd: string): Environment | undefined {
    if (cwd === "") return undefined
    return byFolder.value.get(cwd) ?? byFolder.value.get(useGitStore().linkedMain(cwd) ?? "")
  }

  async function save(environment: Environment): Promise<Environment> {
    ++seq
    const saved = await useConnectionStore().client.call("environment.save", environment, (value) => readEnvironment(value, "environment.save"))
    // Invalidate any list that was requested while the save was in flight.
    ++seq
    refreshing = undefined
    list.value = [...list.value.filter((other) => other.folder !== saved.folder), saved]
    return saved
  }

  async function remove(folder: string): Promise<void> {
    ++seq
    await useConnectionStore().client.call("environment.delete", { folder }, () => undefined)
    // Invalidate any list that was requested while the delete was in flight.
    ++seq
    refreshing = undefined
    list.value = list.value.filter((other) => other.folder !== folder)
  }

  function inspect(paths: string[]): Promise<FolderFacts[]> {
    return useConnectionStore().client.call("environment.inspect", { paths }, readFacts)
  }

  /** Creates an empty `AGENTS.md` in the folder (or finds the one there) and answers its path. */
  function createInstructions(folder: string): Promise<string> {
    return useConnectionStore().client.call("environment.instructions.create", { folder }, (value) => str(obj(value, "environment.instructions.create"), "path", "environment.instructions.create"))
  }

  return { list, byFolder, refresh, forWorkspace, save, remove, inspect, createInstructions }
})
