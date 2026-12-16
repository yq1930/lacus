import { computed, ref } from "vue"
import { defineStore } from "pinia"
import { readAck } from "../rpc/read"
import { readCreatedWorktree, readGitChanges, readGitCommit, readGitDiff, readGitEmpty, readGitLog, readGitShow, readGitStatus, readJobLogs, readPlaces, readPullRequest, type CreatedWorktree, type GitChanges, type GitCommitEntry, type GitCommitResult, type GitCommitShow, type GitDiff, type GitJobLog, type GitPlace, type GitPullRequestView, type GitStatus } from "../rpc/git"
import { useConnectionStore } from "./connection"

/** What Git says about the directories Sessions run in, and the worktrees new Sessions start in. */
export const useGitStore = defineStore("git", () => {
  const connection = useConnectionStore()
  /** Each directory looked up this page load, by path. */
  const places = ref<Record<string, GitPlace>>({})
  const available = computed(() => connection.supports("git.inspect"))
  const changesAvailable = computed(() => connection.supports("git.changes"))
  const discardAvailable = computed(() => connection.supports("git.discard"))
  const logAvailable = computed(() => connection.supports("git.log") && connection.supports("git.show"))
  const asking = new Set<string>()

  /** Looks up the directories not known yet; one request for all of them. */
  async function inspect(paths: readonly string[]): Promise<void> {
    const unknown = [...new Set(paths)].filter((path) => places.value[path] === undefined && !asking.has(path))
    if (!available.value || unknown.length === 0) return
    for (const path of unknown) asking.add(path)
    try {
      const found = await connection.client.call("git.inspect", { paths: unknown }, readPlaces)
      places.value = { ...places.value, ...Object.fromEntries(found.map((place) => [place.path, place])) }
    } catch {
      // Best effort, as its callers do not wait for it: the paths stay unknown and are asked about again.
    } finally {
      for (const path of unknown) asking.delete(path)
    }
  }

  /** The main worktree of the linked worktree rooted at `cwd`; undefined for any other directory. */
  function linkedMain(cwd: string): string | undefined {
    const place = places.value[cwd]
    return place?.root === cwd && place.main !== undefined && place.main !== cwd ? place.main : undefined
  }

  async function status(cwd: string): Promise<GitStatus> {
    const found = await connection.client.call("git.status", { cwd }, readGitStatus)
    const known = places.value[cwd]
    if (known !== undefined && known.branch !== found.branch) {
      const { branch: _, ...rest } = known
      places.value = { ...places.value, [cwd]: found.branch === undefined ? rest : { ...rest, branch: found.branch } }
    }
    return found
  }

  function pullRequest(cwd: string): Promise<GitPullRequestView> {
    return connection.client.call("git.pr", { cwd }, readPullRequest, 45_000)
  }

  function changes(cwd: string): Promise<GitChanges> {
    return connection.client.call("git.changes", { cwd }, readGitChanges)
  }

  function diff(cwd: string, path: string, staged = false): Promise<GitDiff> {
    return connection.client.call("git.diff", { cwd, path, staged }, readGitDiff)
  }

  async function stage(cwd: string, options: { paths?: string[]; all?: boolean }): Promise<void> {
    await connection.client.call("git.stage", { cwd, paths: options.paths ?? [], all: options.all === true }, readGitEmpty)
  }

  async function unstage(cwd: string, options: { paths?: string[]; all?: boolean }): Promise<void> {
    await connection.client.call("git.unstage", { cwd, paths: options.paths ?? [], all: options.all === true }, readGitEmpty)
  }

  async function discard(cwd: string, options: { paths?: string[]; all?: boolean; includeUntracked?: boolean }): Promise<void> {
    await connection.client.call("git.discard", { cwd, paths: options.paths ?? [], all: options.all === true, includeUntracked: options.includeUntracked === true }, readGitEmpty)
  }

  function commit(cwd: string, message: string): Promise<GitCommitResult> {
    return connection.client.call("git.commit", { cwd, message }, readGitCommit, 45_000)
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
    places.value = { ...places.value, [created.path]: { path: created.path, root: created.path, main: places.value[cwd]?.main ?? cwd, branch: created.branch } }
    return created
  }

  async function removeWorktree(path: string): Promise<void> {
    await connection.client.call("git.worktree.remove", { path }, readAck, 150_000)
    const { [path]: _, ...rest } = places.value
    places.value = rest
  }

  return { places, available, changesAvailable, discardAvailable, logAvailable, inspect, linkedMain, status, pullRequest, jobLogs, createWorktree, removeWorktree, changes, diff, stage, unstage, discard, commit, log, show }
})
