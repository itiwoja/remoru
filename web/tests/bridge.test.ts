import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import indexHtml from "../index.html?raw";
import {
  BridgeError,
  DEFAULT_REQUEST_TIMEOUT_MS,
  bindUiBridge,
  createUiClient,
  type BridgeTransport,
} from "../src/bridge";
import { mountHistoryView } from "../src/chat";
import {
  ConnClient,
  TOKEN_STORAGE_KEY,
  type HistoryLike,
  type HistoryReloadReason,
  type LocationLike,
  type Scheduler,
  type StorageLike,
  type WebSocketLike,
} from "../src/conn";
import type {
  Envelope,
  ErrorBody,
  HistLoadResponse,
  HistMessage,
  RepoAddResponse,
  RepoCloneProgress,
  RepoInfo,
  WorktreeInfo,
} from "../src/protocol.gen";
import { mountShellUi, type ShellUiController } from "../src/shell";
import { createConnStore } from "../src/core";
import { initUi, type UiController } from "../src/layout";

class FakeScheduler implements Scheduler {
  private nextId = 1;
  private tasks = new Map<number, { fn: () => void; delay: number }>();

  setTimeout(fn: () => void, ms: number): number {
    const id = this.nextId++;
    this.tasks.set(id, { fn, delay: ms });
    return id;
  }

  clearTimeout(id: unknown): void {
    this.tasks.delete(id as number);
  }

  get activeCount(): number {
    return this.tasks.size;
  }

  scheduledDelays(): number[] {
    return Array.from(this.tasks.values()).map((task) => task.delay);
  }

  runAll(): void {
    const entries = Array.from(this.tasks.entries());
    this.tasks.clear();
    for (const [, task] of entries) {
      task.fn();
    }
  }
}

class FakeTransport implements BridgeTransport {
  private seq = 0;
  private messageListeners = new Set<(env: Envelope) => void>();
  private historyReloadListeners = new Set<
    (sessionId: string | null, reason: HistoryReloadReason, requestId: string | null) => void
  >();

  connected = true;
  sent: Array<{ id: string; type: string; data: unknown }> = [];
  activeSessionCalls: Array<string | null> = [];
  disconnectCalls = 0;

  send(type: string, data: unknown): string | null {
    if (!this.connected) return null;
    const id = `c-${String(++this.seq).padStart(6, "0")}`;
    this.sent.push({ id, type, data });
    return id;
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

  setActiveSession(sessionId: string | null): void {
    this.activeSessionCalls.push(sessionId);
  }

  disconnect(): void {
    this.disconnectCalls += 1;
    this.connected = false;
  }

  emit(env: Envelope): void {
    for (const listener of this.messageListeners) {
      listener(env);
    }
  }

  emitHistoryReload(
    sessionId: string | null,
    reason: HistoryReloadReason,
    requestId: string | null,
  ): void {
    for (const listener of this.historyReloadListeners) {
      listener(sessionId, reason, requestId);
    }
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

class FakeWebSocket implements WebSocketLike {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 3;

  readonly url: string;
  readyState = FakeWebSocket.CONNECTING;
  sent: string[] = [];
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
    if (this.readyState === FakeWebSocket.CLOSED) return;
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

  sentEnvelopes(): Envelope[] {
    return this.sent.map((raw) => JSON.parse(raw) as Envelope);
  }
}

function makeEnvelope(partial: Partial<Envelope> & { type: string }): Envelope {
  return {
    v: 1,
    id: partial.id ?? "h-000001",
    type: partial.type,
    ref: partial.ref ?? null,
    seq: partial.seq ?? null,
    data: partial.data ?? null,
    error: partial.error ?? null,
  };
}

function makeMessage(seq: number, overrides: Partial<HistMessage> = {}): HistMessage {
  return {
    seq,
    role: "user",
    kind: "chat",
    content: `msg-${seq}`,
    harness: null,
    model: null,
    effort: null,
    status: "complete",
    exitCode: null,
    outputBytes: null,
    outputTruncated: null,
    createdAt: "2026-01-01T00:00:00Z",
    parts: null,
    ...overrides,
  };
}

function mountBody(): void {
  const body = indexHtml
    .replace(/^[\s\S]*<body>/, "")
    .replace(/<\/body>[\s\S]*$/, "")
    .replace(/<script[\s\S]*?<\/script>/g, "");
  document.body.innerHTML = body;
}

function createMockUi() {
  return {
    setConnected: vi.fn(),
    setRepos: vi.fn(),
    handleRepoChanged: vi.fn(),
    handleCloneProgress: vi.fn(),
    renderThreadMessages: vi.fn(),
  } as unknown as UiController;
}

describe("bridge.ts: ConnClient と UiClient のアダプタ", () => {
  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
  });

  afterEach(() => {
    document.body.innerHTML = "";
    localStorage.clear();
    sessionStorage.clear();
  });

  it("1. send() で送った Envelope.id と同じ ref を持つ応答で Promise が解決し data が返る", async () => {
    const transport = new FakeTransport();
    const scheduler = new FakeScheduler();
    const uiClient = createUiClient(transport, { scheduler });

    const addPromise = uiClient.addRepo!({
      url: "https://example.com/remoru.git",
    });
    expect(transport.sent).toHaveLength(1);
    expect(transport.sent[0].type).toBe("repo.add");
    expect(uiClient.getPendingCount()).toBe(1);

    const addRes: RepoAddResponse = { repoId: "repo-1", status: "cloning" };
    transport.emit(
      makeEnvelope({
        type: "repo.add",
        ref: transport.sent[0].id,
        data: addRes,
      }),
    );

    await expect(addPromise).resolves.toEqual(addRes);
    expect(uiClient.getPendingCount()).toBe(0);

    // repo.list / tree.list / tree.create / deleteRepo / deleteWorktree / loadThread
    const listReposP = uiClient.listRepos!();
    const repos: RepoInfo[] = [
      {
        repoId: "repo-1",
        name: "remoru",
        defaultBranch: "main",
        harness: "pi",
        status: "ready",
      },
    ];
    transport.emit(
      makeEnvelope({
        type: "repo.list",
        ref: transport.sent[1].id,
        data: { repos },
      }),
    );
    await expect(listReposP).resolves.toEqual(repos);

    const listWtP = uiClient.listWorktrees!("repo-1");
    const worktrees: WorktreeInfo[] = [
      { branch: "main", isMain: true, sessionId: null },
      { branch: "feat/a", isMain: false, sessionId: "sess-a" },
    ];
    transport.emit(
      makeEnvelope({
        type: "tree.list",
        ref: transport.sent[2].id,
        data: { worktrees },
      }),
    );
    await expect(listWtP).resolves.toEqual(worktrees);

    const createWtP = uiClient.createWorktree!({
      repoId: "repo-1",
      branch: "feat/b",
      baseBranch: "main",
    });
    const createdWt: WorktreeInfo = {
      branch: "feat/b",
      isMain: false,
      sessionId: "sess-b",
    };
    transport.emit(
      makeEnvelope({
        type: "tree.create",
        ref: transport.sent[3].id,
        data: createdWt,
      }),
    );
    await expect(createWtP).resolves.toEqual(createdWt);

    const delRepoP = uiClient.deleteRepo!({ repoId: "repo-1" });
    transport.emit(
      makeEnvelope({
        type: "repo.delete",
        ref: transport.sent[4].id,
        data: null,
      }),
    );
    await expect(delRepoP).resolves.toBeUndefined();

    const delWtP = uiClient.deleteWorktree!({ sessionId: "sess-b" });
    transport.emit(
      makeEnvelope({
        type: "tree.delete",
        ref: transport.sent[5].id,
        data: null,
      }),
    );
    await expect(delWtP).resolves.toBeUndefined();

    const loadP = uiClient.loadThread!("sess-a");
    const messages = [makeMessage(2), makeMessage(1)];
    transport.emit(
      makeEnvelope({
        type: "hist.load",
        ref: transport.sent[6].id,
        data: {
          messages,
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
      }),
    );
    await expect(loadP).resolves.toEqual([makeMessage(1), makeMessage(2)]);
    expect(uiClient.getPendingCount()).toBe(0);
    expect(scheduler.activeCount).toBe(0);

    uiClient.dispose();
  });

  it("2. 応答に error があれば ErrorCode と details を保持した Error で reject する", async () => {
    const transport = new FakeTransport();
    const scheduler = new FakeScheduler();
    const uiClient = createUiClient(transport, { scheduler });

    const p = uiClient.createWorktree!({
      repoId: "repo-1",
      branch: "feat/dup",
      baseBranch: "main",
    });

    const errBody: ErrorBody = {
      code: "SESSION_EXISTS",
      message: "すでに同じブランチのセッションがあります",
      details: { sessionId: "sess-existing" },
    };
    transport.emit(
      makeEnvelope({
        type: "tree.create",
        ref: transport.sent[0].id,
        error: errBody,
      }),
    );

    await expect(p).rejects.toSatisfy((err: unknown) => {
      return (
        err instanceof Error &&
        err instanceof BridgeError &&
        err.code === "SESSION_EXISTS" &&
        err.message === errBody.message &&
        err.details !== null &&
        "sessionId" in err.details &&
        err.details.sessionId === "sess-existing"
      );
    });
    expect(uiClient.getPendingCount()).toBe(0);

    uiClient.dispose();
  });

  it("3. 切断中（send() が null）は即 reject し未解決の Promise を残さない", async () => {
    const transport = new FakeTransport();
    transport.connected = false;
    const scheduler = new FakeScheduler();
    const uiClient = createUiClient(transport, { scheduler });

    await expect(uiClient.listRepos!()).rejects.toThrow();
    expect(uiClient.getPendingCount()).toBe(0);
    expect(scheduler.activeCount).toBe(0);

    uiClient.dispose();
  });

  it("4. タイムアウト・二重応答・無関係な ref を無視し待機マップがリークしない", async () => {
    const transport = new FakeTransport();
    const scheduler = new FakeScheduler();
    const uiClient = createUiClient(transport, { scheduler, timeoutMs: 5_000 });

    // 無関係な ref や ref: null は無視する
    transport.emit(makeEnvelope({ type: "repo.list", ref: null, data: { repos: [] } }));
    transport.emit(makeEnvelope({ type: "repo.list", ref: "c-999999", data: { repos: [] } }));
    expect(uiClient.getPendingCount()).toBe(0);

    // 二重応答: 1回目で解決し、2回目は無視される
    const p1 = uiClient.addRepo!({ url: "https://example.com/a.git" });
    const req1 = transport.sent[0].id;
    transport.emit(
      makeEnvelope({
        type: "repo.add",
        ref: req1,
        data: { repoId: "r-first", status: "cloning" } satisfies RepoAddResponse,
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "repo.add",
        ref: req1,
        data: { repoId: "r-second", status: "failed" } satisfies RepoAddResponse,
      }),
    );
    await expect(p1).resolves.toEqual({ repoId: "r-first", status: "cloning" });
    expect(uiClient.getPendingCount()).toBe(0);

    // タイムアウト: 注入 scheduler を進めると reject され待機マップが空になる
    const p2 = uiClient.listRepos!();
    expect(uiClient.getPendingCount()).toBe(1);
    expect(scheduler.activeCount).toBe(1);
    scheduler.runAll();

    await expect(p2).rejects.toThrow();
    expect(uiClient.getPendingCount()).toBe(0);
    expect(scheduler.activeCount).toBe(0);

    // タイムアウト後に遅れて応答が届いても無視される
    transport.emit(
      makeEnvelope({
        type: "repo.list",
        ref: transport.sent[1].id,
        data: { repos: [] },
      }),
    );
    expect(uiClient.getPendingCount()).toBe(0);

    uiClient.dispose();
  });

  it("5. conn.welcome で ui.setConnected(true, hostLabel)、conn.deny / 切断で false になる", () => {
    const store = createConnStore();
    const sockets: FakeWebSocket[] = [];
    const local = new MemoryStorage();
    const session = new MemoryStorage();
    const location: LocationLike = {
      protocol: "https:",
      host: "home.tailnet.ts.net",
      pathname: "/",
      search: "",
      hash: "",
    };
    const history: HistoryLike = { state: null, replaceState() {} };
    const client = new ConnClient({
      store,
      createWebSocket: (url) => {
        const ws = new FakeWebSocket(url);
        sockets.push(ws);
        return ws;
      },
      scheduler: new FakeScheduler(),
      localStorage: local,
      sessionStorage: session,
      location,
      history,
    });
    const ui = createMockUi();
    const bridge = bindUiBridge({
      client,
      ui,
      store,
      hostLabel: "home.tailnet.ts.net",
      localStorage: local,
      sessionStorage: session,
      fetchReposOnWelcome: false,
    });

    client.connect("tok-1");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(
      makeEnvelope({
        type: "conn.welcome",
        data: {
          hostVersion: "0.1.0",
          currentSeq: 1,
          capabilities: ["pi"],
          activeRuns: [],
        },
      }),
    );
    expect(ui.setConnected).toHaveBeenLastCalledWith(true, "home.tailnet.ts.net");

    // 切断で false
    sockets[0].close();
    expect(ui.setConnected).toHaveBeenLastCalledWith(false, "home.tailnet.ts.net");

    // 再接続して conn.welcome → true
    client.connect("tok-1");
    sockets[1].emitOpen();
    sockets[1].emitEnvelope(
      makeEnvelope({
        type: "conn.welcome",
        data: {
          hostVersion: "0.1.0",
          currentSeq: 2,
          capabilities: ["pi"],
          activeRuns: [],
        },
      }),
    );
    expect(ui.setConnected).toHaveBeenLastCalledWith(true, "home.tailnet.ts.net");

    // conn.deny (SUPERSEDED) で false
    sockets[1].emitEnvelope(
      makeEnvelope({
        type: "conn.deny",
        error: {
          code: "SUPERSEDED",
          message: "別の端末が接続しました",
          details: null,
        },
      }),
    );
    expect(ui.setConnected).toHaveBeenLastCalledWith(false, "home.tailnet.ts.net");

    bridge.dispose();
    client.dispose();
  });

  it("6. repo.changed ★ で ui.handleRepoChanged、repo.cloneProgress で ui.handleCloneProgress が呼ばれる", () => {
    const transport = new FakeTransport();
    const ui = createMockUi();
    const bridge = bindUiBridge({
      client: transport,
      ui,
      fetchReposOnWelcome: false,
    });

    const repos: RepoInfo[] = [
      {
        repoId: "r-1",
        name: "remoru",
        defaultBranch: "main",
        harness: "pi",
        status: "ready",
      },
    ];
    transport.emit(
      makeEnvelope({
        type: "repo.changed",
        seq: 10,
        data: { repos },
      }),
    );
    expect(ui.handleRepoChanged).toHaveBeenCalledTimes(1);
    expect(ui.handleRepoChanged).toHaveBeenCalledWith(repos);

    const progress: RepoCloneProgress = {
      repoId: "r-2",
      phase: "receiving",
      receivedBytes: 12345,
      message: "50%",
    };
    transport.emit(
      makeEnvelope({
        type: "repo.cloneProgress",
        data: progress,
      }),
    );
    expect(ui.handleCloneProgress).toHaveBeenCalledTimes(1);
    expect(ui.handleCloneProgress).toHaveBeenCalledWith(progress);

    bridge.dispose();
  });

  it("7. hist.load / hist.more の応答が ui.renderThreadMessages に流れ、SEQ_TOO_OLD で hist.load を再送する", () => {
    const transport = new FakeTransport();
    const ui = createMockUi();
    const bridge = bindUiBridge({
      client: transport,
      ui,
      fetchReposOnWelcome: false,
    });

    bridge.handleSelectSession("sess-7", "repo-1", "main");

    const msg2 = makeMessage(2, { content: "二番目" });
    const msg3 = makeMessage(3, { content: "三番目" });
    transport.emit(
      makeEnvelope({
        type: "hist.load",
        ref: "c-000010",
        data: {
          messages: [msg3, msg2],
          oldestSeq: 2,
          hasMore: true,
        } satisfies HistLoadResponse,
      }),
    );
    expect(ui.renderThreadMessages).toHaveBeenLastCalledWith([msg2, msg3]);

    const msg1 = makeMessage(1, { content: "一番目" });
    transport.emit(
      makeEnvelope({
        type: "hist.more",
        ref: "c-000011",
        data: {
          messages: [msg1],
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
      }),
    );
    expect(ui.renderThreadMessages).toHaveBeenLastCalledWith([msg1, msg2, msg3]);

    // SEQ_TOO_OLD で hist.load を再送する
    transport.emit(
      makeEnvelope({
        type: "conn.resync",
        ref: "c-000012",
        error: {
          code: "SEQ_TOO_OLD",
          message: "古すぎます",
          details: null,
        },
      }),
    );
    const loadReqs = transport.sent.filter((s) => s.type === "hist.load");
    expect(loadReqs).toHaveLength(1);
    expect(loadReqs[0].data).toEqual({ sessionId: "sess-7" });

    // ConnClient 側がすでに onHistoryReload で hist.load を送っていた場合は二重送信しない
    transport.emitHistoryReload("sess-7", "seq_too_old", "c-000099");
    transport.emit(
      makeEnvelope({
        type: "conn.resync",
        ref: "c-000013",
        error: {
          code: "SEQ_TOO_OLD",
          message: "古すぎます",
          details: null,
        },
      }),
    );
    expect(transport.sent.filter((s) => s.type === "hist.load")).toHaveLength(1);

    bridge.dispose();
  });

  it("8. onSelectSession で client.setActiveSession(sessionId) が呼ばれる", () => {
    const transport = new FakeTransport();
    const ui = createMockUi();
    const bridge = bindUiBridge({
      client: transport,
      ui,
      fetchReposOnWelcome: false,
    });

    bridge.handleSelectSession("sess-8", "repo-1", "feat/x");
    bridge.handleSelectSession(null, "repo-1", "main");

    expect(transport.activeSessionCalls).toEqual(["sess-8", null]);

    bridge.dispose();
  });

  it("9. onForgetToken で保存トークンが消え client.disconnect() が呼ばれる", () => {
    const local = new MemoryStorage();
    const session = new MemoryStorage();
    local.setItem(TOKEN_STORAGE_KEY, "tok-local");
    session.setItem(TOKEN_STORAGE_KEY, "tok-session");

    const transport = new FakeTransport();
    const ui = createMockUi();
    const bridge = bindUiBridge({
      client: transport,
      ui,
      localStorage: local,
      sessionStorage: session,
      fetchReposOnWelcome: false,
    });

    bridge.handleForgetToken();

    expect(local.getItem(TOKEN_STORAGE_KEY)).toBeNull();
    expect(session.getItem(TOKEN_STORAGE_KEY)).toBeNull();
    expect(transport.disconnectCalls).toBe(1);

    bridge.dispose();
  });

  it("11. listFiles / readFile は未結線（M4）である", () => {
    const transport = new FakeTransport();
    const uiClient = createUiClient(transport);

    expect(uiClient.listFiles).toBeUndefined();
    expect(uiClient.readFile).toBeUndefined();

    uiClient.dispose();
  });

  it("11b. hist.load の応答を描画するとき #10 のライブシェルカードと履歴側の .msg-shell が同一セッションで重複しない", async () => {
    mountBody();
    const transport = new FakeTransport();
    const scheduler = new FakeScheduler();
    const uiClient = createUiClient(transport, { scheduler });
    let shellUi: ShellUiController | null = null;
    let bridgeRef: ReturnType<typeof bindUiBridge> | null = null;

    const ui = initUi({
      client: uiClient,
      manageThread: true,
      onSelectSession: (sid, repoId, branch) => {
        bridgeRef?.handleSelectSession(sid, repoId, branch);
      },
    });
    shellUi = mountShellUi({
      transport,
      getLang: () => ui.getSettings().lang,
      shouldSend: (e) => ui.shouldSend(e),
    });
    bridgeRef = bindUiBridge({
      client: transport,
      uiClient,
      ui,
      shellUi,
      threadEl: document.getElementById("thread")!,
      manageThread: true,
      fetchReposOnWelcome: false,
    });

    const threadEl = document.getElementById("thread")!;
    ui.setRepos(
      [
        {
          repoId: "repo-1",
          name: "remoru",
          defaultBranch: "main",
          harness: "pi",
          status: "ready",
        },
      ],
      {
        "repo-1": [{ branch: "main", isMain: false, sessionId: "sess-11b" }],
      },
    );

    // ワークツリーを選択して初回 hist.load（空）を完了させる
    const selectPromise = ui.selectWorktree("repo-1", "main", "sess-11b");
    const firstLoadReq = transport.sent.find((s) => s.type === "hist.load")!;
    transport.emit(
      makeEnvelope({
        type: "hist.load",
        ref: firstLoadReq.id,
        data: {
          messages: [],
          oldestSeq: null,
          hasMore: false,
        } satisfies HistLoadResponse,
      }),
    );
    await selectPromise;

    // 1) シェルコマンドを実行して完了させる（ライブカードが 1 枚 DOM に残る）
    expect(shellUi.submitCommand("echo hello")).toBe(true);
    const execReq = transport.sent.find((s) => s.type === "shell.exec")!;
    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: execReq.id,
        data: { runId: "run-done-1" },
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.chunk",
        data: { sessionId: "sess-11b", runId: "run-done-1", data: "hello\n" },
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.exit",
        seq: 5,
        data: {
          sessionId: "sess-11b",
          runId: "run-done-1",
          status: "exited",
          exitCode: 0,
          truncated: false,
        },
      }),
    );
    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(1);

    // 2) 同一セッションの hist.load 応答（完了済みコマンドを含む）が .loader なしで届く
    transport.emit(
      makeEnvelope({
        type: "hist.load",
        ref: "c-reload-1",
        data: {
          messages: [
            makeMessage(1, {
              role: "user",
              kind: "shell",
              content: "echo hello",
              status: "complete",
              exitCode: 0,
            }),
          ],
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
      }),
    );

    // MutationObserver のマイクロタスクを確実に消化する
    await Promise.resolve();
    await Promise.resolve();

    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(1);

    // 3) 実行中コマンドがある状態で hist.load 応答が来ても、ライブカードと履歴の running が重複しない
    expect(shellUi.submitCommand("sleep 10")).toBe(true);
    const execReq2 = transport.sent.filter((s) => s.type === "shell.exec")[1];
    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: execReq2.id,
        data: { runId: "run-live-2" },
      }),
    );
    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(2);

    transport.emit(
      makeEnvelope({
        type: "hist.load",
        ref: "c-reload-2",
        data: {
          messages: [
            makeMessage(2, {
              role: "user",
              kind: "shell",
              content: "sleep 10",
              status: "running",
              exitCode: null,
            }),
            makeMessage(1, {
              role: "user",
              kind: "shell",
              content: "echo hello",
              status: "complete",
              exitCode: 0,
            }),
          ],
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
      }),
    );

    await Promise.resolve();
    await Promise.resolve();

    // 完了済み 1 枚 + 実行中ライブカード 1 枚 = 計 2 枚（3 枚に重複しない）
    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(2);
    expect(threadEl.querySelector('[data-shell-ui="1"][data-run-id="run-live-2"]')).not.toBeNull();

    bridgeRef.dispose();
    shellUi.destroy();
    ui.destroy();
    uiClient.dispose();
  });

  it("15. (指摘4) リクエスト待機中に uiClient.dispose() すると待機中 Promise が破棄エラーで reject され pending が 0 になる", async () => {
    const transport = new FakeTransport();
    const scheduler = new FakeScheduler();
    const uiClient = createUiClient(transport, { scheduler, timeoutMs: 30_000 });

    const p1 = uiClient.listRepos!();
    const p2 = uiClient.addRepo!({ url: "https://example.com/disposed.git" });
    expect(uiClient.getPendingCount()).toBe(2);
    expect(scheduler.activeCount).toBe(2);

    // 結果の settled 状態をタイムアウトなしで即座に判定できるよう記録する
    let settled1: "pending" | "resolved" | "rejected" = "pending";
    let settled2: "pending" | "resolved" | "rejected" = "pending";
    let err1: unknown = null;
    let err2: unknown = null;
    p1.then(
      () => {
        settled1 = "resolved";
      },
      (err) => {
        settled1 = "rejected";
        err1 = err;
      },
    );
    p2.then(
      () => {
        settled2 = "resolved";
      },
      (err) => {
        settled2 = "rejected";
        err2 = err;
      },
    );

    uiClient.dispose();

    expect(uiClient.getPendingCount()).toBe(0);
    expect(scheduler.activeCount).toBe(0);

    // マイクロタスクを消化すると reject 済みであること（永久未解決にならない）
    await Promise.resolve();
    await Promise.resolve();

    expect(settled1).toBe("rejected");
    expect(settled2).toBe("rejected");
    expect(err1).toBeInstanceOf(Error);
    expect(err2).toBeInstanceOf(Error);
    expect((err1 as Error).message).toMatch(/disposed/i);
    expect((err2 as Error).message).toMatch(/disposed/i);
  });

  it("16. (指摘2) 別セッションの実行中コマンド・同セッションの別実行・対応を判別できない実行中履歴は消さず残す", async () => {
    mountBody();
    const transport = new FakeTransport();
    const store = createConnStore({ lang: "ja" });
    const threadEl = document.getElementById("thread")!;
    const historyView = mountHistoryView({
      container: threadEl,
      transport,
      store,
    });
    const ui = createMockUi();
    const shellUi = mountShellUi({
      transport,
      lang: "ja",
      threadEl,
    });
    const bridge = bindUiBridge({
      client: transport,
      ui,
      store,
      historyView,
      shellUi,
      threadEl,
      manageThread: false,
      fetchReposOnWelcome: false,
    });

    // 1) sess-a を選択し、初回履歴（空）を受信してから !sleep 10 を実行中にする
    bridge.handleSelectSession("sess-a", "repo-1", "branch-a");
    const loadA1 = transport.sent.filter((s) => s.type === "hist.load").at(-1)!;
    transport.emit(
      makeEnvelope({
        type: "hist.load",
        ref: loadA1.id,
        data: {
          messages: [],
          oldestSeq: null,
          hasMore: false,
        } satisfies HistLoadResponse,
      }),
    );

    expect(shellUi.submitCommand("sleep 10")).toBe(true);
    const execA = transport.sent.filter((s) => s.type === "shell.exec").at(-1)!;
    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: execA.id,
        data: { runId: "run-a-1" },
      }),
    );
    expect(shellUi.getActiveRunId()).toBe("run-a-1");

    // 2) 同セッション (sess-a) に「ライブ対応あり (sleep 10)」と「別実行 (cargo test)」が混在する hist.load が届く
    historyView.reload();
    const loadA2 = transport.sent.filter((s) => s.type === "hist.load").at(-1)!;
    transport.emit(
      makeEnvelope({
        type: "hist.load",
        ref: loadA2.id,
        data: {
          messages: [
            makeMessage(2, {
              role: "user",
              kind: "shell",
              content: "cargo test",
              status: "running",
            }),
            makeMessage(1, {
              role: "user",
              kind: "shell",
              content: "sleep 10",
              status: "running",
            }),
          ],
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
      }),
    );
    await Promise.resolve();
    await Promise.resolve();

    // sleep 10 はライブカードのみ（履歴側 seq=1 は除去）、別実行 cargo test (seq=2) は履歴カードが残る
    expect(threadEl.querySelector('[data-shell-ui="1"][data-run-id="run-a-1"]')).not.toBeNull();
    expect(threadEl.querySelector('.hist-shell-fallback[data-seq="1"]')).toBeNull();
    expect(threadEl.querySelector('.hist-shell-fallback[data-seq="2"]')).not.toBeNull();
    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(2);

    // 3) 別セッション (sess-b) へ切替。sess-a の実行 run-a-1 が追跡中だが、sess-b の実行中履歴（同名コマンド含む）は消えない
    bridge.handleSelectSession("sess-b", "repo-1", "branch-b");
    const loadB1 = transport.sent.filter((s) => s.type === "hist.load").at(-1)!;
    transport.emit(
      makeEnvelope({
        type: "hist.load",
        ref: loadB1.id,
        data: {
          messages: [
            makeMessage(10, {
              role: "user",
              kind: "shell",
              content: "sleep 10",
              status: "running",
            }),
            makeMessage(11, {
              role: "user",
              kind: "shell",
              content: "npm run build",
              status: "running",
            }),
          ],
          oldestSeq: 10,
          hasMore: false,
        } satisfies HistLoadResponse,
      }),
    );
    await Promise.resolve();
    await Promise.resolve();

    expect(threadEl.querySelector('.hist-shell-fallback[data-seq="10"]')).not.toBeNull();
    expect(threadEl.querySelector('.hist-shell-fallback[data-seq="11"]')).not.toBeNull();
    expect(threadEl.querySelectorAll(".msg-shell")).toHaveLength(2);

    // 4) sess-b にコマンド不明の chunk 由来ライブカード（対応を判別できない）が存在しても、実行中履歴は消えない
    transport.emit(
      makeEnvelope({
        type: "shell.chunk",
        data: { sessionId: "sess-b", runId: "run-chunk-unknown", data: "output\n" },
      }),
    );
    historyView.reload();
    const loadB2 = transport.sent.filter((s) => s.type === "hist.load").at(-1)!;
    transport.emit(
      makeEnvelope({
        type: "hist.load",
        ref: loadB2.id,
        data: {
          messages: [
            makeMessage(10, {
              role: "user",
              kind: "shell",
              content: "sleep 10",
              status: "running",
            }),
          ],
          oldestSeq: 10,
          hasMore: false,
        } satisfies HistLoadResponse,
      }),
    );
    await Promise.resolve();
    await Promise.resolve();

    // 対応を判別できないため seq=10 は残る（chunk 由来のライブカードと合わせて 2 枚）
    expect(threadEl.querySelector('.hist-shell-fallback[data-seq="10"]')).not.toBeNull();
    expect(
      threadEl.querySelector('[data-shell-ui="1"][data-run-id="run-chunk-unknown"]'),
    ).not.toBeNull();

    bridge.dispose();
    shellUi.destroy();
    historyView.dispose();
  });

  it("17. (指摘3) manageThread: true 経路でも初回取得後に完了したライブカードが hist.more で消えない", async () => {
    mountBody();
    const transport = new FakeTransport();
    const scheduler = new FakeScheduler();
    const uiClient = createUiClient(transport, { scheduler });
    let bridgeRef: ReturnType<typeof bindUiBridge> | null = null;
    const ui = initUi({
      client: uiClient,
      manageThread: true,
      onSelectSession: (sid, repoId, branch) => {
        bridgeRef?.handleSelectSession(sid, repoId, branch);
      },
    });
    const shellUi = mountShellUi({
      transport,
      getLang: () => ui.getSettings().lang,
      shouldSend: (e) => ui.shouldSend(e),
    });
    const threadEl = document.getElementById("thread")!;
    bridgeRef = bindUiBridge({
      client: transport,
      uiClient,
      ui,
      shellUi,
      threadEl,
      manageThread: true,
      fetchReposOnWelcome: false,
    });

    ui.setRepos(
      [
        {
          repoId: "repo-1",
          name: "remoru",
          defaultBranch: "main",
          harness: "pi",
          status: "ready",
        },
      ],
      {
        "repo-1": [{ branch: "main", isMain: false, sessionId: "sess-17" }],
      },
    );

    const selectP = ui.selectWorktree("repo-1", "main", "sess-17");
    const initLoad = transport.sent.find((s) => s.type === "hist.load")!;
    transport.emit(
      makeEnvelope({
        type: "hist.load",
        ref: initLoad.id,
        data: {
          messages: [makeMessage(10, { content: "最近の会話" })],
          oldestSeq: 10,
          hasMore: true,
        } satisfies HistLoadResponse,
      }),
    );
    await selectP;

    // 初回取得後にコマンドを実行して完了させる
    expect(shellUi.submitCommand("echo newer")).toBe(true);
    const execReq = transport.sent.find((s) => s.type === "shell.exec")!;
    transport.emit(
      makeEnvelope({
        type: "shell.exec",
        ref: execReq.id,
        data: { runId: "run-17" },
      }),
    );
    transport.emit(
      makeEnvelope({
        type: "shell.exit",
        seq: 20,
        data: {
          sessionId: "sess-17",
          runId: "run-17",
          status: "exited",
          exitCode: 0,
          truncated: false,
        },
      }),
    );
    expect(threadEl.querySelector('[data-shell-ui="1"][data-run-id="run-17"]')).not.toBeNull();

    // hist.more で古い履歴（seq: 9）を追加取得しても、初回取得後に完了したライブカードは残る
    transport.emit(
      makeEnvelope({
        type: "hist.more",
        ref: "c-more-17",
        data: {
          messages: [makeMessage(9, { content: "古い会話" })],
          oldestSeq: 9,
          hasMore: false,
        } satisfies HistLoadResponse,
      }),
    );
    await Promise.resolve();
    await Promise.resolve();

    expect(threadEl.textContent).toContain("古い会話");
    expect(threadEl.querySelector('[data-shell-ui="1"][data-run-id="run-17"]')).not.toBeNull();

    bridgeRef.dispose();
    shellUi.destroy();
    ui.destroy();
    uiClient.dispose();
  });

  it("18. 通常要求は 30 秒のタイムアウトを使い、個別 timeoutMs で上書きできる", async () => {
    const transport = new FakeTransport();
    const scheduler = new FakeScheduler();
    const uiClient = createUiClient(transport, { scheduler });

    const pModels = uiClient.request("ai.models", { harness: "pi" });
    expect(scheduler.scheduledDelays()).toEqual([DEFAULT_REQUEST_TIMEOUT_MS]);
    transport.emit(makeEnvelope({ type: "ai.models", ref: transport.sent[0].id, data: { models: [] } }));
    await expect(pModels).resolves.toEqual({ models: [] });

    // 呼び出し側で個別 timeoutMs を上書きできる
    const pCustom = uiClient.request("ai.models", { harness: "pi" }, { timeoutMs: 75_000 });
    expect(scheduler.scheduledDelays()).toEqual([75_000]);
    transport.emit(makeEnvelope({ type: "ai.models", ref: transport.sent[1].id, data: { models: [] } }));
    await pCustom;

    uiClient.dispose();
  });

  it("19. getUsage は ai.usage を送り応答の providers/windows を正規化する", async () => {
    const transport = new FakeTransport();
    const uiClient = createUiClient(transport);

    const p = uiClient.getUsage!({ harness: "claude-code", force: true });
    expect(transport.sent[0]).toMatchObject({
      type: "ai.usage",
      data: { harness: "claude-code", force: true },
    });
    transport.emit(
      makeEnvelope({
        type: "ai.usage",
        ref: transport.sent[0].id,
        data: {
          providers: [
            {
              harness: "claude-code",
              providerId: "anthropic",
              name: "Anthropic",
              keyStatus: "oauth",
              status: "ok",
              plan: "pro",
              windows: null,
              balance: null,
              fetchedAt: "2026-12-14T00:00:00Z",
              error: null,
            },
          ],
        },
      }),
    );
    const res = await p;
    expect(res.providers).toHaveLength(1);
    expect(res.providers[0].windows).toEqual([]);

    uiClient.dispose();
  });

  it("20. listIssues / getIssue は issue.* を送り、応答の配列を正規化する", async () => {
    const transport = new FakeTransport();
    const uiClient = createUiClient(transport);

    const p = uiClient.listIssues!({ repoIds: ["r1"], kind: "pull", state: "closed", assignedToMe: true, page: 2 });
    expect(transport.sent[0]).toMatchObject({ type: "issue.list", data: { repoIds: ["r1"], kind: "pull", state: "closed", assignedToMe: true, page: 2 } });
    const summary = {
      repoId: "r1",
      number: 7,
      assignees: null,
      title: "t",
      state: "open",
      author: "octo",
      labels: null,
      comments: 0,
      createdAt: "2026-12-01T00:00:00Z",
      updatedAt: "2026-12-01T00:00:00Z",
      url: "https://github.com/o/r/issues/7",
    };
    transport.emit(makeEnvelope({ type: "issue.list", ref: transport.sent[0].id, data: { issues: [summary], hasMore: true } }));
    const list = await p;
    expect(list.hasMore).toBe(true);
    expect(list.issues[0].labels).toEqual([]);
    expect(list.issues[0].assignees).toEqual([]);
    expect(list.totalCount).toBe(1);

    const g = uiClient.getIssue!({ repoId: "r1", number: 7 });
    expect(transport.sent[1]).toMatchObject({ type: "issue.get", data: { repoId: "r1", number: 7 } });
    transport.emit(
      makeEnvelope({
        type: "issue.get",
        ref: transport.sent[1].id,
        data: { issue: { ...summary, body: null }, comments: null, commentsTruncated: false },
      }),
    );
    const detail = await g;
    expect(detail.issue.body).toBe("");
    expect(detail.issue.labels).toEqual([]);
    expect(detail.comments).toEqual([]);
    expect(detail.pull).toBeNull();
    expect(detail.issue.kind).toBe("issue");

    uiClient.dispose();
  });

  it("21. Issue の書き込み（起票・コメント・担当）は issue.* を送り、応答を正規化する", async () => {
    const transport = new FakeTransport();
    const uiClient = createUiClient(transport);
    const reply = (i: number, data: unknown): void =>
      transport.emit(makeEnvelope({ type: transport.sent[i].type, ref: transport.sent[i].id, data }));

    const c = uiClient.createIssue!({ repoId: "r1", title: "t", body: "b" });
    expect(transport.sent[0]).toMatchObject({ type: "issue.create", data: { repoId: "r1", title: "t", body: "b" } });
    reply(0, { issue: { repoId: "r1", kind: "issue", number: 9, labels: null, assignees: null } });
    expect((await c).issue.labels).toEqual([]);

    const cm = uiClient.commentIssue!({ repoId: "r1", number: 9, body: "x" });
    expect(transport.sent[1]).toMatchObject({ type: "issue.comment", data: { repoId: "r1", number: 9, body: "x" } });
    reply(1, { comment: { author: "me", body: "x", createdAt: "t" } });
    expect((await cm).comment.author).toBe("me");

    const as = uiClient.listAssignable!({ repoId: "r1" });
    expect(transport.sent[2]).toMatchObject({ type: "issue.assignable" });
    reply(2, { logins: null });
    expect((await as).logins).toEqual([]);

    const sa = uiClient.setAssignees!({ repoId: "r1", number: 9, assignees: ["me"] });
    expect(transport.sent[3]).toMatchObject({ type: "issue.setAssignees", data: { assignees: ["me"] } });
    reply(3, { assignees: ["me"] });
    expect((await sa).assignees).toEqual(["me"]);

    const g = uiClient.getIssue!({ repoId: "r1", number: 2 });
    reply(4, {
      issue: { repoId: "r1", kind: "pull", number: 2, body: "" },
      comments: [],
      commentsTruncated: false,
      pull: { base: "main", head: "x", requestedReviewers: null, files: [{ path: "a", patch: null }], reviews: null },
    });
    const pr = await g;
    expect(pr.pull?.requestedReviewers).toEqual([]);
    expect(pr.pull?.reviews).toEqual([]);
    expect(pr.pull?.files[0].patch).toBe("");

    uiClient.dispose();
  });
});
