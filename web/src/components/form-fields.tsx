import { Field as FormischField } from "@formisch/solid/v2"
import { Show } from "solid-js"
import { Field, FieldDescription, FieldError, FieldLabel } from "~/components/ui/field"
import { Input } from "~/components/ui/input"
import { Switch } from "~/components/ui/switch"
import { Textarea } from "~/components/ui/textarea"
import { SimpleSelect, opts } from "~/components/simple-select"

// The wrappers deliberately take loosely typed form/path: the schema is checked where the form is created.
type AnyForm = any
type Path = readonly (string | number)[]

export type FieldProps = {
  form: AnyForm
  path: Path
  label: string
  hint?: string
  placeholder?: string
  type?: string
  autocomplete?: string
  class?: string
}

const idOf = (path: Path) => `f-${path.join("-")}`

export function TextField(props: FieldProps) {
  return (
    <FormischField of={props.form} path={props.path as never}>
      {(field: any) => (
        <Field class={props.class} data-invalid={!!field.errors}>
          <FieldLabel for={idOf(props.path)}>{props.label}</FieldLabel>
          <Input
            {...field.props}
            id={idOf(props.path)}
            type={props.type ?? "text"}
            value={field.input ?? ""}
            onValueChange={field.onInput}
            placeholder={props.placeholder}
            autocomplete={props.autocomplete ?? "off"}
            aria-invalid={field.errors ? "true" : undefined}
          />
          <Show when={props.hint && !field.errors}>
            <FieldDescription>{props.hint}</FieldDescription>
          </Show>
          <FieldError errors={field.errors?.map((message: string) => ({ message }))} />
        </Field>
      )}
    </FormischField>
  )
}

export function TextAreaField(props: FieldProps & { rows?: number }) {
  return (
    <FormischField of={props.form} path={props.path as never}>
      {(field: any) => (
        <Field class={props.class} data-invalid={!!field.errors}>
          <FieldLabel for={idOf(props.path)}>{props.label}</FieldLabel>
          <Textarea
            {...field.props}
            id={idOf(props.path)}
            rows={props.rows ?? 4}
            value={field.input ?? ""}
            placeholder={props.placeholder}
            aria-invalid={field.errors ? "true" : undefined}
            class="font-mono text-xs"
          />
          <FieldError errors={field.errors?.map((message: string) => ({ message }))} />
        </Field>
      )}
    </FormischField>
  )
}

export function SelectField(props: FieldProps & { options: readonly string[]; labels?: Record<string, string>; onValueChange?: (v: string) => void }) {
  return (
    <FormischField of={props.form} path={props.path as never}>
      {(field: any) => (
        <Field class={props.class} data-invalid={!!field.errors}>
          <FieldLabel for={idOf(props.path)}>{props.label}</FieldLabel>
          <SimpleSelect
            id={idOf(props.path)}
            value={field.input ?? ""}
            options={props.options.map(o => ({ value: o, label: props.labels?.[o] ?? (o === "" ? "(default)" : o) }))}
            onChange={(v: string) => {
              field.onInput(v)
              props.onValueChange?.(v)
            }}
            aria-label={props.label}
          />
          <Show when={props.hint && !field.errors}>
            <FieldDescription>{props.hint}</FieldDescription>
          </Show>
          <FieldError errors={field.errors?.map((message: string) => ({ message }))} />
        </Field>
      )}
    </FormischField>
  )
}

export function SwitchField(props: FieldProps) {
  return (
    <FormischField of={props.form} path={props.path as never}>
      {(field: any) => (
        <Field class={props.class} orientation="horizontal" data-invalid={!!field.errors}>
          <Switch
            id={idOf(props.path)}
            checked={!!field.input}
            onCheckedChange={(c: boolean) => field.onInput(c)}
            aria-label={props.label}
          />
          <FieldLabel for={idOf(props.path)}>{props.label}</FieldLabel>
          <FieldError errors={field.errors?.map((message: string) => ({ message }))} />
        </Field>
      )}
    </FormischField>
  )
}

export { opts }
