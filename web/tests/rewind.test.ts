import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { bindUiBridge, BridgeError, createUiClient } from "../src/bridge";
import {
  mountChatUi,
  type ChatUiController,
  type ChatUiTransport,
} from "../src/chat-ui";
import { mountHistoryView, type HistoryTransport } from "../src/history";
import { t, type Lang } from "../src/i18n";
import type {
  AiModel,
  AiModelsResponse,
  AiSigninStatusResponse,
  ChatDone,
  ChatSendResponse,
  ConnWelcome,
  Envelope,
  HarnessKind,
  HistLoadResponse,
  HistMessage,
  ShellExit,
} from "../src/protocol.gen";
import { mountShellUi } from "../src/shell-ui";
import { createConnStore } from "../src/state";
import type { UiController } from "../src/ui";

function makeEnvelope(
  type: string,
  data: unknown,
  overrides: Partial<Envelope> = {},
): Envelope {
  return {
    v: 1,
    id: overrides.id ?? "h-1",
    type,
    ref: overrides.ref ?? null,
    seq: overrides.seq ?? null,
    data,
    error: overrides.error ?? null,
  };
}

function makeMessage(seq: number, overrides: Partial<HistMessage> = {}): HistMessage {
  return {
    seq,
    role: "user",
    kind: "chat",
    content: `msg-${seq}`,
    harness: "pi",
    model: "anthropic/claude-sonnet-4",
    effort: "medium",
    status: "complete",
    exitCode: null,
    outputBytes: null,
    outputTruncated: null,
    createdAt: "2026-12-04T00:00:00Z",
    parts: null,
    ...overrides,
  };
}

const DEFAULT_MODELS: Record<HarnessKind, AiModel[]> = {
  pi: [
    { id: "anthropic/claude-sonnet-4", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
  ],
  opencode: [
    { id: "opencode/big-pickle", efforts: ["low", "high"], defaultEffort: "low" },
  ],
  "claude-code": [
    { id: "claude-sonnet-4", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
  ],
};

function mountChatDom() {
  document.body.innerHTML = `
    <main class="main" id="main">
      <section class="thread" id="thread"></section>
      <div class="composer-wrap">
        <div class="composer" id="composer">
          <textarea id="input" rows="1"></textarea>
          <div class="composer-bar">
            <span class="shell-badge"><span id="shellBadgeLabel"></span> <small id="shellWhere"></small></span>
            <button class="tool-btn" id="attachBtn" type="button"></button>
            <span class="spacer"></span>
            <div class="effort" id="effort">
              <button class="effort-btn" id="effortBtn" type="button" aria-haspopup="menu" aria-expanded="false">
                <span id="modelText"></span><span class="sep">·</span><span id="effortText"></span>
              </button>
              <div class="effort-menu" id="effortMenu" role="menu" hidden></div>
            </div>
            <button class="send" id="send" type="button" disabled></button>
          </div>
        </div>
      </div>
    </main>
  `;
  return {
    threadEl: document.getElementById("thread")!,
    composerEl: document.getElementById("composer")!,
    inputEl: document.getElementById("input") as HTMLTextAreaElement,
    sendBtn: document.getElementById("send") as HTMLButtonElement,
    effortEl: document.getElementById("effort")!,
    effortBtn: document.getElementById("effortBtn") as HTMLButtonElement,
    effortMenu: document.getElementById("effortMenu")!,
    modelTextEl: document.getElementById("modelText")!,
    effortTextEl: document.getElementById("effortText")!,
  };
}

async function flushMicrotasks(count = 8): Promise<void> {
  for (let i = 0; i < count; i += 1) {
    await Promise.resolve();
  }
}

function appendHistoryDom(threadEl: HTMLElement, messages: HistMessage[]): void {
  const inner = document.createElement("div");
  inner.className = "thread-inner";
  for (const m of messages) {
    if (m.role === "user" && m.kind === "chat") {
      const wrap = document.createElement("div");
      wrap.className = "msg-user-wrap";
      wrap.dataset.seq = String(m.seq);
      const bubble = document.createElement("div");
      bubble.className = "msg-user";
      bubble.textContent = m.content;
      wrap.appendChild(bubble);
      inner.appendChild(wrap);
    } else if (m.role === "assistant" && m.kind === "chat") {
      const ai = document.createElement("div");
      ai.className = "msg-ai";
      ai.dataset.seq = String(m.seq);
      const p = document.createElement("p");
      p.textContent =
        m.parts && m.parts[0]?.kind === "text" ? m.parts[0].text : m.content;
      ai.appendChild(p);
      inner.appendChild(ai);
    }
  }
  threadEl.replaceChildren(inner);
}

describe("Issue #49: 発言の編集・再送信（rewind）", () => {
  let activeCleanups: Array<() => void> = [];

  beforeEach(() => {
    window.localStorage.clear();
    activeCleanups = [];
  });

  afterEach(() => {
    for (const fn of activeCleanups.reverse()) {
      fn();
    }
    activeCleanups = [];
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  function setupStandalone(opts: { lang?: Lang; history?: HistMessage[] } = {}) {
    const dom = mountChatDom();
    const listeners = new Set<(env: Envelope) => void>();
    const request = vi.fn<(type: string, data: unknown) => Promise<unknown>>();
    const transport: ChatUiTransport & { emit: (env: Envelope) => void } = {
      request: request as ChatUiTransport["request"],
      onMessage(listener) {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      emit(env) {
        for (const l of Array.from(listeners)) l(env);
      },
    };

    let lang: Lang = opts.lang ?? "ja";
    let history = opts.history ?? [
      makeMessage(1, { role: "user", content: "最初の発言" }),
      makeMessage(2, {
        role: "assistant",
        content: "",
        parts: [{ kind: "text", text: "最初の応答" }],
      }),
      makeMessage(3, { role: "user", content: "編集対象の発言" }),
      makeMessage(4, {
        role: "assistant",
        content: "",
        parts: [{ kind: "text", text: "消える応答" }],
      }),
    ];

    request.mockImplementation((type, data) => {
      if (type === "ai.models") {
        const h = (data as { harness: HarnessKind }).harness;
        const res: AiModelsResponse = { models: DEFAULT_MODELS[h] ?? [] };
        return Promise.resolve(res);
      }
      if (type === "ai.signin.status") {
        const res: AiSigninStatusResponse = {
          statuses: [{ harness: "pi", provider: "anthropic", signedIn: true }],
        };
        return Promise.resolve(res);
      }
      if (type === "chat.send") {
        const res: ChatSendResponse = { runId: "run-rewind-1", harnessContextFresh: true };
        return Promise.resolve(res);
      }
      return Promise.resolve({});
    });

    const reloadHistory = vi.fn();
    const controller: ChatUiController = mountChatUi({
      transport,
      ...dom,
      getLang: () => lang,
      getSessionId: () => "sess-1",
      getRepoHarness: () => "pi",
      isPlainHttp: () => false,
      isConnected: () => true,
      getCapabilities: () => ["pi", "claude-code"],
      getActiveRuns: () => [],
      getHistoryMessages: () => history,
      reloadHistory,
      onOpenSignin: vi.fn(),
      onOpenFile: vi.fn(),
      onFocusThread: vi.fn(),
    });
    activeCleanups.push(() => controller.destroy());

    appendHistoryDom(dom.threadEl, history);

    return {
      dom,
      transport,
      request,
      controller,
      reloadHistory,
      setLang(next: Lang) {
        lang = next;
        controller.setLang(next);
      },
      setHistory(next: HistMessage[]) {
        history = next;
      },
    };
  }

  it("自分の発言にコピー・編集・再送信ボタンが付き、ja / en で文言が切り替わる", async () => {
    const ctx = setupStandalone({ lang: "ja" });
    await flushMicrotasks();

    const wrap = ctx.dom.threadEl.querySelector<HTMLElement>('.msg-user-wrap[data-seq="3"]')!;
    const copyBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="copy"]')!;
    const editBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="edit"]')!;
    const resendBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="resend"]')!;

    expect(copyBtn).toBeTruthy();
    expect(editBtn).toBeTruthy();
    expect(resendBtn).toBeTruthy();

    expect(copyBtn.getAttribute("aria-label")).toBe(t("ja", "chat.copy"));
    expect(editBtn.getAttribute("aria-label")).toBe(t("ja", "chat.edit"));
    expect(resendBtn.getAttribute("aria-label")).toBe(t("ja", "chat.resend"));

    // 英語へ切り替え
    ctx.setLang("en");
    await flushMicrotasks();

    expect(copyBtn.getAttribute("aria-label")).toBe(t("en", "chat.copy"));
    expect(editBtn.getAttribute("aria-label")).toBe(t("en", "chat.edit"));
    expect(resendBtn.getAttribute("aria-label")).toBe(t("en", "chat.resend"));

    // 編集モードのキャンセル・送信ボタンも en になる
    editBtn.click();
    await flushMicrotasks();

    const cancelBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="edit-cancel"]')!;
    const saveBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="edit-save"]')!;
    expect(cancelBtn.textContent).toBe(t("en", "chat.cancel"));
    expect(saveBtn.textContent).toBe(t("en", "chat.send"));

    ctx.setLang("ja");
    await flushMicrotasks();
    expect(cancelBtn.textContent).toBe(t("ja", "chat.cancel"));
    expect(saveBtn.textContent).toBe(t("ja", "chat.send"));
  });

  it("編集中はキャンセル・Escape で元に戻り、空白では送信できず、Enter で再送できる", async () => {
    const ctx = setupStandalone();
    await flushMicrotasks();

    const wrap = ctx.dom.threadEl.querySelector<HTMLElement>('.msg-user-wrap[data-seq="3"]')!;
    wrap.querySelector<HTMLButtonElement>('button[data-action="edit"]')!.click();
    await flushMicrotasks();

    const ta1 = wrap.querySelector<HTMLTextAreaElement>(".msg-edit textarea")!;
    ta1.value = "   ";
    ta1.dispatchEvent(new Event("input"));
    const saveBtn1 = wrap.querySelector<HTMLButtonElement>('button[data-action="edit-save"]')!;
    expect(saveBtn1.disabled).toBe(true);
    saveBtn1.click();
    expect(ctx.request.mock.calls.filter(([type]) => type === "chat.send")).toHaveLength(0);

    // Escape でキャンセルして元の発言に戻る
    ta1.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await flushMicrotasks();
    expect(wrap.classList.contains("editing")).toBe(false);
    expect(wrap.querySelector(".msg-user")?.textContent).toBe("編集対象の発言");

    // 再度編集を開き、キャンセルボタンでも戻せる
    wrap.querySelector<HTMLButtonElement>('button[data-action="edit"]')!.click();
    await flushMicrotasks();
    wrap.querySelector<HTMLButtonElement>('button[data-action="edit-cancel"]')!.click();
    await flushMicrotasks();
    expect(wrap.classList.contains("editing")).toBe(false);

    // 編集して Enter キーで送信
    wrap.querySelector<HTMLButtonElement>('button[data-action="edit"]')!.click();
    await flushMicrotasks();
    const ta2 = wrap.querySelector<HTMLTextAreaElement>(".msg-edit textarea")!;
    ta2.value = "Enter で再送";
    ta2.dispatchEvent(new Event("input"));
    ta2.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await flushMicrotasks();

    const sendCalls = ctx.request.mock.calls.filter(([type]) => type === "chat.send");
    expect(sendCalls).toHaveLength(1);
    expect(sendCalls[0][1]).toMatchObject({ text: "Enter で再送", rewindFromSeq: 3 });
  });

  it("編集 → 再送で rewindFromSeq が送られ、古いメッセージが消え、再送中は停止ボタンと警告が出る", async () => {
    const ctx = setupStandalone();
    await flushMicrotasks();

    let resolveSend!: (v: ChatSendResponse) => void;
    ctx.request.mockImplementation((type, data) => {
      if (type === "ai.models") {
        const h = (data as { harness: HarnessKind }).harness;
        return Promise.resolve({ models: DEFAULT_MODELS[h] ?? [] });
      }
      if (type === "ai.signin.status") {
        return Promise.resolve({
          statuses: [{ harness: "pi", provider: "anthropic", signedIn: true }],
        });
      }
      if (type === "chat.send") {
        return new Promise<ChatSendResponse>((r) => {
          resolveSend = r;
        });
      }
      return Promise.resolve({});
    });

    const wrap = ctx.dom.threadEl.querySelector<HTMLElement>('.msg-user-wrap[data-seq="3"]')!;
    const editBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="edit"]')!;
    editBtn.click();
    await flushMicrotasks();

    expect(wrap.classList.contains("editing")).toBe(true);
    const textarea = wrap.querySelector<HTMLTextAreaElement>(".msg-edit textarea")!;
    expect(textarea.value).toBe("編集対象の発言");

    textarea.value = "書き換えた発言";
    textarea.dispatchEvent(new Event("input"));
    const saveBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="edit-save"]')!;
    saveBtn.click();

    // 再送中: 送信ボタンは「停止」になり、rewindFromSeq 付きで chat.send が飛ぶ
    expect(ctx.dom.sendBtn.dataset.action).toBe("chat-abort");
    expect(ctx.dom.sendBtn.getAttribute("aria-label")).toBe(t("ja", "chat.abort"));

    const sendCalls = ctx.request.mock.calls.filter(([type]) => type === "chat.send");
    expect(sendCalls).toHaveLength(1);
    expect(sendCalls[0][1]).toEqual({
      sessionId: "sess-1",
      harness: "pi",
      model: "anthropic/claude-sonnet-4",
      effort: "medium",
      text: "書き換えた発言",
      rewindFromSeq: 3,
    });

    resolveSend({ runId: "run-rewind-1", harnessContextFresh: true });
    await flushMicrotasks();

    // 古い seq=3, 4 は消え、seq=1, 2 は残る
    expect(ctx.dom.threadEl.querySelector('[data-seq="1"]')).toBeTruthy();
    expect(ctx.dom.threadEl.querySelector('[data-seq="2"]')).toBeTruthy();
    expect(ctx.dom.threadEl.querySelector('[data-seq="3"]')).toBeNull();
    expect(ctx.dom.threadEl.querySelector('[data-seq="4"]')).toBeNull();

    // 「このハーネスはこれまでの会話を知りません」が表示され、hist.load で取り直す
    expect(ctx.dom.composerEl.textContent).toContain(t("ja", "chat.harnessFresh"));
    expect(ctx.reloadHistory).toHaveBeenCalledTimes(1);
  });

  it("再送信ボタンで同じ本文のまま rewindFromSeq 付きで再送する", async () => {
    const ctx = setupStandalone();
    await flushMicrotasks();

    const wrap = ctx.dom.threadEl.querySelector<HTMLElement>('.msg-user-wrap[data-seq="3"]')!;
    const resendBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="resend"]')!;
    resendBtn.click();
    await flushMicrotasks();

    const sendCalls = ctx.request.mock.calls.filter(([type]) => type === "chat.send");
    expect(sendCalls).toHaveLength(1);
    expect(sendCalls[0][1]).toEqual({
      sessionId: "sess-1",
      harness: "pi",
      model: "anthropic/claude-sonnet-4",
      effort: "medium",
      text: "編集対象の発言",
      rewindFromSeq: 3,
    });
    expect(ctx.dom.threadEl.querySelector('[data-seq="3"]')).toBeNull();
    expect(ctx.dom.threadEl.querySelector('[data-seq="4"]')).toBeNull();
  });

  it("再送失敗時に自動再送せず、理由を出して元のメッセージを戻す", async () => {
    const ctx = setupStandalone();
    await flushMicrotasks();

    ctx.request.mockImplementation((type) => {
      if (type === "chat.send") {
        return Promise.reject(
          new BridgeError({
            code: "NOT_FOUND",
            message: "指定されたメッセージが見つかりません",
            details: null,
          }),
        );
      }
      return Promise.resolve({});
    });

    const wrap = ctx.dom.threadEl.querySelector<HTMLElement>('.msg-user-wrap[data-seq="3"]')!;
    wrap.querySelector<HTMLButtonElement>('button[data-action="resend"]')!.click();
    await flushMicrotasks();

    // 自動再送されない（呼び出しは 1 回だけ）
    const sendCalls = ctx.request.mock.calls.filter(([type]) => type === "chat.send");
    expect(sendCalls).toHaveLength(1);

    // 失敗理由が表示され、送信ボタンも通常状態へ戻る
    expect(ctx.dom.composerEl.textContent).toContain(t("ja", "chat.statusFailed"));
    expect(ctx.dom.composerEl.textContent).toContain(t("ja", "error.notFound"));
    expect(ctx.dom.sendBtn.dataset.action).toBe("send");

    // 失敗したので元のメッセージは消えずに復元される
    const seq3 = ctx.dom.threadEl.querySelector<HTMLElement>('[data-seq="3"]');
    const seq4 = ctx.dom.threadEl.querySelector<HTMLElement>('[data-seq="4"]');
    expect(seq3).toBeTruthy();
    expect(seq3?.hidden).toBe(false);
    expect(seq4).toBeTruthy();
    expect(seq4?.hidden).toBe(false);
  });

  it("再接続・SEQ_TOO_OLD のあとに消したメッセージ（および古い chat.done / shell.exit）が復活しない", async () => {
    const dom = mountChatDom();
    const store = createConnStore({ lang: "ja", phase: "connected" });

    // 擬似ホストの履歴（最初は 1..=5。巻き戻し後は 1, 2, 6, 7 に切り替わる）
    let serverMessages: HistMessage[] = [
      makeMessage(1, { role: "user", content: "残る質問" }),
      makeMessage(2, {
        role: "assistant",
        content: "",
        parts: [{ kind: "text", text: "残る応答" }],
      }),
      makeMessage(3, { role: "user", content: "消される質問" }),
      makeMessage(4, {
        role: "assistant",
        content: "",
        parts: [{ kind: "text", text: "消される応答" }],
      }),
    ];

    let reqCounter = 0;
    const listeners = new Set<(env: Envelope) => void>();
    const emit = (env: Envelope) => {
      for (const l of Array.from(listeners)) l(env);
    };

    const fakeClient: HistoryTransport & {
      setActiveSession: (sid: string | null) => void;
      disconnect: () => void;
    } = {
      send(type: string, data: unknown): string {
        const id = `c-${++reqCounter}`;
        queueMicrotask(() => {
          if (type === "ai.models") {
            const h = (data as { harness: HarnessKind }).harness;
            emit(makeEnvelope(type, { models: DEFAULT_MODELS[h] ?? [] }, { ref: id }));
            return;
          }
          if (type === "ai.signin.status") {
            emit(
              makeEnvelope(
                type,
                { statuses: [{ harness: "pi", provider: "anthropic", signedIn: true }] },
                { ref: id },
              ),
            );
            return;
          }
          if (type === "hist.load") {
            const res: HistLoadResponse = {
              messages: [...serverMessages].reverse(),
              oldestSeq: serverMessages[0]?.seq ?? null,
              hasMore: false,
            };
            emit(makeEnvelope(type, res, { ref: id }));
            return;
          }
          if (type === "shell.exec") {
            emit(makeEnvelope(type, { runId: "shell-old-1" }, { ref: id }));
            return;
          }
          if (type === "chat.send") {
            const payload = data as { text: string; rewindFromSeq?: number | null };
            if (payload.rewindFromSeq) {
              serverMessages = serverMessages.filter((m) => m.seq < payload.rewindFromSeq!);
            }
            serverMessages.push(
              makeMessage(6, { role: "user", content: payload.text }),
              makeMessage(7, {
                role: "assistant",
                content: "",
                status: "running",
                parts: [],
              }),
            );
            emit(
              makeEnvelope(
                type,
                { runId: "run-new-1", harnessContextFresh: true } satisfies ChatSendResponse,
                { ref: id },
              ),
            );
            return;
          }
          emit(makeEnvelope(type, {}, { ref: id }));
        });
        return id;
      },
      onMessage(listener) {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
      setActiveSession() {},
      disconnect() {},
    };

    const uiClient = createUiClient(fakeClient);
    activeCleanups.push(() => uiClient.dispose());

    const historyView = mountHistoryView({
      container: dom.threadEl,
      transport: fakeClient,
      store,
      lang: "ja",
    });
    activeCleanups.push(() => historyView.dispose());

    const shellUi = mountShellUi({
      transport: fakeClient,
      getLang: () => "ja",
      sessionId: "sess-1",
      threadEl: dom.threadEl,
      composerEl: dom.composerEl,
      inputEl: dom.inputEl,
      sendBtn: dom.sendBtn,
      effortEl: dom.effortEl,
    });
    activeCleanups.push(() => shellUi.destroy());

    const chatUi = mountChatUi({
      transport: {
        request: (type, data) => uiClient.request(type, data),
        onMessage: (listener) => fakeClient.onMessage(listener),
      },
      ...dom,
      getLang: () => "ja",
      getSessionId: () => "sess-1",
      getRepoHarness: () => "pi",
      isPlainHttp: () => false,
      isConnected: () => true,
      getCapabilities: () => ["pi"],
      getActiveRuns: () => [],
      getHistoryMessages: () => historyView.getMessages(),
      reloadHistory: () => historyView.reload(),
      onOpenSignin: vi.fn(),
      onOpenFile: vi.fn(),
      onFocusThread: vi.fn(),
    });
    activeCleanups.push(() => chatUi.destroy());

    const stubUi = {
      setConnected: vi.fn(),
      setRepos: vi.fn(),
      setWorktrees: vi.fn(),
      setCloneProgress: vi.fn(),
      renderThreadMessages: vi.fn(),
      getActiveSelection: () => ({ sessionId: "sess-1", repoId: "r-1", branch: "main" }),
      getActiveRepoHarness: () => "pi" as HarnessKind,
      getSettings: () => ({
        lang: "ja" as Lang,
        theme: "dark" as const,
        fontSize: "medium" as const,
        sendKey: "enter" as const,
        sidebarOpen: true,
        filesOpen: false,
      }),
    } as unknown as UiController;

    const bridge = bindUiBridge({
      client: fakeClient,
      ui: stubUi,
      uiClient,
      store,
      historyView,
      shellUi,
      chatUi,
      threadEl: dom.threadEl,
      manageThread: false,
      fetchReposOnWelcome: false,
    });
    activeCleanups.push(() => bridge.dispose());

    bridge.handleSelectSession("sess-1", "r-1", "main");
    await flushMicrotasks(12);

    // 巻き戻し前にシェルを 1 回実行して完了ライブカードを置く
    shellUi.submitCommand("echo doomed-shell");
    await flushMicrotasks(8);
    emit(
      makeEnvelope(
        "shell.exit",
        {
          sessionId: "sess-1",
          runId: "shell-old-1",
          status: "exited",
          exitCode: 0,
          truncated: false,
        } satisfies ShellExit,
        { seq: 10 },
      ),
    );
    await flushMicrotasks(8);
    expect(dom.threadEl.textContent).toContain("doomed-shell");

    // seq=3 を編集して再送
    const wrap3 = dom.threadEl.querySelector<HTMLElement>('.msg-user-wrap[data-seq="3"]')!;
    wrap3.querySelector<HTMLButtonElement>('button[data-action="edit"]')!.click();
    await flushMicrotasks();
    const ta = wrap3.querySelector<HTMLTextAreaElement>(".msg-edit textarea")!;
    ta.value = "やり直した質問";
    wrap3.querySelector<HTMLButtonElement>('button[data-action="edit-save"]')!.click();
    await flushMicrotasks(16);

    // 実行中のライブカードと履歴が重複していないこと
    expect(dom.threadEl.querySelectorAll('[data-chat-live="1"]')).toHaveLength(1);
    expect(dom.threadEl.querySelectorAll(".msg-user")).toHaveLength(2);
    expect(dom.threadEl.textContent).toContain("残る質問");
    expect(dom.threadEl.textContent).toContain("やり直した質問");
    expect(dom.threadEl.textContent).not.toContain("消される質問");
    expect(dom.threadEl.textContent).not.toContain("消される応答");
    expect(dom.threadEl.textContent).not.toContain("doomed-shell");

    // 実行完了
    serverMessages[serverMessages.length - 1] = makeMessage(7, {
      role: "assistant",
      content: "",
      status: "complete",
      parts: [{ kind: "text", text: "やり直した応答" }],
    });
    emit(
      makeEnvelope(
        "chat.done",
        {
          sessionId: "sess-1",
          runId: "run-new-1",
          status: "completed",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone,
        { seq: 11 },
      ),
    );
    await flushMicrotasks(16);

    // 再接続（conn.welcome）＋ 消された過去実行の chat.done / shell.exit 再同期
    emit(
      makeEnvelope("conn.welcome", {
        hostVersion: "0.1.0",
        currentSeq: 12,
        capabilities: ["pi"],
        activeRuns: [],
      } satisfies ConnWelcome),
    );
    emit(
      makeEnvelope(
        "chat.done",
        {
          sessionId: "sess-1",
          runId: "run-deleted-old",
          status: "completed",
          error: null,
          usage: null,
          truncated: false,
        } satisfies ChatDone,
        { seq: 5 },
      ),
    );
    emit(
      makeEnvelope(
        "shell.exit",
        {
          sessionId: "sess-1",
          runId: "shell-old-1",
          status: "exited",
          exitCode: 0,
          truncated: false,
        } satisfies ShellExit,
        { seq: 10 },
      ),
    );
    await flushMicrotasks(16);

    // SEQ_TOO_OLD が来ても hist.load で取り直され、消したメッセージは復活しない
    emit(
      makeEnvelope("conn.resync", null, {
        error: { code: "SEQ_TOO_OLD", message: "too old", details: null },
      }),
    );
    await flushMicrotasks(16);

    expect(dom.threadEl.textContent).toContain("残る質問");
    expect(dom.threadEl.textContent).toContain("やり直した質問");
    expect(dom.threadEl.textContent).toContain("やり直した応答");
    expect(dom.threadEl.textContent).not.toContain("消される質問");
    expect(dom.threadEl.textContent).not.toContain("消される応答");
    expect(dom.threadEl.textContent).not.toContain("doomed-shell");
    expect(dom.threadEl.querySelectorAll('[data-chat-live="1"]')).toHaveLength(0);
  });
});
