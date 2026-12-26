const dash = "—"
const ok = (n: number | null | undefined): n is number => typeof n === "number" && Number.isFinite(n)

export const num = (n: number | null | undefined, digits = 2) =>
  ok(n) ? n.toLocaleString("en-US", { minimumFractionDigits: digits, maximumFractionDigits: digits }) : dash
export const int = (n: number | null | undefined) => (ok(n) ? Math.round(n).toLocaleString("en-US") : dash)
export const pct = (n: number | null | undefined, digits = 1) => (ok(n) ? `${(n * 100).toFixed(digits)}%` : dash)
/** Price with adaptive precision: small prices keep more decimals. */
export const price = (n: number | null | undefined) =>
  ok(n) ? n.toLocaleString("en-US", { maximumFractionDigits: Math.abs(n) >= 100 ? 2 : Math.abs(n) >= 1 ? 4 : 8 }) : dash

export const parseTime = (t: string | number | null | undefined): number | null => {
  if (t === null || t === undefined) return null
  const ms = typeof t === "number" ? (t < 1e11 ? t * 1000 : t) : Date.parse(t)
  return Number.isFinite(ms) ? ms : null
}

export const date = (t: string | number | null | undefined) => {
  const ms = parseTime(t)
  return ms === null ? dash : new Date(ms).toLocaleDateString("en-GB", { day: "2-digit", month: "short", year: "numeric" })
}
export const dateTime = (t: string | number | null | undefined) => {
  const ms = parseTime(t)
  return ms === null
    ? dash
    : new Date(ms).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" })
}

export function ago(t: string | number | null | undefined): string {
  const ms = parseTime(t)
  if (ms === null) return dash
  const s = Math.max(0, (Date.now() - ms) / 1000)
  if (s < 60) return "just now"
  if (s < 3600) return `${Math.floor(s / 60)}m ago`
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`
  return `${Math.floor(s / 86400)}d ago`
}

export const signClass = (n: number | null | undefined) =>
  !ok(n) || n === 0 ? "text-muted-foreground" : n > 0 ? "text-emerald-600 dark:text-emerald-400" : "text-rose-600 dark:text-rose-400"
