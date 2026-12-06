import { beforeEach, describe, expect, it } from "vitest";
import { ConnClient, IDLE_TIMEOUT_MS, WELCOME_TIMEOUT_MS, type LocationLike, type HistoryLike, type StorageLike, type WebSocketLike } from "../src/conn";
import { t } from "../src/i18n";
import { mountHistoryView, type HistoryTransport } from "../src/history";
import type { Envelope, HistLoadResponse, HistMessage } from "../src/protocol.gen";
import { createConnStore } from "../src/state";

class FakeTransport implements HistoryTransport {
  private seq = 0;
  private listeners = new Set<(env: Envelope) => void>();
  sent: Array<{ id: string; type: string; data: unknown }> = [];
  activeSessionId: string | null = null;

  send(type: string, data: unknown): string | null {
    const id = `c-${String(++this.seq).padStart(6, "0")}`;
    this.sent.push({ id, type, data });
    return id;
  }

  onMessage(listener: (env: Envelope) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  setActiveSession(sessionId: string | null): void {
    this.activeSessionId = sessionId;
  }

  emit(env: Envelope): void {
    for (const listener of this.listeners) {
      listener(env);
    }
  }

  lastSent(type?: string): { id: string; type: string; data: unknown } | undefined {
    const list = type ? this.sent.filter((s) => s.type === type) : this.sent;
    return list[list.length - 1];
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

  emitClose(): void {
    this.readyState = FakeWebSocket.CLOSED;
    this.onclose?.({});
  }

  sentEnvelopes(): Envelope[] {
    return this.sent.map((raw) => JSON.parse(raw) as Envelope);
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

function makeLocation(): LocationLike {
  return {
    protocol: "https:",
    host: "home.tailnet.ts.net",
    pathname: "/",
    search: "",
    hash: "",
  };
}

function makeHistory(): HistoryLike {
  return {
    state: null,
    replaceState() {},
  };
}

function makeEnvelope(
  type: string,
  data: unknown,
  overrides: Partial<Envelope> = {},
): Envelope {
  return {
    v: 1,
    id: overrides.id ?? "h-000001",
    type,
    ref: overrides.ref ?? null,
    seq: overrides.seq ?? null,
    data,
    error: overrides.error ?? null,
  };
}

function makeMessage(overrides: Partial<HistMessage> & { seq: number }): HistMessage {
  return {
    role: "user",
    kind: "chat",
    content: `message-${overrides.seq}`,
    harness: "pi",
    model: "gpt-5",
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

describe("履歴表示（SCR-004: hist.load / hist.more）", () => {
  let container: HTMLElement;

  beforeEach(() => {
    document.body.innerHTML = '<section class="thread" id="thread"></section>';
    container = document.getElementById("thread")!;
  });

  it("空のときは chat.empty「何をしましょうか？」を出す", () => {
    const transport = new FakeTransport();
    const view = mountHistoryView({ container, transport, lang: "ja" });

    // 初期状態は空表示
    expect(container.textContent).toContain(t("ja", "chat.empty"));
    expect(container.querySelector(".empty h1")?.textContent).toBe("何をしましょうか？");

    // hist.load が空配列を返したときも空表示
    view.load("s-empty");
    const req = transport.lastSent("hist.load")!;
    const emptyResp: HistLoadResponse = {
      messages: [],
      oldestSeq: null,
      hasMore: false,
    };
    transport.emit(makeEnvelope("hist.load", emptyResp, { ref: req.id }));

    expect(container.querySelector(".empty h1")?.textContent).toBe(t("ja", "chat.empty"));
    expect(container.querySelector('[data-role="hist-load-more"]')).toBeNull();

    // 英語に切替えると en.json の文言に変わる
    view.setLang("en");
    expect(container.querySelector(".empty h1")?.textContent).toBe(t("en", "chat.empty"));

    view.dispose();
  });

  it("hasMore のとき「過去のメッセージを読み込む」を出し、押すと hist.more で先頭に挿入し hasMore: false で消える", () => {
    const transport = new FakeTransport();
    const view = mountHistoryView({ container, transport, lang: "ja", pageLimit: 2 });

    view.load("s-1");
    const loadReq = transport.lastSent("hist.load")!;
    expect(loadReq.data).toEqual({ sessionId: "s-1" });

    // サーバーからは新しい順（seq 降順）で返る
    const initialResp: HistLoadResponse = {
      messages: [
        makeMessage({ seq: 4, content: "四番目" }),
        makeMessage({ seq: 3, content: "三番目" }),
      ],
      oldestSeq: 3,
      hasMore: true,
    };
    transport.emit(makeEnvelope("hist.load", initialResp, { ref: loadReq.id }));

    const loadMoreBtn = container.querySelector<HTMLButtonElement>('[data-role="hist-load-more"]');
    expect(loadMoreBtn).not.toBeNull();
    expect(loadMoreBtn!.textContent).toBe(t("ja", "hist.loadMore"));

    // 画面上は古い順（3 -> 4）に並ぶ
    const initialSeqs = Array.from(container.querySelectorAll<HTMLElement>("[data-seq]")).map(
      (el) => Number(el.dataset.seq),
    );
    expect(initialSeqs).toEqual([3, 4]);

    // ボタンを押すと hist.more を送信する
    loadMoreBtn!.click();
    const moreReq = transport.lastSent("hist.more")!;
    expect(moreReq.data).toEqual({
      sessionId: "s-1",
      beforeSeq: 3,
      limit: 2,
    });

    // 応答が返ると先頭に挿入され、hasMore: false でボタンが消える
    const moreResp: HistLoadResponse = {
      messages: [
        makeMessage({ seq: 2, content: "二番目" }),
        makeMessage({ seq: 1, content: "一番目" }),
      ],
      oldestSeq: 1,
      hasMore: false,
    };
    transport.emit(makeEnvelope("hist.more", moreResp, { ref: moreReq.id }));

    const mergedSeqs = Array.from(container.querySelectorAll<HTMLElement>("[data-seq]")).map(
      (el) => Number(el.dataset.seq),
    );
    expect(mergedSeqs).toEqual([1, 2, 3, 4]);
    expect(container.querySelector('[data-role="hist-load-more"]')).toBeNull();

    view.dispose();
  });

  it("再接続（conn.welcome のあと）と SEQ_TOO_OLD のとき hist.load で取り直す", () => {
    const sockets: FakeWebSocket[] = [];
    const scheduled: Array<() => void> = [];
    const store = createConnStore({ lang: "ja" });
    const client = new ConnClient({
      store,
      createWebSocket: (url) => {
        const ws = new FakeWebSocket(url);
        sockets.push(ws);
        return ws;
      },
      scheduler: {
        setTimeout(fn, ms) {
          // conn.welcome の期限と生存の期限はこのテストでは動かさない
          if (ms === WELCOME_TIMEOUT_MS || ms === IDLE_TIMEOUT_MS) return 0;
          scheduled.push(fn);
          return scheduled.length;
        },
        clearTimeout() {},
      },
      localStorage: new MemoryStorage(),
      sessionStorage: new MemoryStorage(),
      location: makeLocation(),
      history: makeHistory(),
    });

    const view = mountHistoryView({ container, transport: client, store });

    // 初回接続
    client.connect("tok-1");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(
      makeEnvelope("conn.welcome", {
        hostVersion: "0.1.0",
        currentSeq: 10,
        capabilities: ["pi"],
        activeRuns: [],
      }),
    );

    // スレッド読み込み
    view.load("s-reconnect");
    const firstLoad = sockets[0]
      .sentEnvelopes()
      .filter((e) => e.type === "hist.load");
    expect(firstLoad).toHaveLength(1);
    sockets[0].emitEnvelope(
      makeEnvelope(
        "hist.load",
        {
          messages: [makeMessage({ seq: 1, content: "切断前" })],
          oldestSeq: 1,
          hasMore: true,
        } satisfies HistLoadResponse,
        { ref: firstLoad[0].id },
      ),
    );
    expect(container.textContent).toContain("切断前");

    // 切断して再接続 -> conn.welcome のあとに hist.load で取り直す
    sockets[0].emitClose();
    scheduled.shift()?.();
    expect(sockets).toHaveLength(2);
    sockets[1].emitOpen();
    sockets[1].emitEnvelope(
      makeEnvelope("conn.welcome", {
        hostVersion: "0.1.0",
        currentSeq: 12,
        capabilities: ["pi"],
        activeRuns: [],
      }),
    );

    const reconnectLoads = sockets[1]
      .sentEnvelopes()
      .filter((e) => e.type === "hist.load");
    expect(reconnectLoads).toHaveLength(1);
    expect(reconnectLoads[0].data).toEqual({ sessionId: "s-reconnect" });

    // 取り直し応答が画面に反映される
    sockets[1].emitEnvelope(
      makeEnvelope(
        "hist.load",
        {
          messages: [
            makeMessage({ seq: 2, content: "再接続後の新着" }),
            makeMessage({ seq: 1, content: "切断前" }),
          ],
          oldestSeq: 1,
          hasMore: true,
        } satisfies HistLoadResponse,
        { ref: reconnectLoads[0].id },
      ),
    );
    expect(container.textContent).toContain("再接続後の新着");

    // hist.more が SEQ_TOO_OLD を返したときも hist.load で取り直す
    const loadMoreBtn = container.querySelector<HTMLButtonElement>('[data-role="hist-load-more"]')!;
    loadMoreBtn.click();
    const moreEnvs = sockets[1].sentEnvelopes().filter((e) => e.type === "hist.more");
    expect(moreEnvs).toHaveLength(1);

    sockets[1].emitEnvelope(
      makeEnvelope("hist.more", null, {
        ref: moreEnvs[0].id,
        error: {
          code: "SEQ_TOO_OLD",
          message: "too old",
          details: null,
        },
      }),
    );

    const afterSeqTooOldLoads = sockets[1]
      .sentEnvelopes()
      .filter((e) => e.type === "hist.load");
    expect(afterSeqTooOldLoads).toHaveLength(2);
    expect(afterSeqTooOldLoads[1].data).toEqual({ sessionId: "s-reconnect" });

    sockets[1].emitEnvelope(
      makeEnvelope(
        "hist.load",
        {
          messages: [makeMessage({ seq: 3, content: "SEQ_TOO_OLD後の再取得" })],
          oldestSeq: 3,
          hasMore: false,
        } satisfies HistLoadResponse,
        { ref: afterSeqTooOldLoads[1].id },
      ),
    );
    expect(container.textContent).toContain("SEQ_TOO_OLD後の再取得");

    view.dispose();
    client.dispose();
  });

  it("parts[] の text / tool / file_edit を文字列として描き、<script> 等を実行しない", () => {
    const transport = new FakeTransport();
    const openedFiles: string[] = [];
    const view = mountHistoryView({
      container,
      transport,
      lang: "ja",
      onOpenFile: (p) => openedFiles.push(p),
    });

    view.load("s-xss");
    const req = transport.lastSent("hist.load")!;

    const xssText = '<script>window.__xss=1</script><b>太字ではない</b>';
    const xssTool = '<img src=x onerror="window.__xss=2">';
    const xssPath = 'src/<script>alert(1)</script>.ts';

    const resp: HistLoadResponse = {
      messages: [
        makeMessage({
          seq: 2,
          role: "assistant",
          kind: "chat",
          content: "",
          parts: [
            { kind: "text", text: xssText },
            {
              kind: "tool",
              toolId: "tool-1",
              name: "bash",
              summary: xssTool,
              state: "done",
            },
            {
              kind: "file_edit",
              path: xssPath,
              added: 12,
              removed: 3,
            },
          ],
        }),
        makeMessage({
          seq: 1,
          role: "user",
          kind: "chat",
          content: '<script>window.__xss=3</script>',
          parts: null,
        }),
      ],
      oldestSeq: 1,
      hasMore: false,
    };
    transport.emit(makeEnvelope("hist.load", resp, { ref: req.id }));

    // HTML 要素として解釈されていないこと
    expect(container.querySelector("script")).toBeNull();
    expect(container.querySelector("img")).toBeNull();
    expect(container.querySelector("b")).toBeNull();

    // 文字列（textContent）としてそのまま描かれていること
    const textPart = container.querySelector('[data-part-kind="text"]');
    expect(textPart?.textContent).toBe(xssText);

    const toolPart = container.querySelector('[data-part-kind="tool"]');
    expect(toolPart?.textContent).toContain(t("ja", "chat.ran"));
    expect(toolPart?.textContent).toContain(xssTool);

    const editPart = container.querySelector('[data-part-kind="file_edit"]');
    expect(editPart?.textContent).toContain(t("ja", "chat.edited"));
    expect(editPart?.textContent).toContain(xssPath);
    expect(editPart?.textContent).toContain("+12");
    expect(editPart?.textContent).toContain("3");

    // file_edit のファイル名ボタンを押すと onOpenFile に生パスが渡る
    const fileBtn = editPart?.querySelector<HTMLButtonElement>("button.diff-file");
    expect(fileBtn).not.toBeNull();
    fileBtn!.click();
    expect(openedFiles).toEqual([xssPath]);

    // user 発言も文字列のまま
    expect(container.querySelector(".msg-user")?.textContent).toBe(
      '<script>window.__xss=3</script>',
    );

    view.dispose();
  });

  it("shell の描画フックを優先し、なければ履歴の終了コードを表示する", () => {
    const transport = new FakeTransport();
    const view = mountHistoryView({ container, transport, lang: "ja" });

    view.load("s-shell");
    const req = transport.lastSent("hist.load")!;
    transport.emit(
      makeEnvelope(
        "hist.load",
        {
          messages: [
            makeMessage({
              seq: 1,
              role: "user",
              kind: "shell",
              content: "ls -la",
              exitCode: 0,
              outputBytes: 12,
              outputTruncated: false,
            }),
          ],
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
        { ref: req.id },
      ),
    );

    // ライブカードがなくても、履歴から成功を確認できる。
    expect(container.querySelector(".shell-status.ok")?.textContent).toBe(t("ja", "shell.exit").replace("{code}", "0"));
    expect(container.querySelector(".shell-status.err")).toBeNull();
    expect(container.querySelector(".cwd")).toBeNull();
    expect(container.textContent).toContain("ls -la");

    view.dispose();

    // #10 の差し込みフックが渡された場合はそれを使う
    const transport2 = new FakeTransport();
    const view2 = mountHistoryView({
      container,
      transport: transport2,
      lang: "ja",
      renderShellMessage: (m) => {
        const el = document.createElement("div");
        el.className = "custom-shell-card";
        el.textContent = `custom:${m.content}`;
        return el;
      },
    });
    view2.load("s-shell-2");
    const req2 = transport2.lastSent("hist.load")!;
    transport2.emit(
      makeEnvelope(
        "hist.load",
        {
          messages: [
            makeMessage({ seq: 1, role: "user", kind: "shell", content: "pwd" }),
          ],
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
        { ref: req2.id },
      ),
    );
    expect(container.querySelector(".custom-shell-card")?.textContent).toContain("custom:pwd");
    expect(container.querySelector('.custom-shell-card [data-role="shell-output"]')).not.toBeNull();
    view2.dispose();
  });

  it("保存済み出力をページごとに表示し、切替前の応答を無視する", () => {
    const transport = new FakeTransport();
    const view = mountHistoryView({ container, transport, lang: "en" });
    const load = (session: string) => {
      view.load(session);
      const req = transport.lastSent("hist.load")!;
      transport.emit(makeEnvelope("hist.load", {
        messages: [makeMessage({ seq: 1, kind: "shell", content: "printf", outputTruncated: true })],
        oldestSeq: 1, hasMore: false,
      }, { ref: req.id }));
    };
    const click = () => container.querySelector<HTMLButtonElement>('[data-role="shell-output"]')!.click();
    load("first");
    click();
    const first = transport.lastSent("shell.output")!;
    expect(first.data).toEqual({ sessionId: "first", seq: 1, offset: 0 });
    transport.emit(makeEnvelope("shell.output", { data: "<script>日本", nextOffset: 13 }, { ref: first.id }));
    expect(container.querySelector(".shell-out")?.textContent).toBe("<script>日本");
    expect(container.querySelector("script")).toBeNull();
    expect(container.textContent).toContain(t("en", "shell.truncated"));
    click();
    const second = transport.lastSent("shell.output")!;
    expect(second.data).toEqual({ sessionId: "first", seq: 1, offset: 13 });
    transport.emit(makeEnvelope("shell.output", { data: "語", nextOffset: null }, { ref: second.id }));
    expect(container.querySelector(".shell-out")?.textContent).toBe("<script>日本語");
    expect(container.querySelector('[data-role="shell-output"]')).toBeNull();

    load("first");
    click();
    const stale = transport.lastSent("shell.output")!;
    load("second");
    transport.emit(makeEnvelope("shell.output", { data: "secret", nextOffset: null }, { ref: stale.id }));
    expect(container.textContent).not.toContain("secret");
    click();
    const current = transport.lastSent("shell.output")!;
    transport.emit(makeEnvelope("shell.output", { data: "new", nextOffset: null }, { ref: current.id }));
    expect(container.querySelector(".shell-out")?.textContent).toBe("new");
    view.dispose();
  });

  it("保存出力を取得中に切断すると読み込み中を解除する", () => {
    const transport = new FakeTransport();
    const store = createConnStore({ lang: "en" });
    store.update({ phase: "connected" });
    const view = mountHistoryView({ container, transport, store });
    view.load("session");
    transport.emit(makeEnvelope("hist.load", {
      messages: [makeMessage({ seq: 1, kind: "shell", outputBytes: 5 })],
      oldestSeq: 1, hasMore: false,
    }, { ref: transport.lastSent("hist.load")!.id }));
    const button = () => container.querySelector<HTMLButtonElement>('[data-role="shell-output"]')!;
    button().click();
    const request = transport.lastSent("shell.output")!;
    expect(button().disabled).toBe(true);

    store.update({ phase: "disconnected" });
    expect(button().disabled).toBe(false);
    expect(container.querySelector('[role="alert"]')?.textContent).toBe(t("en", "shell.outputError"));
    transport.emit(makeEnvelope("shell.output", { data: "stale", nextOffset: null }, { ref: request.id }));
    expect(container.querySelector(".shell-out")).toBeNull();
    view.dispose();
  });

  it("セッション切替後に遅れて届いた古い hist.load 応答を破棄し、素のトランスポートでも conn.welcome / SEQ_TOO_OLD で再取得する", () => {
    const transport = new FakeTransport();
    const view = mountHistoryView({ container, transport, lang: "ja" });

    // 初回 conn.welcome
    transport.emit(makeEnvelope("conn.welcome", { hostVersion: "0.1.0", currentSeq: 1, capabilities: [], activeRuns: [] }));

    // s-old を読み込み中に s-new へ切替
    view.load("s-old");
    const oldReq = transport.lastSent("hist.load")!;
    view.load("s-new");
    const newReq = transport.lastSent("hist.load")!;

    // s-old の応答が遅れて届いても無視される
    transport.emit(
      makeEnvelope(
        "hist.load",
        {
          messages: [makeMessage({ seq: 1, content: "古いセッション" })],
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
        { ref: oldReq.id },
      ),
    );
    expect(container.textContent).not.toContain("古いセッション");

    // s-new の応答が反映される
    transport.emit(
      makeEnvelope(
        "hist.load",
        {
          messages: [makeMessage({ seq: 1, content: "新しいセッション" })],
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
        { ref: newReq.id },
      ),
    );
    expect(container.textContent).toContain("新しいセッション");

    // 再接続の conn.welcome で hist.load を再送する
    const countBeforeWelcome = transport.sent.filter((s) => s.type === "hist.load").length;
    transport.emit(makeEnvelope("conn.welcome", { hostVersion: "0.1.0", currentSeq: 5, capabilities: [], activeRuns: [] }));
    const afterWelcome = transport.sent.filter((s) => s.type === "hist.load");
    expect(afterWelcome).toHaveLength(countBeforeWelcome + 1);
    expect(afterWelcome[afterWelcome.length - 1].data).toEqual({ sessionId: "s-new" });

    // 応答を受け取った後、conn.resync の SEQ_TOO_OLD でも hist.load を再送する
    transport.emit(
      makeEnvelope(
        "hist.load",
        {
          messages: [makeMessage({ seq: 2, content: "再接続後" })],
          oldestSeq: 2,
          hasMore: false,
        } satisfies HistLoadResponse,
        { ref: afterWelcome[afterWelcome.length - 1].id },
      ),
    );
    transport.emit(
      makeEnvelope("conn.resync", null, {
        error: { code: "SEQ_TOO_OLD", message: "too old", details: null },
      }),
    );
    const afterResyncErr = transport.sent.filter((s) => s.type === "hist.load");
    expect(afterResyncErr).toHaveLength(countBeforeWelcome + 2);
    expect(afterResyncErr[afterResyncErr.length - 1].data).toEqual({ sessionId: "s-new" });

    view.dispose();
  });

  it("初回取得の応答待ち中に conn.resync が SEQ_TOO_OLD を返して外部再取得が重なっても、env.ref が一致する最新の hist.load 応答だけを受理する", () => {
    const sockets: FakeWebSocket[] = [];
    const scheduled: Array<() => void> = [];
    const store = createConnStore({ lang: "ja" });
    const reloadEvents: Array<{
      sessionId: string | null;
      reason: string;
      requestId: string | null;
    }> = [];

    const client = new ConnClient({
      store,
      createWebSocket: (url) => {
        const ws = new FakeWebSocket(url);
        sockets.push(ws);
        return ws;
      },
      scheduler: {
        setTimeout(fn, ms) {
          // conn.welcome の期限と生存の期限はこのテストでは動かさない
          if (ms === WELCOME_TIMEOUT_MS || ms === IDLE_TIMEOUT_MS) return 0;
          scheduled.push(fn);
          return scheduled.length;
        },
        clearTimeout() {},
      },
      localStorage: new MemoryStorage(),
      sessionStorage: new MemoryStorage(),
      location: makeLocation(),
      history: makeHistory(),
    });
    client.onHistoryReload((sessionId, reason, requestId) => {
      reloadEvents.push({
        sessionId,
        reason,
        requestId,
      });
    });

    const view = mountHistoryView({ container, transport: client, store });

    // 初回接続
    client.connect("tok-overlap");
    sockets[0].emitOpen();
    sockets[0].emitEnvelope(
      makeEnvelope("conn.welcome", {
        hostVersion: "0.1.0",
        currentSeq: 10,
        capabilities: ["pi"],
        activeRuns: [],
      }),
    );

    // 切断して再接続する（この時点ではアクティブセッション無しなので conn.resync のみ送信される）
    sockets[0].emitClose();
    scheduled.shift()?.();
    expect(sockets).toHaveLength(2);
    sockets[1].emitOpen();
    sockets[1].emitEnvelope(
      makeEnvelope("conn.welcome", {
        hostVersion: "0.1.0",
        currentSeq: 100,
        capabilities: ["pi"],
        activeRuns: [],
      }),
    );

    const resyncReqs = sockets[1].sentEnvelopes().filter((e) => e.type === "conn.resync");
    expect(resyncReqs).toHaveLength(1);

    // conn.resync の応答前にユーザーがセッションを選択し、初回 hist.load（古い要求）を送る
    view.load("s-overlap");
    const loadsAfterSelect = sockets[1].sentEnvelopes().filter((e) => e.type === "hist.load");
    expect(loadsAfterSelect).toHaveLength(1);
    const staleReqId = loadsAfterSelect[0].id;

    // 初回取得の応答待ち中に conn.resync が SEQ_TOO_OLD を返し、ConnClient が外部再取得の hist.load を送信する
    sockets[1].emitEnvelope(
      makeEnvelope("conn.resync", null, {
        ref: resyncReqs[0].id,
        error: {
          code: "SEQ_TOO_OLD",
          message: "journal pruned",
          details: null,
        },
      }),
    );

    const loadsAfterResync = sockets[1].sentEnvelopes().filter((e) => e.type === "hist.load");
    expect(loadsAfterResync).toHaveLength(2);
    const latestReqId = loadsAfterResync[1].id;
    expect(latestReqId).not.toBe(staleReqId);

    // onHistoryReload に最新の requestId が渡されていること
    const seqTooOldEvent = reloadEvents.find((ev) => ev.reason === "seq_too_old");
    expect(seqTooOldEvent).toEqual({
      sessionId: "s-overlap",
      reason: "seq_too_old",
      requestId: latestReqId,
    });

    // 古い初回 hist.load の応答が先に届いても受理せず、再読み込み中のまま待つこと
    sockets[1].emitEnvelope(
      makeEnvelope(
        "hist.load",
        {
          messages: [makeMessage({ seq: 1, content: "古い初回応答" })],
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
        { ref: staleReqId },
      ),
    );
    expect(container.textContent).not.toContain("古い初回応答");
    expect(container.querySelector('[data-role="hist-reloading"]')).not.toBeNull();
    expect(view.getMessages()).toEqual([]);

    // 最新の外部再取得 hist.load の応答が届いたら受理して画面に反映されること
    sockets[1].emitEnvelope(
      makeEnvelope(
        "hist.load",
        {
          messages: [
            makeMessage({ seq: 2, content: "最新の再取得応答" }),
            makeMessage({ seq: 1, content: "古いメッセージ" }),
          ],
          oldestSeq: 1,
          hasMore: false,
        } satisfies HistLoadResponse,
        { ref: latestReqId },
      ),
    );
    expect(container.textContent).toContain("最新の再取得応答");
    expect(container.querySelector('[data-role="hist-reloading"]')).toBeNull();
    expect(view.getMessages().map((m) => m.seq)).toEqual([1, 2]);

    view.dispose();
    client.dispose();
  });
});
