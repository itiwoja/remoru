import "./style.css";
import "./connect.css";
import { initUi } from "./ui";
import { mountAiSignin, type AiSigninController } from "./ai-signin";
import { ConnClient, isPlainHttp, loadSavedLang } from "./conn";
import { mountConnectView } from "./connect";
import { createConnStore } from "./state";
import { mountShellUi, type ShellUiController } from "./shell-ui";
import { mountHistoryView } from "./history";
import type { AiSigninBeginResponse, AiSigninStatusResponse } from "./protocol.gen";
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

const threadEl = document.getElementById("thread");

export const historyView = threadEl
  ? mountHistoryView({
      container: threadEl,
      transport: client,
      store,
    })
  : null;

let bridgeRef: UiBridgeController | null = null;
let aiSigninRef: AiSigninController | null = null;
export const ui = initUi({
  client: uiClient,
  manageThread: !historyView,
  onSelectSession: (sessionId, repoId, branch) => {
    bridgeRef?.handleSelectSession(sessionId, repoId, branch);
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

const aiSigninRoot = document.getElementById("aiSigninSection");
export const aiSignin: AiSigninController | null = aiSigninRoot
  ? mountAiSignin({
      root: aiSigninRoot,
      lang: ui.getSettings().lang,
      isPlainHttp: store.getState().isPlainHttp,
      isConnected: () => store.getState().phase === "connected",
      client: {
        getStatus: () => uiClient.request<AiSigninStatusResponse>("ai.signin.status", {}),
        beginSignin: (req) =>
          uiClient.request<AiSigninBeginResponse | AiSigninStatusResponse>("ai.signin.begin", req),
        submitToken: (req) => uiClient.request<AiSigninStatusResponse>("ai.signin.token", req),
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
});

export const bridge: UiBridgeController = bindUiBridge({
  client,
  ui,
  uiClient,
  store,
  historyView,
  shellUi,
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
  shellUi.setLang(state.lang);
  aiSignin?.setLang(state.lang);
  aiSignin?.setPlainHttp(state.isPlainHttp);
});

client.start();
