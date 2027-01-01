import { computed, ref, watch } from "vue"
import { defineStore } from "pinia"
import { readAck } from "../rpc/read"
import { readCreatedWorktree, readGitChanges, readGitCommit, readGitDiff, readGitEmpty, readGitLog, readGitShow, readGitStatus, readJobLogs, readPlaces, readPullRequest, type CreatedWorktree, type GitChangedFile, type GitChanges, type GitCommitEntry, type GitCommitResult, type GitCommitShow, type GitDiff, type GitJobLog, type GitPlace, type GitPullRequestView, type GitStatus } from "../rpc/git"
import { useConnectionStore } from "./connection"

/** What Git says about the directories Sessions run in, and the worktrees new Sessions start in. */
export const useGitStore = defineStore("git", () => {
  const connection = useConnectionStore()
  /** Each directory looked up this page load, by path. */
  const places = ref<Record<string, GitPlace>>({})
  const available = computed(() => connection.supports("git.inspect"))
  const changesAvailable = computed(() => connection.supports("git.changes"))
  const discardAvailable = computed(() => connection.supports("git.discard"))
  const applyPatchAvailable = computed(() => connection.supports("git.applyPatch"))
  const logAvailable = computed(() => connection.supports("git.log") && connection.supports("git.show"))
  const asking = new Set<string>()
  const pendingForce = new Set<string>()
  /** Each directory's changed files by workspace-relative path, refreshed whenever `changes(cwd)` succeeds. */
  const changedByRoot = ref<Record<string, Readonly<Record<string, string>>>>({})
  /** Per-scope (staged vs unstaged/untracked) status maps so AM/MD/RM/CM diffs keep exact scope status. */
  const stagedByRoot = ref<Record<string, Readonly<Record<string, string>>>>({})
  const unstagedByRoot = ref<Record<string, Readonly<Record<string, string>>>>({})
  /** Maps cwd-relative paths back to repository-root-relative paths returned by `git.changes`, for nested cwds. */
  const repoPathByRoot = ref<Record<string, Readonly<Record<string, string>>>>({})
  /** Bumped whenever a directory's changed files were invalidated by a Git write. */
  const changesRevision = ref<Record<string, number>>({})
  /** Latest `changes` request per normalized directory, so an older reply cannot overwrite a newer one. */
  const changesSeq: Record<string, number> = {}
  /** Normalized repository root last reported for each normalized directory, for cross-subdirectory invalidation. */
  const repoRootByDir: Record<string, string> = {}

  const STATUS_PRIORITY: Record<string, number> = { D: 5, R: 4, C: 4, U: 3, A: 2, "?": 2, M: 1 }

  function normalizeDir(path: string): string {
    return path.replace(/\\/g, "/").replace(/\/+$/, "")
  }

  function relativeToCwd(root: string, cwd: string, path: string): string | undefined {
    const normalizedRoot = normalizeDir(root)
    const normalizedCwd = normalizeDir(cwd)
    const normalizedPath = path.replace(/\\/g, "/").replace(/^(\.\/)+/, "")
    if (normalizedCwd === normalizedRoot) return normalizedPath
    if (!normalizedCwd.startsWith(`${normalizedRoot}/`)) return undefined
    const prefix = normalizedCwd.slice(normalizedRoot.length + 1)
    if (normalizedPath === prefix) return ""
    return normalizedPath.startsWith(`${prefix}/`) ? normalizedPath.slice(prefix.length + 1) : undefined
  }

  function rememberChanges(cwd: string, found: GitChanges): void {
    const map: Record<string, string> = {}
    const stagedMap: Record<string, string> = {}
    const unstagedMap: Record<string, string> = {}
    const repoPaths: Record<string, string> = {}
    const addTo = (target: Record<string, string>, file: GitChangedFile): void => {
      const path = relativeToCwd(found.root, cwd, file.path)
      if (path === undefined || path === "") return
      repoPaths[path] = file.path
      const existing = target[path]
      if (existing === undefined || (STATUS_PRIORITY[file.status] ?? 0) > (STATUS_PRIORITY[existing] ?? 0)) target[path] = file.status
    }
    for (const file of found.staged) { addTo(map, file); addTo(stagedMap, file) }
    for (const file of found.unstaged) { addTo(map, file); addTo(unstagedMap, file) }
    for (const file of found.untracked) { addTo(map, file); addTo(unstagedMap, file) }
    const key = normalizeDir(cwd)
    repoRootByDir[key] = normalizeDir(found.root)
    changedByRoot.value = { ...changedByRoot.value, [key]: map }
    stagedByRoot.value = { ...stagedByRoot.value, [key]: stagedMap }
    unstagedByRoot.value = { ...unstagedByRoot.value, [key]: unstagedMap }
    repoPathByRoot.value = { ...repoPathByRoot.value, [key]: repoPaths }
  }

  /** The changed files last read under `cwd`, keyed by `normalizeDir(cwd)`. */
  function changesFor(cwd: string): Readonly<Record<string, string>> | undefined {
    return changedByRoot.value[normalizeDir(cwd)]
  }

  /** Status of `relative` specifically in the staged or unstaged scope, avoiding AM/MD/RM collapse. */
  function changeStatus(cwd: string, relative: string, staged: boolean): string | undefined {
    const key = normalizeDir(cwd)
    const scoped = staged ? stagedByRoot.value[key] : unstagedByRoot.value[key]
    return scoped?.[relative]
  }

  /** Repository-root-relative path corresponding to `relative` (cwd-relative), when known from `git.changes`. */
  function repoPath(cwd: string, relative: string): string | undefined {
    return repoPathByRoot.value[normalizeDir(cwd)]?.[relative]
  }

  function invalidateChanges(cwd: string): void {
    const key = normalizeDir(cwd)
    const placeRoots = new Map<string, string>()
    for (const [path, place] of Object.entries(places.value)) {
      if (place.root !== undefined) {
        const normalizedRoot = normalizeDir(place.root)
        if (normalizedRoot !== "") placeRoots.set(normalizeDir(path), normalizedRoot)
      }
    }
    const repoRoot = repoRootByDir[key] || placeRoots.get(key) || undefined
    const knownDirs = new Set<string>([
      key,
      ...Object.keys(changedByRoot.value),
      ...Object.keys(stagedByRoot.value),
      ...Object.keys(unstagedByRoot.value),
      ...Object.keys(repoPathByRoot.value),
      ...Object.keys(changesRevision.value),
      ...Object.keys(changesSeq),
      ...Object.keys(repoRootByDir),
      ...placeRoots.keys(),
    ])
    const affected: string[] = []
    for (const dir of knownDirs) {
      const dirRoot = repoRootByDir[dir] || placeRoots.get(dir) || undefined
      let matches = dir === key
      if (!matches) {
        if (repoRoot !== undefined && dirRoot !== undefined) {
          matches = dirRoot === repoRoot
        } else if (repoRoot !== undefined && repoRoot !== "") {
          matches = dir === repoRoot || dir.startsWith(`${repoRoot}/`)
        } else if (dirRoot !== undefined && dirRoot !== "") {
          matches = key === dirRoot || key.startsWith(`${dirRoot}/`)
        }
      }
      if (matches) affected.push(dir)
    }
    const nextRevisions = { ...changesRevision.value }
    for (const dir of affected) nextRevisions[dir] = (nextRevisions[dir] ?? 0) + 1
    changesRevision.value = nextRevisions
    const affectedSet = new Set(affected)
    const prune = (record: Record<string, Readonly<Record<string, string>>>): Record<string, Readonly<Record<string, string>>> | undefined => {
      let changed = false
      const next: Record<string, Readonly<Record<string, string>>> = {}
      for (const [dir, value] of Object.entries(record)) {
        if (affectedSet.has(dir)) changed = true
        else next[dir] = value
      }
      return changed ? next : undefined
    }
    const nextChanged = prune(changedByRoot.value)
    if (nextChanged !== undefined) changedByRoot.value = nextChanged
    const nextStaged = prune(stagedByRoot.value)
    if (nextStaged !== undefined) stagedByRoot.value = nextStaged
    const nextUnstaged = prune(unstagedByRoot.value)
    if (nextUnstaged !== undefined) unstagedByRoot.value = nextUnstaged
    const nextRepoPaths = prune(repoPathByRoot.value)
    if (nextRepoPaths !== undefined) repoPathByRoot.value = nextRepoPaths
  }

  /** Matches the App Server's `git.inspect` per-request path cap (`MAX_PATHS = 200`). */
  const MAX_INSPECT_PATHS = 200
  const placeSeq = new Map<string, number>()

  function bumpPlace(path: string): number {
    const next = (placeSeq.get(path) ?? 0) + 1
    placeSeq.set(path, next)
    return next
  }

  function forgetPlace(path: string): void {
    bumpPlace(path)
    if (places.value[path] !== undefined) {
      const { [path]: _, ...rest } = places.value
      places.value = rest
    }
    const key = normalizeDir(path)
    for (const dir of Object.keys(repoRootByDir)) {
      if (dir === key || (key !== "" && dir.startsWith(`${key}/`))) delete repoRootByDir[dir]
    }
  }

  /** Looks up the directories not known yet (or refreshes them when `force` is true); batches by the server cap. */
  async function inspect(paths: readonly string[], force = false): Promise<void> {
    const unique = [...new Set(paths)].filter((path) => path !== "")
    if (force) {
      for (const path of unique) {
        if (asking.has(path)) pendingForce.add(path)
      }
    }
    const targets = unique.filter((path) => (force || places.value[path] === undefined) && !asking.has(path))
    if (!available.value || targets.length === 0) return
    for (const path of targets) asking.add(path)
    try {
      for (let i = 0; i < targets.length; i += MAX_INSPECT_PATHS) {
        const chunk = targets.slice(i, i + MAX_INSPECT_PATHS)
        const startSeq = new Map(chunk.map((path) => [path, placeSeq.get(path) ?? 0]))
        const found = await connection.client.call("git.inspect", { paths: chunk }, readPlaces)
        const fresh = found.filter((place) => (placeSeq.get(place.path) ?? 0) === (startSeq.get(place.path) ?? 0))
        if (fresh.length > 0) {
          places.value = { ...places.value, ...Object.fromEntries(fresh.map((place) => [place.path, place])) }
        }
      }
    } catch {
      // Best effort, as its callers do not wait for it: the paths stay unknown and are asked about again.
    } finally {
      const retry: string[] = []
      for (const path of targets) {
        asking.delete(path)
        if (pendingForce.delete(path)) retry.push(path)
      }
      if (retry.length > 0 && available.value && connection.phase === "connected") {
        void inspect(retry, true)
      }
    }
  }

  watch(() => connection.phase, (phase, previous) => {
    if (phase === "connected" && previous !== undefined && previous !== "connected") {
      const known = Object.keys(places.value)
      if (known.length > 0) void inspect(known, true)
      const roots = [...new Set([...Object.keys(changedByRoot.value), ...Object.keys(changesRevision.value)])]
      if (roots.length > 0) {
        const nextRevisions = { ...changesRevision.value }
        for (const root of roots) nextRevisions[root] = (nextRevisions[root] ?? 0) + 1
        changesRevision.value = nextRevisions
        changedByRoot.value = {}
        stagedByRoot.value = {}
        unstagedByRoot.value = {}
        repoPathByRoot.value = {}
        for (const dir of Object.keys(repoRootByDir)) delete repoRootByDir[dir]
      }
    }
  })

  /** The main worktree of the linked worktree rooted at `cwd`; undefined for any other directory. */
  function linkedMain(cwd: string): string | undefined {
    const place = places.value[cwd]
    return place?.root === cwd && place.main !== undefined && place.main !== cwd ? place.main : undefined
  }

  async function status(cwd: string): Promise<GitStatus> {
    const startSeq = placeSeq.get(cwd) ?? 0
    const found = await connection.client.call("git.status", { cwd }, readGitStatus)
    const known = places.value[cwd]
    if ((placeSeq.get(cwd) ?? 0) === startSeq && known !== undefined && known.branch !== found.branch) {
      bumpPlace(cwd)
      const { branch: _, ...rest } = known
      places.value = { ...places.value, [cwd]: found.branch === undefined ? rest : { ...rest, branch: found.branch } }
    }
    return found
  }

  function pullRequest(cwd: string): Promise<GitPullRequestView> {
    return connection.client.call("git.pr", { cwd }, readPullRequest, 45_000)
  }

  async function changes(cwd: string): Promise<GitChanges> {
    const key = normalizeDir(cwd)
    const rev = changesRevision.value[key] ?? 0
    const seq = (changesSeq[key] ?? 0) + 1
    changesSeq[key] = seq
    const found = await connection.client.call("git.changes", { cwd }, readGitChanges)
    if ((changesRevision.value[key] ?? 0) === rev && changesSeq[key] === seq) rememberChanges(cwd, found)
    return found
  }

  function diff(cwd: string, path: string, staged = false): Promise<GitDiff> {
    return connection.client.call("git.diff", { cwd, path, staged }, readGitDiff)
  }

  async function stage(cwd: string, options: { paths?: string[]; all?: boolean }): Promise<void> {
    await connection.client.call("git.stage", { cwd, paths: options.paths ?? [], all: options.all === true }, readGitEmpty)
    invalidateChanges(cwd)
  }

  async function unstage(cwd: string, options: { paths?: string[]; all?: boolean }): Promise<void> {
    await connection.client.call("git.unstage", { cwd, paths: options.paths ?? [], all: options.all === true }, readGitEmpty)
    invalidateChanges(cwd)
  }

  async function discard(cwd: string, options: { paths?: string[]; all?: boolean; includeUntracked?: boolean }): Promise<void> {
    await connection.client.call("git.discard", { cwd, paths: options.paths ?? [], all: options.all === true, includeUntracked: options.includeUntracked === true }, readGitEmpty)
    invalidateChanges(cwd)
  }

  async function applyPatch(cwd: string, path: string, patch: string, mode: "stage" | "unstage" | "discard"): Promise<void> {
    await connection.client.call("git.applyPatch", { cwd, path, patch, mode }, readGitEmpty)
    invalidateChanges(cwd)
  }

  async function commit(cwd: string, message: string): Promise<GitCommitResult> {
    const result = await connection.client.call("git.commit", { cwd, message }, readGitCommit, 45_000)
    invalidateChanges(cwd)
    return result
  }

  function log(cwd: string, limit = 15): Promise<GitCommitEntry[]> {
    return connection.client.call("git.log", { cwd, limit }, readGitLog)
  }

  function show(cwd: string, commit: string): Promise<GitCommitShow> {
    return connection.client.call("git.show", { cwd, commit }, readGitShow, 45_000)
  }

  /** The end of each failed job's log of the branch's GitLab merge request. */
  function jobLogs(cwd: string): Promise<GitJobLog[]> {
    return connection.client.call("git.pr.logs", { cwd }, readJobLogs, 90_000)
  }

  async function createWorktree(cwd: string, branch: string): Promise<CreatedWorktree> {
    const created = await connection.client.call("git.worktree.create", { cwd, branch }, readCreatedWorktree, 150_000)
    bumpPlace(created.path)
    places.value = { ...places.value, [created.path]: { path: created.path, root: created.path, main: places.value[cwd]?.main ?? cwd, branch: created.branch } }
    return created
  }

  async function removeWorktree(path: string): Promise<void> {
    await connection.client.call("git.worktree.remove", { path }, readAck, 150_000)
    forgetPlace(path)
  }

  return { places, changedByRoot, changesRevision, changesFor, changeStatus, repoPath, available, changesAvailable, discardAvailable, applyPatchAvailable, logAvailable, inspect, forgetPlace, linkedMain, status, pullRequest, jobLogs, createWorktree, removeWorktree, changes, diff, stage, unstage, discard, applyPatch, commit, log, show }
})
