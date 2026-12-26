import { useParams } from "@solidjs/router"
import { For, Show } from "solid-js"
import { Badge } from "~/components/ui/badge"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "~/components/ui/card"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { LinkButton, StatCard } from "~/components/bits"
import { Boundary, CardSkeleton, Empty, PageHeader, QueryView, TableSkeleton } from "~/components/states"
import { usePortfolio, usePortfolioSignals } from "~/api/queries"
import { dateTime, num, pct, signClass } from "~/lib/format"
import type { Schemas } from "~/api/client"

function Signals(props: { id: string }) {
  const signals = usePortfolioSignals(() => props.id)
  return (
    <QueryView query={signals} skeleton={<TableSkeleton rows={4} />} empty={<Empty title="No signals" hint="The portfolio holds cash, so there is nothing to trade." icon="inbox" />}>
      {rows => (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Symbol</TableHead>
              <TableHead class="text-right">Target weight at next bar</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <For each={rows()}>
              {s => (
                <TableRow>
                  <TableCell>{s.symbol}</TableCell>
                  <TableCell class="text-right tabular-nums">{pct(s.target_weight)}</TableCell>
                </TableRow>
              )}
            </For>
          </TableBody>
        </Table>
      )}
    </QueryView>
  )
}

function Detail(props: { p: Schemas["PortfolioRecord"] }) {
  const pay = () => props.p
  const m = () => pay().validation?.development?.metrics
  const weights = () => Object.entries((pay().target_weights ?? {}) as Record<string, number>).sort((a, b) => Math.abs(b[1]) - Math.abs(a[1]))
  const gross = () => weights().reduce((s, [, w]) => s + Math.abs(w), 0)
  return (
    <div class="space-y-6">
      <div class="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <StatCard label="Status" value={pay().eligible ? "Eligible" : "Cash"} hint={pay().eligible ? "passed holdout replay" : "see the reasons below"} />
        <StatCard label="Gross exposure" value={pct(gross())} hint="hard cap 50%" />
        <StatCard label="Development Sharpe" value={num(m()?.sharpe)} hint={`${pay().validation?.development?.observations ?? "—"} observations · holdout ${pay().validation?.final_holdout?.status ?? "—"}`} />
        <StatCard label="Development return" value={<span class={signClass(m()?.total_return)}>{pct(m()?.total_return)}</span>} hint={`max drawdown ${pct(m()?.max_drawdown)}`} />
      </div>

      <Show when={(pay().reasons ?? []).length > 0}>
        <div class="rounded-lg border border-amber-500/40 bg-amber-500/5 p-3 text-sm">
          <p class="mb-1 font-medium">Why this portfolio is not eligible</p>
          <ul class="list-disc pl-5 text-muted-foreground"><For each={pay().reasons}>{r => <li>{r}</li>}</For></ul>
        </div>
      </Show>

      <div class="grid gap-6 lg:grid-cols-2">
        <Card>
          <CardHeader><CardTitle>Target weights</CardTitle><CardDescription>Per symbol, after all caps (max 10% each).</CardDescription></CardHeader>
          <CardContent>
            <Show when={weights().length > 0} fallback={<Empty title="Holding cash" />}>
              <div class="space-y-2">
                <For each={weights()}>
                  {([sym, w]) => (
                    <div class="grid grid-cols-[7rem_1fr_3.5rem] items-center gap-2 text-sm">
                      <span class="truncate">{sym}</span>
                      <div class="h-2 overflow-hidden rounded-full bg-muted">
                        <div class={["h-full rounded-full", w >= 0 ? "bg-emerald-500" : "bg-rose-500"]} style={{ width: `${Math.min(100, Math.abs(w) * 1000)}%` }} />
                      </div>
                      <span class="text-right tabular-nums">{pct(w)}</span>
                    </div>
                  )}
                </For>
              </div>
            </Show>
          </CardContent>
        </Card>
        <Card>
          <CardHeader><CardTitle>Members</CardTitle><CardDescription>{pay().strategies.length} strategies · development ends {dateTime(pay().development_end)}</CardDescription></CardHeader>
          <CardContent>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Strategy</TableHead>
                  <TableHead>Sizing</TableHead>
                  <TableHead class="text-right">Capital</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                <For each={pay().strategies}>
                  {s => (
                    <TableRow>
                      <TableCell class="max-w-48 truncate">
                        <a class="hover:underline" href={`/strategies/${encodeURIComponent(s.key)}`}>{s.spec?.name ?? s.key}</a>{" "}
                        <span class="text-muted-foreground">{s.symbol}</span>
                        {s.kind === "pair" && <Badge variant="outline" class="ml-1">pair</Badge>}
                      </TableCell>
                      <TableCell class="text-muted-foreground">{s.sizing?.mode ?? "—"}</TableCell>
                      <TableCell class="text-right tabular-nums">{pct(pay().capital_weights?.[s.key])}</TableCell>
                    </TableRow>
                  )}
                </For>
              </TableBody>
            </Table>
          </CardContent>
        </Card>
      </div>

      <Card>
        <CardHeader><CardTitle>Next signals</CardTitle><CardDescription>What the portfolio wants at the next bar.</CardDescription></CardHeader>
        <CardContent><Signals id={props.p.id} /></CardContent>
      </Card>
    </div>
  )
}

export default function PortfolioDetail() {
  const params = useParams()
  const portfolio = usePortfolio(() => params.id as string)
  return (
    <Boundary retry={() => portfolio.refetch()} fallback={<CardSkeleton class="h-96 w-full" />}>
      <PageHeader title={`Portfolio ${portfolio.data.id.slice(0, 12)}`} description={`${portfolio.data.source} ${portfolio.data.interval}${portfolio.data.run_id ? ` · run #${portfolio.data.run_id}` : ""}`}>
        <a href="/portfolios" class="text-sm text-muted-foreground hover:text-foreground">← All portfolios</a>
        <LinkButton href="/trading">Trade this portfolio</LinkButton>
      </PageHeader>
      <Detail p={portfolio.data} />
    </Boundary>
  )
}
