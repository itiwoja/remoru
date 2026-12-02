import "./connect.css";
import { ConnClient, isPlainHttp, loadSavedLang } from "./conn";
import { mountConnectView } from "./connect";
import { createConnStore } from "./state";

const app = document.querySelector<HTMLDivElement>("#app");

if (app) {
  const initialLang = loadSavedLang(window.localStorage) ?? "ja";
  document.documentElement.lang = initialLang;

  const store = createConnStore({
    isPlainHttp: isPlainHttp(window.location),
    lang: initialLang,
  });

  const client = new ConnClient({
    store,
  });

  mountConnectView({
    root: app,
    client,
    store,
    localStorage: window.localStorage,
  });

  client.start();
}
