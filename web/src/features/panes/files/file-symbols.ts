export type FileSymbolKind = "function" | "class" | "interface" | "type" | "struct" | "enum" | "trait" | "impl" | "section" | "heading"
export type FileSymbol = { name: string; kind: FileSymbolKind; line: number; depth: number }

type CodeState = { blockComment: boolean; quote?: string }
type ScanRule = { kind: FileSymbolKind; pattern: RegExp }

const TS_RULES: readonly ScanRule[] = [
  { kind: "function", pattern: /^(?:export\s+(?:default\s+)?)?(?:declare\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)/ },
  { kind: "class", pattern: /^(?:export\s+(?:default\s+)?)?(?:declare\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)/ },
  { kind: "interface", pattern: /^(?:export\s+)?(?:declare\s+)?interface\s+([A-Za-z_$][\w$]*)/ },
  { kind: "type", pattern: /^(?:export\s+)?(?:declare\s+)?type\s+([A-Za-z_$][\w$]*)\s*(?:<[^>]*>)?\s*=/ },
  { kind: "function", pattern: /^(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]+)?=\s*(?:async\s*)?(?:\(|[A-Za-z_$][\w$]*\s*=>)/ },
]

const RUST_RULES: readonly ScanRule[] = [
  { kind: "function", pattern: /^(?:pub(?:\([^)]*\))?\s+)?(?:default\s+)?(?:unsafe\s+)?(?:async\s+)?fn\s+([A-Za-z_]\w*)/ },
  { kind: "struct", pattern: /^(?:pub(?:\([^)]*\))?\s+)?struct\s+([A-Za-z_]\w*)/ },
  { kind: "enum", pattern: /^(?:pub(?:\([^)]*\))?\s+)?enum\s+([A-Za-z_]\w*)/ },
  { kind: "trait", pattern: /^(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?trait\s+([A-Za-z_]\w*)/ },
  { kind: "impl", pattern: /^(?:unsafe\s+)?impl(?:\s*<[^>]*>)?\s+(.+?)(?:\s*\{|\s*$)/ },
]

const GO_RULES: readonly ScanRule[] = [
  { kind: "function", pattern: /^func\s+(?:\([^)]*\)\s*)?([A-Za-z_]\w*)/ },
  { kind: "type", pattern: /^type\s+([A-Za-z_]\w*)/ },
]

/** A Rust char or byte char literal (not a lifetime such as `'a` or `'static`). */
const RUST_CHAR_LITERAL = /^'(?:\\(?:[nrt0\\'"abfv]|x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f]{1,6}\})|[^'\\\r\n])'/u

/**
 * Whether a quote left open at the end of a line carries into the next: a
 * template literal or a Rust string may span lines, a short quote only with a
 * backslash continuation. Any other unclosed quote ends with its line.
 */
function quoteSpansNextLine(raw: string, quote: string, rust: boolean): boolean {
  if (raw.endsWith("\\")) return true
  if (quote === "`") return !rust
  return quote === "\"" && rust
}

/** Code with comments and quoted text blanked out, so braces and keywords count once. */
function cleanCodeLine(raw: string, state: CodeState, rust = false): string {
  let out = ""
  let index = 0
  while (index < raw.length) {
    const char = raw[index]!
    const next = raw[index + 1]
    if (state.blockComment) {
      if (char === "*" && next === "/") {
        state.blockComment = false
        index += 2
      } else {
        index++
      }
      continue
    }
    if (state.quote !== undefined) {
      if (char === "\\") {
        index += 2
        continue
      }
      if (char === state.quote) {
        state.quote = undefined
        out += " "
      }
      index++
      continue
    }
    if (char === "/" && next === "/") break
    if (char === "/" && next === "*") {
      state.blockComment = true
      index += 2
      continue
    }
    if (char === "\"" || char === "`" || (char === "'" && !rust)) {
      state.quote = char
      out += " "
      index++
      continue
    }
    if (char === "'" && rust) {
      const literal = RUST_CHAR_LITERAL.exec(raw.slice(index))
      if (literal !== null) {
        out += " "
        index += literal[0].length
        continue
      }
    }
    out += char
    index++
  }
  if (state.quote !== undefined && !quoteSpansNextLine(raw, state.quote, rust)) state.quote = undefined
  return out
}

function braceDelta(line: string): number {
  let delta = 0
  for (const char of line) {
    if (char === "{") delta++
    else if (char === "}") delta--
  }
  return delta
}

function scanBraced(lines: readonly string[], startLine: number, baseDepth: number, rules: readonly ScanRule[], rust = false): FileSymbol[] {
  const symbols: FileSymbol[] = []
  const state: CodeState = { blockComment: false }
  let depth = 0
  for (let index = 0; index < lines.length; index++) {
    const cleaned = cleanCodeLine(lines[index]!, state, rust)
    const trimmed = cleaned.trim()
    if (trimmed !== "") {
      for (const rule of rules) {
        const match = rule.pattern.exec(trimmed)
        const name = match?.[1]?.trim()
        if (name === undefined || name === "") continue
        symbols.push({ name, kind: rule.kind, line: startLine + index, depth: baseDepth + depth })
        break
      }
    }
    depth = Math.max(0, depth + braceDelta(cleaned))
  }
  return symbols
}

type PythonStringState = { triple?: string }

function findPythonTripleClose(raw: string, from: number, quote: string): number {
  let index = from
  while (index < raw.length) {
    if (raw[index] === "\\") {
      index += 2
      continue
    }
    if (raw.startsWith(quote, index)) return index
    index++
  }
  return -1
}

/** A Python line without comments or string literals; triple-quoted strings stay open across lines. */
function pythonCodeLine(raw: string, state: PythonStringState): string {
  let out = ""
  let index = 0
  while (index < raw.length) {
    if (state.triple !== undefined) {
      const close = findPythonTripleClose(raw, index, state.triple)
      if (close === -1) return out
      state.triple = undefined
      index = close + 3
      continue
    }
    const char = raw[index]!
    if (char === "#") break
    if (char === "'" || char === "\"") {
      const triple = char.repeat(3)
      if (raw.startsWith(triple, index)) {
        const close = findPythonTripleClose(raw, index + 3, triple)
        if (close === -1) {
          state.triple = triple
          return out
        }
        index = close + 3
        continue
      }
      let end = index + 1
      while (end < raw.length) {
        if (raw[end] === "\\") {
          end += 2
          continue
        }
        if (raw[end] === char) break
        end++
      }
      if (end >= raw.length) return out
      index = end + 1
      continue
    }
    out += char
    index++
  }
  return out
}

function scanPython(lines: readonly string[], startLine: number): FileSymbol[] {
  const symbols: FileSymbol[] = []
  const indents = [0]
  const stringState: PythonStringState = {}
  for (let index = 0; index < lines.length; index++) {
    const raw = lines[index]!
    const code = pythonCodeLine(raw, stringState)
    const trimmed = code.trim()
    if (trimmed === "") continue
    let indent = 0
    for (const char of raw) {
      if (char === " ") indent++
      else if (char === "\t") indent += 4
      else break
    }
    while (indents.length > 1 && indent < indents.at(-1)!) indents.pop()
    if (indent > indents.at(-1)!) indents.push(indent)
    const depth = indents.length - 1
    const match = /^(?:async\s+)?def\s+([A-Za-z_]\w*)/.exec(trimmed)
    if (match !== null) {
      symbols.push({ name: match[1]!, kind: "function", line: startLine + index, depth })
      continue
    }
    const klass = /^class\s+([A-Za-z_]\w*)/.exec(trimmed)
    if (klass !== null) symbols.push({ name: klass[1]!, kind: "class", line: startLine + index, depth })
  }
  return symbols
}

function scanMarkdown(lines: readonly string[], startLine: number): FileSymbol[] {
  const symbols: FileSymbol[] = []
  let fence: { char: string; length: number } | undefined
  for (let index = 0; index < lines.length; index++) {
    const raw = lines[index]!
    const trimmed = raw.replace(/^ {0,3}/, "")
    if (fence === undefined) {
      const marker = /^(`{3,}|~{3,})/.exec(trimmed)?.[1]
      if (marker !== undefined) {
        fence = { char: marker[0]!, length: marker.length }
        continue
      }
    } else {
      if (new RegExp(`^${fence.char}{${fence.length},}\\s*$`).test(trimmed)) fence = undefined
      continue
    }
    const match = /^\s{0,3}(#{1,3})\s+(.+?)(?:\s+#+)?\s*$/.exec(raw)
    if (match === null) continue
    const name = match[2]!.trim()
    if (name === "") continue
    symbols.push({ name, kind: "heading", line: startLine + index, depth: match[1]!.length - 1 })
  }
  return symbols
}

function scanVue(lines: readonly string[]): FileSymbol[] {
  const symbols: FileSymbol[] = []
  let index = 0
  while (index < lines.length) {
    const line = lines[index]!
    const open = /<(script|template|style)\b[^>]*>/i.exec(line)
    if (open === null) {
      index++
      continue
    }
    const tag = open[1]!.toLowerCase()
    const lineNumber = index + 1
    symbols.push({ name: `<${tag}>`, kind: "section", line: lineNumber, depth: 0 })
    let end = index
    if (tag === "template") {
      let depth = 1
      const token = /<\/?template\b(?:"[^"]*"|'[^']*'|[^'">])*>/gi
      while (end < lines.length) {
        const rest = end === index ? lines[end]!.slice(open.index + open[0].length) : lines[end]!
        let match: RegExpExecArray | null
        while ((match = token.exec(rest)) !== null) {
          const text = match[0]
          if (text.startsWith("</")) {
            depth--
            if (depth === 0) break
          } else if (!/\/\s*>$/.test(text)) {
            depth++
          }
        }
        token.lastIndex = 0
        if (depth === 0) break
        end++
      }
    } else {
      const close = new RegExp(`</${tag}\\s*>`, "i")
      while (end < lines.length) {
        const rest = end === index ? lines[end]!.slice(open.index + open[0].length) : lines[end]!
        if (close.test(rest)) break
        end++
      }
    }
    if (tag === "script" && end > index + 1) {
      const start = index + 1
      symbols.push(...scanBraced(lines.slice(start, end), start + 1, 1, TS_RULES))
    }
    index = Math.max(index + 1, end + 1)
  }
  return symbols.sort((left, right) => left.line - right.line || left.depth - right.depth)
}

function languageOf(path: string): "vue" | "ts" | "rust" | "python" | "go" | "markdown" | undefined {
  const lower = path.toLowerCase()
  if (/\.vue$/.test(lower)) return "vue"
  if (/\.(?:[cm]?[jt]sx?)$/.test(lower)) return "ts"
  if (/\.rs$/.test(lower)) return "rust"
  if (/\.py$/.test(lower)) return "python"
  if (/\.go$/.test(lower)) return "go"
  if (/\.(?:md|markdown|mdx)$/.test(lower)) return "markdown"
  return undefined
}

/** Lightweight symbols from text already loaded in the browser, for the file viewer's outline. */
export function extractSymbols(text: string, path: string): FileSymbol[] {
  const language = languageOf(path)
  if (language === undefined) return []
  const lines = text.split(/\r\n|\r|\n/)
  if (language === "vue") return scanVue(lines)
  if (language === "ts") return scanBraced(lines, 1, 0, TS_RULES)
  if (language === "rust") return scanBraced(lines, 1, 0, RUST_RULES, true)
  if (language === "go") return scanBraced(lines, 1, 0, GO_RULES)
  if (language === "python") return scanPython(lines, 1)
  return scanMarkdown(lines, 1)
}
