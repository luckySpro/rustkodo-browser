export function bytes(n: number | undefined | null): string {
  if (!n || n < 0) return "0 B";
  const u = ["B", "KB", "MB", "GB", "TB", "PB"];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < u.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 100 || i === 0 ? v.toFixed(0) : v.toFixed(1)} ${u[i]}`;
}

export function num(n: number | undefined | null): string {
  return (n ?? 0).toLocaleString();
}

export function date(ms: number | undefined | null): string {
  if (!ms) return "—";
  const d = new Date(ms);
  const p = (x: number) => String(x).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

export function duration(sec: number, t: (k: string, v: Record<string, unknown>) => string): string {
  if (!isFinite(sec) || sec <= 0) return "—";
  if (sec < 60) return t("units.eta.s", { n: Math.ceil(sec) });
  if (sec < 3600) return t("units.eta.m", { n: Math.ceil(sec / 60) });
  return t("units.eta.h", { n: (sec / 3600).toFixed(1) });
}

export function baseName(key: string): string {
  const k = key.endsWith("/") ? key.slice(0, -1) : key;
  return k.slice(k.lastIndexOf("/") + 1);
}

export function pct(a: number, b: number): number {
  if (!b) return 0;
  return Math.min(100, Math.max(0, (a / b) * 100));
}
