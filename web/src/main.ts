import "./styles/style.css";
import "./styles/connect.css";
import { initUi } from "./layout";
import { mountAiSignin, type AiSigninController } from "./ai-signin";
import { type ChatUiController, mountChatUi, mountHistoryView } from "./chat";
import { ConnClient, isPlainHttp, loadSavedLang, mountConnectView } from "./conn";
import { mountFilesUi, type FilesUiController } from "./files";
import { createConnStore } from "./core";
import { mountShellUi, type ShellUiController } from "./shell";
import type {
  AiSigninBeginResponse,
  AiSigninStatusResponse,
} from "./protocol.gen";
import {
  AI_SIGNIN_REQUEST_TIMEOUT_MS,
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
let aiSigninRef: AiSigninController | null = null;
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
  onForgetToken: () => {
    bridgeRef?.handleForgetToken();
  },
  onLangChange: (lang) => {
    store.setLang(lang);
  },
  onAiSigninOpen: () => {
    aiSigninRef?.onOpen();
  },
  onAiSigninClose: () => {
    aiSigninRef?.onClose();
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

const aiSigninRoot = document.getElementById("aiSigninSection");
export const aiSignin: AiSigninController | null = aiSigninRoot
  ? mountAiSignin({
      root: aiSigninRoot,
      lang: ui.getSettings().lang,
      isPlainHttp: store.getState().isPlainHttp,
      isConnected: () => store.getState().phase === "connected",
      onStatusChange: (statuses) => {
        chatUiRef?.handleEnvelope({
          v: 1,
          id: "local-signin",
          type: "ai.signin.status",
          ref: null,
          seq: null,
          data: { statuses },
          error: null,
        });
      },
      client: {
        getStatus: () => uiClient.request<AiSigninStatusResponse>("ai.signin.status", {}),
        beginSignin: (req) =>
          uiClient.request<AiSigninBeginResponse | AiSigninStatusResponse>("ai.signin.begin", req, {
            timeoutMs: AI_SIGNIN_REQUEST_TIMEOUT_MS,
          }),
        submitToken: (req) =>
          uiClient.request<AiSigninStatusResponse>("ai.signin.token", req, {
            timeoutMs: AI_SIGNIN_REQUEST_TIMEOUT_MS,
          }),
      },
    })
  : null;
aiSigninRef = aiSignin;

client.onMessage((env) => {
  aiSignin?.handleEnvelope(env);
});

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
        onOpenSignin: () => {
          ui.openAiSigninModal();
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
  aiSignin?.setLang(state.lang);
  aiSignin?.setPlainHttp(state.isPlainHttp);
});

// 通信が戻った・タブが見えたら、再接続の待ちを打ち切ってすぐつなぎ直す（docs/design/03_architecture.md「Web」）
window.addEventListener("online", () => client.retryNow());
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible") client.retryNow();
});

client.start();
