import { createForm, Form, reset } from "@formisch/solid/v2"
import { createSignal, For, Show } from "solid-js"
import { Alert, AlertDescription, AlertTitle } from "~/components/ui/alert"
import { Badge } from "~/components/ui/badge"
import { Button } from "~/components/ui/button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "~/components/ui/card"
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "~/components/ui/dialog"
import { FieldGroup } from "~/components/ui/field"
import { Input } from "~/components/ui/input"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "~/components/ui/tabs"
import { Textarea } from "~/components/ui/textarea"
import { TextField } from "~/components/form-fields"
import { Icon } from "~/components/icon"
import { Boundary, Empty, PageHeader, QueryView, TableSkeleton } from "~/components/states"
import {
  useChangePassword, useCreateToken, useDeleteSecret, useDeleteStockbit, useDeleteToken, useMe, usePasteStockbit, usePutSecret, useSecrets, useStockbit, useTokens
} from "~/api/queries"
import { PasswordChangeSchema } from "~/schemas/auth"
import { PROVIDERS, PROVIDER_KEY_ENV } from "~/schemas/hunt"
import { ago, dateTime } from "~/lib/format"

function Profile() {
  const me = useMe()
  return (
    <Card>
      <CardHeader><CardTitle>Profile</CardTitle></CardHeader>
      <CardContent>
        <Boundary>
          <dl class="grid max-w-md grid-cols-[8rem_1fr] gap-y-2 text-sm">
            <dt class="text-muted-foreground">Email</dt><dd>{me.data.email}</dd>
            <dt class="text-muted-foreground">Name</dt><dd>{me.data.display_name || "—"}</dd>
            <dt class="text-muted-foreground">Role</dt><dd><Badge variant="secondary">{me.data.role}</Badge></dd>
            <dt class="text-muted-foreground">Member since</dt><dd>{dateTime(me.data.created_at)}</dd>
          </dl>
        </Boundary>
      </CardContent>
    </Card>
  )
}

function Password() {
  const form = createForm({ schema: PasswordChangeSchema, initialInput: { current_password: "", new_password: "", confirm: "" } })
  const change = useChangePassword()
  return (
    <Card>
      <CardHeader><CardTitle>Change password</CardTitle><CardDescription>At least 10 characters.</CardDescription></CardHeader>
      <CardContent>
        <Form
          of={form}
          class="max-w-sm space-y-4"
          onSubmit={async out => {
            try {
              await change.mutate({ current_password: out.current_password, new_password: out.new_password })
              reset(form)
            } catch {
              /* toasted globally */
            }
          }}
        >
          <FieldGroup>
            <TextField form={form} path={["current_password"]} label="Current password" type="password" autocomplete="current-password" />
            <TextField form={form} path={["new_password"]} label="New password" type="password" autocomplete="new-password" />
            <TextField form={form} path={["confirm"]} label="Confirm new password" type="password" autocomplete="new-password" />
          </FieldGroup>
          <Button type="submit" disabled={change.isPending}>Update password</Button>
        </Form>
      </CardContent>
    </Card>
  )
}

function Tokens() {
  const tokens = useTokens()
  const [name, setName] = createSignal("")
  const [created, setCreated] = createSignal<string | null>(null)
  const create = useCreateToken(t => {
    setCreated(t.token ?? null)
    setName("")
  })
  const revoke = useDeleteToken()
  return (
    <Card>
      <CardHeader>
        <CardTitle>API tokens</CardTitle>
        <CardDescription>For bots and scripts: send <code>Authorization: Bearer kwn_…</code>. The token is shown once.</CardDescription>
      </CardHeader>
      <CardContent class="space-y-4">
        <form class="flex max-w-md gap-2" onSubmit={e => { e.preventDefault(); if (name().trim()) create.mutate(name().trim()) }}>
          <Input placeholder="Token name, e.g. execution-bot" aria-label="Token name" value={name()} onValueChange={setName} />
          <Button type="submit" disabled={create.isPending || !name().trim()}>Create</Button>
        </form>
        <QueryView query={tokens} skeleton={<TableSkeleton rows={3} />} empty={<Empty title="No tokens" icon="shield" />}>
          {rows => (
            <Table>
              <TableHeader><TableRow><TableHead>Name</TableHead><TableHead>Created</TableHead><TableHead>Last used</TableHead><TableHead /></TableRow></TableHeader>
              <TableBody>
                <For each={rows()}>
                  {t => (
                    <TableRow>
                      <TableCell>{t.name} <Show when={t.revoked_at}><Badge variant="outline">revoked</Badge></Show></TableCell>
                      <TableCell class="text-muted-foreground">{dateTime(t.created_at)}</TableCell>
                      <TableCell class="text-muted-foreground">{t.last_used_at ? ago(t.last_used_at) : "never"}</TableCell>
                      <TableCell class="text-right">
                        <Show when={!t.revoked_at}>
                          <Button variant="ghost" size="sm" disabled={revoke.isPending} onClick={() => revoke.mutate(t.id)}><Icon name="trash" /> Revoke</Button>
                        </Show>
                      </TableCell>
                    </TableRow>
                  )}
                </For>
              </TableBody>
            </Table>
          )}
        </QueryView>
      </CardContent>
      <Dialog open={created() !== null} onOpenChange={(o: boolean) => !o && setCreated(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Copy your token now</DialogTitle>
            <DialogDescription>It is not stored in plain text and cannot be shown again.</DialogDescription>
          </DialogHeader>
          <Input readonly value={created() ?? ""} class="font-mono text-xs" aria-label="New token" onFocus={(e: FocusEvent) => (e.currentTarget as HTMLInputElement).select()} />
          <Button onClick={() => { void navigator.clipboard?.writeText(created() ?? ""); setCreated(null) }}>Copy and close</Button>
        </DialogContent>
      </Dialog>
    </Card>
  )
}

type SecretDef = { name: string; label: string; secret?: boolean; hint?: string }
const SECRETS: { title: string; items: SecretDef[] }[] = [
  {
    title: "LLM providers",
    items: PROVIDERS.filter(p => PROVIDER_KEY_ENV[p]).map(p => ({ name: `llm.${PROVIDER_KEY_ENV[p]}`, label: `${p} (${PROVIDER_KEY_ENV[p]})`, secret: true }))
  },
  {
    title: "News",
    items: [
      { name: "news.CRYPTOPANIC_TOKEN", label: "CryptoPanic token", secret: true },
      { name: "news.FINNHUB_API_KEY", label: "Finnhub API key", secret: true }
    ]
  },
  { title: "Network", items: [{ name: "net.proxy", label: "Outbound proxy", hint: "http, https or socks5 URL; applies to every request" }] }
]

function SecretRow(props: { def: SecretDef; updatedAt?: string }) {
  const [value, setValue] = createSignal("")
  const put = usePutSecret()
  const del = useDeleteSecret()
  return (
    <div class="grid items-center gap-2 py-2 sm:grid-cols-[14rem_1fr_auto]">
      <div class="min-w-0">
        <p class="truncate text-sm">{props.def.label}</p>
        <p class="text-xs text-muted-foreground">{props.updatedAt ? `set ${ago(props.updatedAt)}` : props.def.hint ?? "not set"}</p>
      </div>
      <Input
        type={props.def.secret ? "password" : "text"}
        autocomplete="off"
        aria-label={props.def.label}
        placeholder={props.updatedAt ? "•••••••• (enter to replace)" : "value"}
        value={value()}
        onValueChange={setValue}
      />
      <div class="flex gap-1">
        <Button
          size="sm"
          disabled={!value().trim() || put.isPending}
          onClick={async () => {
            try {
              await put.mutate({ name: props.def.name, value: value().trim() })
              setValue("")
            } catch {
              /* toasted globally */
            }
          }}
        >
          Save
        </Button>
        <Show when={props.updatedAt}>
          <Button size="icon-sm" variant="ghost" aria-label={`Remove ${props.def.label}`} disabled={del.isPending} onClick={() => del.mutate(props.def.name)}>
            <Icon name="trash" />
          </Button>
        </Show>
      </div>
    </div>
  )
}

function Secrets() {
  const secrets = useSecrets()
  const updated = (name: string) => secrets.data.find(s => s.name === name)?.updated_at
  return (
    <Card>
      <CardHeader>
        <CardTitle>Secrets</CardTitle>
        <CardDescription>Encrypted at rest with the server master key. Values are write-only: they are never returned.</CardDescription>
      </CardHeader>
      <CardContent class="space-y-6">
        <Boundary retry={() => secrets.refetch()} fallback={<TableSkeleton rows={6} />}>
          <For each={SECRETS}>
            {group => (
              <div>
                <h3 class="mb-1 text-xs font-semibold uppercase tracking-wide text-muted-foreground">{group.title}</h3>
                <div class="divide-y">
                  <For each={group.items}>{def => <SecretRow def={def} updatedAt={updated(def.name)} />}</For>
                </div>
              </div>
            )}
          </For>
        </Boundary>
      </CardContent>
    </Card>
  )
}

function Stockbit() {
  const status = useStockbit()
  const paste = usePasteStockbit()
  const remove = useDeleteStockbit()
  const [text, setText] = createSignal("")
  return (
    <Card>
      <CardHeader>
        <CardTitle>Stockbit session</CardTitle>
        <CardDescription>Used for IDX market data and, if enabled on the server, orders. Paste a cURL command, a Cookie header, a refresh token or the <code>credentialStorage</code> value from a logged-in stockbit.com tab.</CardDescription>
      </CardHeader>
      <CardContent class="space-y-3">
        <Boundary fallback={<TableSkeleton rows={1} />}>
          <div class="flex items-center gap-2 text-sm">
            <Badge variant={!status.isError && status.data.logged_in ? "default" : "outline"}>
              {!status.isError && status.data.logged_in ? "connected" : "not connected"}
            </Badge>
            <Show when={!status.isError && status.data.access_expires_in_secs != null}><span class="text-muted-foreground">access token expires in {Math.round((status.data.access_expires_in_secs ?? 0) / 60)} min</span></Show>
            <Show when={!status.isError && status.data.logged_in}>
              <Button variant="ghost" size="sm" disabled={remove.isPending} onClick={() => remove.mutate()}>Disconnect</Button>
            </Show>
          </div>
        </Boundary>
        <Textarea rows={4} class="font-mono text-xs" aria-label="Stockbit session paste" placeholder="curl 'https://exodus.stockbit.com/…' -H 'authorization: Bearer …'" value={text()} onInput={(e: InputEvent & { currentTarget: HTMLTextAreaElement }) => setText(e.currentTarget.value)} />
        <Button
          disabled={!text().trim() || paste.isPending}
          onClick={async () => {
            try {
              await paste.mutate(text().trim())
              setText("")
            } catch {
              /* toasted globally */
            }
          }}
        >
          Save session
        </Button>
        <Alert>
          <AlertTitle>Unofficial API</AlertTitle>
          <AlertDescription>Stockbit has no public trading API. Real orders need a server built with the <code>stockbit-trading</code> feature, enable-live and your PIN; they can put your account at risk.</AlertDescription>
        </Alert>
      </CardContent>
    </Card>
  )
}

export default function Settings() {
  return (
    <>
      <PageHeader title="Settings" description="Your profile, access tokens and the keys the server uses on your behalf." />
      <Tabs defaultValue="profile">
        <TabsList>
          <TabsTrigger value="profile">Profile</TabsTrigger>
          <TabsTrigger value="tokens">API tokens</TabsTrigger>
          <TabsTrigger value="secrets">Secrets</TabsTrigger>
          <TabsTrigger value="stockbit">Stockbit</TabsTrigger>
        </TabsList>
        <TabsContent value="profile" class="space-y-4 pt-3"><Profile /><Password /></TabsContent>
        <TabsContent value="tokens" class="pt-3"><Tokens /></TabsContent>
        <TabsContent value="secrets" class="pt-3"><Secrets /></TabsContent>
        <TabsContent value="stockbit" class="pt-3"><Stockbit /></TabsContent>
      </Tabs>
    </>
  )
}
