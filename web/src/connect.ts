import { t, type Key, type Lang } from "./i18n";
import { saveLang, type ConnClient, type StorageLike } from "./conn";
import type { ConnState, ConnStore } from "./state";

const HTTP_GUARDED_SELECTOR =
  'button[data-action="copy"], button[data-action="notify"], button[data-requires-https]';

export interface ConnectViewOptions {
  root: HTMLElement;
  client: ConnClient;
  store: ConnStore;
  localStorage?: StorageLike;
}

export interface ComposerElements {
  textarea: HTMLTextAreaElement;
  sendButton: HTMLButtonElement;
}

export interface ConnectViewHandle {
  setLang(lang: Lang): void;
  bindComposer(elements: ComposerElements): () => void;
  applyHttpGuard(): void;
  dispose(): void;
}

/**
 * 平文 HTTP のとき、通知・コピーなど HTTPS 必須のボタンを無効にする。
 */
export function applyHttpFeatureGuard(
  container: ParentNode,
  isPlainHttp: boolean,
  lang: Lang,
): void {
  const buttons = container.querySelectorAll<HTMLButtonElement>(HTTP_GUARDED_SELECTOR);
  const warningText = t(lang, "conn.httpWarning");
  for (const button of buttons) {
    if (isPlainHttp) {
      button.disabled = true;
      button.setAttribute("aria-disabled", "true");
      button.title = warningText;
      button.dataset.httpDisabled = "true";
    } else if (button.dataset.httpDisabled === "true") {
      button.disabled = false;
      button.removeAttribute("aria-disabled");
      button.removeAttribute("title");
      delete button.dataset.httpDisabled;
    }
  }
}

function statusKeyForPhase(phase: ConnState["phase"]): Key {
  if (phase === "connected") return "conn.connected";
  if (phase === "connecting") return "conn.connecting";
  return "conn.offline";
}

export function mountConnectView(options: ConnectViewOptions): ConnectViewHandle {
  const { root, client, store } = options;
  const storage = options.localStorage;

  const shell = document.createElement("div");
  shell.className = "conn-shell";

  // 平文 HTTP 警告バー
  const httpWarning = document.createElement("div");
  httpWarning.className = "http-warning";
  httpWarning.dataset.role = "http-warning";
  httpWarning.setAttribute("role", "status");
  httpWarning.hidden = true;

  // SCR-015 切断 / 置き換え済みバナー（モーダルで塞がない）
  const disconnectBanner = document.createElement("div");
  disconnectBanner.className = "conn-banner";
  disconnectBanner.dataset.role = "disconnect-banner";
  disconnectBanner.setAttribute("role", "status");
  disconnectBanner.setAttribute("aria-live", "polite");
  disconnectBanner.hidden = true;

  const bannerText = document.createElement("span");
  bannerText.className = "conn-banner-text";
  bannerText.dataset.role = "banner-text";

  const reconnectBtn = document.createElement("button");
  reconnectBtn.type = "button";
  reconnectBtn.className = "btn btn-primary conn-reconnect-btn";
  reconnectBtn.dataset.role = "reconnect-here";
  reconnectBtn.hidden = true;
  reconnectBtn.addEventListener("click", () => {
    client.reconnectHere();
  });

  disconnectBanner.append(bannerText, reconnectBtn);

  // 再接続後の履歴読み込み中インジケータ
  const reloadingNotice = document.createElement("div");
  reloadingNotice.className = "conn-reloading";
  reloadingNotice.dataset.role = "reloading-notice";
  reloadingNotice.setAttribute("role", "status");
  reloadingNotice.hidden = true;

  // SCR-002 初回接続画面（Web 版：トークン入力 + 記憶しない）
  const connectScreen = document.createElement("section");
  connectScreen.className = "connect-screen";
  connectScreen.dataset.screen = "connect";

  const card = document.createElement("div");
  card.className = "connect-card";

  const head = document.createElement("div");
  head.className = "connect-head";

  const title = document.createElement("h1");
  title.className = "connect-title";
  title.dataset.role = "connect-title";

  const langGroup = document.createElement("div");
  langGroup.className = "connect-lang";
  langGroup.setAttribute("role", "group");

  const langJaBtn = document.createElement("button");
  langJaBtn.type = "button";
  langJaBtn.className = "connect-lang-btn";
  langJaBtn.dataset.lang = "ja";

  const langEnBtn = document.createElement("button");
  langEnBtn.type = "button";
  langEnBtn.className = "connect-lang-btn";
  langEnBtn.dataset.lang = "en";

  langGroup.append(langJaBtn, langEnBtn);
  head.append(title, langGroup);

  const hint = document.createElement("p");
  hint.className = "connect-hint";
  hint.dataset.role = "connect-hint";

  const form = document.createElement("form");
  form.className = "connect-form";
  form.dataset.role = "connect-form";
  form.noValidate = true;

  const tokenField = document.createElement("div");
  tokenField.className = "connect-field";

  const tokenInputId = "remoru-connect-token";
  const tokenLabel = document.createElement("label");
  tokenLabel.className = "connect-label";
  tokenLabel.htmlFor = tokenInputId;
  tokenLabel.dataset.role = "token-label";

  const tokenInput = document.createElement("input");
  tokenInput.id = tokenInputId;
  tokenInput.name = "token";
  tokenInput.type = "password";
  tokenInput.className = "connect-input";
  tokenInput.autocomplete = "off";
  tokenInput.dataset.role = "token-input";

  tokenField.append(tokenLabel, tokenInput);

  const rememberWrap = document.createElement("label");
  rememberWrap.className = "connect-check";

  const rememberInput = document.createElement("input");
  rememberInput.type = "checkbox";
  rememberInput.name = "dontRemember";
  rememberInput.dataset.role = "dont-remember";

  const rememberLabel = document.createElement("span");
  rememberLabel.dataset.role = "remember-label";

  rememberWrap.append(rememberInput, rememberLabel);

  const submitBtn = document.createElement("button");
  submitBtn.type = "submit";
  submitBtn.className = "btn btn-primary connect-submit";
  submitBtn.dataset.role = "connect-submit";

  const statusLine = document.createElement("p");
  statusLine.className = "connect-status";
  statusLine.dataset.role = "connect-status";
  statusLine.setAttribute("role", "status");
  statusLine.setAttribute("aria-live", "polite");

  form.append(tokenField, rememberWrap, submitBtn, statusLine);
  card.append(head, hint, form);
  connectScreen.append(card);

  // 接続状態インジケータ（client.html の .conn 準拠）
  const connIndicator = document.createElement("div");
  connIndicator.className = "conn off";
  connIndicator.dataset.role = "conn-status";
  connIndicator.setAttribute("role", "status");

  const connDot = document.createElement("span");
  connDot.className = "conn-dot";
  connDot.setAttribute("aria-hidden", "true");

  const connStatusText = document.createElement("span");
  connStatusText.dataset.role = "conn-status-text";

  connIndicator.append(connDot, connStatusText);
  // 本体の画面ではサイドバーの下に接続状態（#conn）があるので、メイン欄の上には出さない（client.html と同じ）
  connIndicator.hidden = root.querySelector("#conn") !== null;

  shell.append(httpWarning, disconnectBanner, reloadingNotice, connectScreen, connIndicator);
  // body は横並びなので、横幅を取る接続画面とバナーはメイン欄の中に置く。
  (root.querySelector("#connectOutlet") ?? root).append(shell);

  const composers = new Set<ComposerElements>();
  const composerCleanups = new Set<() => void>();
  let wasConnectScreenVisible = false;

  const setLang = (lang: Lang) => {
    store.setLang(lang);
    if (storage) {
      saveLang(lang, storage);
    }
    if (typeof document !== "undefined" && document.documentElement) {
      document.documentElement.lang = lang;
    }
  };

  langJaBtn.addEventListener("click", () => setLang("ja"));
  langEnBtn.addEventListener("click", () => setLang("en"));

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const token = tokenInput.value;
    if (!token.trim()) {
      tokenInput.focus();
      return;
    }
    client.connect(token, { dontRemember: rememberInput.checked, auto: false });
  });

  const render = (state: Readonly<ConnState>) => {
    const { lang } = state;

    // 言語切替ボタンのラベル・状態
    langGroup.setAttribute("aria-label", t(lang, "settings.language"));
    langJaBtn.textContent = t(lang, "settings.languageJa");
    langEnBtn.textContent = t(lang, "settings.languageEn");
    langJaBtn.setAttribute("aria-pressed", String(lang === "ja"));
    langEnBtn.setAttribute("aria-pressed", String(lang === "en"));

    // 平文 HTTP 警告とボタン無効化
    httpWarning.hidden = !state.isPlainHttp;
    httpWarning.textContent = t(lang, "conn.httpWarning");
    applyHttpFeatureGuard(root, state.isPlainHttp, lang);

    // SCR-002 初回接続画面の表示条件
    const showConnectScreen =
      state.phase === "unregistered" ||
      (state.phase === "connecting" && !state.hasConnectedOnce && !state.autoConnecting);
    connectScreen.hidden = !showConnectScreen;

    title.textContent = t(lang, "conn.title");
    hint.textContent = t(lang, "conn.installHint");
    tokenLabel.textContent = t(lang, "conn.token");
    rememberLabel.textContent = t(lang, "conn.remember");
    submitBtn.textContent = t(lang, "conn.connect");
    submitBtn.disabled = state.phase === "connecting";
    rememberInput.checked = state.dontRemember;

    if (state.phase === "connecting") {
      statusLine.textContent = t(lang, "conn.connecting");
      statusLine.classList.remove("error");
    } else if (state.lastError === "AUTH_FAILED") {
      statusLine.textContent = t(lang, "conn.invalidToken");
      statusLine.classList.add("error");
    } else if (state.lastError && state.phase === "unregistered") {
      statusLine.textContent = t(lang, "error.title");
      statusLine.classList.add("error");
    } else {
      statusLine.textContent = "";
      statusLine.classList.remove("error");
    }

    if (showConnectScreen && !wasConnectScreenVisible) {
      tokenInput.focus();
    }
    wasConnectScreenVisible = showConnectScreen;

    // SCR-015 切断 / 置き換え済みバナー
    if (state.phase === "disconnected") {
      disconnectBanner.hidden = false;
      disconnectBanner.classList.remove("superseded");
      if (state.reconnecting) {
        bannerText.textContent = t(lang, "conn.disconnected");
        reconnectBtn.hidden = true;
      } else {
        bannerText.textContent = t(lang, "conn.offline");
        reconnectBtn.textContent = t(lang, "conn.connect");
        reconnectBtn.hidden = false;
      }
    } else if (state.phase === "superseded") {
      disconnectBanner.hidden = false;
      disconnectBanner.classList.add("superseded");
      bannerText.textContent = t(lang, "conn.superseded");
      reconnectBtn.textContent = t(lang, "conn.reconnectHere");
      reconnectBtn.hidden = false;
    } else {
      disconnectBanner.hidden = true;
      disconnectBanner.classList.remove("superseded");
      reconnectBtn.hidden = true;
    }

    // 復帰後の履歴読み込み中通知
    reloadingNotice.hidden = !(state.phase === "connected" && state.reloadingHistory);
    reloadingNotice.textContent = t(lang, "conn.reloading");

    // 接続状態インジケータ
    connIndicator.classList.toggle("off", state.phase !== "connected");
    connStatusText.textContent = t(lang, statusKeyForPhase(state.phase));

    // バインド済みの入力欄・送信ボタン（切断中は送信停止、下書き保持）
    const canSend = state.phase === "connected";
    for (const composer of composers) {
      composer.sendButton.disabled = !canSend;
      if (composer.textarea.value !== state.draft) {
        composer.textarea.value = state.draft;
      }
    }
  };

  const unsubscribe = store.subscribe(render);
  render(store.getState());

  return {
    setLang,
    bindComposer(elements) {
      composers.add(elements);
      const current = store.getState();
      if (current.draft && !elements.textarea.value) {
        elements.textarea.value = current.draft;
      } else if (elements.textarea.value && !current.draft) {
        store.setDraft(elements.textarea.value);
      }
      elements.sendButton.disabled = current.phase !== "connected";

      const onInput = () => {
        store.setDraft(elements.textarea.value);
      };
      elements.textarea.addEventListener("input", onInput);

      let cleaned = false;
      const cleanup = () => {
        if (cleaned) return;
        cleaned = true;
        elements.textarea.removeEventListener("input", onInput);
        composers.delete(elements);
        composerCleanups.delete(cleanup);
      };
      composerCleanups.add(cleanup);

      return cleanup;
    },
    applyHttpGuard() {
      const state = store.getState();
      applyHttpFeatureGuard(root, state.isPlainHttp, state.lang);
    },
    dispose() {
      unsubscribe();
      for (const cleanup of Array.from(composerCleanups)) {
        cleanup();
      }
      composers.clear();
      shell.remove();
    },
  };
}
