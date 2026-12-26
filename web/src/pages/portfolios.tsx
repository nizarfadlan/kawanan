import { For } from "solid-js"
import { Badge } from "~/components/ui/badge"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { Empty, PageHeader, QueryView, TableSkeleton } from "~/components/states"
import { usePortfolios } from "~/api/queries"
import { num, pct } from "~/lib/format"

export default function Portfolios() {
  const portfolios = usePortfolios()
  return (
    <>
      <PageHeader title="Portfolios" description="Frozen, immutable artifacts built from validated winners. Execution only ever trades a stored portfolio." />
      <QueryView
        query={portfolios}
        skeleton={<TableSkeleton />}
        empty={<Empty title="No portfolios yet" hint="A portfolio is built at the end of a run when enough winners survive the correlation filter." icon="briefcase" />}
      >
        {rows => (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Portfolio</TableHead>
                <TableHead>Run</TableHead>
                <TableHead>Source</TableHead>
                <TableHead class="text-right">Strategies</TableHead>
                <TableHead class="text-right">Dev. Sharpe</TableHead>
                <TableHead class="text-right">Dev. return</TableHead>
                <TableHead />
              </TableRow>
            </TableHeader>
            <TableBody>
              <For each={rows()}>
                {p => (
                  <TableRow>
                    <TableCell><a class="font-mono text-xs hover:underline" href={`/portfolios/${p.id}`}>{p.id.slice(0, 12)}</a></TableCell>
                    <TableCell class="text-muted-foreground">#{p.run_id ?? "—"}</TableCell>
                    <TableCell class="text-muted-foreground">{p.source ?? "—"} {p.interval ?? ""}</TableCell>
                    <TableCell class="text-right tabular-nums">{p.strategies.length}</TableCell>
                    <TableCell class="text-right tabular-nums">{num(p.validation?.development?.metrics?.sharpe)}</TableCell>
                    <TableCell class="text-right tabular-nums">{pct(p.validation?.development?.metrics?.total_return)}</TableCell>
                    <TableCell class="text-right">
                      <Badge variant={p.eligible ? "default" : "outline"}>{p.eligible ? "eligible" : "cash"}</Badge>
                    </TableCell>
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
