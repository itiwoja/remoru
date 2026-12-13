// テスト用の偽の Pi の SDK（ModelRuntime だけ）。login.mjs が呼ぶものだけを持つ。
import { writeFileSync } from "node:fs";

export class ModelRuntime {
  static async create(options) {
    return new ModelRuntime(options);
  }
  constructor(options) {
    this.options = options;
  }
  getProviders() {
    return [
      { id: "openai-codex", name: "OpenAI Codex", auth: { oauth: { name: "OpenAI (ChatGPT Plus/Pro)" } } },
      { id: "anthropic", name: "Anthropic", auth: { oauth: { name: "Anthropic (Claude Pro/Max)" }, apiKey: {} } },
      { id: "github-copilot", name: "GitHub Copilot", auth: { oauth: { loginLabel: "Sign in with GitHub" } } },
      { id: "openai", name: "OpenAI", auth: { apiKey: {} } },
    ];
  }
  async login(providerId, type, interaction) {
    const method = await interaction.prompt({
      type: "select",
      message: "Select login method:",
      options: [
        { id: "browser", label: "Browser" },
        { id: "device", label: "Device code" },
      ],
    });
    if (method === "device") {
      interaction.notify({ type: "device_code", userCode: "WXYZ", verificationUri: "https://example.com/device" });
    } else {
      interaction.notify({ type: "auth_url", url: "javascript:alert(1)" });
      interaction.notify({ type: "auth_url", url: "https://example.com/authorize", instructions: "open it" });
    }
    interaction.notify({ type: "progress", message: "Waiting..." });
    const code = await interaction.prompt({ type: "manual_code", message: "Paste the code" });
    if (code === "bad") throw new Error("invalid code\nsecond line");
    writeFileSync(this.options.authPath, JSON.stringify({ [providerId]: { type: type, access: "a", refresh: "r" } }));
  }
  async refresh() {
    return { aborted: false, errors: new Map() };
  }
}
