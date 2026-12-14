import {
  type ConnStore,
  defaultScheduler,
  type Lang,
  type Scheduler,
  TOKEN_STORAGE_KEY,
  UI_STORAGE_KEY,
} from "../core";
import type {
  ConnHello,
  ConnResync,
  ConnWelcome,
  Envelope,
  ErrorCode,
  HistLoad,
  HostStatus,
} from "../protocol.gen";

export const PROTOCOL_VERSION = 1;
export const CLIENT_VERSION = "0.1.0";
export const BACKOFF_INITIAL_MS = 1000;
export const BACKOFF_MAX_MS = 10_000;
/** ソケットを作ってから `conn.welcome` までの期限（docs/design/03_architecture.md「Web」） */
export const WELCOME_TIMEOUT_MS = 10_000;
/**
 * つながった後、この時間何も届かなければ切断とみなす（docs/design/03_architecture.md「Web」）。
 * ブラウザは WebSocket の ping を JavaScript に見せないので、25 秒ごとの host.status を生存の目印にする。
 */
export const IDLE_TIMEOUT_MS = 60_000;
/** 復帰時に最後の受信からこれ以上経っていれば `conn.resync` で疎通を確かめる */
export const PROBE_MIN_IDLE_MS = 3_000;
/** 疎通確認（`conn.resync`）の応答を待つ期限。来なければゾンビソケットとしてすぐつなぎ直す */
export const PROBE_TIMEOUT_MS = 5_000;
/** 接続試行中（`conn.welcome` 待ち）に復帰したとき、古いソケットを捨ててやり直すまでの最小経過時間 */
export const STALE_CONNECT_RETRY_MS = 2_000;
/** ネットワーク変化通知で接続試行中のソケットをやり直す際の最小デバウンス時間 */
export const NETWORK_CONNECT_RETRY_MS = 500;

const WS_OPEN = 1;

export interface WebSocketLike {
  readonly readyState: number;
  send(data: string): void;
  close(code?: number, reason?: string): void;
  onopen: ((event: unknown) => void) | null;
  onmessage: ((event: unknown) => void) | null;
  onerror: ((event: unknown) => void) | null;
  onclose: ((event: unknown) => void) | null;
}

export type WebSocketFactory = (url: string) => WebSocketLike;

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export interface LocationLike {
  protocol: string;
  host: string;
  pathname: string;
  search: string;
  hash: string;
}

export interface HistoryLike {
  state?: unknown;
  replaceState(data: unknown, unused: string, url?: string | URL | null): void;
}

export type HistoryReloadReason = "reconnected" | "seq_too_old";

export interface ConnClientOptions {
  store: ConnStore;
  createWebSocket?: WebSocketFactory;
  scheduler?: Scheduler;
  /** `conn.welcome` までの期限（ミリ秒）。既定は WELCOME_TIMEOUT_MS */
  welcomeTimeoutMs?: number;
  /** つながった後に何も届かないとき切断とみなすまで（ミリ秒）。既定は IDLE_TIMEOUT_MS */
  idleTimeoutMs?: number;
  /** 復帰時に疎通確認を行う最小無通信時間（ミリ秒）。既定は PROBE_MIN_IDLE_MS */
  probeMinIdleMs?: number;
  /** 疎通確認の応答待ち期限（ミリ秒）。既定は PROBE_TIMEOUT_MS */
  probeTimeoutMs?: number;
  /** 現在時刻（ミリ秒）を返す関数。既定は Date.now */
  now?: () => number;
  localStorage?: StorageLike;
  sessionStorage?: StorageLike;
  location?: LocationLike;
  history?: HistoryLike;
  url?: string;
  clientVersion?: string;
  userAgent?: string | null;
  activeSessionId?: string | null;
  onMessage?: (env: Envelope) => void;
  onHistoryReload?: (
    sessionId: string | null,
    reason: HistoryReloadReason,
    requestId: string | null,
  ) => void;
  onSeqTooOld?: () => void;
}

export interface ConnectOptions {
  dontRemember?: boolean;
  auto?: boolean;
}

export interface RetryNowOptions {
  /** OS からのネットワーク・VPN 変化通知など、通信経路が変わった可能性があるとき true */
  networkChanged?: boolean;
}

export function isPlainHttp(location: Pick<LocationLike, "protocol">): boolean {
  return location.protocol === "http:";
}

export function buildWebSocketUrl(location: Pick<LocationLike, "protocol" | "host">): string {
  const scheme = location.protocol === "https:" ? "wss:" : "ws:";
  return `${scheme}//${location.host}/remoru`;
}

export function nextBackoffMs(attempt: number): number {
  const safeAttempt = Math.max(0, Math.floor(attempt));
  return Math.min(BACKOFF_INITIAL_MS * 2 ** safeAttempt, BACKOFF_MAX_MS);
}

/**
 * URL の `#t=<token>` を読み取り、直後に `history.replaceState` で `#` 以降を消す。
 */
export function consumeTokenFromHash(location: LocationLike, history: HistoryLike): string | null {
  const hash = location.hash;
  if (!hash || !hash.startsWith("#")) return null;

  const raw = hash.slice(1);
  let token: string | null = null;
  for (const part of raw.split("&")) {
    if (part.startsWith("t=")) {
      const encoded = part.slice(2);
      try {
        token = decodeURIComponent(encoded);
      } catch {
        token = encoded;
      }
      break;
    }
  }

  if (!token) return null;

  const cleanUrl = `${location.pathname}${location.search}`;
  history.replaceState(history.state ?? null, "", cleanUrl);
  return token;
}

export function saveToken(
  token: string,
  dontRemember: boolean,
  storages: { localStorage: StorageLike; sessionStorage: StorageLike },
): void {
  if (dontRemember) {
    storages.sessionStorage.setItem(TOKEN_STORAGE_KEY, token);
    storages.localStorage.removeItem(TOKEN_STORAGE_KEY);
  } else {
    storages.localStorage.setItem(TOKEN_STORAGE_KEY, token);
    storages.sessionStorage.removeItem(TOKEN_STORAGE_KEY);
  }
}

export function loadSavedToken(storages: {
  localStorage: StorageLike;
  sessionStorage: StorageLike;
}): { token: string; dontRemember: boolean } | null {
  const ephemeral = storages.sessionStorage.getItem(TOKEN_STORAGE_KEY);
  if (ephemeral) {
    return { token: ephemeral, dontRemember: true };
  }
  const persisted = storages.localStorage.getItem(TOKEN_STORAGE_KEY);
  if (persisted) {
    return { token: persisted, dontRemember: false };
  }
  return null;
}

export function clearSavedToken(storages: {
  localStorage: StorageLike;
  sessionStorage: StorageLike;
}): void {
  storages.localStorage.removeItem(TOKEN_STORAGE_KEY);
  storages.sessionStorage.removeItem(TOKEN_STORAGE_KEY);
}

export function loadSavedLang(storage: StorageLike): Lang | null {
  const raw = storage.getItem(UI_STORAGE_KEY);
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as { lang?: unknown; language?: unknown };
    if (parsed.lang === "ja" || parsed.lang === "en") {
      return parsed.lang;
    }
    if (parsed.language === "ja" || parsed.language === "en") {
      return parsed.language;
    }
  } catch {
    // 壊れた設定は無視して既定値を使う
  }
  return null;
}

export function saveLang(lang: Lang, storage: StorageLike): void {
  let current: Record<string, unknown> = {};
  const raw = storage.getItem(UI_STORAGE_KEY);
  if (raw) {
    try {
      const parsed = JSON.parse(raw) as unknown;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        current = parsed as Record<string, unknown>;
      }
    } catch {
      current = {};
    }
  }
  current.lang = lang;
  delete current.language;
  storage.setItem(UI_STORAGE_KEY, JSON.stringify(current));
}

function defaultWebSocketFactory(): WebSocketFactory {
  return (url) => new WebSocket(url) as unknown as WebSocketLike;
}

function extractMessageData(event: unknown): string | null {
  if (event && typeof event === "object" && "data" in event) {
    const data = (event as { data: unknown }).data;
    if (typeof data === "string") return data;
  }
  return null;
}

function isAuthOrFatalDeny(code: ErrorCode): boolean {
  return (
    code === "AUTH_FAILED" ||
    code === "PROTOCOL_VERSION_MISMATCH" ||
    code === "INVALID_PARAM"
  );
}

export class ConnClient {
  private readonly store: ConnStore;
  private readonly createWebSocket: WebSocketFactory;
  private readonly scheduler: Scheduler;
  private readonly welcomeTimeoutMs: number;
  private readonly idleTimeoutMs: number;
  private readonly probeMinIdleMs: number;
  private readonly probeTimeoutMs: number;
  private readonly now: () => number;
  private readonly localStorage: StorageLike;
  private readonly sessionStorage: StorageLike;
  private readonly location: LocationLike;
  private readonly history: HistoryLike;
  private readonly explicitUrl: string | undefined;
  private readonly clientVersion: string;
  private readonly userAgent: string | null;

  private readonly messageListeners = new Set<(env: Envelope) => void>();
  private readonly historyReloadListeners = new Set<
    (sessionId: string | null, reason: HistoryReloadReason, requestId: string | null) => void
  >();
  private readonly seqTooOldListeners = new Set<() => void>();

  private activeSessionId: string | null;
  private token: string | null = null;
  private ws: WebSocketLike | null = null;
  private socketGen = 0;
  private msgSeq = 0;
  private backoffAttempt = 0;
  private reconnectTimer: unknown = null;
  private welcomeTimer: unknown = null;
  private idleTimer: unknown = null;
  private probeTimer: unknown = null;
  private lastReceivedAt: number | null = null;
  private socketOpenedAt: number | null = null;
  private pendingResyncId: string | null = null;
  private pendingHistLoadId: string | null = null;
  private deniedOnSocket = false;
  private manualDisconnect = false;
  private readonly chunkMarks = new Map<string, number>();
  private chunkHost: string | null = null;

  constructor(options: ConnClientOptions) {
    this.store = options.store;
    this.createWebSocket = options.createWebSocket ?? defaultWebSocketFactory();
    this.scheduler = options.scheduler ?? defaultScheduler();
    this.welcomeTimeoutMs = options.welcomeTimeoutMs ?? WELCOME_TIMEOUT_MS;
    this.idleTimeoutMs = options.idleTimeoutMs ?? IDLE_TIMEOUT_MS;
    this.probeMinIdleMs = options.probeMinIdleMs ?? PROBE_MIN_IDLE_MS;
    this.probeTimeoutMs = options.probeTimeoutMs ?? PROBE_TIMEOUT_MS;
    this.now = options.now ?? (() => Date.now());
    this.localStorage = options.localStorage ?? globalThis.localStorage;
    this.sessionStorage = options.sessionStorage ?? globalThis.sessionStorage;
    this.location = options.location ?? globalThis.location;
    this.history = options.history ?? globalThis.history;
    this.explicitUrl = options.url;
    this.clientVersion = options.clientVersion ?? CLIENT_VERSION;
    this.userAgent =
      options.userAgent !== undefined
        ? options.userAgent
        : typeof navigator !== "undefined"
          ? navigator.userAgent
          : null;
    this.activeSessionId = options.activeSessionId ?? null;

    if (options.onMessage) {
      this.messageListeners.add(options.onMessage);
    }
    if (options.onHistoryReload) {
      this.historyReloadListeners.add(options.onHistoryReload);
    }
    if (options.onSeqTooOld) {
      this.seqTooOldListeners.add(options.onSeqTooOld);
    }
  }

  /**
   * 起動時の接続開始。`#t=<token>` または保存済みトークンがあれば自動接続する。
   */
  start(): void {
    const fromHash = consumeTokenFromHash(this.location, this.history);
    const saved = loadSavedToken({
      localStorage: this.localStorage,
      sessionStorage: this.sessionStorage,
    });
    if (fromHash) {
      // 現在の「記憶しない」設定に従う（保存済みトークンがあればその保存先、なければストアの設定）
      const dontRemember = saved?.dontRemember ?? this.store.getState().dontRemember;
      this.connect(fromHash, { dontRemember, auto: true });
      return;
    }

    if (saved) {
      this.connect(saved.token, { dontRemember: saved.dontRemember, auto: true });
      return;
    }

    this.store.update({
      phase: "unregistered",
      autoConnecting: false,
      reconnecting: false,
      lastError: null,
    });
  }

  /**
   * トークンを保存して接続を開始する。
   */
  connect(token: string, options: ConnectOptions = {}): boolean {
    const trimmed = token.trim();
    if (!trimmed) return false;

    const dontRemember = options.dontRemember ?? this.store.getState().dontRemember;
    saveToken(trimmed, dontRemember, {
      localStorage: this.localStorage,
      sessionStorage: this.sessionStorage,
    });

    this.token = trimmed;
    this.manualDisconnect = false;
    this.cancelReconnectTimer();
    this.backoffAttempt = 0;
    this.detachAndCloseSocket();

    this.store.update({
      phase: "connecting",
      lastError: null,
      dontRemember,
      autoConnecting: options.auto ?? false,
      reconnecting: false,
    });

    this.openSocket();
    return true;
  }

  /**
   * `SUPERSEDED`（別端末による追い出し）後に、ユーザー操作で「接続試行中」へ戻す。
   */
  reconnectHere(): boolean {
    if (!this.token) {
      this.store.update({
        phase: "unregistered",
        autoConnecting: false,
        reconnecting: false,
      });
      return false;
    }

    this.manualDisconnect = false;
    this.cancelReconnectTimer();
    this.backoffAttempt = 0;
    this.detachAndCloseSocket();

    this.store.update({
      phase: "connecting",
      lastError: null,
      autoConnecting: false,
      reconnecting: false,
    });

    this.openSocket();
    return true;
  }

  /**
   * 接続中だけメッセージを送信する。切断中・認証前は送信を止めて `null` を返す。
   */
  send(type: string, data: unknown): string | null {
    if (this.store.getState().phase !== "connected") return null;
    if (!this.ws || this.ws.readyState !== WS_OPEN) return null;
    return this.sendRaw(type, data);
  }

  setActiveSession(sessionId: string | null): void {
    this.activeSessionId = sessionId;
  }

  markHistoryReloaded(): void {
    this.pendingHistLoadId = null;
    if (this.store.getState().reloadingHistory) {
      this.store.update({ reloadingHistory: false });
    }
  }

  onMessage(listener: (env: Envelope) => void): () => void {
    this.messageListeners.add(listener);
    return () => {
      this.messageListeners.delete(listener);
    };
  }

  onHistoryReload(
    listener: (
      sessionId: string | null,
      reason: HistoryReloadReason,
      requestId: string | null,
    ) => void,
  ): () => void {
    this.historyReloadListeners.add(listener);
    return () => {
      this.historyReloadListeners.delete(listener);
    };
  }

  forgetToken(): void {
    clearSavedToken({
      localStorage: this.localStorage,
      sessionStorage: this.sessionStorage,
    });
    this.token = null;
    this.disconnect();
    this.store.update({
      phase: "unregistered",
      autoConnecting: false,
      reconnecting: false,
      lastError: null,
      reloadingHistory: false,
    });
  }

  disconnect(): void {
    this.manualDisconnect = true;
    this.cancelReconnectTimer();
    this.pendingResyncId = null;
    this.pendingHistLoadId = null;
    this.detachAndCloseSocket();
    const current = this.store.getState();
    const nextPhase = current.phase === "unregistered" ? "unregistered" : "disconnected";
    this.store.update({
      phase: nextPhase,
      reconnecting: false,
      autoConnecting: false,
      reloadingHistory: false,
    });
  }

  /**
   * 通信が戻った（`online`）・タブが見えた（`visibilitychange`）・Android アプリが復帰した（`remoru:resume`）ときに呼ぶ。
   * - 再接続の待ち中なら、待ちを打ち切ってすぐつなぎ直し、待ち時間を 1 秒に戻す。
   * - 接続試行中（`conn.welcome` 待ち）に通信が変わった・詰まっているなら、古いソケットを捨ててすぐつなぎ直す。
   * - 接続中とみなしている状態で、実経過時間が `idleTimeoutMs` 以上なら即座につなぎ直し、
   *   `probeMinIdleMs` 以上（または通信経路変化時）なら `conn.resync` で疎通を確かめる。
   */
  retryNow(options: RetryNowOptions = {}): boolean {
    if (this.manualDisconnect || !this.token) return false;

    if (this.reconnectTimer !== null) {
      this.cancelReconnectTimer();
      this.backoffAttempt = 0;
      this.openSocket();
      return true;
    }

    if (this.welcomeTimer !== null && this.ws !== null) {
      const elapsed = this.socketOpenedAt !== null ? this.now() - this.socketOpenedAt : Infinity;
      const minAge = options.networkChanged ? NETWORK_CONNECT_RETRY_MS : STALE_CONNECT_RETRY_MS;
      if (elapsed < minAge) return false;
      this.backoffAttempt = 0;
      this.detachAndCloseSocket();
      this.openSocket();
      return true;
    }

    if (this.store.getState().phase === "connected" && this.ws !== null) {
      if (this.ws.readyState !== WS_OPEN) {
        this.reconnectImmediately();
        return true;
      }
      const elapsed = this.lastReceivedAt !== null ? this.now() - this.lastReceivedAt : Infinity;
      if (elapsed >= this.idleTimeoutMs) {
        this.reconnectImmediately();
        return true;
      }
      if (elapsed >= this.probeMinIdleMs || options.networkChanged) {
        if (this.probeTimer !== null) return false;
        this.startProbe();
        return true;
      }
    }

    return false;
  }

  dispose(): void {
    this.disconnect();
    this.messageListeners.clear();
    this.historyReloadListeners.clear();
    this.seqTooOldListeners.clear();
  }

  private nextId(): string {
    this.msgSeq += 1;
    return `c-${String(this.msgSeq).padStart(6, "0")}`;
  }

  private sendRaw(type: string, data: unknown): string | null {
    if (!this.ws || this.ws.readyState !== WS_OPEN) return null;
    const envelope: Envelope = {
      v: PROTOCOL_VERSION,
      id: this.nextId(),
      type,
      ref: null,
      seq: null,
      data,
      error: null,
    };
    this.ws.send(JSON.stringify(envelope));
    return envelope.id;
  }

  private openSocket(): void {
    const url = this.explicitUrl ?? buildWebSocketUrl(this.location);
    if (this.chunkHost !== null && this.chunkHost !== url) this.chunkMarks.clear();
    this.chunkHost = url;
    const gen = ++this.socketGen;
    this.deniedOnSocket = false;
    this.pendingResyncId = null;
    this.pendingHistLoadId = null;

    let socket: WebSocketLike;
    try {
      socket = this.createWebSocket(url);
    } catch {
      this.handleUnexpectedClose(gen);
      return;
    }

    this.ws = socket;
    this.socketOpenedAt = this.now();
    this.cancelProbeTimer();
    this.cancelWelcomeTimer();
    this.welcomeTimer = this.scheduler.setTimeout(() => {
      this.welcomeTimer = null;
      if (gen !== this.socketGen || this.ws !== socket) return;
      // 期限までに conn.welcome が来なかった。ソケットを捨てて、切断として次の試行を待つ
      this.abandonSocket(gen, socket);
    }, this.welcomeTimeoutMs);

    socket.onopen = () => {
      if (gen !== this.socketGen || !this.token) return;
      const hello: ConnHello = {
        token: this.token,
        clientVersion: this.clientVersion,
        clientOs: "web",
        userAgent: this.userAgent,
      };
      this.sendRaw("conn.hello", hello);
    };

    socket.onmessage = (event) => {
      if (gen !== this.socketGen) return;
      const raw = extractMessageData(event);
      if (raw === null) return;
      let env: Envelope;
      try {
        env = JSON.parse(raw) as Envelope;
      } catch {
        return;
      }
      // つながった後は、何か届くたびに生存の期限を延ばす
      this.lastReceivedAt = this.now();
      this.cancelProbeTimer();
      if (this.idleTimer !== null) this.armIdleTimer();
      this.handleEnvelope(env);
    };

    socket.onerror = () => {
      // ブラウザ標準の WebSocket では onerror の直後に onclose が呼ばれるため、
      // 再接続スケジュールは onclose で一元管理する。
    };

    socket.onclose = () => {
      if (gen !== this.socketGen) return;
      this.ws = null;
      this.socketOpenedAt = null;
      this.lastReceivedAt = null;
      this.cancelWelcomeTimer();
      this.cancelIdleTimer();
      this.cancelProbeTimer();
      this.handleUnexpectedClose(gen);
    };
  }

  private handleEnvelope(env: Envelope): void {
    if (typeof env.seq === "number" && env.seq > this.store.getState().lastSeq) {
      this.store.update({ lastSeq: env.seq });
    }

    if (env.type === "conn.welcome") {
      this.handleWelcome(env.data as ConnWelcome);
    } else if (env.type === "conn.deny") {
      this.handleDeny(env.error?.code ?? "INTERNAL");
    } else if (env.type === "conn.resync" && env.ref === this.pendingResyncId) {
      this.handleResyncResponse(env);
    } else if (env.type === "hist.load" && env.ref === this.pendingHistLoadId) {
      this.pendingHistLoadId = null;
      this.store.update({ reloadingHistory: false });
    } else if (env.type === "host.status" && env.data && typeof env.data === "object") {
      this.store.update({ hostStatus: env.data as HostStatus });
    }

    if (!this.acceptChunk(env)) return;
    for (const listener of this.messageListeners) {
      listener(env);
    }
  }

  private acceptChunk(env: Envelope): boolean {
    if (!env.data || typeof env.data !== "object") return true;
    const data = env.data as { runId?: unknown; chunkIndex?: unknown };
    if (typeof data.runId !== "string") return true;
    if (env.type === "chat.done" || env.type === "shell.exit") {
      this.chunkMarks.delete(data.runId);
    } else if (env.type === "chat.chunk" || env.type === "shell.chunk") {
      const index = data.chunkIndex;
      if (typeof index === "number" && Number.isSafeInteger(index) && index >= 0) {
        const mark = this.chunkMarks.get(data.runId);
        if (mark !== undefined && index <= mark) return false;
        this.chunkMarks.set(data.runId, index);
      }
    }
    return true;
  }

  private handleWelcome(welcome: ConnWelcome): void {
    if (Array.isArray(welcome.activeRuns)) {
      const active = new Set(welcome.activeRuns.map((run) => run.runId));
      for (const runId of this.chunkMarks.keys()) {
        if (!active.has(runId)) this.chunkMarks.delete(runId);
      }
    }
    const prev = this.store.getState();
    const isReconnect = prev.hasConnectedOnce;

    this.cancelReconnectTimer();
    this.cancelWelcomeTimer();
    this.cancelProbeTimer();
    this.lastReceivedAt = this.now();
    this.armIdleTimer();
    this.backoffAttempt = 0;

    if (!isReconnect) {
      this.store.update({
        phase: "connected",
        hasConnectedOnce: true,
        lastSeq: Math.max(prev.lastSeq, welcome.currentSeq),
        welcome,
        lastError: null,
        autoConnecting: false,
        reconnecting: false,
        reloadingHistory: false,
      });
      return;
    }

    const resyncFrom = prev.lastSeq;
    this.store.update({
      phase: "connected",
      welcome,
      lastError: null,
      autoConnecting: false,
      reconnecting: false,
      reloadingHistory: false,
    });

    const resyncPayload: ConnResync = { lastSeq: resyncFrom };
    this.pendingResyncId = this.send("conn.resync", resyncPayload);

    this.requestHistoryReload("reconnected");
  }

  private handleResyncResponse(env: Envelope): void {
    this.pendingResyncId = null;
    if (!env.error) {
      const welcomeSeq = this.store.getState().welcome?.currentSeq ?? 0;
      const currentSeq = this.store.getState().lastSeq;
      if (welcomeSeq > currentSeq) {
        this.store.update({ lastSeq: welcomeSeq });
      }
      return;
    }

    if (env.error.code === "SEQ_TOO_OLD") {
      // 履歴は全件取り直すので、カーソルを現在位置まで進めて次の再接続での再読込を防ぐ
      const welcomeSeq = this.store.getState().welcome?.currentSeq ?? 0;
      const currentSeq = this.store.getState().lastSeq;
      if (welcomeSeq > currentSeq) {
        this.store.update({ lastSeq: welcomeSeq });
      }
      for (const listener of this.seqTooOldListeners) {
        listener();
      }
      if (!this.pendingHistLoadId) {
        this.requestHistoryReload("seq_too_old");
      }
    }
  }

  private requestHistoryReload(reason: HistoryReloadReason): void {
    let reqId: string | null = null;
    if (this.activeSessionId) {
      const payload: HistLoad = { sessionId: this.activeSessionId };
      reqId = this.send("hist.load", payload);
      this.pendingHistLoadId = reqId;
      this.store.update({ reloadingHistory: reqId !== null });
    } else {
      this.pendingHistLoadId = null;
      if (this.store.getState().reloadingHistory) {
        this.store.update({ reloadingHistory: false });
      }
    }
    for (const listener of this.historyReloadListeners) {
      listener(this.activeSessionId, reason, reqId);
    }
  }

  private handleDeny(code: ErrorCode): void {
    this.cancelWelcomeTimer();
    this.cancelIdleTimer();
    this.cancelProbeTimer();
    if (code === "SUPERSEDED") {
      this.deniedOnSocket = true;
      this.cancelReconnectTimer();
      this.store.update({
        phase: "superseded",
        lastError: "SUPERSEDED",
        autoConnecting: false,
        reconnecting: false,
        reloadingHistory: false,
      });
      return;
    }

    if (isAuthOrFatalDeny(code)) {
      this.deniedOnSocket = true;
      this.cancelReconnectTimer();
      if (code === "AUTH_FAILED") {
        clearSavedToken({
          localStorage: this.localStorage,
          sessionStorage: this.sessionStorage,
        });
      }
      this.store.update({
        phase: "unregistered",
        lastError: code,
        autoConnecting: false,
        reconnecting: false,
        reloadingHistory: false,
      });
    }
  }

  private handleUnexpectedClose(gen: number): void {
    if (gen !== this.socketGen) return;
    if (this.manualDisconnect || this.deniedOnSocket) return;
    if (!this.token) return;

    this.store.update({
      phase: "disconnected",
      reconnecting: true,
      autoConnecting: false,
      reloadingHistory: false,
    });

    const delay = nextBackoffMs(this.backoffAttempt);
    this.backoffAttempt += 1;

    this.cancelReconnectTimer();
    this.reconnectTimer = this.scheduler.setTimeout(() => {
      this.reconnectTimer = null;
      if (this.manualDisconnect || !this.token) return;
      // 再接続の待ち時間・試行中も状態は「切断」のまま維持する（docs/design/02_ui.md）
      this.openSocket();
    }, delay);
  }

  private detachAndCloseSocket(): void {
    this.cancelWelcomeTimer();
    this.cancelIdleTimer();
    this.cancelProbeTimer();
    this.socketOpenedAt = null;
    this.lastReceivedAt = null;
    this.socketGen += 1;
    const current = this.ws;
    this.ws = null;
    if (current) {
      current.onopen = null;
      current.onmessage = null;
      current.onerror = null;
      current.onclose = null;
      try {
        current.close();
      } catch {
        // 既に閉じている場合は無視
      }
    }
  }

  /** 応答の無いソケットを捨て、切断として次の試行を待つ（onclose は呼ばせない） */
  private abandonSocket(gen: number, socket: WebSocketLike): void {
    this.cancelWelcomeTimer();
    this.cancelIdleTimer();
    this.cancelProbeTimer();
    this.socketOpenedAt = null;
    this.lastReceivedAt = null;
    this.ws = null;
    socket.onopen = null;
    socket.onmessage = null;
    socket.onerror = null;
    socket.onclose = null;
    try {
      socket.close();
    } catch {
      // 既に閉じている場合は無視
    }
    this.handleUnexpectedClose(gen);
  }

  /** つながっている今のソケットに、生存の期限を（張り直して）付ける */
  private armIdleTimer(): void {
    const gen = this.socketGen;
    const socket = this.ws;
    this.cancelIdleTimer();
    if (!socket) return;
    this.idleTimer = this.scheduler.setTimeout(() => {
      this.idleTimer = null;
      if (gen !== this.socketGen || this.ws !== socket) return;
      // 期限まで何も届かなかった（通信が切れている）
      this.abandonSocket(gen, socket);
    }, this.idleTimeoutMs);
  }

  private cancelIdleTimer(): void {
    if (this.idleTimer !== null) {
      this.scheduler.clearTimeout(this.idleTimer);
      this.idleTimer = null;
    }
  }

  private cancelWelcomeTimer(): void {
    if (this.welcomeTimer !== null) {
      this.scheduler.clearTimeout(this.welcomeTimer);
      this.welcomeTimer = null;
    }
  }

  /** ゾンビソケットを捨てて、待ち時間なしで即座に再接続を試みる */
  private reconnectImmediately(): void {
    if (this.manualDisconnect || !this.token) return;
    this.detachAndCloseSocket();
    this.cancelReconnectTimer();
    this.backoffAttempt = 0;
    this.store.update({
      phase: "disconnected",
      reconnecting: true,
      autoConnecting: false,
      reloadingHistory: false,
    });
    this.openSocket();
  }

  /** つながっているソケットに `conn.resync` を送って疎通を確かめ、応答が無ければ即座につなぎ直す */
  private startProbe(): void {
    if (!this.ws || this.ws.readyState !== WS_OPEN) {
      this.reconnectImmediately();
      return;
    }
    const gen = this.socketGen;
    const socket = this.ws;
    if (this.pendingResyncId === null) {
      const resyncPayload: ConnResync = { lastSeq: this.store.getState().lastSeq };
      let sentId: string | null = null;
      try {
        sentId = this.send("conn.resync", resyncPayload);
      } catch {
        sentId = null;
      }
      if (sentId === null) {
        this.reconnectImmediately();
        return;
      }
      this.pendingResyncId = sentId;
    }
    this.cancelProbeTimer();
    this.probeTimer = this.scheduler.setTimeout(() => {
      this.probeTimer = null;
      if (gen !== this.socketGen || this.ws !== socket) return;
      this.reconnectImmediately();
    }, this.probeTimeoutMs);
  }

  private cancelProbeTimer(): void {
    if (this.probeTimer !== null) {
      this.scheduler.clearTimeout(this.probeTimer);
      this.probeTimer = null;
    }
  }

  private cancelReconnectTimer(): void {
    if (this.reconnectTimer !== null) {
      this.scheduler.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }
}
