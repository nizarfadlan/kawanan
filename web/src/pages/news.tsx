import { createSignal, For, Show } from "solid-js"
import { Badge } from "~/components/ui/badge"
import { Card, CardContent } from "~/components/ui/card"
import { Input } from "~/components/ui/input"
import { SimpleSelect } from "~/components/simple-select"
import { Empty, PageHeader, QueryView, TableSkeleton } from "~/components/states"
import { useNews } from "~/api/queries"
import { ago, dateTime } from "~/lib/format"

const MARKETS = [
  { value: "", label: "All markets" },
  { value: "idx", label: "IDX" },
  { value: "crypto", label: "Crypto" },
  { value: "global", label: "Global" }
]

export default function News() {
  const [market, setMarket] = createSignal("")
  const [symbol, setSymbol] = createSignal("")
  const [text, setText] = createSignal("")
  const news = useNews(() => ({ market: market(), symbol: symbol().trim().toUpperCase(), q: text().trim(), limit: 100 }))
  return (
    <>
      <PageHeader title="News" description="Headlines ingested every 10 minutes from RSS and news APIs. Point-in-time safe for research." />
      <div class="mb-4 flex flex-wrap gap-2">
        <SimpleSelect class="w-40" aria-label="Market" value={market()} options={MARKETS} onChange={setMarket} />
        <Input class="w-40" placeholder="Symbol (BBCA, BTC)" aria-label="Symbol" value={symbol()} onValueChange={setSymbol} />
        <Input class="w-64" placeholder="Search text" aria-label="Search text" value={text()} onValueChange={setText} />
      </div>
      <QueryView
        query={news}
        skeleton={<TableSkeleton rows={8} />}
        empty={<Empty title="No headlines match" hint="Items appear after the first ingest. Try clearing the filters." icon="news" />}
      >
        {rows => (
          <Card size="sm">
            <CardContent class="divide-y">
              <For each={rows()}>
                {n => (
                  <article class="py-3 first:pt-0 last:pb-0">
                    <a href={n.url} target="_blank" rel="noreferrer" class="text-sm font-medium hover:underline">{n.title}</a>
                    <Show when={n.summary}>
                      <p class="mt-1 line-clamp-2 text-sm text-muted-foreground">{n.summary}</p>
                    </Show>
                    <p class="mt-1.5 flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
                      <Badge variant="secondary">{n.source}</Badge>
                      <Show when={n.market}><Badge variant="outline">{n.market}</Badge></Show>
                      <For each={n.symbols.slice(0, 6)}>{s => <Badge variant="outline">{s}</Badge>}</For>
                      <span title={dateTime(n.published_at)}>{ago(n.published_at)}</span>
                    </p>
                  </article>
                )}
              </For>
            </CardContent>
          </Card>
        )}
      </QueryView>
    </>
  )
}
