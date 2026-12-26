import type { GitChangedFile } from "../../../rpc/git"

/** Backend `git.stage` / `git.unstage` cap explicit paths per call at 200. */
export const MAX_GIT_STAGE_PATHS = 200

/** Runs a stage/unstage mutation in sequential 200-path chunks to respect backend limits. */
export async function runStageBatched(
  entries: readonly (string | GitChangedFile)[],
  apply: (batch: string[]) => Promise<void>,
): Promise<void> {
  let batch: string[] = []
  for (const entry of entries) {
    const paths =
      typeof entry === "string"
        ? [entry]
        : entry.status === "R" && entry.oldPath
          ? [entry.oldPath, entry.path]
          : [entry.path]
    if (batch.length > 0 && batch.length + paths.length > MAX_GIT_STAGE_PATHS) {
      await apply(batch)
      batch = []
    }
    batch.push(...paths)
  }
  if (batch.length > 0) await apply(batch)
}
