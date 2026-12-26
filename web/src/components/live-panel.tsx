import { For, Show } from "solid-js"
import { Badge } from "~/components/ui/badge"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "~/components/ui/card"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { PassBadge, StatusBadge } from "~/components/bits"
import { Empty } from "~/components/states"
import { FUNNEL_LABELS, totalFunnel, useLive } from "~/lib/live"
import { num, price, signClass } from "~/lib/format"

function Funnel() {
  const live = useLive()!
  const counts = () => totalFunnel(live.state)
  const top = () => Math.max(1, counts()[0] ?? 0)
  return (
    <div class="space-y-1.5">
      <For each={FUNNEL_LABELS}>
        {(label, i) => (
          <div class="grid grid-cols-[9.5rem_1fr_3rem] items-center gap-2 text-xs">
            <span class="truncate text-muted-foreground">{label}</span>
            <div class="h-2 overflow-hidden rounded-full bg-muted">
              <div
                class={["h-full rounded-full transition-all", i() === FUNNEL_LABELS.length - 1 ? "bg-emerald-500" : "bg-sky-500"]}
                style={{ width: `${Math.min(100, ((counts()[i()] ?? 0) / top()) * 100)}%` }}
              />
            </div>
            <span class="text-right tabular-nums">{counts()[i()] ?? 0}</span>
          </div>
        )}
      </For>
    </div>
  )
}

export function LivePanel(props: { huntId?: string }) {
  const live = useLive()!
  const foreign = () => !!props.huntId && !!live.state.huntId && live.state.huntId !== props.huntId
  return (
    <Card>
      <CardHeader>
        <CardTitle class="flex items-center gap-2">
          Live hunt
          <Show when={live.state.status !== "idle"}>
            <StatusBadge status={live.state.status === "finished" ? (live.state.finalStatus ?? "finished") : "running"} />
          </Show>
          <Show when={!live.connected()}>
            <Badge variant="outline">stream offline</Badge>
          </Show>
        </CardTitle>
        <CardDescription>
          <Show when={live.state.runId !== null} fallback="Waiting for a run. Press “Run now” to watch the swarm work.">
            Run #{live.state.runId} · {live.state.symbols.join(", ")}
            <Show when={live.state.status === "finished"}>
              {" "}· {live.state.tested} tested, {live.state.winnerCount} winners
            </Show>
          </Show>
        </CardDescription>
      </CardHeader>
      <CardContent>
        <Show
          when={live.state.status !== "idle" && !foreign()}
          fallback={<Empty title={foreign() ? "Another hunt is running" : "No live run"} hint={foreign() ? "Its progress shows on that hunt's page." : "Events stream here as soon as a run starts."} icon="target" />}
        >
          <div class="space-y-5">
            <Show when={Object.keys(live.state.prices).length > 0}>
              <div class="flex flex-wrap gap-2">
                <For each={Object.entries(live.state.prices)}>
                  {([symbol, p]) => (
                    <div class="rounded-lg border px-3 py-1.5 text-xs">
                      <span class="font-medium">{symbol}</span>{" "}
                      <span class={["tabular-nums", signClass(p.price - p.prev)]}>{price(p.price)}</span>
                    </div>
                  )}
                </For>
              </div>
            </Show>

            <div class="grid gap-5 xl:grid-cols-2">
              <div>
                <h3 class="mb-2 text-xs font-semibold uppercase tracking-wide text-muted-foreground">Agent swarm</h3>
                <Show when={Object.keys(live.state.agents).length > 0} fallback={<p class="text-sm text-muted-foreground">No agent activity yet.</p>}>
                  <Table>
                    <TableHeader>
                      <TableRow>
                        <TableHead>Agent</TableHead>
                        <TableHead>State</TableHead>
                        <TableHead class="text-right">Ideas</TableHead>
                        <TableHead>Latest</TableHead>
                      </TableRow>
                    </TableHeader>
                    <TableBody>
                      <For each={Object.values(live.state.agents)}>
                        {a => (
                          <TableRow>
                            <TableCell class="whitespace-nowrap">
                              <span class="font-medium">{a.agent}</span> <span class="text-muted-foreground">{a.symbol}</span>
                            </TableCell>
                            <TableCell>
                              <span class="inline-flex items-center gap-1.5">
                                <span class={["size-1.5 rounded-full", a.state === "thinking" ? "animate-pulse bg-amber-500" : "bg-emerald-500"]} />
                                {a.state}
                              </span>
                            </TableCell>
                            <TableCell class="text-right tabular-nums">{a.ideas}</TableCell>
                            <TableCell class="max-w-56 truncate text-muted-foreground">{a.latest ?? "—"}</TableCell>
                          </TableRow>
                        )}
                      </For>
                    </TableBody>
                  </Table>
                </Show>
              </div>
              <div>
                <h3 class="mb-2 text-xs font-semibold uppercase tracking-wide text-muted-foreground">Robustness gate</h3>
                <Funnel />
              </div>
            </div>

            <div class="grid gap-5 xl:grid-cols-2">
              <div>
                <h3 class="mb-2 text-xs font-semibold uppercase tracking-wide text-muted-foreground">Backtest feed</h3>
                <Show when={live.state.feed.length > 0} fallback={<p class="text-sm text-muted-foreground">No backtests yet.</p>}>
                  <div class="max-h-72 overflow-y-auto">
                    <Table>
                      <TableHeader>
                        <TableRow>
                          <TableHead>Strategy</TableHead>
                          <TableHead class="text-right">SR in</TableHead>
                          <TableHead class="text-right">SR oos</TableHead>
                          <TableHead class="text-right">DSR</TableHead>
                          <TableHead />
                        </TableRow>
                      </TableHeader>
                      <TableBody>
                        <For each={live.state.feed.slice(0, 40)}>
                          {e => (
                            <TableRow title={e.reason ?? undefined}>
                              <TableCell class="max-w-44 truncate">
                                {e.name} <span class="text-muted-foreground">{e.symbol}</span>
                              </TableCell>
                              <TableCell class="text-right tabular-nums">{num(e.sharpe_is)}</TableCell>
                              <TableCell class="text-right tabular-nums">{num(e.sharpe_oos)}</TableCell>
                              <TableCell class="text-right tabular-nums">{num(e.dsr)}</TableCell>
                              <TableCell class="text-right"><PassBadge passed={e.passed} /></TableCell>
                            </TableRow>
                          )}
                        </For>
                      </TableBody>
                    </Table>
                  </div>
                </Show>
              </div>
              <div>
                <h3 class="mb-2 text-xs font-semibold uppercase tracking-wide text-muted-foreground">Winners</h3>
                <Show when={live.state.winners.length > 0} fallback={<p class="text-sm text-muted-foreground">No winners yet. Most candidates should fail the gate.</p>}>
                  <Table>
                    <TableHeader>
                      <TableRow>
                        <TableHead>Strategy</TableHead>
                        <TableHead class="text-right">Score</TableHead>
                      </TableRow>
                    </TableHeader>
                    <TableBody>
                      <For each={live.state.winners}>
                        {w => (
                          <TableRow>
                            <TableCell>
                              <a class="hover:underline" href={`/strategies/${encodeURIComponent(`${w.symbol}|${w.strategy_id}`)}`}>{w.name}</a>{" "}
                              <span class="text-muted-foreground">{w.symbol}</span>
                            </TableCell>
                            <TableCell class="text-right tabular-nums">{num(w.score)}</TableCell>
                          </TableRow>
                        )}
                      </For>
                    </TableBody>
                  </Table>
                </Show>
              </div>
            </div>

            <Show when={Object.keys(live.state.briefs).length > 0}>
              <div>
                <h3 class="mb-2 text-xs font-semibold uppercase tracking-wide text-muted-foreground">Research briefs</h3>
                <div class="grid gap-3 md:grid-cols-2">
                  <For each={Object.entries(live.state.briefs)}>
                    {([symbol, brief]) => (
                      <details class="rounded-lg border p-3 text-xs">
                        <summary class="cursor-pointer font-medium">{symbol}</summary>
                        <pre class="mt-2 max-h-56 overflow-auto whitespace-pre-wrap text-muted-foreground">{JSON.stringify(brief, null, 2)}</pre>
                      </details>
                    )}
                  </For>
                </div>
              </div>
            </Show>
          </div>
        </Show>
      </CardContent>
    </Card>
  )
}
