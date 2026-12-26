import { createSignal, For } from "solid-js"
import { Input } from "~/components/ui/input"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { Badge } from "~/components/ui/badge"
import { PassBadge } from "~/components/bits"
import { SimpleSelect } from "~/components/simple-select"
import { Empty, PageHeader, QueryView, TableSkeleton } from "~/components/states"
import { useStrategies } from "~/api/queries"
import { ago, num } from "~/lib/format"

const PASS_OPTS = [
  { value: "passed", label: "Winners only" },
  { value: "failed", label: "Rejected only" },
  { value: "all", label: "All" }
]

export default function Strategies() {
  const [symbol, setSymbol] = createSignal("")
  const [passed, setPassed] = createSignal("passed")
  const strategies = useStrategies(() => ({
    symbol: symbol().trim() || undefined,
    passed: passed() === "all" ? undefined : passed() === "passed",
    top: 200
  }))
  return (
    <>
      <PageHeader title="Strategies" description="Everything the swarm has produced, ranked by score. Winners passed every robustness check." />
      <div class="mb-4 flex flex-wrap gap-2">
        <Input class="w-48" placeholder="Filter by symbol" aria-label="Symbol" value={symbol()} onValueChange={setSymbol} />
        <SimpleSelect class="w-44" aria-label="Result" value={passed()} options={PASS_OPTS} onChange={setPassed} />
      </div>
      <QueryView
        query={strategies}
        skeleton={<TableSkeleton rows={8} />}
        empty={<Empty title="No strategies match" hint="Run a hunt, or relax the filters." icon="chart" />}
      >
        {rows => (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Strategy</TableHead>
                <TableHead>Symbol</TableHead>
                <TableHead>Agent</TableHead>
                <TableHead class="text-right">Gen</TableHead>
                <TableHead class="text-right">Score</TableHead>
                <TableHead class="text-right">SR oos</TableHead>
                <TableHead class="text-right">DSR</TableHead>
                <TableHead class="text-right">Seen</TableHead>
                <TableHead>Updated</TableHead>
                <TableHead />
              </TableRow>
            </TableHeader>
            <TableBody>
              <For each={rows()}>
                {s => (
                  <TableRow>
                    <TableCell class="max-w-64 truncate">
                      <a href={`/strategies/${encodeURIComponent(s.key)}`} class="font-medium hover:underline">{s.name}</a>
                      {s.kind === "pair" && <Badge variant="outline" class="ml-2">pair</Badge>}
                    </TableCell>
                    <TableCell>{s.symbol}</TableCell>
                    <TableCell class="text-muted-foreground">{s.agent}</TableCell>
                    <TableCell class="text-right tabular-nums">{s.generation}</TableCell>
                    <TableCell class="text-right tabular-nums">{num(s.score)}</TableCell>
                    <TableCell class="text-right tabular-nums">{num(s.sharpe_oos)}</TableCell>
                    <TableCell class="text-right tabular-nums">{num(s.dsr)}</TableCell>
                    <TableCell class="text-right tabular-nums">{s.times_validated}×</TableCell>
                    <TableCell class="text-muted-foreground">{ago(s.updated_at)}</TableCell>
                    <TableCell class="text-right"><PassBadge passed={s.passed} /></TableCell>
                  </TableRow>
                )}
              </For>
            </TableBody>
          </Table>
        )}
      </QueryView>
    </>
  )
}
