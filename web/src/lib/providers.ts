// 平台目录与 Rust 端共用同一份数据（crates/kodo-client/src/providers.json）。
import catalog from "../../../crates/kodo-client/src/providers.json";
import type { Profile } from "./api";
import { activeProfile } from "./store";

export interface Provider {
  id: string;
  zh: string;
  en: string;
  endpoint: string;
  endpoint_placeholder?: string;
  storage_classes: number[];
  ak: string;
  sk: string;
  regions: { id: string; zh: string; en: string }[];
}

export const providers = catalog as Provider[];

export const isQiniu = (p?: Profile | null) => p?.mode !== "s3";
export const providerOf = (p?: Profile | null) =>
  isQiniu(p) ? undefined : providers.find((x) => x.id === (p?.provider ?? "custom")) ?? providers.find((x) => x.id === "custom");

/** 当前账号可选的存储类型；七牛为标准、低频、归档直读、归档、深度归档。 */
export const storageClasses = () => providerOf(activeProfile.value)?.storage_classes ?? [0, 1, 4, 2, 3];

/** 需要先解冻才能下载的类型。 */
export const isFrozen = (c: number) => c === 2 || c === 3 || c === 7;

/** 按界面语言取平台、区域的名称。 */
export const localName = (x: { zh: string; en: string }, locale: string) => (locale.startsWith("zh") ? x.zh : x.en);
