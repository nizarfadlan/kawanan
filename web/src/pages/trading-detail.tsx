import { useNavigate, useParams } from "@solidjs/router"
import { createSignal, For, Show } from "solid-js"
import { Alert, AlertDescription, AlertTitle } from "~/components/ui/alert"
import { Button } from "~/components/ui/button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "~/components/ui/card"
import { Input } from "~/components/ui/input"
import { Label } from "~/components/ui/label"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "~/components/ui/tabs"
import { ConfirmDialog } from "~/components/confirm-dialog"
import { Icon } from "~/components/icon"
import { SimpleSelect } from "~/components/simple-select"
import { StatCard, StatusBadge } from "~/components/bits"
import { Boundary, CardSkeleton, Empty, ErrorState, PageHeader, QueryView, TableSkeleton } from "~/components/states"
import {
  useBatches, useBrokerState, useBrokers, useDeleteBroker, useDisableLive, useEnableLive, useExecute, useFills, useIntents, usePortfolios
} from "~/api/queries"
import { AccountBadges } from "./trading"
import { dateTime, num, pct, price, signClass } from "~/lib/format"
import type { Schemas } from "~/api/client"

function IntentsTable(props: { rows: Schemas["Intent"][] }) {
  return (
    <Table>
      <TableHeader>
        <TableRow>
          <TableHead>Order</TableHead>
          <TableHead>Symbol</TableHead>
          <TableHead>Side</TableHead>
          <TableHead class="text-right">Qty</TableHead>
          <TableHead class="text-right">Filled</TableHead>
          <TableHead class="text-right">Avg price</TableHead>
          <TableHead>State</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        <For each={props.rows}>
          {i => (
            <TableRow>
              <TableCell class="max-w-40 truncate font-mono text-xs" title={i.client_order_id}>{i.client_order_id}</TableCell>
              <TableCell>{i.symbol}</TableCell>
              <TableCell class={i.side.toLowerCase() === "buy" ? "text-emerald-600 dark:text-emerald-400" : "text-rose-600 dark:text-rose-400"}>{i.side}</TableCell>
              <TableCell class="text-right tabular-nums">{num(Number(i.qty), 4)}</TableCell>
              <TableCell class="text-right tabular-nums">{num(Number(i.filled_qty), 4)}</TableCell>
              <TableCell class="text-right tabular-nums">{price(i.filled_avg_price == null ? null : Number(i.filled_avg_price))}</TableCell>
              <TableCell><StatusBadge status={i.state} /></TableCell>
            </TableRow>
          )}
        </For>
      </TableBody>
    </Table>
  )
}

function StateView(props: { id: string }) {
  const state = useBrokerState(() => props.id)
  return (
    <Boundary retry={() => state.refetch()} fallback={<CardSkeleton class="h-40 w-full" />}>
      <Show when={state.data.halt?.halted}>
        <Alert variant="destructive" class="mb-4">
          <AlertTitle>Trading halted</AlertTitle>
          <AlertDescription>
            {state.data.halt?.reason ?? "The session loss limit or a basket failure latched the halt."} New risk is blocked until the next session; reductions are still allowed.
          </AlertDescription>
        </Alert>
      </Show>
      <div class="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <StatCard label="Equity" value={`${num(Number(state.data.account.equity))}`} hint={state.data.account.currency} />
        <StatCard label="Cash" value={num(Number(state.data.account.cash))} hint={state.data.account.can_trade ? "trading allowed" : "trading blocked"} />
        <StatCard label="Session P&L" value={<span class={signClass(Number(state.data.account.equity) / Number(state.data.account.baseline_equity) - 1)}>{pct(Number(state.data.account.equity) / Number(state.data.account.baseline_equity) - 1, 2)}</span>} hint={`baseline ${num(Number(state.data.account.baseline_equity))}`} />
        <StatCard label="Positions" value={String(state.data.positions.length)} hint={`${state.data.open_orders.length} open orders`} />
      </div>
      <div class="mt-4 grid gap-4 lg:grid-cols-2">
        <Card size="sm">
          <CardHeader><CardTitle>Positions</CardTitle></CardHeader>
          <CardContent>
            <Show when={state.data.positions.length > 0} fallback={<p class="text-sm text-muted-foreground">Flat.</p>}>
              <Table>
                <TableHeader><TableRow><TableHead>Symbol</TableHead><TableHead class="text-right">Qty</TableHead><TableHead class="text-right">Unrealized P&L</TableHead></TableRow></TableHeader>
                <TableBody>
                  <For each={state.data.positions}>
                    {p => (
                      <TableRow>
                        <TableCell>{p.symbol}</TableCell>
                        <TableCell class="text-right tabular-nums">{num(Number(p.qty), 4)}</TableCell>
                        <TableCell class="text-right tabular-nums">{p.unrealized_pnl == null ? "—" : num(Number(p.unrealized_pnl))}</TableCell>
                      </TableRow>
                    )}
                  </For>
                </TableBody>
              </Table>
            </Show>
          </CardContent>
        </Card>
        <Card size="sm">
          <CardHeader><CardTitle>Open orders</CardTitle></CardHeader>
          <CardContent>
            <Show when={state.data.open_orders.length > 0} fallback={<p class="text-sm text-muted-foreground">None.</p>}>
              <Table>
                <TableHeader><TableRow><TableHead>Symbol</TableHead><TableHead>Side</TableHead><TableHead class="text-right">Qty</TableHead><TableHead class="text-right">Filled</TableHead><TableHead>Status</TableHead></TableRow></TableHeader>
                <TableBody>
                  <For each={state.data.open_orders}>
                    {o => (
                      <TableRow>
                        <TableCell>{o.symbol}</TableCell>
                        <TableCell>{o.side}</TableCell>
                        <TableCell class="text-right tabular-nums">{num(Number(o.qty), 4)}</TableCell>
                        <TableCell class="text-right tabular-nums">{num(Number(o.filled_qty), 4)}</TableCell>
                        <TableCell><StatusBadge status={o.status} /></TableCell>
                      </TableRow>
                    )}
                  </For>
                </TableBody>
              </Table>
            </Show>
          </CardContent>
        </Card>
      </div>
    </Boundary>
  )
}

function Execute(props: { account: Schemas["BrokerAccount"] }) {
  const portfolios = usePortfolios()
  const execute = useExecute(() => props.account.id)
  const [portfolioId, setPortfolioId] = createSignal("")
  const [confirming, setConfirming] = createSignal(false)
  const [outcome, setOutcome] = createSignal<Schemas["ExecuteOutcome"] | null>(null)
  const live = () => props.account.environment === "live"
  const go = async (submit: boolean) => {
    try {
      setOutcome(await execute.mutate({ portfolio_id: portfolioId(), submit }))
    } catch {
      /* the global mutation handler already toasts the error */
    } finally {
      setConfirming(false)
    }
  }
  return (
    <Card>
      <CardHeader>
        <CardTitle>Execute a portfolio</CardTitle>
        <CardDescription>Preview shows the orders that would be placed. Submitting sends them, only inside the opening window.</CardDescription>
      </CardHeader>
      <CardContent class="space-y-4">
        <QueryView
          query={portfolios}
          skeleton={<CardSkeleton class="h-9 w-72" />}
          empty={<Empty title="No portfolios to execute" hint="Run a hunt until a portfolio is built." icon="briefcase" />}
        >
          {rows => (
            <div class="flex flex-wrap items-end gap-3">
              <div class="w-72 space-y-1.5">
                <Label for="exec-portfolio">Portfolio</Label>
                <SimpleSelect
                  id="exec-portfolio"
                  value={portfolioId()}
                  placeholder="Choose a portfolio"
                  options={rows().map(p => ({ value: p.id, label: `${p.id.slice(0, 10)} · ${p.strategies.length} strategies${p.eligible ? "" : " (cash)"}` }))}
                  onChange={setPortfolioId}
                />
              </div>
              <Button variant="outline" disabled={!portfolioId() || execute.isPending} onClick={() => go(false)}>
                <Icon name="shield" /> Preview
              </Button>
              <Button disabled={!portfolioId() || execute.isPending} variant={live() ? "destructive" : "default"} onClick={() => setConfirming(true)}>
                <Icon name="play" /> Submit orders
              </Button>
            </div>
          )}
        </QueryView>

        <Show when={live() && !props.account.live_enabled}>
          <Alert variant="destructive">
            <AlertTitle>Live trading is locked</AlertTitle>
            <AlertDescription>Submitting is refused with 403 until you enable live trading for this account (below).</AlertDescription>
          </Alert>
        </Show>

        <Show when={outcome()}>
          {o => (
            <div class="space-y-3 rounded-lg border p-3">
              <div class="flex items-center gap-2 text-sm">
                <span class="font-medium">Outcome</span>
                <StatusBadge status={o().status} />
                <span class="text-xs text-muted-foreground">{o().mode}</span>
              </div>
              <Show when={(o().reasons ?? []).length > 0}><ul class="list-disc pl-5 text-sm text-muted-foreground"><For each={o().reasons}>{r => <li>{r}</li>}</For></ul></Show>
              <Show when={(o().warnings ?? []).length > 0}><ul class="list-disc pl-5 text-xs text-muted-foreground"><For each={o().warnings}>{r => <li>{r}</li>}</For></ul></Show>
              <Show when={(o().orders ?? []).length > 0}>
                <IntentsTable rows={o().orders} />
              </Show>
            </div>
          )}
        </Show>
      </CardContent>
      <ConfirmDialog
        open={confirming()}
        onOpenChange={setConfirming}
        title={live() ? "Send real orders?" : "Submit orders?"}
        description={live() ? "This places real orders on a live account. Orders are idempotent by client id, but fills cannot be undone." : "Orders go to the simulator or testnet for this account."}
        confirmLabel="Submit orders"
        destructive={live()}
        requireText={live() ? props.account.label : undefined}
        pending={execute.isPending}
        onConfirm={() => go(true)}
      />
    </Card>
  )
}

function LiveControls(props: { account: Schemas["BrokerAccount"] }) {
  const enable = useEnableLive()
  const disable = useDisableLive()
  const [open, setOpen] = createSignal(false)
  const [password, setPassword] = createSignal("")
  return (
    <Card size="sm">
      <CardHeader>
        <CardTitle>Live trading</CardTitle>
        <CardDescription>Two locks protect real orders: this switch (needs your password) and typing the account label on every submit.</CardDescription>
      </CardHeader>
      <CardContent>
        <Show
          when={props.account.live_enabled}
          fallback={<Button variant="destructive" onClick={() => setOpen(true)}>Enable live trading…</Button>}
        >
          <Button variant="outline" disabled={disable.isPending} onClick={() => disable.mutate(props.account.id)}>Disable live trading</Button>
        </Show>
      </CardContent>
      <ConfirmDialog
        open={open()}
        onOpenChange={o => { setOpen(o); if (!o) setPassword("") }}
        title="Enable live trading"
        description="Re-enter your password to confirm. You remain responsible for every order this account sends."
        confirmLabel="Enable"
        destructive
        pending={enable.isPending}
        onConfirm={async () => {
          try {
            await enable.mutate({ id: props.account.id, password: password() })
            setOpen(false)
            setPassword("")
          } catch {
            /* wrong password: the global handler toasts it */
          }
        }}
      >
        <div class="space-y-1.5">
          <Label for="live-pw">Password</Label>
          <Input id="live-pw" type="password" autocomplete="current-password" value={password()} onValueChange={setPassword} />
        </div>
      </ConfirmDialog>
    </Card>
  )
}

function History(props: { id: string }) {
  const batches = useBatches(() => props.id)
  const [batchId, setBatchId] = createSignal<string | undefined>(undefined)
  const intents = useIntents(() => props.id, batchId)
  const fills = useFills(() => props.id)
  return (
    <Tabs defaultValue="batches">
      <TabsList>
        <TabsTrigger value="batches">Batches</TabsTrigger>
        <TabsTrigger value="intents">Intents</TabsTrigger>
        <TabsTrigger value="fills">Fills</TabsTrigger>
      </TabsList>
      <TabsContent value="batches" class="pt-3">
        <QueryView query={batches} skeleton={<TableSkeleton rows={3} />} empty={<Empty title="No batches yet" hint="A batch is created each time you submit a portfolio." icon="inbox" />}>
          {rows => (
            <Table>
              <TableHeader><TableRow><TableHead>Batch</TableHead><TableHead>Session</TableHead><TableHead>Portfolio</TableHead><TableHead>State</TableHead></TableRow></TableHeader>
              <TableBody>
                <For each={rows()}>
                  {b => (
                    <TableRow class="cursor-pointer" onClick={() => setBatchId(b.id)} title="Show its intents">
                      <TableCell class="font-mono text-xs">{b.id.slice(0, 8)}</TableCell>
                      <TableCell>{b.signal_session}</TableCell>
                      <TableCell class="font-mono text-xs">{b.portfolio_id.slice(0, 10)}</TableCell>
                      <TableCell><StatusBadge status={b.state} /></TableCell>
                    </TableRow>
                  )}
                </For>
              </TableBody>
            </Table>
          )}
        </QueryView>
      </TabsContent>
      <TabsContent value="intents" class="space-y-2 pt-3">
        <Show when={batchId()}>
          <p class="text-xs text-muted-foreground">
            Filtered to batch {batchId()!.slice(0, 8)} · <button class="underline" onClick={() => setBatchId(undefined)}>show all</button>
          </p>
        </Show>
        <QueryView query={intents} skeleton={<TableSkeleton rows={3} />} empty={<Empty title="No order intents" icon="inbox" />}>
          {rows => <IntentsTable rows={rows()} />}
        </QueryView>
      </TabsContent>
      <TabsContent value="fills" class="pt-3">
        <QueryView query={fills} skeleton={<TableSkeleton rows={3} />} empty={<Empty title="No fills yet" icon="inbox" />}>
          {rows => (
            <Table>
              <TableHeader><TableRow><TableHead>Time</TableHead><TableHead>Symbol</TableHead><TableHead>Side</TableHead><TableHead class="text-right">Qty</TableHead><TableHead class="text-right">Price</TableHead><TableHead class="text-right">Fee (base)</TableHead></TableRow></TableHeader>
              <TableBody>
                <For each={rows()}>
                  {f => (
                    <TableRow>
                      <TableCell class="whitespace-nowrap">{dateTime(f.occurred_at)}</TableCell>
                      <TableCell>{f.symbol}</TableCell>
                      <TableCell>{f.side}</TableCell>
                      <TableCell class="text-right tabular-nums">{num(Number(f.qty), 4)}</TableCell>
                      <TableCell class="text-right tabular-nums">{price(Number(f.price))}</TableCell>
                      <TableCell class="text-right tabular-nums">{num(Number(f.fee_base), 4)}</TableCell>
                    </TableRow>
                  )}
                </For>
              </TableBody>
            </Table>
          )}
        </QueryView>
      </TabsContent>
    </Tabs>
  )
}

export default function TradingDetail() {
  const params = useParams()
  const navigate = useNavigate()
  const id = () => params.id as string
  const brokers = useBrokers()
  const [removing, setRemoving] = createSignal(false)
  const del = useDeleteBroker(() => navigate("/trading"))
  const account = () => brokers.data.find(b => b.id === id())
  return (
    <Boundary retry={() => brokers.refetch()} fallback={<CardSkeleton class="h-96 w-full" />}>
      <Show when={account()} fallback={<ErrorState error={new Error("Account not found")} />}>
        {acc => (
          <>
            <PageHeader title={acc().label} description={`${acc().base_currency} account`}>
              <AccountBadges b={acc()} />
              <Button variant="outline" size="icon" aria-label="Remove account" onClick={() => setRemoving(true)}><Icon name="trash" /></Button>
            </PageHeader>
            <div class="space-y-6">
              <StateView id={acc().id} />
              <Execute account={acc()} />
              <Show when={acc().environment === "live"}><LiveControls account={acc()} /></Show>
              <Card>
                <CardHeader><CardTitle>History</CardTitle></CardHeader>
                <CardContent><History id={acc().id} /></CardContent>
              </Card>
            </div>
            <ConfirmDialog
              open={removing()}
              onOpenChange={setRemoving}
              title="Remove account?"
              description="Stored credentials and the execution history of this account are deleted. Open orders at the broker are not cancelled."
              confirmLabel="Remove"
              destructive
              requireText={acc().label}
              pending={del.isPending}
              onConfirm={() => del.mutate(acc().id)}
            />
          </>
        )}
      </Show>
    </Boundary>
  )
}
