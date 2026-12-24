import type { TranslationKey } from "../../../i18n"

export type ErrorKind =
  | "context-limit"
  | "rate-limit"
  | "overloaded"
  | "auth"
  | "network"
  | "stream-interrupted"
  | "empty-reply"
  | "generic"

export type ClassifiedError = {
  kind: ErrorKind
  headingKey?: TranslationKey
  hintKey?: TranslationKey
}

const CONTEXT_LIMIT_RE = /context[_ -]?(?:length|window)|maximum context|too many tokens|prompt is too long|input (?:is too long|exceeds)|token limit|request too large|\b413\b/i
const RATE_LIMIT_RE = /rate[_ -]?limit|too many requests|\b429\b|tokens per minute|requests per minute|quota exceeded/i
const OVERLOADED_RE = /overloaded|\b529\b|\b503\b|service unavailable|temporarily unavailable|server(?: is)? busy|high demand|capacity/i
const AUTH_RE = /\b401\b|\b403\b|unauthorized|invalid[_ -]?api[_ -]?key|authentication failed|incorrect api key|invalid[_ -]?token|permission[_ -]?denied|insufficient[_ -]?(?:quota|balance|credit)|billing/i
const NETWORK_RE = /\b(?:econnrefused|econnreset|etimedout|enotfound|fetch failed|network error|connection reset|socket hang up|timed out|timeout|tls|ssl|dns)\b/i

/** Classifies a turn failure message into an actionable category with localized heading and recovery hint. */
export function classifyError(text: string): ClassifiedError {
  if (text.startsWith("invalid_response_data:") && text.includes("Strict stream: the stream ended without ")) {
    return { kind: "stream-interrupted", headingKey: "timeline.streamInterrupted" }
  }
  if (text.includes("Model reply had no text and no tool call")) {
    return { kind: "empty-reply", headingKey: "timeline.emptyReply" }
  }
  if (CONTEXT_LIMIT_RE.test(text)) {
    return {
      kind: "context-limit",
      headingKey: "timeline.error.contextLimit",
      hintKey: "timeline.error.contextLimitHint",
    }
  }
  if (RATE_LIMIT_RE.test(text)) {
    return {
      kind: "rate-limit",
      headingKey: "timeline.error.rateLimit",
      hintKey: "timeline.error.rateLimitHint",
    }
  }
  if (OVERLOADED_RE.test(text)) {
    return {
      kind: "overloaded",
      headingKey: "timeline.error.overloaded",
      hintKey: "timeline.error.overloadedHint",
    }
  }
  if (AUTH_RE.test(text)) {
    return {
      kind: "auth",
      headingKey: "timeline.error.auth",
      hintKey: "timeline.error.authHint",
    }
  }
  if (NETWORK_RE.test(text)) {
    return {
      kind: "network",
      headingKey: "timeline.error.network",
      hintKey: "timeline.error.networkHint",
    }
  }
  return { kind: "generic" }
}
