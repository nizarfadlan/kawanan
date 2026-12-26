import { For } from "solid-js"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "~/components/ui/select"

export type Opt = { value: string; label: string }

/** Thin wrapper over the Solid UI Select for plain string options. */
export function SimpleSelect(props: {
  value: string
  options: readonly Opt[]
  onChange: (value: string) => void
  placeholder?: string
  class?: string
  size?: "sm" | "default"
  "aria-label"?: string
  id?: string
}) {
  return (
    <Select<Opt>
      value={props.options.find(o => o.value === props.value) ?? null}
      onValueChange={o => o && props.onChange(o.value)}
      itemToLabel={o => o.label}
      itemToValue={o => o.value}
      placeholder={props.placeholder}
    >
      <SelectTrigger id={props.id} size={props.size} class={props.class ?? "w-full"} aria-label={props["aria-label"]}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <For each={props.options}>
          {o => (
            <SelectItem value={o} label={o.label}>
              {o.label}
            </SelectItem>
          )}
        </For>
      </SelectContent>
    </Select>
  )
}

export const opts = (values: readonly string[]): Opt[] => values.map(v => ({ value: v, label: v }))
