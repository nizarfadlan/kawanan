import { createSignal, For, Show } from "solid-js"
import { Button } from "~/components/ui/button"
import { Card, CardContent, CardHeader, CardTitle } from "~/components/ui/card"
import { Input } from "~/components/ui/input"
import { CandleChart } from "~/components/charts"
import { Icon } from "~/components/icon"
import { SimpleSelect, opts } from "~/components/simple-select"
import { Boundary, CardSkeleton, Empty, PageHeader, QueryView } from "~/components/states"
import { useAddWatch, useBars, useQuote, useRemoveWatch, useWatchlist } from "~/api/queries"
import { price } from "~/lib/format"

const SOURCES = ["binance", "ajaib", "yahoo", "stockbit"]
const INTERVALS = ["15m", "1h", "4h", "1d", "1w"]

function Watchlist(props: { selected: { source: string; symbol: string }; onSelect: (source: string, symbol: string) => void }) {
  const watch = useWatchlist()
  const add = useAddWatch()
  const remove = useRemoveWatch()
  const [source, setSource] = createSignal("binance")
  const [symbol, setSymbol] = createSignal("")
  const submit = (e: Event) => {
    e.preventDefault()
    const s = symbol().trim().toUpperCase()
    if (!s) return
    add.mutate({ source: source(), symbol: s })
    props.onSelect(source(), s)
    setSymbol("")
  }
  return (
    <Card size="sm">
      <CardHeader><CardTitle>Watchlist</CardTitle></CardHeader>
      <CardContent class="space-y-3">
        <form class="space-y-2" onSubmit={submit}>
          <SimpleSelect size="sm" aria-label="Source" value={source()} options={opts(SOURCES)} onChange={setSource} />
          <div class="flex gap-2">
            <Input aria-label="Symbol" placeholder="BTCUSDT or BBCA.JK" value={symbol()} onValueChange={setSymbol} />
            <Button type="submit" size="icon" aria-label="Add to watchlist" disabled={add.isPending}><Icon name="plus" /></Button>
          </div>
        </form>
        <QueryView query={watch} skeleton={<CardSkeleton class="h-24 w-full" />} empty={<p class="text-sm text-muted-foreground">Nothing watched yet. Add a symbol above.</p>}>
          {rows => (
            <ul class="divide-y">
              <For each={rows()}>
                {w => (
                  <li class="flex items-center justify-between py-1.5">
                    <button
                      type="button"
                      class={["text-left text-sm hover:underline", props.selected.symbol === w.symbol && props.selected.source === w.source ? "font-semibold" : ""]}
                      onClick={() => props.onSelect(w.source, w.symbol)}
                    >
                      {w.symbol} <span class="text-xs text-muted-foreground">{w.source}</span>
                    </button>
                    <Button variant="ghost" size="icon-xs" aria-label={`Remove ${w.symbol}`} onClick={() => remove.mutate(w)}>
                      <Icon name="trash" />
                    </Button>
                  </li>
                )}
              </For>
            </ul>
          )}
        </QueryView>
      </CardContent>
    </Card>
  )
}

export default function Markets() {
  const [sel, setSel] = createSignal({ source: "binance", symbol: "BTCUSDT" })
  const [interval, setInterval] = createSignal("1d")
  const bars = useBars(() => ({ ...sel(), interval: interval() }))
  const quote = useQuote(() => sel())
  return (
    <>
      <PageHeader title="Markets" description="Candles from the shared bar cache. Pick a symbol from the watchlist or add one." />
      <div class="grid gap-4 lg:grid-cols-[18rem_1fr]">
        <Watchlist selected={sel()} onSelect={(source, symbol) => setSel({ source, symbol })} />
        <Card>
          <CardHeader class="flex-row flex-wrap items-center justify-between gap-2">
            <CardTitle class="flex items-baseline gap-3">
              {sel().symbol}
              <span class="text-xs font-normal text-muted-foreground">{sel().source}</span>
              <Show when={!quote.isError}>
                <Boundary fallback={<span class="text-sm text-muted-foreground">…</span>}>
                  <span class="text-lg tabular-nums">{price(quote.data.last)}</span>
                </Boundary>
              </Show>
            </CardTitle>
            <div class="flex gap-2">
              <SimpleSelect size="sm" class="w-28" aria-label="Source" value={sel().source} options={opts(SOURCES)} onChange={s => setSel({ ...sel(), source: s })} />
              <SimpleSelect size="sm" class="w-24" aria-label="Interval" value={interval()} options={opts(INTERVALS)} onChange={setInterval} />
            </div>
          </CardHeader>
          <CardContent>
            <QueryView
              query={bars}
              isEmpty={d => d.bars.length === 0}
              skeleton={<CardSkeleton class="h-96 w-full" />}
              empty={<Empty title="No bars for this selection" hint="Check the symbol format for the source (BTCUSDT, BTC_USDT, BBCA.JK)." icon="candles" />}
            >
              {d => <CandleChart bars={d().bars} />}
            </QueryView>
          </CardContent>
        </Card>
      </div>
    </>
  )
}
