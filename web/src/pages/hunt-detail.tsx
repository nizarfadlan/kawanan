import { createForm, Form, reset } from "@formisch/solid/v2"
import { useNavigate, useParams } from "@solidjs/router"
import { createSignal, For, Show, untrack } from "solid-js"
import { Button } from "~/components/ui/button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "~/components/ui/card"
import { FieldGroup } from "~/components/ui/field"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { ConfirmDialog } from "~/components/confirm-dialog"
import { SelectField, SwitchField, TextField } from "~/components/form-fields"
import { Icon } from "~/components/icon"
import { LivePanel } from "~/components/live-panel"
import { StatusBadge } from "~/components/bits"
import { Boundary, PageHeader, QueryView, TableSkeleton, Empty } from "~/components/states"
import { useCreateHunt, useDeleteHunt, useHunt, useRunHunt, useRuns, useUpdateHunt } from "~/api/queries"
import { CRYPTO_SETTINGS, HuntFormSchema, IDX_SETTINGS, SECTIONS, toFormInput, toHuntInput } from "~/schemas/hunt"
import { ago, dateTime, int } from "~/lib/format"
import type { Schemas } from "~/api/client"

function HuntForm(props: { hunt?: Schemas["Hunt"] }) {
  const navigate = useNavigate()
  // One-shot seed: the form owns its state after mount; saves must not reset what the user is typing.
  const seed = untrack(() => props.hunt)
  const [base, setBase] = createSignal<Schemas["Settings"]>(seed?.config ?? CRYPTO_SETTINGS)
  const form = createForm({
    schema: HuntFormSchema,
    initialInput: toFormInput(seed ?? { name: "", schedule_minutes: null, enabled: false, config: CRYPTO_SETTINGS })
  })
  const create = useCreateHunt(h => navigate(`/hunts/${h.id}`))
  const update = useUpdateHunt()

  const applyPreset = (config: Schemas["Settings"], name: string) => {
    setBase(config)
    reset(form, { initialInput: toFormInput({ name, schedule_minutes: null, enabled: false, config }) })
  }

  return (
    <Form
      of={form}
      class="space-y-4"
      onSubmit={out => {
        const body = toHuntInput(base(), out)
        if (seed) update.mutate({ id: seed.id, body })
        else create.mutate(body)
      }}
    >
      <Card>
        <CardHeader>
          <CardTitle>{seed ? "Configuration" : "New hunt"}</CardTitle>
          <CardDescription>
            Same validation as the server: fractions stay within 0–1, CPCV combinations within 45.
          </CardDescription>
        </CardHeader>
        <CardContent class="space-y-5">
          <Show when={!seed}>
            <div class="flex flex-wrap items-center gap-2">
              <span class="text-sm text-muted-foreground">Start from</span>
              <Button type="button" variant="outline" size="sm" onClick={() => applyPreset(CRYPTO_SETTINGS, "Crypto majors")}>Crypto (Binance)</Button>
              <Button type="button" variant="outline" size="sm" onClick={() => applyPreset(IDX_SETTINGS, "IDX blue chips")}>IDX (Yahoo .JK)</Button>
            </div>
          </Show>
          <FieldGroup class="grid gap-4 md:grid-cols-3">
            <TextField form={form} path={["name"]} label="Name" class="md:col-span-1" />
            <TextField form={form} path={["schedule_minutes"]} label="Schedule (minutes)" hint="empty = manual only" />
            <div class="flex items-end pb-1.5">
              <SwitchField form={form} path={["enabled"]} label="Run on schedule" />
            </div>
          </FieldGroup>
        </CardContent>
      </Card>

      <For each={SECTIONS}>
        {section => (
          <Card>
            <CardHeader>
              <CardTitle>{section.title}</CardTitle>
              <CardDescription>{section.description}</CardDescription>
            </CardHeader>
            <CardContent>
              <FieldGroup class="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
                <For each={section.fields}>
                  {spec => {
                    const cls = spec.span === 2 ? "sm:col-span-2" : undefined
                    return spec.kind === "select" ? (
                      <SelectField form={form} path={spec.path} label={spec.label} hint={spec.hint} options={spec.options!} class={cls} />
                    ) : spec.kind === "switch" ? (
                      <div class="flex items-end pb-1.5"><SwitchField form={form} path={spec.path} label={spec.label} /></div>
                    ) : (
                      <TextField form={form} path={spec.path} label={spec.label} hint={spec.hint} placeholder={spec.placeholder} class={cls} />
                    )
                  }}
                </For>
              </FieldGroup>
            </CardContent>
          </Card>
        )}
      </For>

      <div class="sticky bottom-0 -mx-4 flex justify-end gap-2 border-t bg-background/90 px-4 py-3 backdrop-blur md:-mx-6 md:px-6">
        <Button type="button" variant="outline" onClick={() => navigate("/hunts")}>Cancel</Button>
        <Button type="submit" disabled={create.isPending || update.isPending}>
          {create.isPending || update.isPending ? "Saving…" : seed ? "Save changes" : "Create hunt"}
        </Button>
      </div>
    </Form>
  )
}

function HuntRuns(props: { id: string }) {
  const runs = useRuns(() => ({ hunt_id: props.id, limit: 10 }), true)
  return (
    <QueryView query={runs} skeleton={<TableSkeleton rows={3} />} empty={<Empty title="No runs for this hunt yet" icon="target" />}>
      {rows => (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Run</TableHead>
              <TableHead>Started</TableHead>
              <TableHead>Symbols</TableHead>
              <TableHead class="text-right">Tested</TableHead>
              <TableHead class="text-right">Winners</TableHead>
              <TableHead>Status</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <For each={rows()}>
              {r => (
                <TableRow>
                  <TableCell>#{r.id}</TableCell>
                  <TableCell title={dateTime(r.started_at)}>{ago(r.started_at)}</TableCell>
                  <TableCell class="max-w-56 truncate text-muted-foreground">{r.symbols.join(", ")}</TableCell>
                  <TableCell class="text-right tabular-nums">{int(r.tested)}</TableCell>
                  <TableCell class="text-right tabular-nums">{int(r.winners)}</TableCell>
                  <TableCell><StatusBadge status={r.status} /></TableCell>
                </TableRow>
              )}
            </For>
          </TableBody>
        </Table>
      )}
    </QueryView>
  )
}

export default function HuntDetail() {
  const params = useParams()
  const navigate = useNavigate()
  const id = () => params.id as string | undefined
  const hunt = useHunt(() => id() ?? "")
  const run = useRunHunt()
  const [confirmDelete, setConfirmDelete] = createSignal(false)
  const del = useDeleteHunt(() => navigate("/hunts"))

  return (
    <Show when={id()} fallback={<><PageHeader title="New hunt" /><HuntForm /></>} keyed>
      {huntId => (
        <>
          <Boundary fallback={<PageHeader title="Hunt" />} retry={() => hunt.refetch()}>
            <PageHeader title={hunt.data.name} description={`${hunt.data.config.data.source} · ${hunt.data.config.data.symbols.join(", ")}`}>
              <Button variant="outline" size="icon" aria-label="Delete hunt" onClick={() => setConfirmDelete(true)}>
                <Icon name="trash" />
              </Button>
              <Button disabled={run.isPending} onClick={() => run.mutate(huntId)}>
                <Icon name="play" /> Run now
              </Button>
            </PageHeader>
          </Boundary>
          <div class="space-y-6">
            <LivePanel huntId={huntId} />
            <Card>
              <CardHeader><CardTitle>Runs</CardTitle></CardHeader>
              <CardContent><HuntRuns id={huntId} /></CardContent>
            </Card>
            <Boundary retry={() => hunt.refetch()} fallback={<TableSkeleton rows={10} />}>
              <HuntForm hunt={hunt.data} />
            </Boundary>
          </div>
          <ConfirmDialog
            open={confirmDelete()}
            onOpenChange={setConfirmDelete}
            title="Delete hunt?"
            description="Its schedule stops. Past runs and strategies are kept."
            confirmLabel="Delete"
            destructive
            pending={del.isPending}
            onConfirm={() => del.mutate(huntId)}
          />
        </>
      )}
    </Show>
  )
}
