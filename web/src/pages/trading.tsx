import { createForm, Form, getInput, reset, setInput } from "@formisch/solid/v2"
import { createSignal, For, Show } from "solid-js"
import { Alert, AlertDescription, AlertTitle } from "~/components/ui/alert"
import { Badge } from "~/components/ui/badge"
import { Button } from "~/components/ui/button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "~/components/ui/card"
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "~/components/ui/dialog"
import { FieldGroup } from "~/components/ui/field"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { SelectField, TextAreaField, TextField } from "~/components/form-fields"
import { Icon } from "~/components/icon"
import { Empty, PageHeader, QueryView, TableSkeleton } from "~/components/states"
import { useBrokers, useCreateBroker } from "~/api/queries"
import { BrokerSchema, ENVIRONMENTS, VENUES, credentialFields, type Venue } from "~/schemas/trading"
import { date } from "~/lib/format"
import type { Schemas } from "~/api/client"

export const isSimulated = (b: Pick<Schemas["BrokerAccount"], "venue" | "environment"> & { simulated?: boolean }) =>
  b.simulated ?? (b.venue === "paper" || (b.environment === "testnet" && (b.venue === "ajaib" || b.venue === "stockbit")))

export function AccountBadges(props: { b: Schemas["BrokerAccount"] }) {
  return (
    <span class="inline-flex flex-wrap gap-1">
      <Badge variant="secondary">{props.b.venue}</Badge>
      <Badge variant={props.b.environment === "live" ? "destructive" : "outline"}>{props.b.environment}</Badge>
      <Show when={isSimulated(props.b)}><Badge variant="outline">simulated</Badge></Show>
      <Show when={props.b.environment === "live"}>
        <Badge variant={props.b.live_enabled ? "default" : "outline"}>{props.b.live_enabled ? "live enabled" : "live locked"}</Badge>
      </Show>
    </span>
  )
}

function AddAccount(props: { open: boolean; onOpenChange: (o: boolean) => void }) {
  const form = createForm({
    schema: BrokerSchema,
    initialInput: { venue: "paper", environment: "paper", base_currency: "USDT", label: "", initial_cash: "10000", api_key: "", api_secret: "", private_key_pem: "", pin: "" }
  })
  const venue = () => (getInput(form, { path: ["venue"] }) ?? "paper") as Venue
  const env = () => (getInput(form, { path: ["environment"] }) ?? "paper") as string
  const creds = () => credentialFields(venue(), env())
  const simulated = () => venue() === "paper" || (env() === "testnet" && (venue() === "ajaib" || venue() === "stockbit"))
  const create = useCreateBroker(() => {
    reset(form)
    props.onOpenChange(false)
  })

  return (
    <Dialog open={props.open} onOpenChange={props.onOpenChange}>
      <DialogContent class="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Add broker account</DialogTitle>
          <DialogDescription>Credentials are encrypted with the server master key and never shown again.</DialogDescription>
        </DialogHeader>
        <Form
          of={form}
          class="space-y-4"
          onSubmit={out => {
            const credentials = Object.fromEntries(creds().map(f => [f.name, (out as unknown as Record<string, string>)[f.name].trim()]))
            create.mutate({
              venue: out.venue,
              environment: out.environment as Schemas["BrokerInput"]["environment"],
              label: out.label,
              base_currency: out.base_currency,
              initial_cash: simulated() && out.initial_cash != null ? String(out.initial_cash) : undefined,
              credentials: creds().length ? credentials : undefined
            })
          }}
        >
          <FieldGroup>
            <div class="grid gap-4 sm:grid-cols-2">
              <SelectField
                form={form}
                path={["venue"]}
                label="Venue"
                options={VENUES}
                onValueChange={v => {
                  const first = ENVIRONMENTS[v as Venue][0]
                  setInput(form, { path: ["environment"], input: first })
                  setInput(form, { path: ["base_currency"], input: v === "stockbit" ? "IDR" : "USDT" })
                }}
              />
              <SelectField form={form} path={["environment"]} label="Environment" options={ENVIRONMENTS[venue()]} />
            </div>
            <TextField form={form} path={["label"]} label="Label" placeholder="e.g. binance-testnet" />
            <Show when={simulated()}>
              <div class="grid gap-4 sm:grid-cols-2">
                <TextField form={form} path={["initial_cash"]} label="Starting cash" hint="simulator ledger" />
                <SelectField form={form} path={["base_currency"]} label="Currency" options={["USDT", "IDR"]} />
              </div>
              <p class="text-xs text-muted-foreground">Fills are simulated on real market data with the configured fee and slippage.</p>
            </Show>
            <For each={creds()}>
              {f =>
                f.multiline ? (
                  <TextAreaField form={form} path={[f.name]} label={f.label} rows={5} />
                ) : (
                  <TextField form={form} path={[f.name]} label={f.label} type={f.secret ? "password" : "text"} />
                )
              }
            </For>
          </FieldGroup>
          <Show when={env() === "live"}>
            <Alert variant="destructive">
              <AlertTitle>Real money</AlertTitle>
              <AlertDescription>
                Live accounts start locked. You must enable live trading and type the account label before any order is sent.
                <Show when={venue() === "stockbit"}>
                  {" "}Stockbit uses an unofficial API and needs a server built with <code>--features stockbit-trading</code>; your account may be at risk.
                </Show>
              </AlertDescription>
            </Alert>
          </Show>
          <Button type="submit" class="w-full" disabled={create.isPending}>{create.isPending ? "Adding…" : "Add account"}</Button>
        </Form>
      </DialogContent>
    </Dialog>
  )
}

export default function Trading() {
  const brokers = useBrokers()
  const [adding, setAdding] = createSignal(false)
  return (
    <>
      <PageHeader title="Trading" description="Broker accounts and portfolio execution. Execution previews by default and never shorts.">
        <Button onClick={() => setAdding(true)}><Icon name="plus" /> Add account</Button>
      </PageHeader>
      <Alert class="mb-4">
        <AlertTitle>Venues and environments</AlertTitle>
        <AlertDescription>
          Binance has testnet, demo and live. Ajaib and Stockbit have no public testnet, so their “testnet” is a simulator on real market data.
        </AlertDescription>
      </Alert>
      <QueryView
        query={brokers}
        skeleton={<TableSkeleton rows={3} />}
        empty={<Empty title="No broker accounts" hint="Add a paper account to try an execution preview end to end." icon="wallet"><Button size="sm" onClick={() => setAdding(true)}>Add account</Button></Empty>}
      >
        {rows => (
          <div class="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
            <For each={rows()}>
              {b => (
                <a href={`/trading/${b.id}`} class="block">
                  <Card size="sm" class="transition-colors hover:bg-muted/40">
                    <CardHeader>
                      <CardTitle>{b.label}</CardTitle>
                      <CardDescription>{b.base_currency} · added {date(b.created_at)}</CardDescription>
                    </CardHeader>
                    <CardContent><AccountBadges b={b} /></CardContent>
                  </Card>
                </a>
              )}
            </For>
          </div>
        )}
      </QueryView>
      <AddAccount open={adding()} onOpenChange={setAdding} />
    </>
  )
}
