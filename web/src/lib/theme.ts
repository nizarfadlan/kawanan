import { createSignal } from "solid-js"

const KEY = "kwn-theme"
const [dark, setDark] = createSignal(typeof document !== "undefined" && document.documentElement.classList.contains("dark"))

export const isDark = dark
export function toggleTheme() {
  const next = !dark()
  document.documentElement.classList.toggle("dark", next)
  try {
    localStorage.setItem(KEY, next ? "dark" : "light")
  } catch {}
  setDark(next)
}
