/**
 * The workspace path a Markdown link points at, or undefined when the browser
 * can open the href itself (http(s) in a new tab, mailto:, an in-page anchor).
 *
 * A path has nowhere to go here: `docs/packages/cli/README.md` resolves against
 * the chat URL and a click would leave the session for a not-found page.
 */
const URL_SCHEME = /^[a-z][a-z\d+.-]*:/i
/** `C:/…` and `C:\…` are Windows paths, not a one-letter URL scheme. */
const WINDOWS_DRIVE = /^[a-z]:[\\/]/i
/** Root-level `filename.ext:line[:col]` links (e.g. `README.md:10`, `Cargo.toml:14:5`) are file links, not URL schemes. */
const FILE_LINE = /^[^/:?#]+\.[a-z\d]+:\d+(?::\d+)?(?:[?#].*)?$/i

function decodePath(value: string): string {
  try {
    return decodeURIComponent(value)
  } catch {
    return value
  }
}
/** `file:` URLs give a Windows drive a leading slash (`/C:/…`); the path starts at the drive. */
function localPath(value: string): string {
  return /^\/[a-z]:[\\/]/i.test(value) ? value.slice(1) : value
}

export function markdownLinkPath(href: string): string | undefined {
  if (href === "" || href.startsWith("#")) return undefined
  if (href.startsWith("file:")) {
    const raw = href.replace(/^file:(?:\/\/(?:localhost)?)?/i, "").split(/[?#]/)[0] ?? ""
    const path = localPath(raw)
    return path === "" ? undefined : decodePath(path)
  }
  if (WINDOWS_DRIVE.test(href) || FILE_LINE.test(href)) return decodePath(href.split(/[?#]/)[0] ?? href)
  if (URL_SCHEME.test(href)) return undefined
  return decodePath(href.split(/[?#]/)[0] ?? href)
}

/** The terminal a `#terminal/ID` link names: the model points the user at one of the Session's terminals. */
export function markdownLinkTerminal(href: string): string | undefined {
  return /^#terminal\/([A-Za-z0-9-]+)$/.exec(href)?.[1]
}

/** The lines a link's `#L12` or `#L12-L20` fragment names. */
export function markdownLinkLines(href: string): { line: number; endLine?: number } | undefined {
  const match = /#L(\d+)(?:-L?(\d+))?$/.exec(href)
  if (match === null) return undefined
  const line = Number(match[1])
  const end = match[2] === undefined ? undefined : Number(match[2])
  if (line < 1) return undefined
  return end !== undefined && end > line ? { line, endLine: end } : { line }
}
