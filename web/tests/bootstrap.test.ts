import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import html from "../index.html?raw";
import { TOKEN_STORAGE_KEY, UI_STORAGE_KEY } from "../src/conn";
import { t } from "../src/i18n";
import type { Envelope, HistLoadResponse, HistMessage } from "../src/protocol.gen";

class BootstrapFakeWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 3;
  static instances: BootstrapFakeWebSocket[] = [];

  readonly url: string;
  readyState = BootstrapFakeWebSocket.CONNECTING;
  sent: string[] = [];
  onopen: ((event: unknown) => void) | null = null;
  onmessage: ((event: unknown) => void) | null = null;
  onerror: ((event: unknown) => void) | null = null;
  onclose: ((event: unknown) => void) | null = null;

  constructor(url: string) {
    this.url = url;
    BootstrapFakeWebSocket.instances.push(this);
  }

  send(data: string): void {
    this.sent.push(data);
  }

  close(): void {
    if (this.readyState === BootstrapFakeWebSocket.CLOSED) return;
    this.readyState = BootstrapFakeWebSocket.CLOSED;
    this.onclose?.({});
  }

  emitOpen(): void {
    this.readyState = BootstrapFakeWebSocket.OPEN;
    this.onopen?.({});
  }

  emitEnvelope(env: Envelope): void {
    this.onmessage?.({ data: JSON.stringify(env) });
  }

  sentEnvelopes(): Envelope[] {
    return this.sent.map((raw) => JSON.parse(raw) as Envelope);
  }
}

function mountIndexBody(): void {
  const body = html
    .replace(/^[\s\S]*<body>/, "")
    .replace(/<\/body>[\s\S]*$/, "")
    .replace(/<script[\s\S]*?<\/script>/g, "");
  document.body.innerHTML = body;
}

describe("M2 の起動結線", () => {
  const originalWebSocket = globalThis.WebSocket;
  const cleanups: Array<() => void> = [];

  beforeEach(() => {
    vi.resetModules();
    BootstrapFakeWebSocket.instances = [];
    localStorage.clear();
    sessionStorage.clear();
  });

  afterEach(() => {
    while (cleanups.length > 0) {
      cleanups.pop()?.();
    }
    vi.clearAllTimers();
    vi.useRealTimers();
    globalThis.WebSocket = originalWebSocket;
    localStorage.clear();
    sessionStorage.clear();
  });

  it("3ペイン UI と接続画面が同じページに同居する", async () => {
    mountIndexBody();

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    // #9 の 3ペイン枠
    for (const id of [
      "railChat", "sidebar", "projects", "thread",
      "composer", "input", "send", "settings", "conn",
    ]) {
      expect(document.getElementById(id), id).not.toBeNull();
    }
    // #7 の接続画面・切断バナー
    expect(document.querySelector(".conn-shell")).not.toBeNull();
    expect(document.querySelector('[data-role="disconnect-banner"]')).not.toBeNull();
    expect(document.querySelector('[data-role="http-warning"]')).not.toBeNull();
    expect(document.documentElement.lang).toMatch(/^(ja|en)$/);
  });

  it("起動コード経由でセッション選択すると hist.load を送信し応答が画面に出る（選択解除でクリアされ二重描画しない）", async () => {
    mountIndexBody();
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-bootstrap");
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    expect(mod.historyView).not.toBeNull();
    expect(BootstrapFakeWebSocket.instances).toHaveLength(1);
    const ws = BootstrapFakeWebSocket.instances[0];
    ws.emitOpen();
    ws.emitEnvelope({
      v: 1,
      id: "h-welcome",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 10,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    mod.ui.setRepos(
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
        "repo-1": [
          {
            branch: "main",
            isMain: true,
            sessionId: "sess-boot-1",
          },
          {
            branch: "empty-wt",
            isMain: false,
            sessionId: null,
          },
        ],
      },
    );

    const threadEl = document.getElementById("thread")!;
    const wtBtn = document.querySelector<HTMLButtonElement>(
      '.worktree[data-repo="repo-1"][data-branch="main"]',
    );
    expect(wtBtn).not.toBeNull();
    wtBtn!.click();

    // ui.ts の renderEmptyThread() で上書きされず、historyView の読み込み中が出ていること
    expect(threadEl.querySelector('[data-role="hist-loading"]')).not.toBeNull();

    // hist.load が送信されていること
    const loadReqs = ws.sentEnvelopes().filter((e) => e.type === "hist.load");
    expect(loadReqs).toHaveLength(1);
    expect(loadReqs[0].data).toEqual({ sessionId: "sess-boot-1" });

    // hist.load 応答を返すと画面に出ること
    const messages: HistMessage[] = [
      {
        seq: 2,
        role: "assistant",
        kind: "chat",
        content: "",
        harness: "pi",
        model: "gpt-5",
        effort: null,
        status: "complete",
        exitCode: null,
        outputBytes: null,
        outputTruncated: null,
        createdAt: "2026-01-01T00:00:02Z",
        parts: [{ kind: "text", text: "起動結線からの応答" }],
      },
      {
        seq: 1,
        role: "user",
        kind: "chat",
        content: "起動結線の質問",
        harness: "pi",
        model: "gpt-5",
        effort: null,
        status: "complete",
        exitCode: null,
        outputBytes: null,
        outputTruncated: null,
        createdAt: "2026-01-01T00:00:01Z",
        parts: null,
      },
    ];
    ws.emitEnvelope({
      v: 1,
      id: "h-load-1",
      type: "hist.load",
      ref: loadReqs[0].id,
      seq: null,
      data: {
        messages,
        oldestSeq: 1,
        hasMore: true,
      } satisfies HistLoadResponse,
      error: null,
    });

    expect(threadEl.textContent).toContain("起動結線の質問");
    expect(threadEl.textContent).toContain("起動結線からの応答");
    expect(threadEl.querySelector('[data-role="hist-load-more"]')).not.toBeNull();

    // ui.ts の設定変更（applyI18n）が走っても #thread が上書きされないこと
    mod.ui.setSettings({ fontSize: "large" });
    expect(threadEl.textContent).toContain("起動結線の質問");
    expect(threadEl.textContent).toContain("起動結線からの応答");

    // sessionId が null のワークツリー選択（選択解除）で clear() が呼ばれること
    const emptyWtBtn = document.querySelector<HTMLButtonElement>(
      '.worktree[data-repo="repo-1"][data-branch="empty-wt"]',
    );
    expect(emptyWtBtn).not.toBeNull();
    emptyWtBtn!.click();

    expect(mod.historyView!.getMessages()).toEqual([]);
    expect(threadEl.querySelector(".empty h1")?.textContent).toBe(t("ja", "chat.empty"));
  });

  it("設定で言語を変えた直後に履歴（空表示・追加取得・再取得）・接続画面・接続バナーへ即反映され remoru.ui.lang に一本化される", async () => {
    vi.useFakeTimers();
    mountIndexBody();
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-lang-live");
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    const mod = await import("../src/main");
    cleanups.push(() => {
      mod.historyView?.dispose();
      mod.connectView.dispose();
      mod.ui.destroy();
    });

    const ws1 = BootstrapFakeWebSocket.instances[0];
    ws1.emitOpen();
    ws1.emitEnvelope({
      v: 1,
      id: "h-welcome-1",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 10,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    const threadEl = document.getElementById("thread")!;
    // 初期状態は日本語
    expect(threadEl.querySelector(".empty h1")?.textContent).toBe(t("ja", "chat.empty"));
    expect(document.querySelector('[data-role="connect-title"]')?.textContent).toBe(
      t("ja", "conn.title"),
    );

    // 設定モーダルで英語へ切替
    mod.ui.openSettingsModal();
    document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="en"]')!.click();

    // 保存キーが remoru.ui.lang に一本化されていること
    const saved = JSON.parse(localStorage.getItem(UI_STORAGE_KEY) ?? "{}") as Record<
      string,
      unknown
    >;
    expect(saved.lang).toBe("en");
    expect(saved.language).toBeUndefined();

    // 直後に履歴の空表示・接続画面の文言が英語になること
    expect(document.documentElement.lang).toBe("en");
    expect(threadEl.querySelector(".empty h1")?.textContent).toBe(t("en", "chat.empty"));
    expect(document.querySelector('[data-role="connect-title"]')?.textContent).toBe(
      t("en", "conn.title"),
    );
    expect(document.querySelector('[data-role="connect-submit"]')?.textContent).toBe(
      t("en", "conn.connect"),
    );

    // セッション選択 → 追加取得ボタンが英語で表示されること
    mod.ui.setRepos(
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
        "repo-1": [{ branch: "main", isMain: true, sessionId: "sess-lang-1" }],
      },
    );
    document
      .querySelector<HTMLButtonElement>('.worktree[data-repo="repo-1"][data-branch="main"]')!
      .click();

    const loadReq = ws1.sentEnvelopes().find((e) => e.type === "hist.load")!;
    const msg1: HistMessage = {
      seq: 5,
      role: "user",
      kind: "chat",
      content: "hello",
      harness: "pi",
      model: "gpt-5",
      effort: null,
      status: "complete",
      exitCode: null,
      outputBytes: null,
      outputTruncated: null,
      createdAt: "2026-01-01T00:00:01Z",
      parts: null,
    };
    ws1.emitEnvelope({
      v: 1,
      id: "h-load-1",
      type: "hist.load",
      ref: loadReq.id,
      seq: null,
      data: {
        messages: [msg1],
        oldestSeq: 5,
        hasMore: true,
      } satisfies HistLoadResponse,
      error: null,
    });

    expect(threadEl.querySelector('[data-role="hist-load-more"]')?.textContent).toBe(
      t("en", "hist.loadMore"),
    );

    // 切断すると接続バナーが英語で表示されること
    ws1.close();
    const bannerText = document.querySelector('[data-role="banner-text"]')!;
    expect(bannerText.textContent).toBe(t("en", "conn.disconnected"));

    // 再接続後の再取得表示が履歴ビュー・接続通知とも英語になること
    vi.advanceTimersByTime(1000);
    expect(BootstrapFakeWebSocket.instances).toHaveLength(2);
    const ws2 = BootstrapFakeWebSocket.instances[1];
    ws2.emitOpen();
    ws2.emitEnvelope({
      v: 1,
      id: "h-welcome-2",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 12,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    expect(threadEl.querySelector('[data-role="hist-reloading"]')?.textContent).toBe(
      t("en", "hist.reloading"),
    );
    expect(document.querySelector('[data-role="reloading-notice"]')?.textContent).toBe(
      t("en", "conn.reloading"),
    );

    // 再取得中に日本語へ戻すと即座に日本語へ切り替わること
    document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="ja"]')!.click();
    expect(threadEl.querySelector('[data-role="hist-reloading"]')?.textContent).toBe(
      t("ja", "hist.reloading"),
    );
    expect(document.querySelector('[data-role="reloading-notice"]')?.textContent).toBe(
      t("ja", "conn.reloading"),
    );
    expect(threadEl.querySelector('[data-role="hist-load-more"]')?.textContent).toBe(
      t("ja", "hist.loadMore"),
    );
  });

  it("設定で英語を保存して再起動した後も、接続画面・接続バナー・履歴の空表示・追加取得・再取得表示がすべて英語に揃う", async () => {
    vi.useFakeTimers();
    mountIndexBody();
    globalThis.WebSocket = BootstrapFakeWebSocket as unknown as typeof WebSocket;

    // 1回目の起動で設定モーダルから英語を保存
    const first = await import("../src/main");
    first.ui.openSettingsModal();
    document.querySelector<HTMLButtonElement>('#langSwitch button[data-lang="en"]')!.click();
    first.historyView?.dispose();
    first.connectView.dispose();
    first.ui.destroy();

    // 保存済み設定を残したまま再起動を再現
    vi.resetModules();
    BootstrapFakeWebSocket.instances = [];
    localStorage.setItem(TOKEN_STORAGE_KEY, "tok-lang-reboot");
    mountIndexBody();

    const second = await import("../src/main");
    cleanups.push(() => {
      second.historyView?.dispose();
      second.connectView.dispose();
      second.ui.destroy();
    });

    const threadEl = document.getElementById("thread")!;
    // 再起動直後の空表示と接続画面が英語
    expect(document.documentElement.lang).toBe("en");
    expect(threadEl.querySelector(".empty h1")?.textContent).toBe(t("en", "chat.empty"));
    expect(document.querySelector('[data-role="connect-title"]')?.textContent).toBe(
      t("en", "conn.title"),
    );
    expect(document.querySelector('[data-role="connect-submit"]')?.textContent).toBe(
      t("en", "conn.connect"),
    );
    expect(document.getElementById("settingsTitle")?.textContent).toBe(t("en", "settings.title"));

    // 接続確立 → セッション選択 → 追加取得ボタンが英語
    const ws1 = BootstrapFakeWebSocket.instances[0];
    ws1.emitOpen();
    ws1.emitEnvelope({
      v: 1,
      id: "h-reboot-w1",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 20,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    second.ui.setRepos(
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
        "repo-1": [{ branch: "main", isMain: true, sessionId: "sess-reboot-1" }],
      },
    );
    document
      .querySelector<HTMLButtonElement>('.worktree[data-repo="repo-1"][data-branch="main"]')!
      .click();

    const loadReq = ws1.sentEnvelopes().find((e) => e.type === "hist.load")!;
    ws1.emitEnvelope({
      v: 1,
      id: "h-reboot-load",
      type: "hist.load",
      ref: loadReq.id,
      seq: null,
      data: {
        messages: [
          {
            seq: 10,
            role: "user",
            kind: "chat",
            content: "reboot msg",
            harness: "pi",
            model: "gpt-5",
            effort: null,
            status: "complete",
            exitCode: null,
            outputBytes: null,
            outputTruncated: null,
            createdAt: "2026-01-01T00:00:01Z",
            parts: null,
          },
        ],
        oldestSeq: 10,
        hasMore: true,
      } satisfies HistLoadResponse,
      error: null,
    });

    expect(threadEl.querySelector('[data-role="hist-load-more"]')?.textContent).toBe(
      t("en", "hist.loadMore"),
    );

    // 切断 → 接続バナーが英語、再接続 → 再取得表示が英語
    ws1.close();
    expect(document.querySelector('[data-role="banner-text"]')?.textContent).toBe(
      t("en", "conn.disconnected"),
    );

    vi.advanceTimersByTime(1000);
    const ws2 = BootstrapFakeWebSocket.instances[1];
    ws2.emitOpen();
    ws2.emitEnvelope({
      v: 1,
      id: "h-reboot-w2",
      type: "conn.welcome",
      ref: null,
      seq: null,
      data: {
        hostVersion: "0.1.0",
        currentSeq: 22,
        capabilities: ["pi"],
        activeRuns: [],
      },
      error: null,
    });

    expect(threadEl.querySelector('[data-role="hist-reloading"]')?.textContent).toBe(
      t("en", "hist.reloading"),
    );
    expect(document.querySelector('[data-role="reloading-notice"]')?.textContent).toBe(
      t("en", "conn.reloading"),
    );
  });

  it("接続画面の言語切替でも remoru.ui.lang に保存して UI と同期し、旧キー remoru.ui.language も後方互換で読める", async () => {
    mountIndexBody();
    // 旧キー remoru.ui.language が残っていた場合の後方互換
    localStorage.setItem(UI_STORAGE_KEY, JSON.stringify({ language: "en" }));

    const first = await import("../src/main");
    expect(document.documentElement.lang).toBe("en");
    expect(document.querySelector('[data-role="connect-title"]')?.textContent).toBe(
      t("en", "conn.title"),
    );
    expect(document.getElementById("thread")?.querySelector(".empty h1")?.textContent).toBe(
      t("en", "chat.empty"),
    );
    expect(document.getElementById("settingsTitle")?.textContent).toBe(t("en", "settings.title"));

    // 接続画面の言語ボタンで日本語へ切替 -> remoru.ui.lang に保存され UI も同期する
    document.querySelector<HTMLButtonElement>('.connect-lang-btn[data-lang="ja"]')!.click();
    const saved = JSON.parse(localStorage.getItem(UI_STORAGE_KEY) ?? "{}") as Record<
      string,
      unknown
    >;
    expect(saved.lang).toBe("ja");
    expect(saved.language).toBeUndefined();
    expect(document.getElementById("settingsTitle")?.textContent).toBe(t("ja", "settings.title"));
    expect(document.getElementById("thread")?.querySelector(".empty h1")?.textContent).toBe(
      t("ja", "chat.empty"),
    );

    first.historyView?.dispose();
    first.connectView.dispose();
    first.ui.destroy();
  });
});
