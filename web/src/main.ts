import "./styles/style.css";
import "./styles/connect.css";
import "./styles/mobile-shell.css";
import "./styles/mobile-content.css";
import "./styles/mobile-panels.css";
import { initUi } from "./layout";
import { type ChatUiController, mountChatUi, mountHistoryView } from "./chat";
import {
  ConnClient,
  fetchIndexHtml,
  isPlainHttp,
  loadSavedLang,
  mountConnectView,
  watchWebUpdate,
} from "./conn";
import { mountFilesUi, type FilesUiController } from "./files";
import { createConnStore } from "./core";
import { mountShellUi, type ShellUiController } from "./shell";
import {
  bindUiBridge,
  createUiClient,
  type UiBridgeController,
} from "./bridge";

// #9 の枠は body 直下の DOM を前提とし、#7 の接続画面はそこへ追加する。
const root = document.querySelector<HTMLElement>("#app") ?? document.body;
const initialLang = loadSavedLang(window.localStorage) ?? "ja";
document.documentElement.lang = initialLang;

const store = createConnStore({
  isPlainHttp: isPlainHttp(window.location),
  lang: initialLang,
});
const client = new ConnClient({ store });
export const uiClient = createUiClient(client);

let bridgeRef: UiBridgeController | null = null;
let chatUiRef: ChatUiController | null = null;
let filesUiRef: FilesUiController | null = null;

function handleOpenFile(path: string): void {
  if (!filesUiRef) return;
  void filesUiRef.openFile(path);
}

const threadEl = document.getElementById("thread");
const filesBodyEl = document.getElementById("filesBody");
const conflictModalEl = document.getElementById("fileConflictModal");

export const historyView = threadEl
  ? mountHistoryView({
      container: threadEl,
      transport: client,
      store,
      onOpenFile: handleOpenFile,
    })
  : null;

export const ui = initUi({
  client: uiClient,
  manageThread: !historyView,
  manageFiles: !(filesBodyEl && threadEl),
  onOpenFile: handleOpenFile,
  onSelectSession: (sessionId, repoId, branch) => {
    bridgeRef?.handleSelectSession(sessionId, repoId, branch);
  },
  onSend: (text) => {
    if (!text.startsWith("!")) {
      chatUiRef?.submit(text);
    }
  },
  onLangChange: (lang) => {
    store.setLang(lang);
  },
  onForgetToken: () => {
    bridgeRef?.handleForgetToken();
  },
  getHarnesses: () => store.getState().welcome?.capabilities ?? [],
  onProvidersChanged: () => {
    chatUiRef?.reloadModels();
  },
});

export const filesUi: FilesUiController | null =
  filesBodyEl && threadEl
    ? mountFilesUi({
        transport: {
          request: (type, data) => uiClient.request(type, data),
          onMessage: (listener) => client.onMessage(listener),
        },
        filesBodyEl,
        threadEl,
        conflictModalEl,
        getLang: () => ui.getSettings().lang,
        isConnected: () => store.getState().phase === "connected",
        isFilesOpen: () => ui.getSettings().filesOpen,
        setFilesOpen: (open) => {
          ui.setFilesOpen(open);
        },
        getHistoryMessages: () => historyView?.getMessages() ?? [],
      })
    : null;
filesUiRef = filesUi;


// #10 のシェル UI は ui を参照するため、initUi() の後に生成する。
export const shellUi: ShellUiController = mountShellUi({
  transport: client,
  getLang: () => ui.getSettings().lang,
  shouldSend: (e) => ui.shouldSend(e),
  isConnected: () => store.getState().phase === "connected",
});

// #17 のチャット UI は shellUi の後に生成し、! コマンドをシェル側へ優先させる。
const composerEl = document.getElementById("composer");
const inputEl = document.getElementById("input") as HTMLTextAreaElement | null;
const sendBtn = document.getElementById("send") as HTMLButtonElement | null;
const effortEl = document.getElementById("effort");
const effortBtn = document.getElementById("effortBtn") as HTMLButtonElement | null;
const effortMenu = document.getElementById("effortMenu");
const modelTextEl = document.getElementById("modelText");
const effortTextEl = document.getElementById("effortText");

export const chatUi: ChatUiController | null =
  threadEl &&
  composerEl &&
  inputEl &&
  sendBtn &&
  effortEl &&
  effortBtn &&
  effortMenu &&
  modelTextEl &&
  effortTextEl
    ? mountChatUi({
        transport: {
          request: (type, data) => uiClient.request(type, data),
          onMessage: (listener) => client.onMessage(listener),
        },
        threadEl,
        composerEl,
        inputEl,
        sendBtn,
        effortEl,
        effortBtn,
        effortMenu,
        modelTextEl,
        effortTextEl,
        compactBtn: document.getElementById("compactBtn") as HTMLButtonElement | null,
        compactLabelEl: document.getElementById("compactLabel"),
        attachBtn: document.getElementById("attachBtn") as HTMLButtonElement | null,
        getLang: () => ui.getSettings().lang,
        getSessionId: () => ui.getActiveSelection()?.sessionId ?? null,
        getRepoHarness: () => ui.getActiveRepoHarness(),
        isPlainHttp: () => store.getState().isPlainHttp,
        isConnected: () => store.getState().phase === "connected",
        getCapabilities: () => store.getState().welcome?.capabilities ?? [],
        getActiveRuns: () => store.getState().welcome?.activeRuns ?? [],
        getHistoryMessages: () => historyView?.getMessages() ?? [],
        reloadHistory: () => {
          historyView?.reload();
        },
        onOpenFile: handleOpenFile,
        onFocusThread: () => {
          window.focus();
          inputEl.focus();
        },
        onSelectThread: (sessionId) => {
          if (ui.getActiveSelection()?.sessionId !== sessionId) {
            void ui.openSession(sessionId);
          }
        },
        shouldSend: (e) => ui.shouldSend(e),
        onSlashCommand: (text) => ui.handleSlashCommand(text),
        getSlashSuggestions: (text) => ui.getSlashSuggestions(text),
        onHarnessSlashCommands: (commands) => ui.setHarnessSlashCommands(commands),
        getThreadLabel: (sessionId) =>
          sessionId && ui.getActiveSelection()?.sessionId !== sessionId
            ? ""
            : (ui.getActiveThreadLabel() ?? ui.getActiveSelection()?.sessionId ?? ""),
      })
    : null;
chatUiRef = chatUi;

export const bridge: UiBridgeController = bindUiBridge({
  client,
  ui,
  uiClient,
  store,
  historyView,
  shellUi,
  chatUi,
  filesUi,
  threadEl,
  manageThread: !historyView,
  hostLabel: window.location.host,
  localStorage: window.localStorage,
  sessionStorage: window.sessionStorage,
});
bridgeRef = bridge;

// ホストを更新したら、送っていない入力・保存していないファイルが無いときに新しい Web へ読み直す
watchWebUpdate({
  store,
  doc: document,
  fetchIndex: fetchIndexHtml,
  canReload: () => (inputEl?.value.trim() ?? "") === "" && !(filesUiRef?.hasUnsaved() ?? false),
  reload: () => window.location.reload(),
});

export const connectView = mountConnectView({
  root,
  client,
  store,
  localStorage: window.localStorage,
});

store.subscribe((state) => {
  document.documentElement.lang = state.lang;
  if (ui.getSettings().lang !== state.lang) {
    ui.setSettings({ lang: state.lang });
  }
  // setLang は送信ボタンの状態も整え直すので、接続状態が変わったときにもここで呼ぶ
  shellUi.setLang(state.lang);
  chatUi?.setLang(state.lang);
  chatUi?.setPlainHttp(state.isPlainHttp);
  filesUi?.setLang(state.lang);
});

// 通信が戻った・タブが見えた・Android アプリから復帰/ネットワーク変化の通知を受けたら、すぐつなぎ直す・疎通を確かめる（docs/design/03_architecture.md「Web」）
window.addEventListener("online", () => client.retryNow({ networkChanged: true }));
window.addEventListener("remoru:resume", () => client.retryNow({ networkChanged: true }));
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible") client.retryNow();
});

client.start();
