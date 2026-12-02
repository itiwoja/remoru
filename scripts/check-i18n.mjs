// i18n/ja.json と i18n/en.json のキーがそろっているか調べる。そろっていなければ終了コード 1。
import { readFileSync } from "node:fs";
const load = (lang) => JSON.parse(readFileSync(new URL(`../i18n/${lang}.json`, import.meta.url), "utf8"));
const ja = load("ja"), en = load("en");
const missing = [
  ...Object.keys(ja).filter((k) => !(k in en)).map((k) => `en にない: ${k}`),
  ...Object.keys(en).filter((k) => !(k in ja)).map((k) => `ja にない: ${k}`),
  ...Object.entries({ ...ja, ...en }).filter(([, v]) => typeof v !== "string").map(([k]) => `値が文字列でない: ${k}`),
];
if (missing.length) { console.error(missing.join("\n")); process.exit(1); }
console.log(`i18n OK（${Object.keys(ja).length} キー）`);
