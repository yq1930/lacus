/** Backend `git.stage` / `git.unstage` cap explicit paths per call at 200. */
export const MAX_GIT_STAGE_PATHS = 200

/** Runs a stage/unstage mutation in sequential 200-path chunks to respect backend limits. */
export async function runStageBatched(
  paths: readonly string[],
  apply: (batch: string[]) => Promise<void>,
): Promise<void> {
  for (let offset = 0; offset < paths.length; offset += MAX_GIT_STAGE_PATHS) {
    await apply(paths.slice(offset, offset + MAX_GIT_STAGE_PATHS))
  }
}
