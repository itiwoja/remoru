import type { Envelope } from "./protocol.gen";
import { t } from "./i18n";

const app = document.querySelector<HTMLDivElement>("#app")!;
app.textContent = t("ja", "chat.empty");

// 土台の確認用。接続は M1 で conn に書く
export const hello: Envelope = {
  v: 1, id: "c-000001", type: "conn.hello", ref: null, seq: null, data: {}, error: null,
};
