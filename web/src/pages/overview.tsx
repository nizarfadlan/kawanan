import { For, Show } from "solid-js"
import { Card, CardContent } from "~/components/ui/card"
import { Badge } from "~/components/ui/badge"
import { Boundary, Empty, PageHeader, QueryView, CardSkeleton } from "~/components/states"
import { ImpactBadge, Section, StatCard, StatusBadge } from "~/components/bits"
import { useCalendar, useLatestPortfolio, useNews, useRuns, useStrategies } from "~/api/queries"
import { useLive } from "~/lib/live"
import { ago, dateTime, int, pct } from "~/lib/format"

const dayRange = () => {
  const from = new Date()
  from.setHours(0, 0, 0, 0)
  const to = new Date(from.getTime() + 86400000)
  return { from: from.toISOString(), to: to.toISOString() }
}

function Stats() {
  const runs = useRuns(() => ({ limit: 1 }))
  const winners = useStrategies(() => ({ passed: true, top: 500 }))
  const portfolio = useLatestPortfolio()
  const live = useLive()!
  return (
    <div class="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
      <Boundary fallback={<CardSkeleton />}>
        <StatCard label="Winning strategies" value={int(winners.data.length)} hint="passed every gate check" />
      </Boundary>
      <Boundary fallback={<CardSkeleton />}>
        <StatCard
          label="Latest run"
          value={runs.data[0] ? `${int(runs.data[0].winners)} / ${int(runs.data[0].tested)}` : "—"}
          hint={runs.data[0] ? <>winners / tested · {ago(runs.data[0].started_at)}</> : "no runs yet"}
        />
      </Boundary>
      <Boundary fallback={<CardSkeleton />}>
        <StatCard
          label="Latest portfolio"
          value={portfolio.isError ? "—" : `${portfolio.data.strategies.length} strategies`}
          hint={
            portfolio.isError
              ? "none built yet"
              : portfolio.data.eligible
                ? <a href={`/portfolios/${portfolio.data.id}`} class="underline underline-offset-4">eligible · open</a>
                : "not eligible (cash)"
          }
        />
      </Boundary>
      <StatCard
        label="Live hunt"
        value={live.state.status === "idle" ? "Idle" : live.state.status === "running" ? "Running" : "Finished"}
        hint={live.connected() ? `${live.state.events} events this run` : "event stream disconnected"}
      />
    </div>
  )
}

function RecentRuns() {
  const runs = useRuns(() => ({ limit: 6 }), true)
  return (
    <QueryView query={runs} skeleton={<CardSkeleton class="h-40 w-full" />} empty={<Empty title="No runs yet" hint="Create a hunt and run it." icon="target"><a class="text-sm underline underline-offset-4" href="/hunts/new">New hunt</a></Empty>}>
      {rows => (
        <Card size="sm">
          <CardContent class="divide-y">
            <For each={rows()}>
              {r => (
                <div class="flex items-center justify-between gap-3 py-2 first:pt-0 last:pb-0">
                  <div class="min-w-0">
                    <p class="truncate text-sm font-medium">{r.symbols.join(", ")}</p>
                    <p class="text-xs text-muted-foreground">
                      {r.source} · {r.model} · {ago(r.started_at)}
                    </p>
                  </div>
                  <div class="flex shrink-0 items-center gap-3 text-xs tabular-nums text-muted-foreground">
                    <span>{int(r.winners)}/{int(r.tested)}</span>
                    <StatusBadge status={r.status} />
                  </div>
                </div>
              )}
            </For>
          </CardContent>
        </Card>
      )}
    </QueryView>
  )
}

function TodayEvents() {
  const events = useCalendar(() => ({ kind: "economic", impact: "High", ...dayRange() }))
  return (
    <QueryView query={events} skeleton={<CardSkeleton class="h-40 w-full" />} empty={<Empty title="No high-impact events today" icon="calendar" />}>
      {rows => (
        <Card size="sm">
          <CardContent class="divide-y">
            <For each={rows()}>
              {e => (
                <div class="flex items-center justify-between gap-3 py-2 first:pt-0 last:pb-0">
                  <div class="min-w-0">
                    <p class="truncate text-sm">{e.title}</p>
                    <p class="text-xs text-muted-foreground">
                      {e.region} · {dateTime(e.event_at)}
                      <Show when={e.forecast}> · forecast {e.forecast}</Show>
                    </p>
                  </div>
                  <ImpactBadge impact={e.impact} />
                </div>
              )}
            </For>
          </CardContent>
        </Card>
      )}
    </QueryView>
  )
}

function Headlines(props: { market: "idx" | "crypto"; title: string }) {
  const news = useNews(() => ({ market: props.market, limit: 5 }))
  return (
    <Section title={props.title} action={<a href="/news" class="text-xs text-muted-foreground hover:text-foreground">All news</a>}>
      <QueryView query={news} skeleton={<CardSkeleton class="h-40 w-full" />} empty={<Empty title="No headlines yet" hint="News is ingested every 10 minutes." icon="news" />}>
        {rows => (
          <Card size="sm">
            <CardContent class="divide-y">
              <For each={rows()}>
                {n => (
                  <a href={n.url} target="_blank" rel="noreferrer" class="block py-2 first:pt-0 last:pb-0">
                    <p class="line-clamp-2 text-sm hover:underline">{n.title}</p>
                    <p class="mt-0.5 flex items-center gap-2 text-xs text-muted-foreground">
                      <Badge variant="outline">{n.source}</Badge>
                      {ago(n.published_at)}
                    </p>
                  </a>
                )}
              </For>
            </CardContent>
          </Card>
        )}
      </QueryView>
    </Section>
  )
}

export default function Overview() {
  return (
    <>
      <PageHeader title="Overview" description="What the swarm found, and what the markets are doing today." />
      <div class="space-y-6">
        <Stats />
        <div class="grid gap-6 lg:grid-cols-2">
          <Section title="Latest runs" action={<a href="/hunts" class="text-xs text-muted-foreground hover:text-foreground">Hunts</a>}>
            <RecentRuns />
          </Section>
          <Section title="Today's high-impact events" action={<a href="/calendar" class="text-xs text-muted-foreground hover:text-foreground">Calendar</a>}>
            <TodayEvents />
          </Section>
        </div>
        <div class="grid gap-6 lg:grid-cols-2">
          <Headlines market="idx" title="IDX headlines" />
          <Headlines market="crypto" title="Crypto headlines" />
        </div>
      </div>
    </>
  )
}
