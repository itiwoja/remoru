import "./style.css";
import "./connect.css";
import { initUi } from "./ui";
import { ConnClient, isPlainHttp, loadSavedLang } from "./conn";
import { mountConnectView } from "./connect";
import { createConnStore } from "./state";
import { mountShellUi } from "./shell-ui";
import { mountHistoryView } from "./history";

// #9 の枠は body 直下の DOM を前提とし、#7 の接続画面はそこへ追加する。
const root = document.querySelector<HTMLElement>("#app") ?? document.body;
const initialLang = loadSavedLang(window.localStorage) ?? "ja";
document.documentElement.lang = initialLang;

const store = createConnStore({
  isPlainHttp: isPlainHttp(window.location),
  lang: initialLang,
});
const client = new ConnClient({ store });

const threadEl = document.getElementById("thread");
export const historyView = threadEl
  ? mountHistoryView({
      container: threadEl,
      transport: client,
      store,
    })
  : null;
export const ui = initUi({
  manageThread: !historyView,
  onSelectSession: (sessionId) => {
    if (!historyView) return;
    if (sessionId) {
      historyView.load(sessionId);
    } else {
      historyView.clear();
    }
  },
  onLangChange: (lang) => {
    store.setLang(lang);
  },
});
// #10 のシェル UI は ui を参照するため、initUi() の後に生成する。
export const shellUi = mountShellUi({
  transport: client,
  getLang: () => ui.getSettings().lang,
  shouldSend: (e) => ui.shouldSend(e),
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
});

client.start();
