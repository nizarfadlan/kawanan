import { useParams } from "@solidjs/router"
import { For, Show } from "solid-js"
import { Badge } from "~/components/ui/badge"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "~/components/ui/card"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { EquityChart, equityPoints } from "~/components/charts"
import { PassBadge, StatCard } from "~/components/bits"
import { Boundary, CardSkeleton, Empty, PageHeader } from "~/components/states"
import { useStrategy } from "~/api/queries"
import { num, pct, signClass } from "~/lib/format"
import type { Schemas } from "~/api/client"

type Metrics = Schemas["Metrics"]
const METRIC_ROWS: { key: keyof Metrics; label: string; fmt: (n: number | undefined) => string }[] = [
  { key: "sharpe", label: "Sharpe", fmt: n => num(n) },
  { key: "sortino", label: "Sortino", fmt: n => num(n) },
  { key: "cagr", label: "CAGR", fmt: n => pct(n) },
  { key: "total_return", label: "Total return", fmt: n => pct(n) },
  { key: "ann_vol", label: "Annual vol", fmt: n => pct(n) },
  { key: "max_drawdown", label: "Max drawdown", fmt: n => pct(n) },
  { key: "calmar", label: "Calmar", fmt: n => num(n) },
  { key: "trades", label: "Trades", fmt: n => num(n, 0) },
  { key: "win_rate", label: "Win rate", fmt: n => pct(n) },
  { key: "profit_factor", label: "Profit factor", fmt: n => num(n) },
  { key: "exposure", label: "Exposure", fmt: n => pct(n) },
  { key: "turnover_per_year", label: "Turnover / yr", fmt: n => num(n) }
]

const CHECK_LABELS: Record<string, string> = {
  trades: "Enough trades",
  sharpe_is: "Sharpe in-sample",
  sharpe_oos: "Sharpe dev validation",
  drawdown: "Drawdown cap",
  walk_forward: "Walk-forward stable",
  cost_stress: "Survives 2× costs",
  cpcv: "CPCV paths",
  deflated_sharpe: "Deflated Sharpe"
}

function Detail(props: { s: Schemas["StrategyDetail"] }) {
  const eq = () => equityPoints(props.s.equity ?? [])
  const r = () => props.s.result
  return (
    <div class="space-y-6">
      <div class="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <StatCard label="Score" value={num(props.s.score)} />
        <StatCard label="Sharpe (validation)" value={num(props.s.sharpe_oos)} />
        <StatCard label="Deflated Sharpe" value={num(props.s.dsr)} hint={r().trials_eff ? `${num(r().trials_eff, 0)} effective trials` : undefined} />
        <StatCard label="CAGR" value={<span class={signClass(r().full?.cagr)}>{pct(r().full?.cagr)}</span>} hint={`max drawdown ${pct(r().full?.max_drawdown)}`} />
      </div>

      <Card>
        <CardHeader>
          <CardTitle>Equity curve</CardTitle>
          <CardDescription>Full-sample, net of fees and slippage.</CardDescription>
        </CardHeader>
        <CardContent>
          <Show when={eq().points.length > 1} fallback={<Empty title="No equity curve stored" icon="chart" />}>
            <EquityChart points={eq().points} indexed={eq().indexed} />
          </Show>
        </CardContent>
      </Card>

      <div class="grid gap-6 lg:grid-cols-2">
        <Card>
          <CardHeader><CardTitle>Metrics</CardTitle></CardHeader>
          <CardContent>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead />
                  <TableHead class="text-right">Full</TableHead>
                  <TableHead class="text-right">In-sample</TableHead>
                  <TableHead class="text-right">Validation</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                <For each={METRIC_ROWS}>
                  {m => (
                    <TableRow>
                      <TableCell class="text-muted-foreground">{m.label}</TableCell>
                      <TableCell class="text-right tabular-nums">{m.fmt(r().full?.[m.key])}</TableCell>
                      <TableCell class="text-right tabular-nums">{m.fmt(r().in_sample?.[m.key])}</TableCell>
                      <TableCell class="text-right tabular-nums">{m.fmt(r().out_of_sample?.[m.key])}</TableCell>
                    </TableRow>
                  )}
                </For>
              </TableBody>
            </Table>
          </CardContent>
        </Card>

        <div class="space-y-6">
          <Card>
            <CardHeader>
              <CardTitle class="flex items-center gap-2">Robustness gate <PassBadge passed={props.s.passed} /></CardTitle>
            </CardHeader>
            <CardContent class="space-y-3">
              <Show when={r().checks}>
                <ul class="grid gap-1.5 text-sm">
                  <For each={Object.entries(r().checks ?? {})}>
                    {([k, ok]) => (
                      <li class="flex items-center justify-between">
                        <span>{CHECK_LABELS[k] ?? k}</span>
                        <Badge variant={ok ? "secondary" : "destructive"}>{ok ? "pass" : "fail"}</Badge>
                      </li>
                    )}
                  </For>
                </ul>
              </Show>
              <Show when={(r().reasons ?? []).length > 0}>
                <div class="rounded-lg bg-muted p-3 text-xs text-muted-foreground">
                  <p class="mb-1 font-medium text-foreground">Rejection reasons</p>
                  <ul class="list-disc space-y-0.5 pl-4"><For each={r().reasons}>{x => <li>{x}</li>}</For></ul>
                </div>
              </Show>
              <dl class="grid grid-cols-2 gap-x-4 gap-y-1 text-xs text-muted-foreground">
                <dt>Walk-forward positive</dt><dd class="text-right tabular-nums">{pct(r().wf_positive)}</dd>
                <dt>Stress Sharpe (2× costs)</dt><dd class="text-right tabular-nums">{num(r().stress_sharpe)}</dd>
                <dt>CPCV median Sharpe</dt><dd class="text-right tabular-nums">{num(r().cpcv_median_sharpe)}</dd>
                <dt>CPCV positive paths</dt><dd class="text-right tabular-nums">{pct(r().cpcv_positive_paths)}</dd>
                <dt>Benchmark Sharpe</dt><dd class="text-right tabular-nums">{num(r().benchmark_sharpe)}</dd>
              </dl>
            </CardContent>
          </Card>

          <Card>
            <CardHeader><CardTitle>Rules</CardTitle><CardDescription>{props.s.agent} · generation {props.s.generation}</CardDescription></CardHeader>
            <CardContent>
              <dl class="space-y-2 text-sm">
                <For each={Object.entries(props.s.spec ?? {}).filter(([k]) => k !== "kind")}>
                  {([k, v]) => (
                    <div>
                      <dt class="text-xs text-muted-foreground">{k}</dt>
                      <dd class="font-mono text-xs break-words">{typeof v === "string" ? v : JSON.stringify(v)}</dd>
                    </div>
                  )}
                </For>
              </dl>
            </CardContent>
          </Card>
        </div>
      </div>
    </div>
  )
}

export default function StrategyDetail() {
  const params = useParams()
  const strategy = useStrategy(() => params.key as string)
  return (
    <Boundary retry={() => strategy.refetch()} fallback={<CardSkeleton class="h-96 w-full" />}>
      <PageHeader title={strategy.data.name} description={`${strategy.data.symbol} · ${strategy.data.kind === "pair" ? "pair strategy" : "single-asset strategy"}`}>
        <a href="/strategies" class="text-sm text-muted-foreground hover:text-foreground">← All strategies</a>
      </PageHeader>
      <Detail s={strategy.data} />
    </Boundary>
  )
}
