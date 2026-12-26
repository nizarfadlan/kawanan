import * as v from "valibot"

export type Rule = { min?: number; max?: number; gt?: number; lt?: number; int?: boolean }

function rangeText(r: Rule): string {
  const lo = r.min !== undefined ? `[${r.min}` : r.gt !== undefined ? `(${r.gt}` : ""
  const hi = r.max !== undefined ? `${r.max}]` : r.lt !== undefined ? `${r.lt})` : ""
  return lo || hi ? ` in ${lo || "(-∞"}, ${hi || "∞)"}` : ""
}

const inRange = (n: number, r: Rule) =>
  (r.min === undefined || n >= r.min) &&
  (r.max === undefined || n <= r.max) &&
  (r.gt === undefined || n > r.gt) &&
  (r.lt === undefined || n < r.lt) &&
  (!r.int || Number.isInteger(n))

const rangeMessage = (label: string, r: Rule) => `${label} must be ${r.int ? "a whole number" : "a number"}${rangeText(r)}`

/** Number typed into a text input: string in, number out. Same ranges as the Rust config validation. */
export const num = (label: string, r: Rule = {}) =>
  v.pipe(
    v.string(),
    v.trim(),
    v.nonEmpty(`${label} is required`),
    v.transform(Number),
    v.number(`${label} must be a number`),
    v.finite(`${label} must be finite`),
    v.check(n => inRange(n, r), rangeMessage(label, r))
  )

/** Optional number: empty string → null. */
export const optNum = (label: string, r: Rule = {}) =>
  v.pipe(
    v.string(),
    v.trim(),
    v.transform(s => (s === "" ? null : Number(s))),
    v.check(n => n === null || (Number.isFinite(n) && inRange(n, r)), rangeMessage(label, r))
  )

export const optStr = v.pipe(
  v.string(),
  v.trim(),
  v.transform(s => (s === "" ? null : s))
)

export const strList = (label: string) =>
  v.pipe(
    v.string(),
    v.transform(s => s.split(/[\s,]+/).filter(Boolean)),
    v.minLength(1, `${label}: at least one entry is required`)
  )

export const email = v.pipe(v.string(), v.trim(), v.toLowerCase(), v.email("Enter a valid email address"))
