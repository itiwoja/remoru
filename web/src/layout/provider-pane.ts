import { errorMessageKey, extractErrorBody, formatHarnessName, formatTemplate, type Key, setErrorText } from "../core";
import type {
  AiKeyStatus,
  AiLoginLink,
  AiLoginStep,
  AiLoginStepEvent,
  AiProvider,
  AiProvidersResponse,
  HarnessKind,
} from "../protocol.gen";
import { getEl, setText } from "./dom";
import type { UiClient } from "./types";

/**
 * SCR-016 プロバイダー（設定のタブ）：組み込みのプロバイダーの API キーと、カスタムのプロバイダーを
 * ホストのハーネスに登録する。キーはホストへ送るだけで、一覧には状態しか返ってこない。
 * アカウントでログインできるものは、ホストのハーネスのログインの進み具合（`ai.login.step`）を行の中に描く。
 * ホストに複数のハーネスがあれば、上の切り替えで対象のハーネスを選ぶ。
 */

export interface ProviderPane {
  /** タブが見えたとき（未読み込みなら読み込む） */
  show(): void;
  /** タブが隠れたとき。入力途中のキーは消す */
  hide(): void;
  setConnected(connected: boolean): void;
  applyI18n(): void;
}

export interface ProviderPaneOptions {
  signal: AbortSignal;
  client: UiClient;
  msg: (key: Key) => string;
  isConnected: () => boolean;
  getHarnesses?: () => ReadonlyArray<HarnessKind>;
  onChanged?: () => void;
}

const ID_PATTERN = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const CONFIRM_MS = 4000;

// ハーネスごとの組み込みのプロバイダーの説明と、ログインの案内
const BUILTIN_DESC_KEYS: Record<HarnessKind, Key> = {
  pi: "provider.builtinDesc",
  "claude-code": "provider.builtinDescClaudeCode",
  antigravity: "provider.builtinDescAntigravity",
};
const LOGIN_HINT_KEYS: Record<HarnessKind, Key> = {
  pi: "provider.loginHint",
  "claude-code": "provider.loginHintCli",
  antigravity: "provider.loginHintCli",
};

const STATUS_KEYS: Record<AiKeyStatus, Key> = {
  api_key: "provider.statusApiKey",
  oauth: "provider.statusOauth",
  env: "provider.statusEnv",
  none: "provider.statusNone",
};

type Editing = { mode: "new" } | { mode: "edit"; id: string } | null;

type LoginPrompt = Extract<AiLoginStep, { kind: "prompt" }>;

/** 進行中のログイン（同時に 1 つだけ） */
interface LoginState {
  providerId: string;
  name: string;
  /** ai.login.start の応答を待つ間は null */
  loginId: string | null;
  url: { url: string; instructions: string } | null;
  device: { url: string; code: string } | null;
  info: { message: string; links: AiLoginLink[] } | null;
  progress: string | null;
  prompt: LoginPrompt | null;
  promptDraft: string;
  sending: boolean;
  error: { text: string; raw: string | null } | null;
  copied: string | null;
  /** loginId が分かる前に届いた進み具合 */
  early: AiLoginStepEvent[];
}

const COPIED_MS = 2000;
const MAX_EARLY_STEPS = 50;

export function mountProviderPane(options: ProviderPaneOptions): ProviderPane {
  const { signal, client, msg } = options;

  const statusEl = getEl<HTMLElement>("providerStatus");
  const statusTextEl = getEl<HTMLElement>("providerStatusText");
  const retryBtn = getEl<HTMLButtonElement>("providerRetryBtn");
  const noticeEl = getEl<HTMLElement>("providerNotice");
  const harnessGroup = getEl<HTMLElement>("providerHarnessGroup");
  const harnessSwitch = getEl<HTMLElement>("providerHarnessSwitch");
  const customGroup = getEl<HTMLElement>("providerCustomGroup");
  const builtinList = getEl<HTMLElement>("providerBuiltinList");
  const customList = getEl<HTMLElement>("providerCustomList");
  const addBtn = getEl<HTMLButtonElement>("providerAddBtn");
  const form = getEl<HTMLFormElement>("providerCustomForm");
  const idInput = getEl<HTMLInputElement>("providerIdInput");
  const nameInput = getEl<HTMLInputElement>("providerNameInput");
  const urlInput = getEl<HTMLInputElement>("providerUrlInput");
  const apiSelect = getEl<HTMLSelectElement>("providerApiSelect");
  const customKeyInput = getEl<HTMLInputElement>("providerCustomKeyInput");
  const modelsInput = getEl<HTMLTextAreaElement>("providerModelsInput");
  const formError = getEl<HTMLElement>("providerFormError");
  const formCancel = getEl<HTMLButtonElement>("providerFormCancel");
  const formSubmit = getEl<HTMLButtonElement>("providerFormSubmit");

  let visible = false;
  let connected = options.isConnected();
  let providers: AiProvider[] | null = null;
  let customApis: string[] = [];
  let loading = false;
  let loadFailed = false;
  let loadSeq = 0;
  let busy = false;
  let notice: { key: Key; name: string } | null = null;
  // 削除の失敗（一覧の上に出す）
  let actionError: { text: string; raw: string | null } | null = null;
  // 組み込みのキーの入力欄を開いているプロバイダー（1 つだけ）
  let keyFor: string | null = null;
  let keyDraft = "";
  let keyError: { text: string; raw: string | null } | null = null;
  let editing: Editing = null;
  let confirmDeleteId: string | null = null;
  let confirmTimer: ReturnType<typeof setTimeout> | null = null;
  let login: LoginState | null = null;
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;
  // 切り替えで選んだハーネス。ホストに無ければ先頭を使う
  let selected: HarnessKind | null = null;

  function harnesses(): ReadonlyArray<HarnessKind> {
    return options.getHarnesses?.() ?? [];
  }

  function harness(): HarnessKind | null {
    const list = harnesses();
    if (selected !== null && list.includes(selected)) return selected;
    return list[0] ?? null;
  }

  function selectHarness(next: HarnessKind): void {
    if (next === harness() || busy) return;
    // 一覧・入力欄・ログインはハーネスごとなので、切り替えたら閉じて読み直す
    clearConfirm();
    closeKeyForm();
    closeCustomForm();
    cancelLogin();
    selected = next;
    providers = null;
    customApis = [];
    loadFailed = false;
    notice = null;
    actionError = null;
    loadSeq++;
    loading = false;
    applyHarnessText();
    void load();
  }

  function canUse(): boolean {
    return connected && harness() !== null && Boolean(client.listProviders);
  }

  function errorText(err: unknown): { text: string; raw: string | null } {
    if (!options.isConnected()) return { text: msg("error.offline"), raw: null };
    const body = extractErrorBody(err);
    return { text: msg(errorMessageKey(body?.code)), raw: body?.message ?? null };
  }

  function applyResponse(res: AiProvidersResponse): void {
    providers = res.providers;
    customApis = res.customApis;
    loadFailed = false;
  }

  async function load(): Promise<void> {
    const h = harness();
    if (!canUse() || !h || !client.listProviders) {
      render();
      return;
    }
    const seq = ++loadSeq;
    loading = true;
    render();
    try {
      const res = await client.listProviders(h);
      if (signal.aborted || seq !== loadSeq) return;
      applyResponse(res);
    } catch {
      if (signal.aborted || seq !== loadSeq) return;
      loadFailed = true;
    } finally {
      if (seq === loadSeq) {
        loading = false;
        render();
      }
    }
  }

  function clearConfirm(): void {
    confirmDeleteId = null;
    if (confirmTimer !== null) {
      clearTimeout(confirmTimer);
      confirmTimer = null;
    }
  }

  function closeKeyForm(): void {
    keyFor = null;
    keyDraft = "";
    keyError = null;
  }

  function closeCustomForm(): void {
    editing = null;
    form.hidden = true;
    form.reset();
    formError.hidden = true;
    formError.textContent = "";
  }

  function find(id: string): AiProvider | undefined {
    return providers?.find((p) => p.id === id);
  }

  // ---------- 描画 ----------

  function button(label: string, cls: string, onClick: () => void): HTMLButtonElement {
    const b = document.createElement("button");
    b.type = "button";
    b.className = cls;
    b.textContent = label;
    b.disabled = busy || !connected;
    b.addEventListener("click", onClick);
    return b;
  }

  function deleteButton(p: AiProvider): HTMLButtonElement {
    const confirming = confirmDeleteId === p.id;
    const b = button(msg(confirming ? "provider.confirmDelete" : "provider.delete"), "btn btn-ghost", () => {
      if (confirmDeleteId === p.id) {
        clearConfirm();
        void remove(p);
        return;
      }
      clearConfirm();
      confirmDeleteId = p.id;
      confirmTimer = setTimeout(() => {
        confirmDeleteId = null;
        confirmTimer = null;
        render();
      }, CONFIRM_MS);
      render();
      document.querySelector<HTMLButtonElement>(`[data-delete-provider="${CSS.escape(p.id)}"]`)?.focus();
    });
    b.dataset.deleteProvider = p.id;
    if (confirming) b.dataset.confirm = "true";
    return b;
  }

  function rowHead(p: AiProvider, meta: string, actions: HTMLElement[]): HTMLElement {
    const head = document.createElement("div");
    head.className = "provider-head";
    const info = document.createElement("div");
    info.className = "provider-info";
    const name = document.createElement("span");
    name.className = "provider-name";
    name.textContent = p.name;
    const metaEl = document.createElement("span");
    metaEl.className = "provider-meta";
    metaEl.textContent = meta;
    metaEl.title = meta;
    info.append(name, metaEl);
    const badge = document.createElement("span");
    badge.className = "provider-badge";
    badge.dataset.status = p.keyStatus;
    badge.textContent = msg(STATUS_KEYS[p.keyStatus] ?? "provider.statusNone");
    const acts = document.createElement("div");
    acts.className = "provider-actions";
    acts.append(...actions);
    head.append(info, badge, acts);
    return head;
  }

  function keyForm(p: AiProvider): HTMLElement {
    const wrap = document.createElement("form");
    wrap.className = "provider-keyform";
    wrap.noValidate = true;
    const row = document.createElement("div");
    row.className = "provider-keyform-row";
    const input = document.createElement("input");
    input.className = "field-input mono";
    input.type = "password";
    input.autocomplete = "off";
    input.spellcheck = false;
    input.dataset.role = "provider-key-input";
    input.placeholder = msg("provider.apiKey");
    input.setAttribute("aria-label", `${p.name} ${msg("provider.apiKey")}`);
    input.value = keyDraft;
    input.disabled = busy;
    input.addEventListener("input", () => {
      keyDraft = input.value;
    });
    const save = document.createElement("button");
    save.type = "submit";
    save.className = "btn btn-primary";
    save.textContent = msg(busy ? "provider.saving" : "provider.save");
    save.disabled = busy || !connected;
    const cancel = button(msg("common.cancel"), "btn btn-ghost", () => {
      closeKeyForm();
      render();
    });
    cancel.disabled = busy;
    row.append(input, save, cancel);
    wrap.append(row);
    if (keyError) {
      const err = document.createElement("div");
      err.className = "field-error";
      err.setAttribute("role", "alert");
      setErrorText(err, keyError.text, keyError.raw);
      wrap.append(err);
    }
    wrap.addEventListener("submit", (e) => {
      e.preventDefault();
      void saveKey(p);
    });
    return wrap;
  }

  function textEl(cls: string, text: string): HTMLElement {
    const el = document.createElement("div");
    el.className = cls;
    el.textContent = text;
    return el;
  }

  function line(...children: HTMLElement[]): HTMLElement {
    const el = document.createElement("div");
    el.className = "provider-login-line";
    el.append(...children);
    return el;
  }

  function openLink(url: string): HTMLAnchorElement {
    const a = document.createElement("a");
    a.className = "btn btn-primary";
    a.href = url;
    a.target = "_blank";
    a.rel = "noopener noreferrer";
    a.textContent = msg("provider.loginOpen");
    return a;
  }

  function urlText(url: string): HTMLElement {
    const el = document.createElement("span");
    el.className = "provider-login-url";
    el.textContent = url;
    el.title = url;
    return el;
  }

  function copyButton(value: string): HTMLButtonElement | null {
    if (!navigator.clipboard?.writeText) return null;
    const b = document.createElement("button");
    b.type = "button";
    b.className = "btn btn-ghost";
    b.textContent = msg(login?.copied === value ? "provider.loginCopied" : "provider.loginCopy");
    b.addEventListener("click", () => void copy(value));
    return b;
  }

  function loginPanel(l: LoginState): HTMLElement {
    const panel = document.createElement("div");
    panel.className = "provider-login";
    panel.dataset.login = l.providerId;
    const hint = document.createElement("p");
    hint.className = "provider-login-hint";
    const h = harness();
    hint.textContent = msg(h ? LOGIN_HINT_KEYS[h] : "provider.loginHint");
    panel.append(hint);

    if (l.device) {
      const block = document.createElement("div");
      block.className = "provider-login-block";
      const code = document.createElement("span");
      code.className = "provider-login-code";
      code.textContent = l.device.code;
      code.dataset.role = "login-code";
      const copyCode = copyButton(l.device.code);
      block.append(
        textEl("provider-login-text", msg("provider.loginCode")),
        line(code, ...(copyCode ? [copyCode] : [])),
        line(urlText(l.device.url), openLink(l.device.url)),
      );
      panel.append(block);
    }
    if (l.url) {
      const block = document.createElement("div");
      block.className = "provider-login-block";
      if (l.url.instructions) block.append(textEl("provider-login-text", l.url.instructions));
      const copyUrl = copyButton(l.url.url);
      block.append(line(urlText(l.url.url), openLink(l.url.url), ...(copyUrl ? [copyUrl] : [])));
      panel.append(block);
    }
    if (l.info) {
      const block = document.createElement("div");
      block.className = "provider-login-block";
      if (l.info.message) block.append(textEl("provider-login-text", l.info.message));
      for (const link of l.info.links) {
        block.append(line(urlText(link.label || link.url), openLink(link.url)));
      }
      panel.append(block);
    }
    if (l.prompt) panel.append(promptBlock(l, l.prompt));
    if (l.error) {
      const err = document.createElement("div");
      err.className = "field-error";
      err.setAttribute("role", "alert");
      setErrorText(err, l.error.text, l.error.raw);
      panel.append(err);
    }
    if (l.progress) {
      const progress = textEl("provider-login-progress", l.progress);
      progress.setAttribute("role", "status");
      panel.append(progress);
    }
    const actions = document.createElement("div");
    actions.className = "provider-login-actions";
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.className = "btn btn-ghost";
    cancel.textContent = msg("common.cancel");
    cancel.dataset.role = "login-cancel";
    cancel.addEventListener("click", () => cancelLogin());
    actions.append(cancel);
    panel.append(actions);
    return panel;
  }

  function promptBlock(l: LoginState, prompt: LoginPrompt): HTMLElement {
    if (prompt.input === "select") {
      const block = document.createElement("div");
      block.className = "provider-login-block";
      block.append(textEl("provider-login-text", prompt.message));
      const opts = document.createElement("div");
      opts.className = "provider-login-options";
      for (const o of prompt.options) {
        const b = document.createElement("button");
        b.type = "button";
        b.className = "btn btn-ghost";
        b.dataset.loginOption = o.id;
        b.disabled = l.sending || !connected;
        b.append(document.createTextNode(o.label || o.id));
        if (o.description) {
          const small = document.createElement("small");
          small.textContent = o.description;
          b.append(small);
        }
        b.addEventListener("click", () => void answer(o.id));
        opts.append(b);
      }
      block.append(opts);
      return block;
    }
    const form = document.createElement("form");
    form.className = "provider-login-block";
    form.noValidate = true;
    const id = `loginPrompt-${prompt.promptId}`;
    const label = document.createElement("label");
    label.className = "provider-login-text";
    label.htmlFor = id;
    label.textContent = prompt.message;
    const input = document.createElement("input");
    input.id = id;
    input.className = "field-input mono";
    input.type = prompt.input === "secret" ? "password" : "text";
    input.autocomplete = "off";
    input.spellcheck = false;
    input.placeholder = prompt.placeholder;
    input.dataset.role = "login-prompt-input";
    input.value = l.promptDraft;
    input.disabled = l.sending;
    input.addEventListener("input", () => {
      l.promptDraft = input.value;
    });
    const send = document.createElement("button");
    send.type = "submit";
    send.className = "btn btn-primary";
    send.textContent = msg("provider.loginSend");
    send.disabled = l.sending || !connected;
    form.append(label, line(input, send));
    form.addEventListener("submit", (e) => {
      e.preventDefault();
      const value = l.promptDraft.trim();
      if (!value) {
        input.focus();
        return;
      }
      void answer(value);
    });
    return form;
  }

  function renderBuiltin(list: AiProvider[]): void {
    const rows = list.map((p) => {
      const row = document.createElement("div");
      row.className = "provider-row";
      row.setAttribute("role", "listitem");
      row.dataset.provider = p.id;
      const loggingIn = login?.providerId === p.id;
      const open = keyFor === p.id;
      row.dataset.open = String(open || loggingIn);
      const actions: HTMLElement[] = [];
      if (p.loginLabel && !loggingIn) {
        const b = button(msg(p.keyStatus === "oauth" ? "provider.relogin" : "provider.login"), "btn btn-ghost", () => {
          void startLogin(p);
        });
        b.title = p.loginLabel;
        b.dataset.loginProvider = p.id;
        actions.push(b);
      }
      if (p.apiKey && !open && !loggingIn) {
        const label = p.keyStatus === "api_key" ? "provider.change" : "provider.register";
        const b = button(msg(label), "btn btn-ghost", () => {
          clearConfirm();
          closeKeyForm();
          keyFor = p.id;
          render();
          builtinList.querySelector<HTMLInputElement>('[data-role="provider-key-input"]')?.focus();
        });
        b.dataset.registerProvider = p.id;
        actions.push(b);
      }
      if (p.keyStatus === "api_key" || p.keyStatus === "oauth") actions.push(deleteButton(p));
      row.append(rowHead(p, p.id, actions));
      if (open) row.append(keyForm(p));
      if (loggingIn && login) row.append(loginPanel(login));
      return row;
    });
    builtinList.replaceChildren(...rows);
  }

  function renderCustom(list: AiProvider[]): void {
    if (list.length === 0) {
      const empty = document.createElement("div");
      empty.className = "provider-empty";
      empty.textContent = msg("provider.empty");
      customList.replaceChildren(empty);
      return;
    }
    const rows = list.map((p) => {
      const row = document.createElement("div");
      row.className = "provider-row";
      row.setAttribute("role", "listitem");
      row.dataset.provider = p.id;
      row.dataset.open = String(editing?.mode === "edit" && editing.id === p.id);
      const meta = [
        p.id,
        p.baseUrl ?? "",
        p.api ?? "",
        formatTemplate(msg("provider.modelCount"), { count: String(p.models.length) }),
      ]
        .filter(Boolean)
        .join(" · ");
      const edit = button(msg("provider.edit"), "btn btn-ghost", () => openCustomForm({ mode: "edit", id: p.id }));
      edit.dataset.editProvider = p.id;
      row.append(rowHead(p, meta, [edit, deleteButton(p)]));
      return row;
    });
    customList.replaceChildren(...rows);
  }

  function renderHarnessSwitch(): void {
    const list = harnesses();
    harnessGroup.hidden = list.length < 2;
    if (list.length < 2) {
      harnessSwitch.replaceChildren();
      return;
    }
    const current = harness();
    harnessSwitch.classList.toggle("cols3", list.length === 3);
    harnessSwitch.replaceChildren(
      ...list.map((h) => {
        const b = document.createElement("button");
        b.type = "button";
        b.textContent = formatHarnessName(h);
        b.dataset.providerHarness = h;
        b.setAttribute("aria-pressed", String(h === current));
        b.disabled = busy;
        b.addEventListener("click", () => {
          selectHarness(h);
          harnessSwitch.querySelector<HTMLButtonElement>(`[data-provider-harness="${CSS.escape(h)}"]`)?.focus();
        });
        return b;
      }),
    );
  }

  function render(): void {
    renderHarnessSwitch();
    const usable = canUse();
    let status: Key | null = null;
    if (!usable) status = "provider.offline";
    else if (loadFailed) status = "provider.loadFailed";
    else if (loading && providers === null) status = "provider.loading";
    statusEl.hidden = status === null && actionError === null;
    if (status) setErrorText(statusTextEl, msg(status), null);
    else if (actionError) setErrorText(statusTextEl, actionError.text, actionError.raw);
    else setErrorText(statusTextEl, "", null);
    retryBtn.hidden = status !== "provider.loadFailed";

    noticeEl.hidden = notice === null;
    noticeEl.textContent = notice ? formatTemplate(msg(notice.key), { name: notice.name }) : "";

    const list = usable && providers ? providers : [];
    // 進み具合が届くたびに描き直すので、入力中の欄のフォーカスを戻す
    const active = document.activeElement;
    const focusRole = active instanceof HTMLElement && builtinList.contains(active) ? active.dataset.role : undefined;
    renderBuiltin(list.filter((p) => !p.custom));
    if (focusRole) builtinList.querySelector<HTMLElement>(`[data-role="${CSS.escape(focusRole)}"]`)?.focus();
    // カスタムのプロバイダーを登録できないハーネス（Claude Code・Antigravity）では欄ごと隠す
    const customs = list.filter((p) => p.custom);
    customGroup.hidden = !(usable && providers) || (customApis.length === 0 && customs.length === 0);
    if (usable && providers) {
      renderCustom(customs);
    } else {
      customList.replaceChildren();
    }
    addBtn.hidden = !(usable && providers) || editing !== null;
    addBtn.disabled = busy;
    formSubmit.disabled = busy || !connected;
    formSubmit.textContent = msg(busy && editing ? "provider.saving" : "provider.save");
    formCancel.disabled = busy;
    if (!usable && editing) closeCustomForm();
  }

  // ---------- カスタムの入力欄 ----------

  function fillApis(selected: string | null): void {
    const apis = selected && !customApis.includes(selected) ? [...customApis, selected] : customApis;
    apiSelect.replaceChildren(
      ...apis.map((a) => {
        const o = document.createElement("option");
        o.value = a;
        o.textContent = a;
        return o;
      }),
    );
    if (selected) apiSelect.value = selected;
  }

  function openCustomForm(next: Exclude<Editing, null>): void {
    clearConfirm();
    closeKeyForm();
    editing = next;
    form.reset();
    formError.hidden = true;
    const p = next.mode === "edit" ? find(next.id) : undefined;
    idInput.value = p?.id ?? "";
    idInput.disabled = next.mode === "edit";
    nameInput.value = p && p.name !== p.id ? p.name : "";
    urlInput.value = p?.baseUrl ?? "";
    fillApis(p?.api ?? null);
    customKeyInput.value = "";
    customKeyInput.placeholder = next.mode === "edit" ? msg("provider.apiKeyKeep") : "";
    modelsInput.value = p ? p.models.join("\n") : "";
    form.hidden = false;
    render();
    (next.mode === "edit" ? nameInput : idInput).focus();
  }

  function showFormError(text: string, raw: string | null = null): void {
    setErrorText(formError, text, raw);
    formError.hidden = false;
  }

  function validateCustom(): string | null {
    const id = idInput.value.trim();
    if (editing?.mode === "new") {
      if (!ID_PATTERN.test(id)) return msg("provider.idInvalid");
      if (find(id)) return msg("provider.idTaken");
    }
    let url: URL | null = null;
    try {
      url = new URL(urlInput.value.trim());
    } catch {
      url = null;
    }
    if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) return msg("provider.baseUrlInvalid");
    if (parseModels(modelsInput.value).length === 0) return msg("provider.modelsRequired");
    return null;
  }

  // ---------- 送信 ----------

  async function run(
    target: { id: string; name: string },
    send: () => Promise<AiProvidersResponse>,
    doneKey: Key,
    onError: (e: { text: string; raw: string | null }) => void,
  ): Promise<boolean> {
    busy = true;
    notice = null;
    actionError = null;
    render();
    try {
      const res = await send();
      if (signal.aborted) return false;
      applyResponse(res);
      notice = { key: doneKey, name: target.name };
      options.onChanged?.();
      return true;
    } catch (err) {
      if (signal.aborted) return false;
      onError(errorText(err));
      return false;
    } finally {
      busy = false;
      if (!signal.aborted) render();
    }
  }

  async function saveKey(p: AiProvider): Promise<void> {
    const h = harness();
    const key = keyDraft.trim();
    if (!key) {
      keyError = { text: msg("provider.apiKeyRequired"), raw: null };
      render();
      builtinList.querySelector<HTMLInputElement>('[data-role="provider-key-input"]')?.focus();
      return;
    }
    if (!h || !client.saveProvider || busy) return;
    const save = client.saveProvider;
    keyError = null;
    const ok = await run(p, () => save({ harness: h, id: p.id, apiKey: key, custom: null }), "provider.saved", (e) => {
      keyError = e;
    });
    if (ok) {
      closeKeyForm();
      render();
      builtinList.querySelector<HTMLButtonElement>(`[data-register-provider="${CSS.escape(p.id)}"]`)?.focus();
    }
  }

  async function saveCustom(): Promise<void> {
    const h = harness();
    if (!editing || !h || !client.saveProvider || busy) return;
    const invalid = validateCustom();
    if (invalid) {
      showFormError(invalid);
      return;
    }
    formError.hidden = true;
    const id = editing.mode === "edit" ? editing.id : idInput.value.trim();
    const name = nameInput.value.trim();
    const key = customKeyInput.value.trim();
    // 変えるときに空なら登録済みのキーを残す（null）。新しく作るときの空は「キーなし」
    const apiKey = key ? key : editing.mode === "edit" ? null : "";
    const save = client.saveProvider;
    const ok = await run(
      { id, name: name || id },
      () =>
        save({
          harness: h,
          id,
          apiKey,
          custom: { name, baseUrl: urlInput.value.trim(), api: apiSelect.value, models: parseModels(modelsInput.value) },
        }),
      "provider.saved",
      (e) => showFormError(e.text, e.raw),
    );
    if (ok) {
      closeCustomForm();
      render();
      addBtn.focus();
    }
  }

  async function remove(p: AiProvider): Promise<void> {
    const h = harness();
    if (!h || !client.deleteProvider || busy) return;
    const del = client.deleteProvider;
    if (editing?.mode === "edit" && editing.id === p.id) closeCustomForm();
    if (keyFor === p.id) closeKeyForm();
    await run(p, () => del({ harness: h, id: p.id }), "provider.deleted", (e) => {
      actionError = e;
    });
  }

  // ---------- ログイン ----------

  function focusLogin(): void {
    const panel = builtinList.querySelector<HTMLElement>(".provider-login");
    if (!panel) return;
    const target =
      panel.querySelector<HTMLElement>('[data-role="login-prompt-input"]') ??
      panel.querySelector<HTMLElement>("[data-login-option]") ??
      panel.querySelector<HTMLElement>('[data-role="login-cancel"]');
    target?.focus();
  }

  async function startLogin(p: AiProvider): Promise<void> {
    const h = harness();
    if (!h || !client.startLogin || busy) return;
    const start = client.startLogin;
    clearConfirm();
    closeKeyForm();
    if (login?.loginId && client.cancelLogin) void client.cancelLogin(login.loginId).catch(() => {});
    notice = null;
    actionError = null;
    const state: LoginState = {
      providerId: p.id,
      name: p.name,
      loginId: null,
      url: null,
      device: null,
      info: null,
      progress: msg("provider.loginStarting"),
      prompt: null,
      promptDraft: "",
      sending: false,
      error: null,
      copied: null,
      early: [],
    };
    login = state;
    render();
    focusLogin();
    try {
      const loginId = await start({ harness: h, providerId: p.id });
      if (signal.aborted) return;
      if (login !== state) {
        // 待つ間に取り消した
        if (client.cancelLogin) void client.cancelLogin(loginId).catch(() => {});
        return;
      }
      state.loginId = loginId;
      const early = state.early;
      state.early = [];
      for (const ev of early) handleStep(ev);
      render();
    } catch (err) {
      if (signal.aborted || login !== state) return;
      login = null;
      actionError = errorText(err);
      render();
    }
  }

  function handleStep(ev: AiLoginStepEvent): void {
    const l = login;
    if (!l) return;
    if (l.loginId === null) {
      if (l.early.length < MAX_EARLY_STEPS) l.early.push(ev);
      return;
    }
    if (ev.loginId !== l.loginId) return;
    const step = ev.step;
    let focus = false;
    switch (step.kind) {
      case "url":
        l.url = { url: step.url, instructions: step.instructions };
        l.progress = null;
        break;
      case "device_code":
        l.device = { url: step.url, code: step.code };
        l.progress = null;
        break;
      case "info":
        l.info = { message: step.message, links: step.links };
        break;
      case "progress":
        l.progress = step.message;
        break;
      case "prompt":
        l.prompt = step;
        l.promptDraft = "";
        l.error = null;
        if (l.progress === msg("provider.loginStarting")) l.progress = null;
        focus = true;
        break;
      case "prompt_closed":
        if (l.prompt?.promptId === step.promptId) l.prompt = null;
        break;
      case "done":
        login = null;
        if (step.status === "completed") {
          notice = { key: "provider.loggedIn", name: l.name };
          options.onChanged?.();
          void load();
        } else if (step.status === "failed") {
          actionError = { text: msg("provider.loginFailed"), raw: step.error };
        }
        break;
    }
    render();
    if (focus) focusLogin();
  }

  async function answer(value: string): Promise<void> {
    const l = login;
    const prompt = l?.prompt;
    if (!l || !prompt || !l.loginId || l.sending || !client.answerLogin) return;
    l.sending = true;
    l.error = null;
    render();
    try {
      await client.answerLogin({ loginId: l.loginId, promptId: prompt.promptId, value });
      if (signal.aborted) return;
      if (l.prompt === prompt) l.prompt = null;
      l.promptDraft = "";
    } catch (err) {
      if (signal.aborted) return;
      l.error = errorText(err);
    } finally {
      l.sending = false;
      if (!signal.aborted) render();
    }
  }

  function cancelLogin(): void {
    const l = login;
    if (!l) return;
    login = null;
    if (l.loginId && client.cancelLogin) void client.cancelLogin(l.loginId).catch(() => {});
    render();
    builtinList.querySelector<HTMLButtonElement>(`[data-login-provider="${CSS.escape(l.providerId)}"]`)?.focus();
  }

  async function copy(value: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(value);
    } catch {
      return;
    }
    if (!login || signal.aborted) return;
    login.copied = value;
    if (copiedTimer !== null) clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => {
      copiedTimer = null;
      if (login) login.copied = null;
      render();
    }, COPIED_MS);
    render();
  }

  const offLoginStep = client.onLoginStep?.((ev) => {
    if (!signal.aborted) handleStep(ev);
  });

  // ---------- 操作 ----------

  retryBtn.addEventListener("click", () => void load(), { signal });
  addBtn.addEventListener("click", () => openCustomForm({ mode: "new" }), { signal });
  formCancel.addEventListener(
    "click",
    () => {
      closeCustomForm();
      render();
      addBtn.focus();
    },
    { signal },
  );
  form.addEventListener(
    "submit",
    (e) => {
      e.preventDefault();
      void saveCustom();
    },
    { signal },
  );
  signal.addEventListener("abort", () => {
    clearConfirm();
    offLoginStep?.();
    if (copiedTimer !== null) clearTimeout(copiedTimer);
  });

  function applyHarnessText(): void {
    const h = harness();
    setText("providerBuiltinDesc", msg(h ? BUILTIN_DESC_KEYS[h] : "provider.builtinDesc"));
  }

  function applyI18n(): void {
    setText("providerHarnessLabel", msg("provider.harness"));
    setText("providerBuiltinLabel", msg("provider.builtin"));
    applyHarnessText();
    setText("providerCustomLabel", msg("provider.custom"));
    setText("providerCustomDesc", msg("provider.customDesc"));
    retryBtn.textContent = msg("provider.retry");
    addBtn.textContent = msg("provider.addCustom");
    setText("providerIdLabel", msg("provider.id"));
    setText("providerIdDesc", msg("provider.idDesc"));
    setText("providerNameLabel", msg("provider.name"));
    setText("providerUrlLabel", msg("provider.baseUrl"));
    setText("providerApiLabel", msg("provider.api"));
    setText("providerCustomKeyLabel", msg("provider.apiKeyOptional"));
    setText("providerModelsLabel", msg("provider.models"));
    formCancel.textContent = msg("common.cancel");
    if (editing?.mode === "edit") customKeyInput.placeholder = msg("provider.apiKeyKeep");
    render();
  }

  return {
    show() {
      if (visible) return;
      visible = true;
      notice = null;
      applyHarnessText();
      if (providers === null || loadFailed) void load();
      else render();
    },
    hide() {
      if (!visible) return;
      visible = false;
      clearConfirm();
      closeKeyForm();
      closeCustomForm();
      // 閉じたらログインも取り消す
      cancelLogin();
      notice = null;
      actionError = null;
      render();
    },
    setConnected(next) {
      const was = connected;
      connected = next;
      if (!next) {
        loadSeq++;
        loading = false;
        // ホストのログインは期限まで続くが、再接続しても途中の欄は出さない
        login = null;
      }
      applyHarnessText();
      if (visible && next && !was) void load();
      else render();
    },
    applyI18n,
  };
}

/** 1 行に 1 つ（カンマ区切りも可）のモデル ID を、空と重複を除いて並べる */
export function parseModels(text: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of text.split(/[\n,]/)) {
    const id = raw.trim();
    if (!id || seen.has(id)) continue;
    seen.add(id);
    out.push(id);
  }
  return out;
}
