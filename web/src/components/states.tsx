import { Errored, Loading, Show } from "solid-js"
import type { JSX } from "@solidjs/web"
import { Button } from "~/components/ui/button"
import { Skeleton } from "~/components/ui/skeleton"
import { Icon, type IconName } from "~/components/icon"
import { errorMessage } from "~/api/client"

export function Empty(props: { title: string; hint?: string; icon?: IconName; children?: JSX.Element }) {
  return (
    <div class="flex flex-col items-center justify-center gap-2 rounded-xl border border-dashed px-6 py-12 text-center">
      <Icon name={props.icon ?? "inbox"} class="size-6 text-muted-foreground" />
      <p class="text-sm font-medium">{props.title}</p>
      {props.hint && <p class="max-w-sm text-sm text-muted-foreground">{props.hint}</p>}
      {props.children}
    </div>
  )
}

export function ErrorState(props: { error: unknown; retry?: () => void }) {
  return (
    <div role="alert" class="flex flex-col items-center gap-2 rounded-xl border border-destructive/30 bg-destructive/5 px-6 py-10 text-center">
      <Icon name="alert" class="size-6 text-destructive" />
      <p class="text-sm font-medium">Could not load this</p>
      <p class="max-w-md text-sm text-muted-foreground">{errorMessage(props.error)}</p>
      {props.retry && (
        <Button variant="outline" size="sm" onClick={props.retry}>
          <Icon name="refresh" /> Retry
        </Button>
      )}
    </div>
  )
}

export function TableSkeleton(props: { rows?: number }) {
  return (
    <div class="space-y-2" aria-busy="true" aria-label="Loading">
      <Skeleton class="h-8 w-full" />
      {Array.from({ length: props.rows ?? 6 }, () => (
        <Skeleton class="h-6 w-full" />
      ))}
    </div>
  )
}

export function CardSkeleton(props: { class?: string }) {
  return <Skeleton class={props.class ?? "h-24 w-full"} />
}

/**
 * Error + loading boundary for any query-backed view. Children read `query.data`,
 * which suspends into the Loading fallback and rejects into the Errored fallback.
 */
export function Boundary(props: {
  fallback?: JSX.Element
  retry?: () => void
  children: JSX.Element
}) {
  return (
    <Errored fallback={(err, reset) => <ErrorState error={err()} retry={() => { props.retry?.(); reset() }} />}>
      <Loading fallback={props.fallback ?? <TableSkeleton />}>{props.children}</Loading>
    </Errored>
  )
}

export function PageHeader(props: { title: string; description?: string; children?: JSX.Element }) {
  return (
    <div class="flex flex-wrap items-end justify-between gap-3 pb-5">
      <div>
        <h1 class="text-xl font-semibold tracking-tight">{props.title}</h1>
        {props.description && <p class="mt-0.5 text-sm text-muted-foreground">{props.description}</p>}
      </div>
      <div class="flex items-center gap-2">{props.children}</div>
    </div>
  )
}

/** Query-backed view with all three states: skeleton while loading, error with retry, empty hint. */
export function QueryView<T>(props: {
  query: { readonly data: T; refetch: () => unknown }
  skeleton?: JSX.Element
  empty?: JSX.Element
  isEmpty?: (data: T) => boolean
  children: (data: () => T) => JSX.Element
}) {
  const isEmpty = (d: T) => (props.isEmpty ? props.isEmpty(d) : Array.isArray(d) && d.length === 0)
  return (
    <Boundary retry={() => props.query.refetch()} fallback={props.skeleton}>
      <Show when={!isEmpty(props.query.data)} fallback={props.empty ?? <Empty title="Nothing here yet" />}>
        {props.children(() => props.query.data)}
      </Show>
    </Boundary>
  )
}
