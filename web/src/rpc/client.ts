/**
 * JSON-RPC 2.0 over the web entry's same-origin `/ws`: `hello` v3, request
 * timeouts, a `daemon.ping` heartbeat, and reconnect with backoff. Replies and
 * notifications are decoded by the readers in `read.ts` before they leave here.
 */
import { PROTOCOL_VERSION, type HelloResult, type Notification } from "./protocol"
import { ProtocolError, readHello, readNotification } from "./read"

export type ConnectionPhase =
  | "connecting"
  | "connected"
  | "reconnecting"
  /** The entry refused the access cookie; only a fresh link from Lacus helps. */
  | "unauthenticated"
  | "version-mismatch"

/** A JSON-RPC error reply; `appError` is the server's stable error code. */
export class RpcError extends Error {
  override name = "RpcError"
  constructor(readonly code: number, message: string, readonly appError: string | undefined) {
    super(message)
  }
}

/** The request could not complete because the socket closed; `sent` is false for one never sent, the socket being closed already. */
export class ConnectionLost extends Error {
  override name = "ConnectionLost"
  constructor(message: string, readonly sent = true) {
    super(message)
  }
}

/** No reply within the request's timeout; the connection itself may still be fine, so it is probed. */
export class RequestTimeout extends Error {
  override name = "RequestTimeout"
}

export type ClientHandlers = {
  phase(phase: ConnectionPhase): void
  /** After every successful `hello`, including those of a reconnect. */
  ready(hello: HelloResult, reconnected: boolean): void
  notification(notification: Notification): void
  /** A notification that does not match the protocol. */
  invalid(error: ProtocolError): void
}

const REQUEST_TIMEOUT_MS = 30_000
const CONNECT_TIMEOUT_MS = 10_000
const CONNECT_PROBE_GRACE_MS = 3_000
const HEARTBEAT_INTERVAL_MS = 20_000
const HEARTBEAT_TIMEOUT_MS = 10_000
const PROBE_TIMEOUT_MS = 5_000
const BACKOFF_MS = [500, 1_000, 2_000, 3_000, 5_000]

type Pending = {
  resolve(value: unknown): void
  reject(error: Error): void
  timer: ReturnType<typeof setTimeout>
  progress?: (data: unknown) => void
}

export class RpcClient {
  private socket: WebSocket | undefined
  private nextId = 1
  private pending = new Map<number, Pending>()
  private heartbeat: ReturnType<typeof setInterval> | undefined
  private retry: ReturnType<typeof setTimeout> | undefined
  private connectTimer: ReturnType<typeof setTimeout> | undefined
  private openedAt = 0
  private epoch = 0
  private attempt = 0
  private connectedOnce = false
  private stopped = false
  /** `hello` succeeded on the current socket. */
  private handshaken = false
  private probing = false

  constructor(private readonly handlers: ClientHandlers) {}

  start(): void {
    this.stopped = false
    this.open()
  }

  stop(): void {
    this.stopped = true
    this.epoch += 1
    clearTimeout(this.retry)
    this.retry = undefined
    clearTimeout(this.connectTimer)
    this.connectTimer = undefined
    clearInterval(this.heartbeat)
    this.heartbeat = undefined
    const socket = this.socket
    this.socket = undefined
    this.handshaken = false
    if (socket !== undefined) {
      socket.onopen = null
      socket.onclose = null
      socket.onmessage = null
      socket.close()
    }
    const lost = new ConnectionLost("Connection closed")
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer)
      pending.reject(lost)
    }
    this.pending.clear()
  }

  /** Reconnects now instead of waiting out the backoff. */
  retryNow(): void {
    if (this.socket !== undefined || this.stopped) return
    clearTimeout(this.retry)
    this.retry = undefined
    this.open()
  }

  /**
   * Checks the connection now, for when the page wakes, comes back into view,
   * regains focus or the network returns: a closed connection reconnects at
   * once, an open one is pinged and closed (so it reconnects) when it no
   * longer answers.
   */
  probe(): void {
    if (this.stopped) return
    const socket = this.socket
    if (socket === undefined) {
      this.attempt = 0
      this.retryNow()
      return
    }
    if (socket.readyState === WebSocket.CLOSING || socket.readyState === WebSocket.CLOSED) {
      this.abandon(socket, this.handshaken)
      return
    }
    if (!this.handshaken) {
      if ((socket.readyState === WebSocket.CONNECTING || socket.readyState === WebSocket.OPEN) && Date.now() - this.openedAt > CONNECT_PROBE_GRACE_MS) {
        this.abandon(socket, socket.readyState !== WebSocket.CONNECTING)
      }
      return
    }
    if (this.probing) return
    this.probing = true
    void this.ping(PROBE_TIMEOUT_MS).finally(() => {
      this.probing = false
    })
  }

  /** Sends one request and decodes its result with `read`; `progress` receives the call's `management.progress` data until the reply. */
  call<T>(method: string, params: Record<string, unknown>, read: (value: unknown) => T, timeoutMs = REQUEST_TIMEOUT_MS, progress?: (data: unknown) => void): Promise<T> {
    const socket = this.socket
    if (socket === undefined || socket.readyState !== WebSocket.OPEN || (!this.handshaken && method !== "hello")) return Promise.reject(new ConnectionLost("Not connected", false))
    const id = this.nextId++
    return new Promise<unknown>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id)
        reject(new RequestTimeout(`${method} timed out`))
        if (method !== "daemon.ping") this.probe()
      }, timeoutMs)
      this.pending.set(id, { resolve, reject, timer, ...(progress === undefined ? {} : { progress }) })
      try {
        socket.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }))
      } catch (cause) {
        clearTimeout(timer)
        this.pending.delete(id)
        reject(cause)
      }
    }).then(read)
  }

  private open(): void {
    if (this.socket !== undefined || this.stopped) return
    clearTimeout(this.retry)
    this.retry = undefined
    clearTimeout(this.connectTimer)
    this.connectTimer = undefined
    const epoch = ++this.epoch
    this.openedAt = Date.now()
    this.handlers.phase(this.connectedOnce ? "reconnecting" : "connecting")
    const scheme = location.protocol === "https:" ? "wss:" : "ws:"
    const socket = new WebSocket(`${scheme}//${location.host}/ws`)
    this.socket = socket
    let opened = false
    this.connectTimer = setTimeout(() => {
      if (this.socket === socket && socket.readyState === WebSocket.CONNECTING) {
        this.abandon(socket, false)
      }
    }, CONNECT_TIMEOUT_MS)
    socket.onopen = () => {
      if (this.socket !== socket) return
      clearTimeout(this.connectTimer)
      this.connectTimer = undefined
      opened = true
      this.openedAt = Date.now()
      void this.handshake()
    }
    socket.onmessage = (event) => this.receive(event.data)
    socket.onclose = () => this.closed(socket, opened, epoch)
  }

  private closed(socket: WebSocket, opened: boolean, epoch: number): void {
    if (this.socket !== socket) return
    this.socket = undefined
    this.handshaken = false
    clearTimeout(this.connectTimer)
    this.connectTimer = undefined
    clearInterval(this.heartbeat)
    this.heartbeat = undefined
    for (const [id, pending] of this.pending) {
      clearTimeout(pending.timer)
      pending.reject(new ConnectionLost("Connection closed"))
      this.pending.delete(id)
    }
    if (this.stopped) return
    if (opened) this.schedule()
    else void this.diagnoseRefusal(epoch)
  }

  /**
   * Gives up on a socket that stopped answering. Closing one whose peer hangs
   * waits for a close handshake that can take a minute, so it is cut loose at
   * once and a new one opens.
   */
  private abandon(socket: WebSocket, opened = true): void {
    if (this.socket !== socket) return
    socket.onopen = null
    socket.onclose = null
    socket.onmessage = null
    socket.close()
    this.closed(socket, opened, this.epoch)
  }

  /** Pings the current socket; one that does not answer is abandoned. A reply, even an error, shows it is alive. */
  private ping(timeoutMs: number): Promise<void> {
    const socket = this.socket
    return this.call("daemon.ping", {}, () => undefined, timeoutMs).catch((error: unknown) => {
      if (!(error instanceof RpcError) && socket !== undefined) this.abandon(socket)
    })
  }

  private async handshake(): Promise<void> {
    const socket = this.socket
    let hello: HelloResult
    try {
      hello = await this.call("hello", { protocolVersion: PROTOCOL_VERSION, clientKind: "web", clientName: "lacus-web" }, readHello, CONNECT_TIMEOUT_MS)
    } catch (error) {
      if (error instanceof RpcError && error.appError === "protocol_version") {
        this.stopped = true
        this.handlers.phase("version-mismatch")
      }
      if (socket !== undefined) this.abandon(socket)
      return
    }
    if (this.stopped || this.socket !== socket) return
    if (hello.protocolVersion !== PROTOCOL_VERSION) {
      this.stopped = true
      this.handlers.phase("version-mismatch")
      if (socket !== undefined) this.abandon(socket)
      return
    }
    const reconnected = this.connectedOnce
    this.connectedOnce = true
    this.handshaken = true
    this.attempt = 0
    clearInterval(this.heartbeat)
    this.heartbeat = setInterval(() => void this.ping(HEARTBEAT_TIMEOUT_MS), HEARTBEAT_INTERVAL_MS)
    this.handlers.phase("connected")
    this.handlers.ready(hello, reconnected)
  }

  /**
   * A browser does not expose why an upgrade failed, so ask the entry whether
   * the access cookie is still valid. Any other outcome (entry down, closing)
   * is retried.
   */
  private async diagnoseRefusal(epoch: number): Promise<void> {
    let signedOut = false
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), PROBE_TIMEOUT_MS)
    try {
      signedOut = (await fetch("/api/auth/session", { cache: "no-store", signal: controller.signal })).status === 401
    } catch {
      signedOut = false
    } finally {
      clearTimeout(timer)
    }
    if (this.stopped || epoch !== this.epoch || this.socket !== undefined) return
    if (signedOut) {
      this.stopped = true
      this.handlers.phase("unauthenticated")
    } else {
      this.schedule()
    }
  }

  private schedule(): void {
    // A probe may have reconnected while the refusal was being diagnosed.
    if (this.socket !== undefined || this.stopped) return
    clearTimeout(this.retry)
    this.handlers.phase(this.connectedOnce ? "reconnecting" : "connecting")
    const delay = BACKOFF_MS[Math.min(this.attempt, BACKOFF_MS.length - 1)]!
    this.attempt += 1
    this.retry = setTimeout(() => {
      this.retry = undefined
      this.open()
    }, delay)
  }

  private receive(data: unknown): void {
    let message: Record<string, unknown>
    try {
      const parsed: unknown = JSON.parse(String(data))
      if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) throw new ProtocolError("Expected a JSON-RPC object")
      message = parsed as Record<string, unknown>
    } catch (error) {
      this.handlers.invalid(error instanceof ProtocolError ? error : new ProtocolError("Invalid JSON frame"))
      return
    }
    if (typeof message.id === "number") {
      const pending = this.pending.get(message.id)
      if (pending === undefined) return
      this.pending.delete(message.id)
      clearTimeout(pending.timer)
      if ("error" in message) pending.reject(rpcError(message.error))
      else pending.resolve(message.result)
      return
    }
    if (typeof message.method !== "string") return
    if (message.method === "management.progress") {
      const params = message.params !== null && typeof message.params === "object" ? message.params as Record<string, unknown> : {}
      if (typeof params.id === "number") this.pending.get(params.id)?.progress?.(params.data)
      return
    }
    let notification: Notification | undefined
    try {
      notification = readNotification(message.method, message.params)
    } catch (error) {
      this.handlers.invalid(error instanceof ProtocolError ? error : new ProtocolError(String(error)))
      return
    }
    if (notification !== undefined) this.handlers.notification(notification)
  }
}

function rpcError(value: unknown): RpcError {
  const error = value !== null && typeof value === "object" ? value as Record<string, unknown> : {}
  const data = error.data !== null && typeof error.data === "object" ? error.data as Record<string, unknown> : {}
  return new RpcError(
    typeof error.code === "number" ? error.code : -32603,
    typeof error.message === "string" ? error.message : "Request failed",
    typeof data.appError === "string" ? data.appError : undefined,
  )
}

/**
 * Trades a `#bootstrap=<token>` fragment for the access cookie. The fragment
 * is removed from the address bar first, so the token never stays in history.
 * A refused token needs no handling of its own: a cookie from an earlier
 * exchange may still be valid, and the socket reports when none is.
 */
export async function exchangeBootstrapToken(): Promise<void> {
  const token = new URLSearchParams(location.hash.slice(1)).get("bootstrap")
  if (token === null) return
  history.replaceState(history.state, "", `${location.pathname}${location.search}`)
  try {
    await fetch("/api/auth/exchange", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ token }),
    })
  } catch {
  }
}
