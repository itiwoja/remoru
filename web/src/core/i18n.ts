import ja from "../../../i18n/ja.json";
import en from "../../../i18n/en.json";

export type Lang = "ja" | "en";
export type Key = keyof typeof ja;

const dicts: Record<Lang, Record<Key, string>> = { ja, en };

export function t(lang: Lang, key: Key): string {
  return dicts[lang][key];
}
