import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import indexHtml from "../index.html?raw";
import {
  isAiSigninBeginResponse,
  isAiSigninStatusResponse,
  mountAiSignin,
  type AiSigninClient,
  type AiSigninController,
} from "../src/ai-signin";
import { BridgeError } from "../src/bridge";
import { t } from "../src/core";
import type {
  AiSigninBeginResponse,
  AiSigninStatusResponse,
  Envelope,
  HarnessStatus,
} from "../src/protocol.gen";
import { initUi, type UiController } from "../src/layout";

function loadBodyFromIndexHtml(): void {
  const match = indexHtml.match(/<body[^>]*>([\s\S]*?)<\/body>/i);
  const bodyHtml = (match ? match[1] : indexHtml).replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "");
  document.body.innerHTML = bodyHtml;
  document.body.className = "";
  document.documentElement.lang = "ja";
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeStatusEnvelope(statuses: HarnessStatus[], seq = 42): Envelope {
  return {
    v: 1,
    id: `h-status-${seq}`,
    type: "ai.signin.status",
    ref: null,
    seq,
    data: { statuses },
    error: null,
  };
}

describe("SCR-007 AI サインイン", () => {
  let controller: AiSigninController | null = null;
  let ui: UiController | null = null;

  beforeEach(() => {
    vi.useRealTimers();
    localStorage.clear();
    sessionStorage.clear();
    loadBodyFromIndexHtml();
    // 単体テストではパネルを可視状態にして開いた状態から検証する
    const paneExt = document.getElementById("pane-extensions");
    if (paneExt) paneExt.hidden = false;
  });

  afterEach(() => {
    controller?.dispose();
    controller = null;
    ui?.destroy();
    ui = null;
    vi.clearAllTimers();
    vi.useRealTimers();
    localStorage.clear();
    sessionStorage.clear();
    document.body.innerHTML = "";
  });

  describe("1. ハーネスごとのサインイン状態一覧と XSS 対策・i18n", () => {
    it("Pi はプロバイダごとに 1 行、ホストでログイン済みなら最初から「サインイン済み」と出す", () => {
      controller = mountAiSignin({ lang: "ja" });
      controller.handleStatus([
        { harness: "pi", provider: "anthropic", signedIn: true },
        { harness: "pi", provider: "opencode-go", signedIn: false },
        { harness: "opencode", provider: null, signedIn: false },
        { harness: "claude-code", provider: null, signedIn: true },
      ]);

      const rows = Array.from(document.querySelectorAll<HTMLElement>("#aiSigninList .ai-signin-row"));
      expect(rows).toHaveLength(4);

      expect(rows[0].dataset.harness).toBe("pi");
      expect(rows[0].dataset.provider).toBe("anthropic");
      expect(rows[0].dataset.signedIn).toBe("true");
      expect(rows[0].textContent).toContain("Pi");
      expect(rows[0].textContent).toContain("anthropic");
      expect(rows[0].querySelector('[data-role="ai-signin-status"]')?.textContent).toBe(
        t("ja", "aiSignin.signedIn"),
      );

      expect(rows[1].dataset.harness).toBe("pi");
      expect(rows[1].dataset.provider).toBe("opencode-go");
      expect(rows[1].dataset.signedIn).toBe("false");
      expect(rows[1].querySelector('[data-role="ai-signin-status"]')?.textContent).toBe(
        t("ja", "aiSignin.notSignedIn"),
      );

      expect(rows[2].dataset.harness).toBe("opencode");
      expect(rows[2].dataset.provider).toBeUndefined();
      expect(rows[2].textContent).toContain("OpenCode");
      expect(rows[2].querySelector('[data-role="ai-signin-status"]')?.textContent).toBe(
        t("ja", "aiSignin.notSignedIn"),
      );

      expect(rows[3].dataset.harness).toBe("claude-code");
      expect(rows[3].textContent).toContain("Claude Code");
      expect(rows[3].querySelector('[data-role="ai-signin-status"]')?.textContent).toBe(
        t("ja", "aiSignin.signedIn"),
      );

      // 英語へ切替すると全ラベルが i18n で切り替わる
      controller.setLang("en");
      expect(document.getElementById("aiSigninTitle")?.textContent).toBe(t("en", "aiSignin.title"));
      const rowsEn = Array.from(document.querySelectorAll<HTMLElement>("#aiSigninList .ai-signin-row"));
      expect(rowsEn[0].querySelector('[data-role="ai-signin-status"]')?.textContent).toBe(
        t("en", "aiSignin.signedIn"),
      );
      expect(rowsEn[1].querySelector('[data-role="ai-signin-status"]')?.textContent).toBe(
        t("en", "aiSignin.notSignedIn"),
      );
    });

    it("プロバイダ名・URL・デバイスコードに含まれる HTML 文字列を textContent として描く", async () => {
      const xssProvider = '<img src=x onerror="alert(1)">';
      const xssCode = "<script>evil()</script>";
      const beginSignin = vi.fn<NonNullable<AiSigninClient["beginSignin"]>>().mockResolvedValue({
        authUrl: "https://auth.example.com/login?q=<b>bold</b>",
        userCode: xssCode,
        expiresIn: 300,
      });

      controller = mountAiSignin({ client: { beginSignin } });
      controller.onOpen();
      controller.handleStatus([{ harness: "pi", provider: xssProvider, signedIn: false }]);

      const row = document.querySelector<HTMLElement>("#aiSigninList .ai-signin-row")!;
      expect(row.querySelector("img")).toBeNull();
      expect(row.textContent).toContain(xssProvider);

      row.querySelector<HTMLButtonElement>("[data-select-harness]")!.click();
      document.getElementById("aiSigninBeginBtn")!.click();
      await Promise.resolve();
      await Promise.resolve();

      const section = document.getElementById("aiSigninSection")!;
      expect(section.querySelector("img")).toBeNull();
      expect(section.querySelector("script")).toBeNull();
      expect(section.querySelector("b")).toBeNull();
      expect(document.getElementById("aiSigninUrlText")?.textContent).toBe(
        "https://auth.example.com/login?q=<b>bold</b>",
      );
      expect(document.getElementById("aiSigninCodeText")?.textContent).toBe(xssCode);
    });
  });

  describe("2. 方法 1：ai.signin.begin と ai.signin.status（★ イベント）", () => {
    it("URL 発行・ブラウザで開くリンク・コピー・デバイスコード表示・status イベントでの自動完了が動く", async () => {
      const beginSignin = vi.fn<NonNullable<AiSigninClient["beginSignin"]>>().mockResolvedValue({
        authUrl: "https://example.com/oauth/device",
        userCode: "ABCD-EFGH",
        expiresIn: 600,
      });
      const copyText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);

      controller = mountAiSignin({
        client: { beginSignin },
        copyText,
      });
      controller.onOpen();
      controller.handleStatus([
        { harness: "pi", provider: "anthropic", signedIn: false },
        { harness: "claude-code", provider: null, signedIn: false },
      ]);

      // Pi (anthropic) を選択して URL を発行
      const selectBtn = document.querySelector<HTMLButtonElement>(
        '[data-select-harness="pi"][data-select-provider="anthropic"]',
      )!;
      selectBtn.click();

      const beginBtn = document.getElementById("aiSigninBeginBtn") as HTMLButtonElement;
      beginBtn.click();
      await Promise.resolve();
      await Promise.resolve();

      expect(beginSignin).toHaveBeenCalledWith({ harness: "pi", provider: "anthropic" });

      const flowEl = document.getElementById("aiSigninFlow")!;
      expect(flowEl.hidden).toBe(false);
      expect(document.getElementById("aiSigninUrlText")?.textContent).toBe(
        "https://example.com/oauth/device",
      );

      const openLink = document.getElementById("aiSigninOpenUrl") as HTMLAnchorElement;
      expect(openLink.href).toBe("https://example.com/oauth/device");
      expect(openLink.target).toBe("_blank");
      expect(openLink.rel).toContain("noopener");
      expect(openLink.rel).toContain("noreferrer");

      const codeWrap = document.getElementById("aiSigninCodeWrap")!;
      expect(codeWrap.hidden).toBe(false);
      expect(document.getElementById("aiSigninCodeText")?.textContent).toBe("ABCD-EFGH");

      // URL とコードをコピー
      document.getElementById("aiSigninCopyUrl")!.click();
      await Promise.resolve();
      expect(copyText).toHaveBeenCalledWith("https://example.com/oauth/device");
      expect(document.getElementById("aiSigninCopyUrl")?.textContent).toBe(t("ja", "chat.copied"));

      document.getElementById("aiSigninCopyCode")!.click();
      await Promise.resolve();
      expect(copyText).toHaveBeenCalledWith("ABCD-EFGH");
      expect(document.getElementById("aiSigninCopyCode")?.textContent).toBe(t("ja", "chat.copied"));

      // ai.signin.status（★ イベント）を受信すると自動でサインイン済みに切り替わる
      controller.handleEnvelope(
        makeStatusEnvelope([
          { harness: "pi", provider: "anthropic", signedIn: true },
          { harness: "claude-code", provider: null, signedIn: false },
        ]),
      );

      const updatedRow = document.querySelector<HTMLElement>(
        '.ai-signin-row[data-harness="pi"][data-provider="anthropic"]',
      )!;
      expect(updatedRow.dataset.signedIn).toBe("true");
      expect(updatedRow.querySelector('[data-role="ai-signin-status"]')?.textContent).toBe(
        t("ja", "aiSignin.signedIn"),
      );
      expect(flowEl.hidden).toBe(true);
      expect(document.getElementById("aiSigninSuccess")?.hidden).toBe(false);
      expect(document.getElementById("aiSigninSuccess")?.textContent).toBe(
        t("ja", "aiSignin.completed"),
      );
    });

    it("デバイスコード方式でない（userCode が null）ときはコード欄を隠す", async () => {
      const beginSignin = vi.fn<NonNullable<AiSigninClient["beginSignin"]>>().mockResolvedValue({
        authUrl: "https://example.com/oauth/authorize",
        userCode: null,
        expiresIn: 300,
      });

      controller = mountAiSignin({ client: { beginSignin } });
      controller.onOpen();
      controller.handleStatus([{ harness: "opencode", provider: null, signedIn: false }]);
      controller.selectTarget("opencode", null);

      document.getElementById("aiSigninBeginBtn")!.click();
      await Promise.resolve();
      await Promise.resolve();

      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(false);
      expect(document.getElementById("aiSigninCodeWrap")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninCodeText")?.textContent).toBe("");
    });

    it("平文 HTTP ではコピーボタンを無効にし、不正なスキームの URL は拒否する", async () => {
      const copyText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);
      const beginSignin = vi
        .fn<NonNullable<AiSigninClient["beginSignin"]>>()
        .mockResolvedValueOnce({
          authUrl: "javascript:alert(1)",
          userCode: null,
          expiresIn: 300,
        })
        .mockResolvedValueOnce({
          authUrl: "https://example.com/auth",
          userCode: "CODE-1234",
          expiresIn: 300,
        });

      controller = mountAiSignin({
        client: { beginSignin },
        isPlainHttp: true,
        copyText,
      });
      controller.onOpen();
      controller.handleStatus([{ harness: "claude-code", provider: null, signedIn: false }]);
      controller.selectTarget("claude-code", null);

      // 不正なスキームは拒否され href に流れない
      document.getElementById("aiSigninBeginBtn")!.click();
      await Promise.resolve();
      await Promise.resolve();

      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninOpenUrl")?.getAttribute("href")).toBeNull();
      expect(document.getElementById("aiSigninError")?.textContent).toBe(
        t("ja", "aiSignin.invalidUrl"),
      );

      // 正常 URL を再発行すると平文 HTTP 時はコピーボタンが無効化される
      document.getElementById("aiSigninBeginBtn")!.click();
      await Promise.resolve();
      await Promise.resolve();

      const copyUrlBtn = document.getElementById("aiSigninCopyUrl") as HTMLButtonElement;
      const copyCodeBtn = document.getElementById("aiSigninCopyCode") as HTMLButtonElement;
      expect(copyUrlBtn.disabled).toBe(true);
      expect(copyCodeBtn.disabled).toBe(true);
      expect(copyUrlBtn.title).toBe(t("ja", "conn.httpWarning"));

      copyUrlBtn.click();
      copyCodeBtn.click();
      expect(copyText).not.toHaveBeenCalled();
    });

    it("すでにサインイン済みで ai.signin.begin が statuses[] を返したときは URL フローへ進まず完了表示と状態更新を行う", async () => {
      vi.useFakeTimers();
      const onStatusChange = vi.fn();
      const beginSignin = vi.fn<NonNullable<AiSigninClient["beginSignin"]>>().mockResolvedValue({
        statuses: [
          { harness: "claude-code", provider: null, signedIn: true },
          { harness: "opencode", provider: null, signedIn: true },
        ],
      });

      controller = mountAiSignin({
        client: { beginSignin },
        onStatusChange,
      });
      controller.onOpen();
      controller.handleStatus([
        { harness: "claude-code", provider: null, signedIn: true },
        { harness: "opencode", provider: null, signedIn: false },
      ]);

      // ログイン済みハーネスの「再サインイン」から認証開始を押す
      const reSignInBtn = document.querySelector<HTMLButtonElement>(
        '[data-select-harness="claude-code"]',
      )!;
      expect(reSignInBtn.textContent).toBe(t("ja", "aiSignin.reSignIn"));
      reSignInBtn.click();

      const beginBtn = document.getElementById("aiSigninBeginBtn") as HTMLButtonElement;
      beginBtn.click();
      await Promise.resolve();
      await Promise.resolve();

      expect(beginSignin).toHaveBeenCalledWith({ harness: "claude-code", provider: null });
      expect(beginBtn.disabled).toBe(false);

      // URL 発行フローには進まず、エラーも出ず、完了メッセージが出る
      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninUrlText")?.textContent).toBe("");
      expect(document.getElementById("aiSigninOpenUrl")?.getAttribute("href")).toBeNull();
      expect(document.getElementById("aiSigninError")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninSuccess")?.hidden).toBe(false);
      expect(document.getElementById("aiSigninSuccess")?.textContent).toBe(
        t("ja", "aiSignin.completed"),
      );

      // statuses[] が反映されていること
      const opencodeRow = document.querySelector<HTMLElement>(
        '.ai-signin-row[data-harness="opencode"]',
      )!;
      expect(opencodeRow.dataset.signedIn).toBe("true");
      expect(onStatusChange).toHaveBeenLastCalledWith([
        { harness: "claude-code", provider: null, signedIn: true },
        { harness: "opencode", provider: null, signedIn: true },
      ]);

      // 有効期限タイマーも動いていないこと
      vi.advanceTimersByTime(60_000);
      expect(document.getElementById("aiSigninExpired")?.hidden).toBe(true);
    });

    it("判別関数 isAiSigninBeginResponse / isAiSigninStatusResponse が応答形式を区別できる", () => {
      const beginRes: AiSigninBeginResponse = {
        authUrl: "https://example.com/auth",
        userCode: "ABCD-1234",
        expiresIn: 300,
      };
      const statusRes: AiSigninStatusResponse = {
        statuses: [{ harness: "pi", provider: "anthropic", signedIn: true }],
      };

      expect(isAiSigninBeginResponse(beginRes)).toBe(true);
      expect(isAiSigninStatusResponse(beginRes)).toBe(false);

      expect(isAiSigninStatusResponse(statusRes)).toBe(true);
      expect(isAiSigninBeginResponse(statusRes)).toBe(false);

      expect(isAiSigninBeginResponse({ authUrl: "https://example.com/auth", userCode: null, expiresIn: Number.NaN })).toBe(false);
      expect(isAiSigninBeginResponse(null)).toBe(false);
    });
  });

  describe("3. 方法 2：API キー / トークン登録と機密保持", () => {
    it("ai.signin.token 送信直後に入力値を消し、localStorage / sessionStorage / DOM に残さない", async () => {
      const pending = deferred<AiSigninStatusResponse>();
      const submitToken = vi
        .fn<NonNullable<AiSigninClient["submitToken"]>>()
        .mockReturnValue(pending.promise);

      controller = mountAiSignin({ client: { submitToken } });
      controller.onOpen();
      controller.handleStatus([{ harness: "pi", provider: "opencode-go", signedIn: false }]);
      controller.selectTarget("pi", "opencode-go");

      const input = document.getElementById("aiSigninTokenInput") as HTMLInputElement;
      const form = document.getElementById("aiSigninTokenForm") as HTMLFormElement;
      const sampleInput = "remoru-sample-input-value";
      input.value = sampleInput;

      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));

      // 送信した瞬間に DOM の入力値から消えていること
      expect(input.value).toBe("");
      expect(submitToken).toHaveBeenCalledTimes(1);
      expect(submitToken.mock.calls[0][0].harness).toBe("pi");
      expect(submitToken.mock.calls[0][0].provider).toBe("opencode-go");
      expect(submitToken.mock.calls[0][0].token.length).toBe(sampleInput.length);

      // ストレージと DOM に一切残っていないこと
      expect(localStorage.length).toBe(0);
      expect(sessionStorage.length).toBe(0);
      expect(document.body.innerHTML.includes(sampleInput)).toBe(false);
      expect(document.body.textContent?.includes(sampleInput)).toBe(false);

      // 応答を受け取るとサインイン済みに切り替わる
      pending.resolve({
        statuses: [{ harness: "pi", provider: "opencode-go", signedIn: true }],
      });
      await Promise.resolve();
      await Promise.resolve();

      const row = document.querySelector<HTMLElement>(
        '.ai-signin-row[data-harness="pi"][data-provider="opencode-go"]',
      )!;
      expect(row.dataset.signedIn).toBe("true");
      expect(document.getElementById("aiSigninSuccess")?.hidden).toBe(false);
      expect(input.value).toBe("");
      expect(localStorage.length).toBe(0);
      expect(sessionStorage.length).toBe(0);
    });

    it("空送信はバリデーションエラーを出し、モーダルを閉じると未送信の入力も消す", () => {
      const submitToken = vi.fn<NonNullable<AiSigninClient["submitToken"]>>();
      controller = mountAiSignin({ client: { submitToken } });
      controller.onOpen();
      controller.handleStatus([{ harness: "opencode", provider: null, signedIn: false }]);
      controller.selectTarget("opencode", null);

      const input = document.getElementById("aiSigninTokenInput") as HTMLInputElement;
      const form = document.getElementById("aiSigninTokenForm") as HTMLFormElement;

      input.value = "   ";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      expect(submitToken).not.toHaveBeenCalled();
      expect(input.value).toBe("");
      expect(document.getElementById("aiSigninError")?.textContent).toBe(
        t("ja", "aiSignin.tokenEmpty"),
      );

      // 未送信の入力がある状態でモーダルを閉じると値が消去される
      input.value = "unsent-value";
      controller.onClose();
      expect(input.value).toBe("");
    });
  });

  describe("4. 有効期限切れ（expiresIn）とやり直し", () => {
    it("expiresIn 秒後に期限切れ案内を出し、やり直しボタンで再度 begin できる", async () => {
      vi.useFakeTimers();
      const beginSignin = vi
        .fn<NonNullable<AiSigninClient["beginSignin"]>>()
        .mockResolvedValueOnce({
          authUrl: "https://example.com/auth-1",
          userCode: "FIRST-CODE",
          expiresIn: 10,
        })
        .mockResolvedValueOnce({
          authUrl: "https://example.com/auth-2",
          userCode: "SECOND-CODE",
          expiresIn: 60,
        });

      controller = mountAiSignin({ client: { beginSignin } });
      controller.onOpen();
      controller.handleStatus([{ harness: "claude-code", provider: null, signedIn: false }]);
      controller.selectTarget("claude-code", null);

      document.getElementById("aiSigninBeginBtn")!.click();
      await Promise.resolve();
      await Promise.resolve();

      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(false);
      expect(document.getElementById("aiSigninExpired")?.hidden).toBe(true);

      // 期限切れ前（9 秒）はまだ待機中
      vi.advanceTimersByTime(9_000);
      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(false);
      expect(document.getElementById("aiSigninExpired")?.hidden).toBe(true);

      // 10 秒経過で期限切れになる
      vi.advanceTimersByTime(1_000);
      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninUrlText")?.textContent).toBe("");
      expect(document.getElementById("aiSigninCodeText")?.textContent).toBe("");
      expect(document.getElementById("aiSigninExpired")?.hidden).toBe(false);
      expect(document.getElementById("aiSigninExpired")?.textContent).toBe(
        t("ja", "aiSignin.expired"),
      );

      const retryBtn = document.getElementById("aiSigninRetryBtn") as HTMLButtonElement;
      expect(retryBtn.hidden).toBe(false);

      // やり直しボタンで再度 begin
      retryBtn.click();
      await Promise.resolve();
      await Promise.resolve();

      expect(beginSignin).toHaveBeenCalledTimes(2);
      expect(document.getElementById("aiSigninExpired")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(false);
      expect(document.getElementById("aiSigninUrlText")?.textContent).toBe(
        "https://example.com/auth-2",
      );
      expect(document.getElementById("aiSigninCodeText")?.textContent).toBe("SECOND-CODE");
    });

    it("期限切れ前に ai.signin.status でサインイン済みになればタイマーが取り消される", async () => {
      vi.useFakeTimers();
      const beginSignin = vi.fn<NonNullable<AiSigninClient["beginSignin"]>>().mockResolvedValue({
        authUrl: "https://example.com/auth-ok",
        userCode: null,
        expiresIn: 10,
      });

      controller = mountAiSignin({ client: { beginSignin } });
      controller.onOpen();
      controller.handleStatus([{ harness: "opencode", provider: null, signedIn: false }]);
      controller.selectTarget("opencode", null);

      document.getElementById("aiSigninBeginBtn")!.click();
      await Promise.resolve();
      await Promise.resolve();

      // 期限切れ前にサインイン完了イベント
      controller.handleStatus([{ harness: "opencode", provider: null, signedIn: true }]);
      expect(document.getElementById("aiSigninSuccess")?.hidden).toBe(false);

      // 10 秒以上進めても期限切れ表示にならない
      vi.advanceTimersByTime(15_000);
      expect(document.getElementById("aiSigninExpired")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninSuccess")?.hidden).toBe(false);
    });
  });

  describe("5. エラー処理（ホストのエラー文をそのまま表示しない）", () => {
    it("BridgeError / 一般エラーを i18n の固定文言で表示し、生の message を DOM や title に出さない", async () => {
      const rawHostDetail = "SECRET_HOST_STACK_TRACE_INTERNAL_DETAIL";
      const beginSignin = vi
        .fn<NonNullable<AiSigninClient["beginSignin"]>>()
        .mockRejectedValueOnce(
          new BridgeError({
            code: "HARNESS_UNAVAILABLE",
            message: rawHostDetail,
            details: null,
          }),
        )
        .mockRejectedValueOnce(new Error("raw-network-failure-message"));

      const submitToken = vi.fn<NonNullable<AiSigninClient["submitToken"]>>().mockRejectedValue(
        new BridgeError({
          code: "INVALID_PARAM",
          message: "raw-invalid-token-reason",
          details: null,
        }),
      );

      controller = mountAiSignin({ client: { beginSignin, submitToken } });
      controller.onOpen();
      controller.handleStatus([{ harness: "pi", provider: "anthropic", signedIn: false }]);
      controller.selectTarget("pi", "anthropic");

      const errorEl = document.getElementById("aiSigninError")!;

      // begin: HARNESS_UNAVAILABLE
      document.getElementById("aiSigninBeginBtn")!.click();
      await Promise.resolve();
      await Promise.resolve();

      expect(errorEl.hidden).toBe(false);
      expect(errorEl.textContent).toBe(t("ja", "error.harnessUnavailable"));
      expect(errorEl.getAttribute("title")).toBeNull();
      expect(document.body.textContent).not.toContain(rawHostDetail);

      // 未サインインのまま
      const row = document.querySelector<HTMLElement>(
        '.ai-signin-row[data-harness="pi"][data-provider="anthropic"]',
      )!;
      expect(row.dataset.signedIn).toBe("false");

      // begin: 汎用 Error
      document.getElementById("aiSigninBeginBtn")!.click();
      await Promise.resolve();
      await Promise.resolve();

      expect(errorEl.textContent).toBe(t("ja", "error.unknown"));
      expect(errorEl.getAttribute("title")).toBeNull();
      expect(document.body.textContent).not.toContain("raw-network-failure-message");

      // token: INVALID_PARAM
      const input = document.getElementById("aiSigninTokenInput") as HTMLInputElement;
      const form = document.getElementById("aiSigninTokenForm") as HTMLFormElement;
      input.value = "placeholder-credential";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      await Promise.resolve();
      await Promise.resolve();

      expect(errorEl.textContent).toBe(t("ja", "error.invalidParam"));
      expect(errorEl.getAttribute("title")).toBeNull();
      expect(document.body.textContent).not.toContain("raw-invalid-token-reason");
      expect(row.dataset.signedIn).toBe("false");
    });
  });

  describe("6. 古い応答の無視（世代管理）", () => {
    it("モーダルを閉じた後に届いた ai.signin.begin の古い応答を画面に反映しない", async () => {
      vi.useFakeTimers();
      const pending = deferred<AiSigninBeginResponse>();
      const beginSignin = vi
        .fn<NonNullable<AiSigninClient["beginSignin"]>>()
        .mockReturnValue(pending.promise);

      controller = mountAiSignin({ client: { beginSignin } });
      controller.onOpen();
      controller.handleStatus([{ harness: "claude-code", provider: null, signedIn: false }]);
      controller.selectTarget("claude-code", null);

      document.getElementById("aiSigninBeginBtn")!.click();
      controller.onClose();

      pending.resolve({
        authUrl: "https://example.com/stale-closed",
        userCode: "STALE-1",
        expiresIn: 5,
      });
      await Promise.resolve();
      await Promise.resolve();

      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninUrlText")?.textContent).toBe("");
      expect(document.getElementById("aiSigninCodeText")?.textContent).toBe("");

      // タイマーも動いていないこと
      vi.advanceTimersByTime(10_000);
      expect(document.getElementById("aiSigninExpired")?.hidden).toBe(true);
    });

    it("別のハーネスへ切り替えた後に届いた ai.signin.begin の古い応答を無視する", async () => {
      const firstReq = deferred<AiSigninBeginResponse>();
      const secondReq = deferred<AiSigninBeginResponse>();
      const beginSignin = vi
        .fn<NonNullable<AiSigninClient["beginSignin"]>>()
        .mockReturnValueOnce(firstReq.promise)
        .mockReturnValueOnce(secondReq.promise);

      controller = mountAiSignin({ client: { beginSignin } });
      controller.onOpen();
      controller.handleStatus([
        { harness: "pi", provider: "anthropic", signedIn: false },
        { harness: "opencode", provider: null, signedIn: false },
      ]);

      // Pi で begin 開始
      controller.selectTarget("pi", "anthropic");
      document.getElementById("aiSigninBeginBtn")!.click();

      // 応答前に OpenCode へ切替
      controller.selectTarget("opencode", null);

      // 古い Pi の応答が後から届く → 無視される
      firstReq.resolve({
        authUrl: "https://example.com/stale-pi",
        userCode: "STALE-PI",
        expiresIn: 60,
      });
      await Promise.resolve();
      await Promise.resolve();

      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninUrlText")?.textContent).toBe("");

      // OpenCode の新しい begin は正常に反映される
      document.getElementById("aiSigninBeginBtn")!.click();
      secondReq.resolve({
        authUrl: "https://example.com/fresh-opencode",
        userCode: null,
        expiresIn: 60,
      });
      await Promise.resolve();
      await Promise.resolve();

      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(false);
      expect(document.getElementById("aiSigninUrlText")?.textContent).toBe(
        "https://example.com/fresh-opencode",
      );
    });

    it("別ハーネス切替・閉鎖後に届いた ai.signin.begin の statuses[] 応答も無視する", async () => {
      const pending = deferred<AiSigninStatusResponse>();
      const beginSignin = vi
        .fn<NonNullable<AiSigninClient["beginSignin"]>>()
        .mockReturnValue(pending.promise);

      controller = mountAiSignin({ client: { beginSignin } });
      controller.onOpen();
      controller.handleStatus([
        { harness: "claude-code", provider: null, signedIn: true },
        { harness: "opencode", provider: null, signedIn: false },
      ]);

      controller.selectTarget("claude-code", null);
      document.getElementById("aiSigninBeginBtn")!.click();

      // 応答前に別ハーネスへ切替
      controller.selectTarget("opencode", null);

      pending.resolve({
        statuses: [
          { harness: "claude-code", provider: null, signedIn: true },
          { harness: "opencode", provider: null, signedIn: true },
        ],
      });
      await Promise.resolve();
      await Promise.resolve();

      expect(document.getElementById("aiSigninSuccess")?.hidden).toBe(true);
      const opencodeRow = document.querySelector<HTMLElement>(
        '.ai-signin-row[data-harness="opencode"]',
      )!;
      expect(opencodeRow.dataset.signedIn).toBe("false");
    });

    it("別のハーネスへ切替・閉じた後に届いた ai.signin.token の古い応答やエラーを無視する", async () => {
      const pending = deferred<AiSigninStatusResponse>();
      const submitToken = vi
        .fn<NonNullable<AiSigninClient["submitToken"]>>()
        .mockReturnValue(pending.promise);

      controller = mountAiSignin({ client: { submitToken } });
      controller.onOpen();
      controller.handleStatus([
        { harness: "pi", provider: "anthropic", signedIn: false },
        { harness: "claude-code", provider: null, signedIn: false },
      ]);

      controller.selectTarget("pi", "anthropic");
      const input = document.getElementById("aiSigninTokenInput") as HTMLInputElement;
      const form = document.getElementById("aiSigninTokenForm") as HTMLFormElement;
      input.value = "placeholder-token";
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));

      // 別のハーネスへ切替
      controller.selectTarget("claude-code", null);

      // 古いエラー応答が届いても表示されない
      pending.reject(
        new BridgeError({
          code: "INTERNAL",
          message: "stale error",
          details: null,
        }),
      );
      await Promise.resolve();
      await Promise.resolve();

      expect(document.getElementById("aiSigninError")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninError")?.textContent).toBe("");
    });

    it("モーダルを閉じた後に届いた getStatus の古い応答を無視する", async () => {
      const pendingStatus = deferred<AiSigninStatusResponse>();
      const getStatus = vi
        .fn<NonNullable<AiSigninClient["getStatus"]>>()
        .mockReturnValue(pendingStatus.promise);

      controller = mountAiSignin({ client: { getStatus } });
      controller.onOpen();
      expect(getStatus).toHaveBeenCalledTimes(1);

      controller.onClose();
      pendingStatus.resolve({
        statuses: [{ harness: "opencode", provider: null, signedIn: true }],
      });
      await Promise.resolve();
      await Promise.resolve();

      expect(controller.getStatuses()).toHaveLength(0);
    });

    it("expiresIn が 0 以下のときは即座に期限切れ案内を出しやり直せる", async () => {
      const beginSignin = vi
        .fn<NonNullable<AiSigninClient["beginSignin"]>>()
        .mockResolvedValueOnce({
          authUrl: "https://example.com/already-expired",
          userCode: null,
          expiresIn: 0,
        })
        .mockResolvedValueOnce({
          authUrl: "https://example.com/fresh",
          userCode: null,
          expiresIn: 120,
        });

      controller = mountAiSignin({ client: { beginSignin } });
      controller.onOpen();
      controller.handleStatus([{ harness: "claude-code", provider: null, signedIn: false }]);
      controller.selectTarget("claude-code", null);

      document.getElementById("aiSigninBeginBtn")!.click();
      await Promise.resolve();
      await Promise.resolve();

      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(true);
      expect(document.getElementById("aiSigninExpired")?.hidden).toBe(false);
      expect(document.getElementById("aiSigninRetryBtn")?.hidden).toBe(false);

      document.getElementById("aiSigninRetryBtn")!.click();
      await Promise.resolve();
      await Promise.resolve();

      expect(document.getElementById("aiSigninFlow")?.hidden).toBe(false);
      expect(document.getElementById("aiSigninUrlText")?.textContent).toBe(
        "https://example.com/fresh",
      );
    });
  });

  describe("7. SCR-014 設定モーダルとの連携", () => {
    it("設定モーダルから SCR-007 を開閉でき、閉鎖で進行中の応答が無効化されフォーカスが戻る", async () => {
      loadBodyFromIndexHtml();
      const pending = deferred<AiSigninBeginResponse>();
      const beginSignin = vi
        .fn<NonNullable<AiSigninClient["beginSignin"]>>()
        .mockReturnValue(pending.promise);

      let signinRef: AiSigninController | null = null;
      ui = initUi({
        onAiSigninOpen: () => signinRef?.onOpen(),
        onAiSigninClose: () => signinRef?.onClose(),
      });
      controller = mountAiSignin({
        lang: ui.getSettings().lang,
        client: { beginSignin },
      });
      signinRef = controller;
      controller.handleStatus([{ harness: "claude-code", provider: null, signedIn: false }]);

      const opener = document.getElementById("openSettings") as HTMLButtonElement;
      opener.focus();

      // 一般タブで開いたとき、隠れているトークン入力欄へフォーカスを奪われない
      ui.openSettingsModal(opener);
      expect(document.activeElement).not.toBe(document.getElementById("aiSigninTokenInput"));

      // 一般タブの入口ボタンから SCR-007 タブを開ける
      document.getElementById("openAiSigninBtn")!.click();
      expect(document.getElementById("pane-extensions")?.hidden).toBe(false);

      // 発行途中で ESC によりモーダルを閉じる
      controller.selectTarget("claude-code", null);
      document.getElementById("aiSigninBeginBtn")!.click();
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));

      expect(document.getElementById("settings")?.classList.contains("open")).toBe(false);
      expect(document.activeElement).toBe(opener);

      // 閉じた後に届いた応答は反映されない
      pending.resolve({
        authUrl: "https://example.com/late-after-esc",
        userCode: "LATE",
        expiresIn: 60,
      });
      await Promise.resolve();
      await Promise.resolve();
      expect(document.getElementById("aiSigninUrlText")?.textContent).toBe("");

      // openAiSigninModal() で直接 SCR-007 を開ける
      ui.openAiSigninModal(opener);
      expect(document.getElementById("settings")?.classList.contains("open")).toBe(true);
      expect(document.getElementById("pane-extensions")?.hidden).toBe(false);
    });
  });
});
