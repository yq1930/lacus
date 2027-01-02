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

const CONTEXT_LIMIT_RE = /context[_ -]?(?:length|window)|maximum context|too many tokens|prompt is too long|input (?:is too long|exceeds)|token limit|request too large|payload too large|(?:^|(?:http|status|code|error)[\s:=(\[]*)413\b/i
const AUTH_RE = /(?:^|(?:http|status|code|error)[\s:=(\[]*)40[123]\b|\b401\s+unauthorized|\b402\s+payment|\b403\s+forbidden|unauthorized|invalid[_ -]?api[_ -]?key|authentication failed|incorrect api key|invalid[_ -]?token|permission[_ -]?denied|insufficient[_ -]?(?:quota|balance|credit)|quota[_ -]?exceeded|credit[_ -]?exhausted|billing/i
const RATE_LIMIT_RE = /rate[_ -]?limit|too many requests|(?:^|(?:http|status|code|error)[\s:=(\[]*)429\b|\b429\s+too many|tokens per minute|requests per minute/i
const OVERLOADED_RE = /overloaded|(?:^|(?:http|status|code|error)[\s:=(\[]*)(?:50[0234]|52[0-79])\b|\b500\s+internal|\b502\s+bad|\b503\s+service|\b504\s+gateway|\b529\s+overloaded|bad gateway|gateway timeout|internal server error|service unavailable|temporarily unavailable|server(?: is)? busy|high demand|capacity/i
const STREAM_INTERRUPTED_RE = /strict stream: the stream ended without|model stream ended without a stop|without message_stop|error decoding response body|failed to read response body|the stream delivered nothing for|unexpected eof|incomplete message|incomplete chunked|chunked encoding|premature end|stream closed|connection closed|upstream[_ ]error/i
const NETWORK_RE = /\b(?:econnrefused|econnreset|etimedout|enotfound|fetch failed|network error|connection reset|socket hang up|broken pipe|timed out|timeout|tls|ssl|dns)\b/i

/** Whether a classified failure is transient or self-healable via automatic retry/compaction. */
export function isAutoRecoverableError(classified: ClassifiedError): boolean {
  return classified.kind === "stream-interrupted"
    || classified.kind === "network"
    || classified.kind === "overloaded"
    || classified.kind === "rate-limit"
    || classified.kind === "empty-reply"
    || classified.kind === "context-limit"
}

/** Classifies a turn failure message into an actionable category with localized heading and recovery hint. */
export function classifyError(text: string): ClassifiedError {
  if (AUTH_RE.test(text)) {
    return {
      kind: "auth",
      headingKey: "timeline.error.auth",
      hintKey: "timeline.error.authHint",
    }
  }
  if (STREAM_INTERRUPTED_RE.test(text) && !/\bhttp\s+4(?:0[0134]|13|22)\b/i.test(text)) {
    return {
      kind: "stream-interrupted",
      headingKey: "timeline.streamInterrupted",
      hintKey: "timeline.error.networkHint",
    }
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
  if (NETWORK_RE.test(text)) {
    return {
      kind: "network",
      headingKey: "timeline.error.network",
      hintKey: "timeline.error.networkHint",
    }
  }
  return { kind: "generic" }
}
