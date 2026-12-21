import { createI18n } from "vue-i18n";
import zhCN from "./zh-CN";
import zhTW from "./zh-TW";
import en from "./en";
import ja from "./ja";

export const LANGS = [
  { id: "zh-CN", label: "简体中文" },
  { id: "zh-TW", label: "繁體中文" },
  { id: "en", label: "English" },
  { id: "ja", label: "日本語" },
];

export function systemLang(): string {
  const l = (navigator.language || "zh-CN").toLowerCase();
  if (l.startsWith("zh")) return l.includes("tw") || l.includes("hk") || l.includes("hant") ? "zh-TW" : "zh-CN";
  if (l.startsWith("ja")) return "ja";
  if (l.startsWith("en")) return "en";
  return "zh-CN";
}

export const i18n = createI18n({
  legacy: false,
  locale: systemLang(),
  fallbackLocale: "zh-CN",
  messages: { "zh-CN": zhCN, "zh-TW": zhTW, en, ja },
});

export function setLang(pref: string) {
  const lang = pref === "system" || !pref ? systemLang() : pref;
  i18n.global.locale.value = lang as "zh-CN";
  document.documentElement.lang = lang;
}
