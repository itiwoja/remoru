import { afterEach, beforeEach, describe, expect, it, type Mock, vi } from "vitest";
import indexHtml from "../index.html?raw";
import type { AiLoginStart, AiLoginStep, AiLoginStepEvent, AiProvider, AiProviderSave, AiProvidersResponse } from "../src/protocol.gen";
import { t } from "../src/core";
import { initUi, type UiClient, type UiController } from "../src/layout";
import { parseModels } from "../src/layout/provider-pane";

function loadBody(): void {
  const match = indexHtml.match(/<body[^>]*>([\s\S]*?)<\/body>/i);
  document.body.innerHTML = (match ? match[1] : indexHtml).replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "");
  document.documentElement.lang = "ja";
}

async function flush(): Promise<void> {
  for (let i = 0; i < 5; i++) await Promise.resolve();
}

const anthropic: AiProvider = {
  id: "anthropic",
  name: "Anthropic",
  custom: false,
  keyStatus: "none",
  baseUrl: null,
  api: null,
  models: [],
  apiKey: true,
  loginLabel: null,
};
const codex: AiProvider = {
  ...anthropic,
  id: "openai-codex",
  name: "OpenAI Codex",
  keyStatus: "oauth",
  apiKey: false,
  loginLabel: "OpenAI (ChatGPT Plus/Pro)",
};
const ollama: AiProvider = {
  id: "ollama",
  name: "<b>Ollama</b>",
  custom: true,
  keyStatus: "api_key",
  baseUrl: "http://localhost:11434/v1",
  api: "openai-completions",
  models: ["qwen", "llama"],
  apiKey: false,
  loginLabel: null,
};

function response(providers: AiProvider[]): AiProvidersResponse {
  return { providers, customApis: ["openai-completions", "anthropic-messages"] };
}

function row(id: string): HTMLElement {
  return document.querySelector<HTMLElement>(`.provider-row[data-provider="${id}"]`)!;
}

describe("SCR-016 プロバイダー（設定のタブ）", () => {
  let ui: UiController | null = null;

  beforeEach(() => {
    localStorage.clear();
    loadBody();
  });

  afterEach(() => {
    ui?.destroy();
    ui = null;
    document.body.innerHTML = "";
  });

  function open(client: UiClient, extra: Partial<Parameters<typeof initUi>[0]> = {}) {
    ui = initUi({ client, getHarnesses: () => ["pi"], ...extra });
    ui.setConnected(true);
    ui.openSettingsModal(null, "providers");
  }

  it("一覧を状態つきで出し、ホストの文字列は HTML として解釈しない", async () => {
    const listProviders = vi.fn().mockResolvedValue(response([anthropic, codex, ollama]));
    open({ listProviders });
    expect(document.getElementById("providerStatusText")!.textContent).toBe(t("ja", "provider.loading"));
    await flush();

    expect(listProviders).toHaveBeenCalledWith("pi");
    expect(document.getElementById("providerStatus")!.hidden).toBe(true);
    expect(row("anthropic").querySelector(".provider-badge")!.textContent).toBe(t("ja", "provider.statusNone"));
    expect(row("openai-codex").querySelector(".provider-badge")!.textContent).toBe(t("ja", "provider.statusOauth"));
    // ログインのものは消せて、ログインし直せる。API キーで登録できないものに登録ボタンは出さない
    expect(row("openai-codex").querySelector("[data-delete-provider]")).not.toBeNull();
    expect(row("openai-codex").querySelector("[data-register-provider]")).toBeNull();
    const relogin = row("openai-codex").querySelector<HTMLButtonElement>("[data-login-provider]")!;
    expect(relogin.textContent).toBe(t("ja", "provider.relogin"));
    expect(relogin.title).toBe("OpenAI (ChatGPT Plus/Pro)");
    expect(row("anthropic").querySelector("[data-login-provider]")).toBeNull();
    expect(row("anthropic").querySelector("[data-delete-provider]")).toBeNull();

    const custom = document.getElementById("providerCustomList")!;
    expect(custom.querySelector('[data-provider="ollama"] .provider-name')!.textContent).toBe("<b>Ollama</b>");
    expect(custom.querySelector("b")).toBeNull();
    expect(custom.querySelector('[data-provider="ollama"] .provider-meta')!.textContent).toContain(
      "http://localhost:11434/v1",
    );
    expect(document.getElementById("providerBuiltinList")!.querySelector('[data-provider="ollama"]')).toBeNull();
  });

  it("組み込みの API キーを登録すると一覧を差し替え、モデルを取り直させ、入力欄を閉じる", async () => {
    const listProviders = vi.fn().mockResolvedValue(response([anthropic]));
    const saveProvider = vi.fn().mockResolvedValue(response([{ ...anthropic, keyStatus: "api_key" }]));
    const onProvidersChanged = vi.fn();
    open({ listProviders, saveProvider }, { onProvidersChanged });
    await flush();

    row("anthropic").querySelector<HTMLButtonElement>("[data-register-provider]")!.click();
    const input = row("anthropic").querySelector<HTMLInputElement>('[data-role="provider-key-input"]')!;
    expect(input.type).toBe("password");
    expect(document.activeElement).toBe(input);

    // 空では送らない
    row("anthropic").querySelector("form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(saveProvider).not.toHaveBeenCalled();
    expect(row("anthropic").querySelector(".field-error")!.textContent).toBe(t("ja", "provider.apiKeyRequired"));

    const again = row("anthropic").querySelector<HTMLInputElement>('[data-role="provider-key-input"]')!;
    again.value = "  sk-ant-xyz  ";
    again.dispatchEvent(new Event("input"));
    row("anthropic").querySelector("form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    const req = saveProvider.mock.calls[0][0] as AiProviderSave;
    expect(req).toEqual({ harness: "pi", id: "anthropic", apiKey: "sk-ant-xyz", custom: null });
    expect(onProvidersChanged).toHaveBeenCalledTimes(1);
    expect(row("anthropic").querySelector('[data-role="provider-key-input"]')).toBeNull();
    expect(row("anthropic").querySelector(".provider-badge")!.textContent).toBe(t("ja", "provider.statusApiKey"));
    expect(row("anthropic").querySelector("[data-register-provider]")!.textContent).toBe(t("ja", "provider.change"));
    expect(document.getElementById("providerNotice")!.textContent).toBe(
      t("ja", "provider.saved").replace("{name}", "Anthropic"),
    );
    // キーは画面のどこにも残らない
    expect(document.body.innerHTML).not.toContain("sk-ant-xyz");
  });

  it("保存に失敗したら入力を残してエラーを出す", async () => {
    const listProviders = vi.fn().mockResolvedValue(response([anthropic]));
    const saveProvider = vi
      .fn()
      .mockRejectedValue({ error: { code: "INVALID_PARAM", message: "API キーに改行は使えません", details: null } });
    open({ listProviders, saveProvider });
    await flush();
    row("anthropic").querySelector<HTMLButtonElement>("[data-register-provider]")!.click();
    const input = row("anthropic").querySelector<HTMLInputElement>('[data-role="provider-key-input"]')!;
    input.value = "k";
    input.dispatchEvent(new Event("input"));
    row("anthropic").querySelector("form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    const err = row("anthropic").querySelector<HTMLElement>(".field-error")!;
    expect(err.textContent).toBe(t("ja", "error.invalidParam"));
    expect(err.title).toBe("API キーに改行は使えません");
    expect(row("anthropic").querySelector<HTMLInputElement>('[data-role="provider-key-input"]')!.value).toBe("k");
  });

  it("削除は 2 回押して確定する", async () => {
    const listProviders = vi.fn().mockResolvedValue(response([codex]));
    const deleteProvider = vi.fn().mockResolvedValue(response([]));
    open({ listProviders, deleteProvider });
    await flush();

    row("openai-codex").querySelector<HTMLButtonElement>("[data-delete-provider]")!.click();
    expect(deleteProvider).not.toHaveBeenCalled();
    const confirm = row("openai-codex").querySelector<HTMLButtonElement>("[data-delete-provider]")!;
    expect(confirm.textContent).toBe(t("ja", "provider.confirmDelete"));
    confirm.click();
    await flush();
    expect(deleteProvider).toHaveBeenCalledWith({ harness: "pi", id: "openai-codex" });
    expect(row("openai-codex")).toBeNull();
  });

  it("カスタムを追加する：入力を検査してから送る", async () => {
    const listProviders = vi.fn().mockResolvedValue(response([anthropic, ollama]));
    const saveProvider = vi.fn().mockResolvedValue(response([anthropic, ollama]));
    open({ listProviders, saveProvider });
    await flush();

    document.getElementById("providerAddBtn")!.click();
    const form = document.getElementById("providerCustomForm") as HTMLFormElement;
    expect(form.hidden).toBe(false);
    expect(document.activeElement).toBe(document.getElementById("providerIdInput"));
    const set = (id: string, v: string) => {
      (document.getElementById(id) as HTMLInputElement).value = v;
    };
    const submit = () => form.dispatchEvent(new Event("submit", { cancelable: true }));
    const error = () => document.getElementById("providerFormError")!;

    set("providerIdInput", "Bad ID");
    submit();
    expect(error().textContent).toBe(t("ja", "provider.idInvalid"));
    set("providerIdInput", "ollama");
    submit();
    expect(error().textContent).toBe(t("ja", "provider.idTaken"));
    set("providerIdInput", "lmstudio");
    set("providerUrlInput", "ftp://x");
    submit();
    expect(error().textContent).toBe(t("ja", "provider.baseUrlInvalid"));
    set("providerUrlInput", "http://localhost:1234/v1");
    submit();
    expect(error().textContent).toBe(t("ja", "provider.modelsRequired"));
    expect(saveProvider).not.toHaveBeenCalled();

    set("providerNameInput", "LM Studio");
    (document.getElementById("providerApiSelect") as HTMLSelectElement).value = "anthropic-messages";
    set("providerModelsInput", "a\n\nb, a");
    submit();
    await flush();
    expect(saveProvider).toHaveBeenCalledWith({
      harness: "pi",
      id: "lmstudio",
      apiKey: "",
      custom: { name: "LM Studio", baseUrl: "http://localhost:1234/v1", api: "anthropic-messages", models: ["a", "b"] },
    });
    expect(form.hidden).toBe(true);
  });

  it("カスタムを編集する：ID は変えられず、キーが空なら残す（null）", async () => {
    const listProviders = vi.fn().mockResolvedValue(response([ollama]));
    const saveProvider = vi.fn().mockResolvedValue(response([ollama]));
    open({ listProviders, saveProvider });
    await flush();

    document.querySelector<HTMLButtonElement>('[data-edit-provider="ollama"]')!.click();
    const idInput = document.getElementById("providerIdInput") as HTMLInputElement;
    expect(idInput.value).toBe("ollama");
    expect(idInput.disabled).toBe(true);
    expect((document.getElementById("providerModelsInput") as HTMLTextAreaElement).value).toBe("qwen\nllama");
    expect((document.getElementById("providerApiSelect") as HTMLSelectElement).value).toBe("openai-completions");
    expect((document.getElementById("providerCustomKeyInput") as HTMLInputElement).placeholder).toBe(
      t("ja", "provider.apiKeyKeep"),
    );
    document.getElementById("providerCustomForm")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect((saveProvider.mock.calls[0][0] as AiProviderSave).apiKey).toBeNull();
    expect((saveProvider.mock.calls[0][0] as AiProviderSave).id).toBe("ollama");
  });

  it("切断中は読み込まず案内を出し、つながったら読み込む。閉じると入力途中のキーを消す", async () => {
    const listProviders = vi.fn().mockResolvedValue(response([anthropic]));
    ui = initUi({ client: { listProviders }, getHarnesses: () => ["pi"] });
    ui.openSettingsModal(null, "providers");
    await flush();
    expect(listProviders).not.toHaveBeenCalled();
    expect(document.getElementById("providerStatusText")!.textContent).toBe(t("ja", "provider.offline"));

    ui.setConnected(true);
    await flush();
    expect(listProviders).toHaveBeenCalledTimes(1);

    row("anthropic").querySelector<HTMLButtonElement>("[data-register-provider]")!.click();
    const input = row("anthropic").querySelector<HTMLInputElement>('[data-role="provider-key-input"]')!;
    input.value = "half-typed";
    input.dispatchEvent(new Event("input"));
    ui.closeModal();
    ui.openSettingsModal(null, "providers");
    await flush();
    expect(row("anthropic").querySelector('[data-role="provider-key-input"]')).toBeNull();
  });

  it("読み込みに失敗したら再読み込みを出す", async () => {
    const listProviders = vi.fn().mockRejectedValueOnce(new Error("x")).mockResolvedValue(response([anthropic]));
    open({ listProviders });
    await flush();
    const retry = document.getElementById("providerRetryBtn") as HTMLButtonElement;
    expect(document.getElementById("providerStatusText")!.textContent).toBe(t("ja", "provider.loadFailed"));
    expect(retry.hidden).toBe(false);
    retry.click();
    await flush();
    expect(row("anthropic")).not.toBeNull();
    expect(document.getElementById("providerStatus")!.hidden).toBe(true);
  });

  it("ホストに複数のハーネスがあれば切り替えて、そのハーネスの一覧を読む（カスタムを持たないハーネスでは欄を隠す）", async () => {
    const claude: AiProvider = { ...anthropic, keyStatus: "oauth", apiKey: false, loginLabel: "Claude account" };
    const listProviders = vi.fn(async (h: string) =>
      h === "pi" ? response([anthropic, ollama]) : { providers: [claude], customApis: [] },
    );
    open({ listProviders }, { getHarnesses: () => ["pi", "claude-code", "antigravity"] });
    await flush();

    const group = document.getElementById("providerHarnessGroup")!;
    expect(group.hidden).toBe(false);
    const buttons = [...group.querySelectorAll<HTMLButtonElement>("[data-provider-harness]")];
    expect(buttons.map((b) => b.textContent)).toEqual(["Pi", "Claude Code", "Antigravity"]);
    expect(buttons[0].getAttribute("aria-pressed")).toBe("true");
    expect(document.getElementById("providerCustomGroup")!.hidden).toBe(false);

    buttons[1].click();
    await flush();
    expect(listProviders).toHaveBeenLastCalledWith("claude-code");
    expect(group.querySelector('[data-provider-harness="claude-code"]')!.getAttribute("aria-pressed")).toBe("true");
    expect(document.getElementById("providerCustomGroup")!.hidden).toBe(true);
    expect(document.getElementById("providerBuiltinDesc")!.textContent).toBe(t("ja", "provider.builtinDescClaudeCode"));
    expect(row("anthropic").querySelector("[data-login-provider]")!.textContent).toBe(t("ja", "provider.relogin"));
    expect(row("anthropic").querySelector("[data-delete-provider]")).not.toBeNull();
  });

  it("ハーネスが 1 つなら切り替えを出さない", async () => {
    open({ listProviders: vi.fn().mockResolvedValue(response([anthropic])) });
    await flush();
    expect(document.getElementById("providerHarnessGroup")!.hidden).toBe(true);
  });

  describe("アカウントでのログイン", () => {
    function loginClient(extra: { startLogin?: Mock<(req: AiLoginStart) => Promise<string>> } = {}) {
      let listener: ((ev: AiLoginStepEvent) => void) | null = null;
      const fresh = { ...codex, keyStatus: "none" as const };
      const client = {
        listProviders: vi.fn().mockResolvedValue(response([anthropic, fresh])),
        startLogin: extra.startLogin ?? vi.fn<(req: AiLoginStart) => Promise<string>>().mockResolvedValue("L1"),
        answerLogin: vi.fn().mockResolvedValue(undefined),
        cancelLogin: vi.fn().mockResolvedValue(undefined),
        onLoginStep: vi.fn((fn: (ev: AiLoginStepEvent) => void) => {
          listener = fn;
          return () => {
            listener = null;
          };
        }),
      };
      const step = (s: AiLoginStep, loginId = "L1") => listener?.({ loginId, step: s });
      return { client, step, hasListener: () => listener !== null };
    }

    it("方法を選び、デバイスコードを出し、終わったら一覧とモデルを取り直す", async () => {
      const { client, step } = loginClient();
      const onProvidersChanged = vi.fn();
      open(client, { onProvidersChanged });
      await flush();

      const btn = row("openai-codex").querySelector<HTMLButtonElement>("[data-login-provider]")!;
      expect(btn.textContent).toBe(t("ja", "provider.login"));
      btn.click();
      expect(row("openai-codex").querySelector(".provider-login")).not.toBeNull();
      expect(row("openai-codex").querySelector(".provider-login-progress")!.textContent).toBe(
        t("ja", "provider.loginStarting"),
      );
      await flush();
      expect(client.startLogin).toHaveBeenCalledWith({ harness: "pi", providerId: "openai-codex" });

      // 別のログインの進み具合は無視する
      step({ kind: "progress", message: "other" }, "L0");
      expect(row("openai-codex").textContent).not.toContain("other");

      step({
        kind: "prompt",
        promptId: "p1",
        input: "select",
        message: "<b>Select</b> method",
        placeholder: "",
        options: [
          { id: "browser", label: "Browser", description: "" },
          { id: "device_code", label: "Device code", description: "headless" },
        ],
      });
      const opts = row("openai-codex").querySelectorAll<HTMLButtonElement>("[data-login-option]");
      expect(opts).toHaveLength(2);
      expect(row("openai-codex").querySelector(".provider-login b")).toBeNull();
      expect(document.activeElement).toBe(opts[0]);
      opts[1].click();
      await flush();
      expect(client.answerLogin).toHaveBeenCalledWith({ loginId: "L1", promptId: "p1", value: "device_code" });
      expect(row("openai-codex").querySelector("[data-login-option]")).toBeNull();

      step({ kind: "device_code", url: "https://auth.example.com/device", code: "K7QX-3M9P" });
      expect(row("openai-codex").querySelector(".provider-login-code")!.textContent).toBe("K7QX-3M9P");
      const link = row("openai-codex").querySelector<HTMLAnchorElement>(".provider-login a")!;
      expect(link.href).toBe("https://auth.example.com/device");
      expect(link.target).toBe("_blank");
      expect(link.rel).toBe("noopener noreferrer");

      client.listProviders.mockResolvedValue(response([anthropic, codex]));
      step({ kind: "done", status: "completed", error: null });
      await flush();
      expect(row("openai-codex").querySelector(".provider-login")).toBeNull();
      expect(onProvidersChanged).toHaveBeenCalledTimes(1);
      expect(client.listProviders).toHaveBeenCalledTimes(2);
      expect(document.getElementById("providerNotice")!.textContent).toBe(
        t("ja", "provider.loggedIn").replace("{name}", "OpenAI Codex"),
      );
      expect(row("openai-codex").querySelector(".provider-badge")!.textContent).toBe(t("ja", "provider.statusOauth"));
    });

    it("貼り付けの入力は描き直しても下書きとフォーカスを残し、空では送らない", async () => {
      const { client, step } = loginClient();
      open(client);
      await flush();
      row("openai-codex").querySelector<HTMLButtonElement>("[data-login-provider]")!.click();
      await flush();
      step({ kind: "url", url: "https://auth.example.com/authorize?x=1", instructions: "Open it" });
      step({ kind: "prompt", promptId: "p2", input: "text", message: "Paste URL", placeholder: "http://localhost", options: [] });
      const input = () => row("openai-codex").querySelector<HTMLInputElement>('[data-role="login-prompt-input"]')!;
      expect(document.activeElement).toBe(input());
      const form = () => input().closest("form")!;
      form().dispatchEvent(new Event("submit", { cancelable: true }));
      await flush();
      expect(client.answerLogin).not.toHaveBeenCalled();

      input().value = "http://localhost:1455/auth/callback?code=abc";
      input().dispatchEvent(new Event("input"));
      step({ kind: "progress", message: "Waiting..." });
      expect(input().value).toBe("http://localhost:1455/auth/callback?code=abc");
      expect(document.activeElement).toBe(input());
      form().dispatchEvent(new Event("submit", { cancelable: true }));
      await flush();
      expect(client.answerLogin).toHaveBeenCalledWith({
        loginId: "L1",
        promptId: "p2",
        value: "http://localhost:1455/auth/callback?code=abc",
      });

      // ほかの方法で済んだら入力を閉じる
      step({ kind: "prompt", promptId: "p3", input: "secret", message: "Code", placeholder: "", options: [] });
      expect(input().type).toBe("password");
      step({ kind: "prompt_closed", promptId: "p3" });
      expect(row("openai-codex").querySelector('[data-role="login-prompt-input"]')).toBeNull();
    });

    it("失敗は理由を上に出し、キャンセルと設定を閉じるのはホストへ取り消しを送る", async () => {
      const { client, step } = loginClient();
      open(client);
      await flush();
      row("openai-codex").querySelector<HTMLButtonElement>("[data-login-provider]")!.click();
      await flush();
      step({ kind: "done", status: "failed", error: "device code expired" });
      expect(row("openai-codex").querySelector(".provider-login")).toBeNull();
      expect(document.getElementById("providerStatus")!.hidden).toBe(false);
      expect(document.getElementById("providerStatusText")!.textContent).toContain(t("ja", "provider.loginFailed"));

      row("openai-codex").querySelector<HTMLButtonElement>("[data-login-provider]")!.click();
      await flush();
      row("openai-codex").querySelector<HTMLButtonElement>('[data-role="login-cancel"]')!.click();
      expect(client.cancelLogin).toHaveBeenCalledWith("L1");
      expect(row("openai-codex").querySelector(".provider-login")).toBeNull();
      expect(document.activeElement).toBe(row("openai-codex").querySelector("[data-login-provider]"));

      client.cancelLogin.mockClear();
      row("openai-codex").querySelector<HTMLButtonElement>("[data-login-provider]")!.click();
      await flush();
      document.getElementById("closeSettings")!.click();
      expect(client.cancelLogin).toHaveBeenCalledWith("L1");
    });

    it("始められなければエラーを出し、切断したら欄を閉じる", async () => {
      const { client, step } = loginClient({
        startLogin: vi.fn<(req: AiLoginStart) => Promise<string>>().mockRejectedValueOnce({ code: "HARNESS_UNAVAILABLE", message: "no node" }).mockResolvedValue("L2"),
      });
      open(client);
      await flush();
      row("openai-codex").querySelector<HTMLButtonElement>("[data-login-provider]")!.click();
      await flush();
      expect(row("openai-codex").querySelector(".provider-login")).toBeNull();
      expect(document.getElementById("providerStatus")!.hidden).toBe(false);

      row("openai-codex").querySelector<HTMLButtonElement>("[data-login-provider]")!.click();
      await flush();
      step({ kind: "progress", message: "Waiting" }, "L2");
      expect(row("openai-codex").querySelector(".provider-login-progress")!.textContent).toBe("Waiting");
      ui!.setConnected(false);
      ui!.setConnected(true);
      await flush();
      expect(row("openai-codex").querySelector(".provider-login")).toBeNull();
    });
  });

  it("parseModels は空と重複を除く", () => {
    expect(parseModels(" a \n\nb,c\na")).toEqual(["a", "b", "c"]);
  });
});
