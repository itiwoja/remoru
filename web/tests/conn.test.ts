import { describe, expect, it } from "vitest";
import { t, type Key, type Lang } from "../src/core";
import type { Envelope } from "../src/protocol.gen";
import { createConnStore, type ConnPhase } from "../src/core";
import {
  ConnClient,
  TOKEN_STORAGE_KEY,
  buildWebSocketUrl,
  consumeTokenFromHash,
  isPlainHttp,
  nextBackoffMs,
  type HistoryLike,
  type LocationLike,
  type Scheduler,
  type StorageLike,
  type WebSocketLike,
} from "../src/conn";
import { applyHttpFeatureGuard, mountConnectView } from "../src/conn";

class FakeWebSocket implements WebSocketLike {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  readonly url: string;
  readyState = FakeWebSocket.CONNECTING;
  sent: string[] = [];
  closed = false;
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: unknown) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;

  constructor(url: string) {
    this.url = url;
  }

  send(data: string): void {
    this.sent.push(data);
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.readyState = FakeWebSocket.CLOSED;
    this.onclose?.({});
  }

  emitOpen(): void {
    this.readyState = FakeWebSocket.OPEN;
    this.onopen?.({});
  }

  emitEnvelope(env: Envelope): void {
    this.onmessage?.({ data: JSON.stringify(env) });
  }

  emitClose(): void {
    if (this.readyState === FakeWebSocket.CLOSED) return;
    this.readyState = FakeWebSocket.CLOSED;
    this.onclose?.({});
  }

  sentEnvelopes(): Envelope[] {
    return this.sent.map((raw) => JSON.parse(raw) as Envelope);
  }
}

/** 待ち時間（最大 10 秒）と見分けられるよう、テストでは welcome の期限をずらす */
const TEST_WELCOME_TIMEOUT_MS = 9_000;
/** 同じく、生存の期限も他と見分けられる値にする */
const TEST_IDLE_TIMEOUT_MS = 59_000;
/** 同じく、疎通確認の期限も他と見分けられる値にする */
const TEST_PROBE_TIMEOUT_MS = 4_500;

class FakeScheduler implements Scheduler {
  private nextId = 1;
  private tasks = new Map<number, { fn: () => void; ms: number }>();
  scheduledDelays: number[] = [];

  setTimeout(fn: () => void, ms: number): number {
    const id = this.nextId++;
    this.tasks.set(id, { fn, ms });
    this.scheduledDelays.push(ms);
    return id;
  }

  clearTimeout(id: unknown): void {
    if (typeof id === "number") {
      this.tasks.delete(id);
    }
  }

  pendingCount(): number {
    return this.tasks.size;
  }

  /** 再接続の待ち時間だけ（conn.welcome の期限・生存の期限・疎通確認の期限を除く） */
  reconnectDelays(): number[] {
    return this.scheduledDelays.filter(
      (ms) =>
        ms !== TEST_WELCOME_TIMEOUT_MS &&
        ms !== TEST_IDLE_TIMEOUT_MS &&
        ms !== TEST_PROBE_TIMEOUT_MS,
    );
  }

  runNext(): boolean {
    const first = this.tasks.entries().next();
    if (first.done) return false;
    const [id, task] = first.value;
    this.tasks.delete(id);
    task.fn();
    return true;
  }

  runByDelay(ms: number): boolean {
    for (const [id, task] of this.tasks.entries()) {
      if (task.ms === ms) {
        this.tasks.delete(id);
        task.fn();
        return true;
      }
    }
    return false;
  }
}

class MemoryStorage implements StorageLike {
  private map = new Map<string, string>();

  getItem(key: string): string | null {
    return this.map.get(key) ?? null;
  }

  setItem(key: string, value: string): void {
    this.map.set(key, value);
  }

  removeItem(key: string): void {
    this.map.delete(key);
  }
}

function makeLocation(overrides: Partial<LocationLike> = {}): LocationLike {
  return {
    protocol: "https:",
    host: "dev.tailnet.ts.net",
    pathname: "/",
    search: "",
    hash: "",
    ...overrides,
  };
}

function makeHistory(location: LocationLike): {
  history: HistoryLike;
  calls: Array<{ data: unknown; unused: string; url: string | URL | null | undefined }>;
} {
  const calls: Array<{ data: unknown; unused: string; url: string | URL | null | undefined }> = [];
  const history: HistoryLike = {
    state: null,
    replaceState(data, unused, url) {
      calls.push({ data, unused, url });
      if (typeof url === "string") {
        const hashIdx = url.indexOf("#");
        location.hash = hashIdx >= 0 ? url.slice(hashIdx) : "";
      }
    },
  };
  return { history, calls };
}

function welcomeEnvelope(currentSeq = 0, ref = "c-000001"): Envelope {
  return {
    v: 1,
    id: "h-000001",
    type: "conn.welcome",
    ref,
    seq: null,
    data: {
      hostVersion: "0.1.0",
      currentSeq,
      capabilities: ["pi"],
      activeRuns: [],
    },
    error: null,
  };
}

function denyEnvelope(
  code: "AUTH_FAILED" | "SUPERSEDED" | "PROTOCOL_VERSION_MISMATCH",
  message = "denied",
  ref: string | null = null,
): Envelope {
  return {
    v: 1,
    id: "h-000002",
    type: "conn.deny",
    ref,
    seq: null,
    data: null,
    error: {
      code,
      message,
      details: null,
    },
  };
}

function setupClient(options: {
  location?: LocationLike;
  localStorage?: MemoryStorage;
  sessionStorage?: MemoryStorage;
  activeSessionId?: string | null;
  lang?: Lang;
  now?: () => number;
} = {}) {
  let currentNow = 1_000_000;
  const nowFn = options.now ?? (() => currentNow);
  const advanceNow = (ms: number) => {
    currentNow += ms;
  };
  const sockets: FakeWebSocket[] = [];
  const scheduler = new FakeScheduler();
  const location = options.location ?? makeLocation();
  const { history, calls: historyCalls } = makeHistory(location);
  const localStorage = options.localStorage ?? new MemoryStorage();
  const sessionStorage = options.sessionStorage ?? new MemoryStorage();
  const store = createConnStore({
    isPlainHttp: isPlainHttp(location),
    lang: options.lang ?? "ja",
  });
  const historyReloads: Array<{ sessionId: string | null; reason: string }> = [];

  const client = new ConnClient({
    store,
    createWebSocket: (url) => {
      const ws = new FakeWebSocket(url);
      sockets.push(ws);
      return ws;
    },
    scheduler,
    welcomeTimeoutMs: TEST_WELCOME_TIMEOUT_MS,
    idleTimeoutMs: TEST_IDLE_TIMEOUT_MS,
    probeTimeoutMs: TEST_PROBE_TIMEOUT_MS,
    now: nowFn,
    localStorage,
    sessionStorage,
    location,
    history,
    userAgent: "RemoruTestBrowser/1.0",
    activeSessionId: options.activeSessionId ?? null,
    onHistoryReload: (sessionId, reason) => {
      historyReloads.push({ sessionId, reason });
    },
  });

  return {
    client,
    store,
    sockets,
    scheduler,
    advanceNow,
    location,
    history,
    historyCalls,
    localStorage,
    sessionStorage,
    historyReloads,
  };
}

describe("conn: chunk の重複抑止", () => {
  it("再接続・別 run・旧形式・終了・ホスト変更を扱う", () => {
    const { client, sockets, scheduler, location } = setupClient();
    const received: Envelope[] = [];
    client.onMessage((env) => { if (env.type.endsWith(".chunk")) received.push(env); });
    const chunk = (type: string, runId: string, chunkIndex?: unknown): Envelope => ({
      v: 1, id: "chunk", type, ref: null, seq: null,
      data: chunkIndex === undefined ? { runId } : { runId, chunkIndex }, error: null,
    });
    const welcome = (runs: string[]): Envelope => {
      const env = welcomeEnvelope();
      env.data = { hostVersion: "0.1.0", currentSeq: 0, capabilities: [],
        activeRuns: runs.map((runId) => ({ runId, sessionId: "s", kind: "chat" })) };
      return env;
    };
    client.connect("token");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcome(["r", "other"]));
    sockets[0].emitEnvelope(chunk("chat.chunk", "r", 0));
    sockets[0].emitEnvelope(chunk("shell.chunk", "other", 0));
    sockets[0].emitClose();
    expect(scheduler.runNext()).toBe(true);
    sockets[1].emitOpen();
    sockets[1].emitEnvelope(welcome(["r", "other"]));
    sockets[1].emitEnvelope(chunk("chat.chunk", "r", 0));
    sockets[1].emitEnvelope(chunk("chat.chunk", "r", 1));
    sockets[1].emitEnvelope(chunk("shell.chunk", "other", 0));
    sockets[1].emitEnvelope(chunk("shell.chunk", "other", 1));
    sockets[1].emitEnvelope(chunk("chat.chunk", "r"));
    sockets[1].emitEnvelope(chunk("chat.chunk", "r"));
    sockets[1].emitEnvelope(chunk("chat.chunk", "r", -1));
    sockets[1].emitEnvelope(chunk("chat.chunk", "r", 9007199254740992));
    expect(received).toHaveLength(8);
    sockets[1].emitEnvelope({ v: 1, id: "end", type: "chat.done", ref: null, seq: 1, data: { runId: "r" }, error: null });
    sockets[1].emitEnvelope(chunk("chat.chunk", "r", 0));
    expect(received).toHaveLength(9);
    location.host = "another-host";
    client.connect("token");
    sockets[2].emitOpen();
    sockets[2].emitEnvelope(welcome(["r", "other"]));
    sockets[2].emitEnvelope(chunk("shell.chunk", "other", 0));
    expect(received).toHaveLength(10);
    sockets[2].emitClose();
    expect(scheduler.runNext()).toBe(true);
    sockets[3].emitOpen();
    sockets[3].emitEnvelope(welcome([]));
    sockets[3].emitEnvelope(chunk("shell.chunk", "other", 0));
    expect(received).toHaveLength(11);
  });
});

describe("conn: WebSocket URL・conn.hello", () => {
  it("HTTPS は wss://、HTTP は ws:// の同一オリジン /remoru に接続する", () => {
    expect(buildWebSocketUrl(makeLocation({ protocol: "https:", host: "box.ts.net" }))).toBe(
      "wss://box.ts.net/remoru",
    );
    expect(buildWebSocketUrl(makeLocation({ protocol: "http:", host: "192.168.1.10:4649" }))).toBe(
      "ws://192.168.1.10:4649/remoru",
    );
  });

  it("conn.hello が最初のメッセージで、v: 1・clientOs: 'web' を持つ", () => {
    const { client, sockets } = setupClient();
    client.connect("tok_secret_123");

    expect(sockets).toHaveLength(1);
    const ws = sockets[0];
    // conn.welcome 前は通常 send() を止める
    expect(client.send("repo.list", {})).toBeNull();

    ws.emitOpen();
    const sent = ws.sentEnvelopes();
    expect(sent).toHaveLength(1);
    expect(sent[0]).toEqual({
      v: 1,
      id: "c-000001",
      type: "conn.hello",
      ref: null,
      seq: null,
      data: {
        token: "tok_secret_123",
        clientVersion: "0.1.0",
        clientOs: "web",
        userAgent: "RemoruTestBrowser/1.0",
      },
      error: null,
    });
  });
});

describe("conn: 指数バックオフと切断状態", () => {
  it("指数バックオフが 1 → 2 → 4 → 8 → 10 → 10 → 10 秒になる", () => {
    expect([0, 1, 2, 3, 4, 5, 6].map((n) => nextBackoffMs(n))).toEqual([
      1000, 2000, 4000, 8000, 10000, 10000, 10000,
    ]);

    const { client, store, sockets, scheduler } = setupClient();
    const phases: ConnPhase[] = [];
    store.subscribe((s) => phases.push(s.phase));

    client.connect("tok_backoff");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(10));
    expect(store.getState().phase).toBe("connected");

    // 切断 → 7 回連続で接続失敗させる
    sockets[0].emitClose();
    expect(store.getState().phase).toBe("disconnected");

    for (let i = 1; i <= 6; i++) {
      expect(scheduler.runNext()).toBe(true);
      // 再接続の待ち時間・試行中も状態は「切断」のまま
      expect(store.getState().phase).toBe("disconnected");
      expect(sockets).toHaveLength(i + 1);
      sockets[i].emitClose();
      expect(store.getState().phase).toBe("disconnected");
    }

    expect(scheduler.reconnectDelays()).toEqual([
      1000, 2000, 4000, 8000, 10000, 10000, 10000,
    ]);

    // 復帰したらバックオフが 1 秒へ戻る
    expect(scheduler.runNext()).toBe(true);
    const recovered = sockets[sockets.length - 1];
    recovered.emitOpen();
    recovered.emitEnvelope(welcomeEnvelope(12));
    expect(store.getState().phase).toBe("connected");

    recovered.emitClose();
    expect(scheduler.reconnectDelays().at(-1)).toBe(1000);
  });

  it("conn.welcome が期限までに来なければソケットを閉じて切断として次の試行を待つ", () => {
    const { client, store, sockets, scheduler } = setupClient();
    client.connect("tok_welcome_timeout");
    sockets[0].emitOpen();
    expect(scheduler.scheduledDelays).toEqual([TEST_WELCOME_TIMEOUT_MS]);

    // 期限が来る（welcome は来ないまま）
    expect(scheduler.runNext()).toBe(true);
    expect(sockets[0].closed).toBe(true);
    expect(store.getState().phase).toBe("disconnected");
    expect(store.getState().reconnecting).toBe(true);
    expect(scheduler.reconnectDelays()).toEqual([1000]);

    // 次の試行で新しいソケットを開き、welcome が来ればつながる
    expect(scheduler.runNext()).toBe(true);
    expect(sockets).toHaveLength(2);
    sockets[1].emitOpen();
    sockets[1].emitEnvelope(welcomeEnvelope(3, "c-000002"));
    expect(store.getState().phase).toBe("connected");
    // 残るのは生存の期限だけ
    expect(scheduler.pendingCount()).toBe(1);
  });

  it("welcome を受けたら welcome の期限は消え、生存の期限に置き換わる", () => {
    const { client, store, sockets, scheduler } = setupClient();
    client.connect("tok_welcome_ok");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(1));
    expect(store.getState().phase).toBe("connected");
    expect(scheduler.pendingCount()).toBe(1);
    expect(scheduler.scheduledDelays).toEqual([TEST_WELCOME_TIMEOUT_MS, TEST_IDLE_TIMEOUT_MS]);
    expect(sockets[0].closed).toBe(false);
  });

  it("つながった後、生存の期限まで何も届かなければ切断とみなしてつなぎ直す", () => {
    const { client, store, sockets, scheduler } = setupClient();
    client.connect("tok_idle");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(1));
    expect(store.getState().phase).toBe("connected");

    // 何も届かないまま生存の期限が来る
    expect(scheduler.runNext()).toBe(true);
    expect(sockets[0].closed).toBe(true);
    expect(store.getState().phase).toBe("disconnected");
    expect(store.getState().reconnecting).toBe(true);
    expect(scheduler.reconnectDelays()).toEqual([1000]);

    // つなぎ直して welcome が来れば戻る
    expect(scheduler.runNext()).toBe(true);
    expect(sockets).toHaveLength(2);
    sockets[1].emitOpen();
    sockets[1].emitEnvelope(welcomeEnvelope(2, "c-000002"));
    expect(store.getState().phase).toBe("connected");
  });

  it("何か届くたびに生存の期限を張り直し、届いている間は切らない", () => {
    const { client, store, sockets, scheduler } = setupClient();
    client.connect("tok_idle_extend");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(1));
    const idleArmed = () => scheduler.scheduledDelays.filter((ms) => ms === TEST_IDLE_TIMEOUT_MS).length;
    expect(idleArmed()).toBe(1);

    const status: Envelope = {
      v: 1,
      id: "h-000010",
      type: "host.status",
      ref: null,
      seq: null,
      data: { uptimeSec: 30, activeRuns: 0, clients: 1 },
      error: null,
    };
    sockets[0].emitEnvelope(status);
    sockets[0].emitEnvelope(status);
    // 張り直すたびに前の期限は消え、残るのは 1 つだけ
    expect(idleArmed()).toBe(3);
    expect(scheduler.pendingCount()).toBe(1);
    expect(store.getState().phase).toBe("connected");
    expect(sockets[0].closed).toBe(false);
  });

  it("手動で切断したら生存の期限も消える", () => {
    const { client, sockets, scheduler } = setupClient();
    client.connect("tok_idle_manual");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(1));
    expect(scheduler.pendingCount()).toBe(1);
    client.disconnect();
    expect(scheduler.pendingCount()).toBe(0);
  });

  it("retryNow() は再接続の待ち中だけ、すぐつなぎ直して待ち時間を 1 秒に戻す", () => {
    const { client, store, sockets, scheduler } = setupClient();
    client.connect("tok_retry_now");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(1));

    // つながっている間は何もしない
    expect(client.retryNow()).toBe(false);
    expect(sockets).toHaveLength(1);

    // 何度か失敗させて待ち時間を伸ばす
    sockets[0].emitClose();
    for (let i = 1; i <= 4; i++) {
      expect(scheduler.runNext()).toBe(true);
      sockets[i].emitClose();
    }
    expect(scheduler.reconnectDelays().at(-1)).toBe(10000);
    expect(scheduler.pendingCount()).toBe(1);

    // 通信が戻った：待ちを打ち切ってすぐ開く
    expect(client.retryNow()).toBe(true);
    expect(sockets).toHaveLength(6);
    expect(store.getState().phase).toBe("disconnected");
    // 待ちのタイマーは消え、残るのは welcome の期限だけ
    expect(scheduler.pendingCount()).toBe(1);

    // この試行も失敗したら、待ち時間は 1 秒からやり直す
    sockets[5].emitClose();
    expect(scheduler.reconnectDelays().at(-1)).toBe(1000);

    // 試行中（待ちではない）に呼んでも二重に開かない
    expect(scheduler.runNext()).toBe(true);
    expect(sockets).toHaveLength(7);
    expect(client.retryNow()).toBe(false);
    expect(sockets).toHaveLength(7);
  });

  it("手動で切断したあとや置き換え済みでは retryNow() でつなぎ直さない", () => {
    const { client, sockets } = setupClient();
    client.connect("tok_retry_manual");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(1));
    client.disconnect();
    expect(client.retryNow()).toBe(false);
    expect(sockets).toHaveLength(1);

    client.reconnectHere();
    sockets[1].emitOpen();
    sockets[1].emitEnvelope(welcomeEnvelope(2, "c-000002"));
    sockets[1].emitEnvelope(denyEnvelope("SUPERSEDED"));
    sockets[1].emitClose();
    expect(client.retryNow()).toBe(false);
    expect(sockets).toHaveLength(2);
  });

  it("スリープ復帰などで実経過時間が idleTimeoutMs を超えていれば retryNow() で即座につなぎ直す", () => {
    const { client, store, sockets, advanceNow } = setupClient();
    client.connect("tok_sleep_resume");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(10));
    expect(store.getState().phase).toBe("connected");

    // Doze 中にタイマーが止まった想定で実時間だけ進める
    advanceNow(TEST_IDLE_TIMEOUT_MS);
    expect(client.retryNow()).toBe(true);
    expect(sockets[0].closed).toBe(true);
    expect(sockets).toHaveLength(2);
    expect(store.getState().phase).toBe("disconnected");
    expect(store.getState().reconnecting).toBe(true);
  });

  it("接続中に一定時間無通信で復帰したら conn.resync で疎通を確かめ、応答があれば維持し、無ければすぐつなぎ直す", () => {
    const { client, store, sockets, scheduler, advanceNow } = setupClient();
    client.connect("tok_probe");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(5));

    // 3 秒以上経過して復帰 → conn.resync で疎通確認を送る
    advanceNow(3_500);
    expect(client.retryNow()).toBe(true);
    expect(sockets).toHaveLength(1);
    const probeEnv = sockets[0].sentEnvelopes().at(-1);
    expect(probeEnv?.type).toBe("conn.resync");
    expect(probeEnv?.data).toEqual({ lastSeq: 5 });

    // 疎通確認の実行中は二重に送らない
    expect(client.retryNow()).toBe(false);

    // 応答が返れば接続を維持し、プローブタイマーは消える
    sockets[0].emitEnvelope({
      v: 1,
      id: "h-probe-ok",
      type: "conn.resync",
      ref: probeEnv?.id ?? null,
      seq: null,
      data: null,
      error: null,
    });
    expect(scheduler.runByDelay(TEST_PROBE_TIMEOUT_MS)).toBe(false);
    expect(store.getState().phase).toBe("connected");
    expect(sockets).toHaveLength(1);

    // 再度ネットワーク変化で疎通確認を送り、応答が無ければ即座につなぎ直す
    expect(client.retryNow({ networkChanged: true })).toBe(true);
    expect(scheduler.runByDelay(TEST_PROBE_TIMEOUT_MS)).toBe(true);
    expect(sockets[0].closed).toBe(true);
    expect(sockets).toHaveLength(2);
    expect(store.getState().phase).toBe("disconnected");
  });

  it("接続試行中（conn.welcome 待ち）に詰まっている状態で復帰・通信変化したら古いソケットを捨ててすぐやり直す", () => {
    const { client, sockets, advanceNow } = setupClient();
    client.connect("tok_stale_connecting");
    expect(sockets).toHaveLength(1);

    // 直後はデバウンスしてやり直さない
    expect(client.retryNow({ networkChanged: true })).toBe(false);
    expect(sockets).toHaveLength(1);

    // 500ms 以上経過後のネットワーク変化でやり直す
    advanceNow(600);
    expect(client.retryNow({ networkChanged: true })).toBe(true);
    expect(sockets[0].closed).toBe(true);
    expect(sockets).toHaveLength(2);

    // 通常の復帰でも 2 秒以上詰まっていればやり直す
    advanceNow(2_100);
    expect(client.retryNow()).toBe(true);
    expect(sockets[1].closed).toBe(true);
    expect(sockets).toHaveLength(3);
  });
});

describe("conn: SUPERSEDED と AUTH_FAILED", () => {
  it("conn.deny の SUPERSEDED では自動再接続せず、reconnectHere() を呼んだときだけ接続試行中へ戻る", () => {
    const { client, store, sockets, scheduler } = setupClient();
    client.connect("tok_one");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(5));
    expect(store.getState().phase).toBe("connected");

    sockets[0].emitEnvelope(denyEnvelope("SUPERSEDED", "別の端末が接続したため切断されました"));
    sockets[0].emitClose();

    expect(store.getState().phase).toBe("superseded");
    expect(scheduler.pendingCount()).toBe(0);
    expect(scheduler.reconnectDelays()).toEqual([]);
    expect(sockets).toHaveLength(1);

    // reconnectHere() を呼ぶと「接続試行中」へ戻り、新しい WebSocket を開く
    expect(client.reconnectHere()).toBe(true);
    expect(store.getState().phase).toBe("connecting");
    expect(sockets).toHaveLength(2);

    sockets[1].emitOpen();
    sockets[1].emitEnvelope(welcomeEnvelope(8, "c-000002"));
    expect(store.getState().phase).toBe("connected");
  });

  it("置き換え済みバナーの「この端末で再接続」ボタン押下で接続試行中へ戻る", () => {
    const root = document.createElement("div");
    const { client, store, sockets, scheduler } = setupClient();
    const view = mountConnectView({ root, client, store });

    client.connect("tok_ui_superseded");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(2));
    sockets[0].emitEnvelope(denyEnvelope("SUPERSEDED"));
    sockets[0].emitClose();

    const banner = root.querySelector<HTMLElement>('[data-role="disconnect-banner"]')!;
    const reconnectBtn = root.querySelector<HTMLButtonElement>('[data-role="reconnect-here"]')!;
    expect(banner.hidden).toBe(false);
    expect(reconnectBtn.hidden).toBe(false);
    expect(scheduler.pendingCount()).toBe(0);

    reconnectBtn.click();
    expect(store.getState().phase).toBe("connecting");
    expect(banner.hidden).toBe(true);
    expect(sockets).toHaveLength(2);

    view.dispose();
  });

  it("conn.deny の AUTH_FAILED では未登録へ戻り自動再接続せず、入力を残したまま再入力を促す", () => {
    const root = document.createElement("div");
    const { client, store, sockets, scheduler } = setupClient();
    const view = mountConnectView({ root, client, store });

    const tokenInput = root.querySelector<HTMLInputElement>('[data-role="token-input"]')!;
    const form = root.querySelector<HTMLFormElement>('[data-role="connect-form"]')!;

    tokenInput.value = "wrong_token_abc";
    form.dispatchEvent(new Event("submit", { cancelable: true }));

    expect(store.getState().phase).toBe("connecting");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(denyEnvelope("AUTH_FAILED", "認証に失敗しました", "c-000001"));
    sockets[0].emitClose();

    expect(store.getState().phase).toBe("unregistered");
    expect(scheduler.pendingCount()).toBe(0);
    // 入力を残したままエラーを出す
    expect(tokenInput.value).toBe("wrong_token_abc");
    const status = root.querySelector<HTMLElement>('[data-role="connect-status"]')!;
    expect(status.textContent).toBe(t("ja", "conn.invalidToken"));

    view.dispose();
  });
});

describe("conn: 再接続時の conn.resync", () => {
  it("再接続して conn.welcome を受けたら conn.resync を lastSeq 付きで送る", () => {
    const { client, store, sockets, scheduler } = setupClient();
    client.connect("tok_resync");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(10));

    // 初回接続では conn.resync を送らない
    expect(sockets[0].sentEnvelopes().map((e) => e.type)).toEqual(["conn.hello"]);
    expect(store.getState().lastSeq).toBe(10);

    // ジャーナル付きイベントを受けて lastSeq が進む
    sockets[0].emitEnvelope({
      v: 1,
      id: "h-000009",
      type: "chat.done",
      ref: null,
      seq: 42,
      data: { sessionId: "s-1", runId: "r-1", status: "completed", error: null, usage: null, truncated: false },
      error: null,
    });
    expect(store.getState().lastSeq).toBe(42);

    // 切断して再接続
    sockets[0].emitClose();
    expect(scheduler.runNext()).toBe(true);
    const ws2 = sockets[1];
    ws2.emitOpen();
    ws2.emitEnvelope(welcomeEnvelope(50, "c-000002"));

    const sent2 = ws2.sentEnvelopes();
    expect(sent2.map((e) => e.type)).toEqual(["conn.hello", "conn.resync"]);
    expect(sent2[1].data).toEqual({ lastSeq: 42 });
  });

  it("conn.resync がエラー応答なら lastSeq を進めず、次回再接続で元の lastSeq を送り、成功時だけカーソルを確定する", () => {
    const { client, store, sockets, scheduler } = setupClient();
    client.connect("tok_resync_err");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(10));

    // ジャーナル付きイベントを受けて lastSeq が 42 に進む
    sockets[0].emitEnvelope({
      v: 1,
      id: "h-000009",
      type: "chat.done",
      ref: null,
      seq: 42,
      data: { sessionId: "s-1", runId: "r-1", status: "completed", error: null, usage: null, truncated: false },
      error: null,
    });
    expect(store.getState().lastSeq).toBe(42);

    // 1回目の再接続: welcome.currentSeq = 50 だが conn.resync が INTERNAL で失敗
    sockets[0].emitClose();
    expect(scheduler.runNext()).toBe(true);
    const ws2 = sockets[1];
    ws2.emitOpen();
    ws2.emitEnvelope(welcomeEnvelope(50, "c-000002"));

    const resyncReq1 = ws2.sentEnvelopes().find((e) => e.type === "conn.resync");
    expect(resyncReq1).toBeDefined();
    expect(resyncReq1!.data).toEqual({ lastSeq: 42 });

    ws2.emitEnvelope({
      v: 1,
      id: "h-000010",
      type: "conn.resync",
      ref: resyncReq1!.id,
      seq: null,
      data: null,
      error: {
        code: "INTERNAL",
        message: "resync failed",
        details: null,
      },
    });

    // 失敗時は welcome.currentSeq (50) へ進めない
    expect(store.getState().lastSeq).toBe(42);

    // 2回目の再接続: 元の lastSeq (42) が再送対象として送られる
    ws2.emitClose();
    expect(scheduler.runNext()).toBe(true);
    const ws3 = sockets[2];
    ws3.emitOpen();
    ws3.emitEnvelope(welcomeEnvelope(60, "c-000004"));

    const resyncReq2 = ws3.sentEnvelopes().find((e) => e.type === "conn.resync");
    expect(resyncReq2).toBeDefined();
    expect(resyncReq2!.data).toEqual({ lastSeq: 42 });

    // 成功応答を受けたら welcome.currentSeq (60) までカーソル確定
    ws3.emitEnvelope({
      v: 1,
      id: "h-000011",
      type: "conn.resync",
      ref: resyncReq2!.id,
      seq: null,
      data: {},
      error: null,
    });
    expect(store.getState().lastSeq).toBe(60);

    // 3回目の再接続では確定済みの 60 が送られる
    ws3.emitClose();
    expect(scheduler.runNext()).toBe(true);
    const ws4 = sockets[3];
    ws4.emitOpen();
    ws4.emitEnvelope(welcomeEnvelope(70, "c-000006"));

    const resyncReq3 = ws4.sentEnvelopes().find((e) => e.type === "conn.resync");
    expect(resyncReq3).toBeDefined();
    expect(resyncReq3!.data).toEqual({ lastSeq: 60 });
  });

  it("conn.resync が SEQ_TOO_OLD なら lastSeq を welcome.currentSeq まで進め、次の再接続ではその値を送る", () => {
    const { client, store, sockets, scheduler } = setupClient({ activeSessionId: "sess-old" });
    client.connect("tok_seq_too_old");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(10));
    sockets[0].emitEnvelope({
      v: 1,
      id: "h-000009",
      type: "chat.done",
      ref: null,
      seq: 42,
      data: { sessionId: "s-1", runId: "r-1", status: "completed", error: null, usage: null, truncated: false },
      error: null,
    });
    expect(store.getState().lastSeq).toBe(42);

    // 1回目の再接続: welcome.currentSeq = 50、conn.resync は SEQ_TOO_OLD
    sockets[0].emitClose();
    expect(scheduler.runNext()).toBe(true);
    const ws2 = sockets[1];
    ws2.emitOpen();
    ws2.emitEnvelope(welcomeEnvelope(50, "c-000002"));

    const resyncReq1 = ws2.sentEnvelopes().find((e) => e.type === "conn.resync");
    expect(resyncReq1!.data).toEqual({ lastSeq: 42 });

    ws2.emitEnvelope({
      v: 1,
      id: "h-000010",
      type: "conn.resync",
      ref: resyncReq1!.id,
      seq: null,
      data: null,
      error: { code: "SEQ_TOO_OLD", message: "too old", details: null },
    });

    // 履歴は取り直すので、カーソルは max(42, 50) = 50 へ進む
    expect(store.getState().lastSeq).toBe(50);

    // 2回目の再接続では 50 が送られる（42 を送り直して再び SEQ_TOO_OLD にならない）
    ws2.emitClose();
    expect(scheduler.runNext()).toBe(true);
    const ws3 = sockets[2];
    ws3.emitOpen();
    ws3.emitEnvelope(welcomeEnvelope(55, "c-000004"));

    const resyncReq2 = ws3.sentEnvelopes().find((e) => e.type === "conn.resync");
    expect(resyncReq2).toBeDefined();
    expect(resyncReq2!.data).toEqual({ lastSeq: 50 });
  });

  it("conn.resync が SEQ_TOO_OLD でも welcome.currentSeq が lastSeq より小さければ lastSeq を戻さない", () => {
    const { client, store, sockets, scheduler } = setupClient();
    client.connect("tok_seq_too_old_lower");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(80));
    expect(store.getState().lastSeq).toBe(80);

    sockets[0].emitClose();
    expect(scheduler.runNext()).toBe(true);
    const ws2 = sockets[1];
    ws2.emitOpen();
    ws2.emitEnvelope(welcomeEnvelope(30, "c-000002"));
    const resyncReq = ws2.sentEnvelopes().find((e) => e.type === "conn.resync");
    ws2.emitEnvelope({
      v: 1,
      id: "h-000010",
      type: "conn.resync",
      ref: resyncReq!.id,
      seq: null,
      data: null,
      error: { code: "SEQ_TOO_OLD", message: "too old", details: null },
    });
    expect(store.getState().lastSeq).toBe(80);
  });
});

describe("conn: トークン付きリンク #t=<token>", () => {
  it("#t=<token> を読んだ直後に history.replaceState で # 以降を消し、URL・履歴にトークンが残らない", () => {
    const location = makeLocation({
      pathname: "/app",
      search: "?x=1",
      hash: "#t=link_token_999",
    });
    const { history, calls } = makeHistory(location);

    const token = consumeTokenFromHash(location, history);
    expect(token).toBe("link_token_999");
    expect(calls).toHaveLength(1);
    expect(calls[0].url).toBe("/app?x=1");
    expect(location.hash).toBe("");
  });

  it("start() で #t=<token> から自動接続し、初回接続画面を出さない", () => {
    const root = document.createElement("div");
    const location = makeLocation({
      pathname: "/",
      search: "",
      hash: "#t=auto_token_777",
    });
    const { client, store, sockets, historyCalls, localStorage } = setupClient({ location });
    const view = mountConnectView({ root, client, store });

    client.start();

    expect(historyCalls).toHaveLength(1);
    expect(historyCalls[0].url).toBe("/");
    expect(location.hash).toBe("");
    expect(localStorage.getItem(TOKEN_STORAGE_KEY)).toBe("auto_token_777");
    expect(store.getState().phase).toBe("connecting");
    expect(sockets).toHaveLength(1);

    // トークン付きリンクで開いたときは初回接続画面（SCR-002）を出さない
    const screen = root.querySelector<HTMLElement>('[data-screen="connect"]')!;
    expect(screen.hidden).toBe(true);

    view.dispose();
  });

  it("「記憶しない」設定のとき #t=<token> は sessionStorage に入り localStorage に入らない", () => {
    const location = makeLocation({ hash: "#t=link_ephemeral_1" });
    const { client, store, localStorage, sessionStorage } = setupClient({ location });
    store.update({ dontRemember: true });

    client.start();

    expect(location.hash).toBe("");
    expect(sessionStorage.getItem(TOKEN_STORAGE_KEY)).toBe("link_ephemeral_1");
    expect(localStorage.getItem(TOKEN_STORAGE_KEY)).toBeNull();
    expect(store.getState().dontRemember).toBe(true);
    expect(store.getState().phase).toBe("connecting");
  });

  it("sessionStorage に保存済みトークンがあれば #t=<token> もその保存先（sessionStorage）に入れる", () => {
    const localStorage = new MemoryStorage();
    const sessionStorage = new MemoryStorage();
    sessionStorage.setItem(TOKEN_STORAGE_KEY, "tok_old_session");
    const location = makeLocation({ hash: "#t=link_ephemeral_2" });
    const { client, store } = setupClient({ location, localStorage, sessionStorage });

    client.start();

    expect(sessionStorage.getItem(TOKEN_STORAGE_KEY)).toBe("link_ephemeral_2");
    expect(localStorage.getItem(TOKEN_STORAGE_KEY)).toBeNull();
    expect(store.getState().dontRemember).toBe(true);
  });
});

describe("conn: 切断中の送信停止・下書き保持・復帰と hist.load", () => {
  it("切断中は send() を止め、入力中の下書きを保持し、復帰後も下書きが残ってバナーが消え hist.load が要求される", () => {
    const root = document.createElement("div");
    const { client, store, sockets, scheduler, historyReloads } = setupClient({
      activeSessionId: "sess-42",
    });
    const view = mountConnectView({ root, client, store });

    // 下書き入力欄と送信ボタンをバインド
    const textarea = document.createElement("textarea");
    const sendBtn = document.createElement("button");
    root.append(textarea, sendBtn);
    view.bindComposer({ textarea, sendButton: sendBtn });

    // 接続確立
    client.connect("tok_draft");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(3));
    expect(store.getState().phase).toBe("connected");
    expect(sendBtn.disabled).toBe(false);

    // 下書きを入力
    textarea.value = "書きかけのメッセージ";
    textarea.dispatchEvent(new Event("input"));
    expect(store.getState().draft).toBe("書きかけのメッセージ");

    // 切断
    sockets[0].emitClose();
    expect(store.getState().phase).toBe("disconnected");

    const banner = root.querySelector<HTMLElement>('[data-role="disconnect-banner"]')!;
    expect(banner.hidden).toBe(false);
    expect(banner.textContent).toContain(t("ja", "conn.disconnected"));
    expect(sendBtn.disabled).toBe(true);

    // 切断中は send() を止める
    const beforeCount = sockets[0].sent.length;
    expect(client.send("chat.send", { sessionId: "sess-42", text: "書きかけのメッセージ" })).toBeNull();
    expect(sockets[0].sent.length).toBe(beforeCount);

    // 切断中に下書きをさらに書き足せる・消えない
    textarea.value = "書きかけのメッセージ（続き）";
    textarea.dispatchEvent(new Event("input"));
    expect(store.getState().draft).toBe("書きかけのメッセージ（続き）");

    // 再接続・復帰
    expect(scheduler.runNext()).toBe(true);
    const ws2 = sockets[1];
    ws2.emitOpen();
    ws2.emitEnvelope(welcomeEnvelope(5, "c-000002"));

    // 復帰後：下書きが残り、切断バナーが消え、送信可能になり、hist.load が要求される
    expect(store.getState().phase).toBe("connected");
    expect(textarea.value).toBe("書きかけのメッセージ（続き）");
    expect(store.getState().draft).toBe("書きかけのメッセージ（続き）");
    expect(banner.hidden).toBe(true);
    expect(sendBtn.disabled).toBe(false);

    const sent2 = ws2.sentEnvelopes();
    const histReq = sent2.find((e) => e.type === "hist.load");
    expect(histReq).toBeDefined();
    expect(histReq?.data).toEqual({ sessionId: "sess-42" });
    expect(historyReloads).toEqual([{ sessionId: "sess-42", reason: "reconnected" }]);

    // hist.load の応答までは読み込み中表示が出、応答で消える
    const reloadingNotice = root.querySelector<HTMLElement>('[data-role="reloading-notice"]')!;
    expect(reloadingNotice.hidden).toBe(false);
    expect(reloadingNotice.textContent).toBe(t("ja", "conn.reloading"));

    ws2.emitEnvelope({
      v: 1,
      id: "h-000020",
      type: "hist.load",
      ref: histReq!.id,
      seq: null,
      data: { messages: [], oldestSeq: null, hasMore: false },
      error: null,
    });
    expect(reloadingNotice.hidden).toBe(true);

    view.dispose();
  });

  it("セッション未選択で再接続したときは hist.load を送らず reloadingHistory も true にしない", () => {
    const root = document.createElement("div");
    const { client, store, sockets, scheduler } = setupClient({
      activeSessionId: null,
    });
    const view = mountConnectView({ root, client, store });

    client.connect("tok_no_session");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(3));
    expect(store.getState().phase).toBe("connected");

    // 切断 → 再接続
    sockets[0].emitClose();
    expect(scheduler.runNext()).toBe(true);
    const ws2 = sockets[1];
    ws2.emitOpen();
    ws2.emitEnvelope(welcomeEnvelope(6, "c-000002"));

    expect(store.getState().phase).toBe("connected");
    expect(ws2.sentEnvelopes().find((e) => e.type === "hist.load")).toBeUndefined();
    expect(store.getState().reloadingHistory).toBe(false);

    const reloadingNotice = root.querySelector<HTMLElement>('[data-role="reloading-notice"]')!;
    expect(reloadingNotice.hidden).toBe(true);

    view.dispose();
  });

  it("disconnect() 後は送信が止まり、状態が切断・履歴読み込み停止になり、自動再接続待ちとは区別した表示になる", () => {
    const root = document.createElement("div");
    const { client, store, sockets, scheduler } = setupClient({
      activeSessionId: "sess-manual",
    });
    const view = mountConnectView({ root, client, store });

    const textarea = document.createElement("textarea");
    const sendBtn = document.createElement("button");
    root.append(textarea, sendBtn);
    view.bindComposer({ textarea, sendButton: sendBtn });

    // 初回接続 → 切断 → 再接続直後（reloadingHistory === true の状態を作る）
    client.connect("tok_manual_disconnect");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(1));
    sockets[0].emitClose();
    expect(scheduler.runNext()).toBe(true);
    const ws2 = sockets[1];
    ws2.emitOpen();
    ws2.emitEnvelope(welcomeEnvelope(2, "c-000002"));

    expect(store.getState().phase).toBe("connected");
    expect(store.getState().reloadingHistory).toBe(true);
    expect(sendBtn.disabled).toBe(false);

    // 明示切断
    const sentBefore = ws2.sent.length;
    client.disconnect();

    expect(store.getState().phase).toBe("disconnected");
    expect(store.getState().reloadingHistory).toBe(false);
    expect(scheduler.pendingCount()).toBe(0);
    expect(client.send("chat.send", { sessionId: "sess-manual", text: "blocked" })).toBeNull();
    expect(ws2.sent.length).toBe(sentBefore);
    expect(sendBtn.disabled).toBe(true);

    const reloadingNotice = root.querySelector<HTMLElement>('[data-role="reloading-notice"]')!;
    expect(reloadingNotice.hidden).toBe(true);

    const statusText = root.querySelector<HTMLElement>('[data-role="conn-status-text"]')!;
    expect(statusText.textContent).toBe(t("ja", "conn.offline"));

    // 自動再接続待ち（「接続が切れました。再接続しています…」）とは区別した表示になる
    const banner = root.querySelector<HTMLElement>('[data-role="disconnect-banner"]')!;
    const bannerText = root.querySelector<HTMLElement>('[data-role="banner-text"]')!;
    const reconnectBtn = root.querySelector<HTMLButtonElement>('[data-role="reconnect-here"]')!;
    expect(banner.hidden).toBe(false);
    expect(bannerText.textContent).toBe(t("ja", "conn.offline"));
    expect(bannerText.textContent).not.toBe(t("ja", "conn.disconnected"));
    expect(reconnectBtn.hidden).toBe(false);
    expect(reconnectBtn.textContent).toBe(t("ja", "conn.connect"));

    // 再接続ボタンを押すと接続試行中へ戻る
    reconnectBtn.click();
    expect(store.getState().phase).toBe("connecting");
    expect(sockets).toHaveLength(3);

    view.dispose();
  });

  it("view.dispose() は bindComposer() の input リスナーをすべて解除し、破棄後の入力で下書きが変わらない", () => {
    const root = document.createElement("div");
    const { client, store } = setupClient();
    const view = mountConnectView({ root, client, store });

    const textarea1 = document.createElement("textarea");
    const sendBtn1 = document.createElement("button");
    const textarea2 = document.createElement("textarea");
    const sendBtn2 = document.createElement("button");
    root.append(textarea1, sendBtn1, textarea2, sendBtn2);

    view.bindComposer({ textarea: textarea1, sendButton: sendBtn1 });
    view.bindComposer({ textarea: textarea2, sendButton: sendBtn2 });

    textarea1.value = "破棄前の下書き";
    textarea1.dispatchEvent(new Event("input"));
    expect(store.getState().draft).toBe("破棄前の下書き");

    // 戻り値の解除関数を呼ばずに dispose() する
    view.dispose();

    textarea1.value = "破棄後の入力1";
    textarea1.dispatchEvent(new Event("input"));
    expect(store.getState().draft).toBe("破棄前の下書き");

    textarea2.value = "破棄後の入力2";
    textarea2.dispatchEvent(new Event("input"));
    expect(store.getState().draft).toBe("破棄前の下書き");
  });
});

describe("conn: トークン保存先（localStorage / sessionStorage）", () => {
  it("「このブラウザに記憶しない」で sessionStorage、通常は localStorage に保存する", () => {
    const root = document.createElement("div");
    const { client, store, localStorage, sessionStorage } = setupClient();
    const view = mountConnectView({ root, client, store });

    const tokenInput = root.querySelector<HTMLInputElement>('[data-role="token-input"]')!;
    const rememberCheck = root.querySelector<HTMLInputElement>('[data-role="dont-remember"]')!;
    const form = root.querySelector<HTMLFormElement>('[data-role="connect-form"]')!;

    // 通常（チェックなし）→ localStorage
    rememberCheck.checked = false;
    tokenInput.value = "tok_persist";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    expect(localStorage.getItem(TOKEN_STORAGE_KEY)).toBe("tok_persist");
    expect(sessionStorage.getItem(TOKEN_STORAGE_KEY)).toBeNull();

    // 「このブラウザに記憶しない」（チェックあり）→ sessionStorage（localStorage は消す）
    rememberCheck.checked = true;
    tokenInput.value = "tok_ephemeral";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    expect(sessionStorage.getItem(TOKEN_STORAGE_KEY)).toBe("tok_ephemeral");
    expect(localStorage.getItem(TOKEN_STORAGE_KEY)).toBeNull();

    view.dispose();
  });

  it("sessionStorage の保存済みトークンで start() したとき localStorage へ漏れない", () => {
    const localStorage = new MemoryStorage();
    const sessionStorage = new MemoryStorage();
    sessionStorage.setItem(TOKEN_STORAGE_KEY, "tok_session_only");
    const { client, store, sockets } = setupClient({ localStorage, sessionStorage });

    client.start();
    expect(store.getState().phase).toBe("connecting");
    expect(store.getState().dontRemember).toBe(true);
    expect(sessionStorage.getItem(TOKEN_STORAGE_KEY)).toBe("tok_session_only");
    expect(localStorage.getItem(TOKEN_STORAGE_KEY)).toBeNull();
    expect(sockets).toHaveLength(1);
  });
});

describe("conn: 平文 HTTP の案内とボタン無効化", () => {
  it("平文 HTTP では conn.httpWarning の案内を出し、通知・コピーのボタンを無効にする", () => {
    const root = document.createElement("div");
    const httpLocation = makeLocation({ protocol: "http:", host: "192.168.0.5:4649" });
    const { client, store } = setupClient({ location: httpLocation });

    const copyBtn = document.createElement("button");
    copyBtn.dataset.action = "copy";
    const notifyBtn = document.createElement("button");
    notifyBtn.dataset.action = "notify";
    const otherBtn = document.createElement("button");
    otherBtn.dataset.action = "other";
    root.append(copyBtn, notifyBtn, otherBtn);

    const view = mountConnectView({ root, client, store });
    applyHttpFeatureGuard(root, store.getState().isPlainHttp, store.getState().lang);

    const warning = root.querySelector<HTMLElement>('[data-role="http-warning"]')!;
    expect(warning.hidden).toBe(false);
    expect(warning.textContent).toBe(t("ja", "conn.httpWarning"));
    expect(copyBtn.disabled).toBe(true);
    expect(notifyBtn.disabled).toBe(true);
    expect(otherBtn.disabled).toBe(false);

    view.dispose();
  });

  it("HTTPS では conn.httpWarning を出さず、通知・コピーのボタンを有効のままにする", () => {
    const root = document.createElement("div");
    const httpsLocation = makeLocation({ protocol: "https:", host: "host.ts.net" });
    const { client, store } = setupClient({ location: httpsLocation });

    const copyBtn = document.createElement("button");
    copyBtn.dataset.action = "copy";
    const notifyBtn = document.createElement("button");
    notifyBtn.dataset.action = "notify";
    root.append(copyBtn, notifyBtn);

    const view = mountConnectView({ root, client, store });
    applyHttpFeatureGuard(root, store.getState().isPlainHttp, store.getState().lang);

    const warning = root.querySelector<HTMLElement>('[data-role="http-warning"]')!;
    expect(warning.hidden).toBe(true);
    expect(copyBtn.disabled).toBe(false);
    expect(notifyBtn.disabled).toBe(false);

    view.dispose();
  });
});

describe("conn: i18n（ja / en 切替・直書きなし）", () => {
  it("ja / en が切り替わり、画面の文言がすべて t() 経由である", () => {
    const root = document.createElement("div");
    const httpLocation = makeLocation({ protocol: "http:", host: "192.168.0.5:4649" });
    const { client, store, sockets } = setupClient({ location: httpLocation, lang: "ja" });
    const view = mountConnectView({ root, client, store });

    const expectText = (selector: string, key: Key, lang: Lang) => {
      const el = root.querySelector<HTMLElement>(selector);
      expect(el, selector).not.toBeNull();
      expect(el!.textContent).toBe(t(lang, key));
    };

    // ja の確認
    expectText('[data-role="connect-title"]', "conn.title", "ja");
    expectText('[data-role="connect-hint"]', "conn.installHint", "ja");
    expectText('[data-role="token-label"]', "conn.token", "ja");
    expectText('[data-role="remember-label"]', "conn.remember", "ja");
    expectText('[data-role="connect-submit"]', "conn.connect", "ja");
    expectText('[data-role="http-warning"]', "conn.httpWarning", "ja");
    expectText('[data-role="conn-status-text"]', "conn.offline", "ja");
    expectText('[data-lang="ja"]', "settings.languageJa", "ja");
    expectText('[data-lang="en"]', "settings.languageEn", "ja");

    // en へ切替
    view.setLang("en");
    expectText('[data-role="connect-title"]', "conn.title", "en");
    expectText('[data-role="connect-hint"]', "conn.installHint", "en");
    expectText('[data-role="token-label"]', "conn.token", "en");
    expectText('[data-role="remember-label"]', "conn.remember", "en");
    expectText('[data-role="connect-submit"]', "conn.connect", "en");
    expectText('[data-role="http-warning"]', "conn.httpWarning", "en");
    expectText('[data-role="conn-status-text"]', "conn.offline", "en");
    expectText('[data-lang="ja"]', "settings.languageJa", "en");
    expectText('[data-lang="en"]', "settings.languageEn", "en");

    // 接続中 → 置き換え済み の文言も en で確認
    client.connect("tok_i18n");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(welcomeEnvelope(1));
    expectText('[data-role="conn-status-text"]', "conn.connected", "en");

    sockets[0].emitEnvelope(denyEnvelope("SUPERSEDED"));
    sockets[0].emitClose();
    expectText('[data-role="banner-text"]', "conn.superseded", "en");
    expectText('[data-role="reconnect-here"]', "conn.reconnectHere", "en");

    // ja に戻すと即反映
    view.setLang("ja");
    expectText('[data-role="banner-text"]', "conn.superseded", "ja");
    expectText('[data-role="reconnect-here"]', "conn.reconnectHere", "ja");

    view.dispose();
  });
});
