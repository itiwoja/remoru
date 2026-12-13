import { type Key, type Lang, TOKEN_STORAGE_KEY } from "../core";
import { getEl, glide, setText } from "./dom";
import type { ModalHost } from "./modal";
import { saveSettings } from "./settings";
import type { UiSettings } from "./types";

/**
 * SCR-014 設定：「一般」（言語・文字の大きさ・テーマ・送信キー・トークンの削除）と
 * 「拡張」（AI サインイン）の 2 タブ。拡張タブが見えている間だけ AI サインインを動かす。
 */

type SettingsTab = "general" | "extensions";

export interface SettingsModal {
  readonly overlay: HTMLElement;
  readonly closeBtn: HTMLElement;
  open(opener?: HTMLElement | null): void;
  /** 拡張タブ（AI サインイン）を開く */
  openAiSignin(opener?: HTMLElement | null): void;
  /** 開いているモーダルが変わったとき。AI サインインの表示を合わせる */
  syncAiSigninVisibility(): void;
  /** 片づけ。AI サインインが見えていたら閉じたことにする */
  destroy(): void;
  applyFontSize(): void;
  applyTheme(): void;
  applySendKey(): void;
  applyI18n(): void;
}

export interface SettingsModalOptions {
  signal: AbortSignal;
  modals: ModalHost;
  msg: (key: Key) => string;
  /** 画面全体と共有する設定（書き換えたら保存する） */
  settings: UiSettings;
  /** 言語を変えたあと、画面全体の文言を描き直す */
  applyAllI18n: () => void;
  onLangChange?: (lang: Lang) => void;
  onForgetToken?: () => void;
  onAiSigninOpen?: () => void;
  onAiSigninClose?: () => void;
}

export function mountSettingsModal(options: SettingsModalOptions): SettingsModal {
  const { signal, modals, msg, settings } = options;

  const overlay = getEl<HTMLElement>("settings");
  const closeBtn = getEl<HTMLButtonElement>("closeSettings");
  const nav = getEl<HTMLElement>("settingsNav");
  const paneGeneral = getEl<HTMLElement>("pane-general");
  const paneExtensions = getEl<HTMLElement>("pane-extensions");
  const langSwitch = getEl<HTMLElement>("langSwitch");
  const langThumb = document.getElementById("langThumb");
  const fontSizeSwitch = getEl<HTMLElement>("fontSizeSwitch");
  const themeSwitch = getEl<HTMLElement>("themeSwitch");
  const sendSwitch = getEl<HTMLElement>("sendSwitch");
  const openAiSigninBtn = document.getElementById("openAiSigninBtn") as HTMLButtonElement | null;
  const forgetTokenBtn = getEl<HTMLButtonElement>("forgetTokenBtn");

  let activeTab: SettingsTab = "general";
  let aiSigninVisible = false;

  function syncAiSigninVisibility(): void {
    const nextVisible = modals.active === overlay && activeTab === "extensions";
    if (nextVisible === aiSigninVisible) return;
    aiSigninVisible = nextVisible;
    if (nextVisible) {
      options.onAiSigninOpen?.();
    } else {
      options.onAiSigninClose?.();
    }
  }

  function isTab(value: string | undefined): value is SettingsTab {
    return value === "general" || value === "extensions";
  }

  function setTab(tab: SettingsTab, focus = false): void {
    activeTab = tab;
    nav.querySelectorAll<HTMLButtonElement>("[role=tab]").forEach((b) => {
      const on = b.dataset.tab === tab;
      b.setAttribute("aria-selected", String(on));
      b.tabIndex = on ? 0 : -1;
      if (on && focus) b.focus();
    });
    paneGeneral.hidden = tab !== "general";
    paneExtensions.hidden = tab !== "extensions";
    if (tab === "general") {
      glide(langThumb, langSwitch.querySelector<HTMLElement>('[aria-pressed="true"]'), false);
    }
    syncAiSigninVisibility();
  }

  nav.addEventListener(
    "click",
    (e: MouseEvent) => {
      const target = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("[role=tab]");
      if (target && isTab(target.dataset.tab)) setTab(target.dataset.tab);
    },
    { signal },
  );

  nav.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      const tabs = Array.from(nav.querySelectorAll<HTMLButtonElement>("[role=tab]"));
      const idx = tabs.findIndex((b) => b.dataset.tab === activeTab);
      const step =
        e.key === "ArrowDown" || e.key === "ArrowRight"
          ? 1
          : e.key === "ArrowUp" || e.key === "ArrowLeft"
            ? -1
            : 0;
      if (!step || idx < 0) return;
      e.preventDefault();
      const next = tabs[(idx + step + tabs.length) % tabs.length];
      if (isTab(next.dataset.tab)) setTab(next.dataset.tab, true);
    },
    { signal },
  );

  /** 切り替えボタンの群れ：押されたボタンの `data-*` の値が許された値なら `apply` に渡す */
  function bindSwitch<T extends string>(
    el: HTMLElement,
    attr: string,
    allowed: ReadonlyArray<T>,
    apply: (value: T) => void,
  ): void {
    el.addEventListener(
      "click",
      (e: MouseEvent) => {
        const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>(`button[data-${attr}]`);
        const value = btn?.getAttribute(`data-${attr}`);
        if (!value || !(allowed as ReadonlyArray<string>).includes(value)) return;
        apply(value as T);
      },
      { signal },
    );
  }

  bindSwitch<Lang>(langSwitch, "lang", ["ja", "en"], (lang) => {
    const changed = settings.lang !== lang;
    settings.lang = lang;
    saveSettings(settings);
    options.applyAllI18n();
    if (changed) options.onLangChange?.(settings.lang);
  });
  bindSwitch<UiSettings["fontSize"]>(fontSizeSwitch, "fs", ["small", "medium", "large"], (fs) => {
    settings.fontSize = fs;
    saveSettings(settings);
    applyFontSize();
  });
  bindSwitch<UiSettings["theme"]>(themeSwitch, "theme", ["light", "dark", "system"], (theme) => {
    settings.theme = theme;
    saveSettings(settings);
    applyTheme();
  });
  bindSwitch<UiSettings["sendKey"]>(sendSwitch, "send", ["enter", "ctrl-enter", "shift-enter"], (sk) => {
    settings.sendKey = sk;
    saveSettings(settings);
    applySendKey();
  });

  openAiSigninBtn?.addEventListener("click", () => setTab("extensions", true), { signal });

  forgetTokenBtn.addEventListener(
    "click",
    () => {
      try {
        localStorage.removeItem(TOKEN_STORAGE_KEY);
        sessionStorage.removeItem(TOKEN_STORAGE_KEY);
      } catch {
        // ignore
      }
      options.onForgetToken?.();
    },
    { signal },
  );

  function applyFontSize(): void {
    document.documentElement.dataset.fs = settings.fontSize;
    fontSizeSwitch.querySelectorAll<HTMLButtonElement>("button[data-fs]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.fs === settings.fontSize));
    });
  }

  function applyTheme(): void {
    document.documentElement.dataset.theme = settings.theme;
    themeSwitch.querySelectorAll<HTMLButtonElement>("button[data-theme]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.theme === settings.theme));
    });
  }

  function applySendKey(): void {
    sendSwitch.querySelectorAll<HTMLButtonElement>("button[data-send]").forEach((b) => {
      b.setAttribute("aria-checked", String(b.dataset.send === settings.sendKey));
    });
  }

  function applyI18n(): void {
    setText("settingsTitle", msg("settings.title"));
    closeBtn.setAttribute("aria-label", msg("common.close"));
    setText("tabGeneralLabel", msg("settings.tabGeneral"));
    setText("tabExtensionsLabel", msg("settings.tabExtensions"));
    setText("langLabel", msg("settings.language"));
    setText("langDesc", msg("settings.languageDesc"));
    setText("fontSizeLabel", msg("settings.fontSize"));
    setText("fontSizeDesc", msg("settings.fontSizeDesc"));
    setText("fsSmallBtn", msg("settings.fontSizeSmall"));
    setText("fsMediumBtn", msg("settings.fontSizeMedium"));
    setText("fsLargeBtn", msg("settings.fontSizeLarge"));
    setText("themeLabel", msg("settings.theme"));
    setText("themeDesc", msg("settings.themeDesc"));
    setText("themeLightBtn", msg("settings.themeLight"));
    setText("themeDarkBtn", msg("settings.themeDark"));
    setText("themeSystemBtn", msg("settings.themeSystem"));
    setText("sendKeyLabel", msg("settings.sendKey"));
    setText("sendKeyDesc", msg("settings.sendKeyDesc"));
    setText("sendEnterLabel", msg("settings.sendEnter"));
    setText("sendCtrlEnterLabel", msg("settings.sendCtrlEnter"));
    setText("sendShiftEnterLabel", msg("settings.sendShiftEnter"));
    setText("aiSigninSettingLabel", msg("settings.aiSignin"));
    setText("aiSigninSettingDesc", msg("settings.aiSigninDesc"));
    if (openAiSigninBtn) openAiSigninBtn.textContent = msg("settings.openAiSignin");
    forgetTokenBtn.textContent = msg("settings.forgetToken");

    langSwitch.querySelectorAll<HTMLButtonElement>("button[data-lang]").forEach((b) => {
      if (b.dataset.lang === "ja") {
        b.textContent = msg("settings.languageJa");
      } else if (b.dataset.lang === "en") {
        b.textContent = msg("settings.languageEn");
      }
      b.setAttribute("aria-pressed", String(b.dataset.lang === settings.lang));
    });
    glide(langThumb, langSwitch.querySelector<HTMLElement>('[aria-pressed="true"]'));
  }

  return {
    overlay,
    closeBtn,
    open(opener) {
      setTab(activeTab);
      modals.open(overlay, opener);
    },
    openAiSignin(opener) {
      setTab("extensions");
      modals.open(overlay, opener);
    },
    syncAiSigninVisibility,
    destroy() {
      if (aiSigninVisible) {
        aiSigninVisible = false;
        options.onAiSigninClose?.();
      }
    },
    applyFontSize,
    applyTheme,
    applySendKey,
    applyI18n,
  };
}
