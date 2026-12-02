import "./style.css";
import "./connect.css";
import { initUi } from "./ui";
import { ConnClient, isPlainHttp, loadSavedLang } from "./conn";
import { mountConnectView } from "./connect";
import { createConnStore } from "./state";
import { mountShellUi } from "./shell-ui";

// #9 の枠は body 直下の DOM を前提とし、#7 の接続画面はそこへ追加する。
const root = document.querySelector<HTMLElement>("#app") ?? document.body;
const initialLang = loadSavedLang(window.localStorage) ?? "ja";
document.documentElement.lang = initialLang;

const store = createConnStore({
  isPlainHttp: isPlainHttp(window.location),
  lang: initialLang,
});
const client = new ConnClient({ store });

export const ui = initUi();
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

client.start();
