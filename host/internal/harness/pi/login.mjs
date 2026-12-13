// Pi の SDK（ModelRuntime）でアカウントのログインを行う補助スクリプト。ホストが `node --input-type=module -e` で動かす。
//
// 引数：<Pi のパッケージのディレクトリ> <agent-dir> list
//       <Pi のパッケージのディレクトリ> <agent-dir> login <providerId>
// 標準出力（1 行 1 JSON）：
//   list  → {"t":"providers","providers":[{"id","name","label"}]}
//   login → {"t":"step","step":{...}} を何度か、最後に {"t":"done"} か {"t":"error","message"}
// 標準入力（1 行 1 JSON）：{"promptId","value"}。閉じたらログインを取り消す。
import { createInterface } from "node:readline";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const [pkgDir, agentDir, mode, providerId] = process.argv.slice(1);
const out = (msg) => process.stdout.write(`${JSON.stringify(msg)}\n`);
const str = (v) => (typeof v === "string" ? v : "");

const { ModelRuntime } = await import(pathToFileURL(join(pkgDir, "dist", "index.js")).href);
const runtime = await ModelRuntime.create({
  authPath: join(agentDir, "auth.json"),
  modelsPath: join(agentDir, "models.json"),
  allowModelNetwork: false,
});

if (mode === "list") {
  const providers = [];
  for (const p of runtime.getProviders()) {
    const oauth = p.auth?.oauth;
    if (oauth) providers.push({ id: str(p.id), name: str(p.name), label: str(oauth.name) || str(oauth.loginLabel) || str(p.name) });
  }
  out({ t: "providers", providers });
  process.exit(0);
}

if (mode !== "login" || !providerId) {
  out({ t: "error", message: "usage: list | login <providerId>" });
  process.exit(2);
}

const controller = new AbortController();
const pending = new Map();
let seq = 0;

const rl = createInterface({ input: process.stdin });
rl.on("line", (line) => {
  let msg;
  try {
    msg = JSON.parse(line);
  } catch {
    return;
  }
  const p = pending.get(msg?.promptId);
  if (p && typeof msg.value === "string") {
    pending.delete(msg.promptId);
    p.resolve(msg.value);
  }
});
rl.on("close", () => controller.abort());

const interaction = {
  signal: controller.signal,
  prompt(prompt) {
    const promptId = `p${++seq}`;
    const input = prompt.type === "secret" ? "secret" : prompt.type === "select" ? "select" : "text";
    const options = prompt.type === "select" ? prompt.options.map((o) => ({ id: str(o.id), label: str(o.label), description: str(o.description) })) : [];
    return new Promise((resolve, reject) => {
      const close = () => {
        if (!pending.delete(promptId)) return;
        out({ t: "step", step: { kind: "prompt_closed", promptId } });
        reject(new Error("Login cancelled"));
      };
      pending.set(promptId, { resolve });
      for (const signal of [controller.signal, prompt.signal]) {
        if (!signal) continue;
        if (signal.aborted) return close();
        signal.addEventListener("abort", close, { once: true });
      }
      out({ t: "step", step: { kind: "prompt", promptId, input, message: str(prompt.message), placeholder: str(prompt.placeholder), options } });
    });
  },
  notify(event) {
    switch (event.type) {
      case "auth_url":
        out({ t: "step", step: { kind: "url", url: str(event.url), instructions: str(event.instructions) } });
        break;
      case "device_code":
        out({ t: "step", step: { kind: "device_code", url: str(event.verificationUri), code: str(event.userCode) } });
        break;
      case "info":
        out({ t: "step", step: { kind: "info", message: str(event.message), links: (event.links ?? []).map((l) => ({ url: str(l.url), label: str(l.label) })) } });
        break;
      default:
        out({ t: "step", step: { kind: "progress", message: str(event.message) } });
    }
  },
};

try {
  const provider = runtime.getProviders().find((p) => p.id === providerId);
  if (!provider?.auth?.oauth) throw new Error(`no account login: ${providerId}`);
  await runtime.login(providerId, "oauth", interaction);
  try {
    // 動的なモデル一覧はログインのあとの初回に取る（`pi auth login` と同じ）
    await runtime.refresh({ providers: [providerId], signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15_000)]) });
  } catch {
    // 取れなくても次の起動で取り直す
  }
  out({ t: "done" });
} catch (error) {
  out({ t: controller.signal.aborted ? "cancelled" : "error", message: error instanceof Error ? error.message : String(error) });
}
process.exit(0);
