import { Loading, Show, createEffect, onSettled } from "solid-js"
import type { JSX } from "@solidjs/web"
import { useLocation, useNavigate } from "@solidjs/router"
import { useQueryClient } from "@tanstack/solid-query"
import { useMe } from "~/api/queries"
import { UNAUTHORIZED_EVENT } from "~/api/client"
import { LiveProvider } from "~/lib/live"
import { Shell } from "~/components/shell"
import { Skeleton } from "~/components/ui/skeleton"

const AUTH_PAGES = ["/login", "/register"]

/** Route guard + layout: auth pages render bare, everything else needs a session. */
export function Root(props: { children?: JSX.Element }) {
  const loc = useLocation()
  const navigate = useNavigate()
  const qc = useQueryClient()
  const me = useMe()
  const onAuthPage = () => AUTH_PAGES.includes(loc.pathname)

  createEffect(
    () => ({ authed: me.isSuccess, failed: me.isError, auth: onAuthPage() }),
    ({ authed, failed, auth }) => {
      if (failed && !auth) navigate("/login", { replace: true })
      else if (authed && auth) navigate("/", { replace: true })
    }
  )
  onSettled(() => {
    const onUnauthorized = () => void qc.invalidateQueries({ queryKey: ["/api/v1/auth/me"] })
    window.addEventListener(UNAUTHORIZED_EVENT, onUnauthorized)
    return () => window.removeEventListener(UNAUTHORIZED_EVENT, onUnauthorized)
  })

  return (
    <Show when={!onAuthPage()} fallback={props.children}>
      <Show when={me.isSuccess} fallback={<Skeleton class="m-6 h-[60vh]" />}>
        <LiveProvider>
          <Shell user={me.data}>
            <Loading fallback={<Skeleton class="h-64 w-full" />}>{props.children}</Loading>
          </Shell>
        </LiveProvider>
      </Show>
    </Show>
  )
}
