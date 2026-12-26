import { createSignal, For, Show } from "solid-js"
import { Button } from "~/components/ui/button"
import { Badge } from "~/components/ui/badge"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { ConfirmDialog } from "~/components/confirm-dialog"
import { Empty, PageHeader, QueryView, TableSkeleton } from "~/components/states"
import { LinkButton } from "~/components/bits"
import { Icon } from "~/components/icon"
import { useDeleteHunt, useHunts, useRunHunt } from "~/api/queries"
import { date } from "~/lib/format"
import type { Schemas } from "~/api/client"

export default function Hunts() {
  const hunts = useHunts()
  const run = useRunHunt()
  const [toDelete, setToDelete] = createSignal<Schemas["Hunt"] | null>(null)
  const del = useDeleteHunt(() => setToDelete(null))
  return (
    <>
      <PageHeader title="Hunts" description="Saved configurations the swarm hunts with, run on demand or on a schedule.">
        <LinkButton href="/hunts/new">
          <Icon name="plus" /> New hunt
        </LinkButton>
      </PageHeader>
      <QueryView
        query={hunts}
        skeleton={<TableSkeleton />}
        empty={
          <Empty title="No hunts yet" hint="A hunt bundles the data, swarm, gate and portfolio settings. Start from the crypto or IDX preset." icon="target">
            <LinkButton href="/hunts/new" size="sm">Create your first hunt</LinkButton>
          </Empty>
        }
      >
        {rows => (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Name</TableHead>
                <TableHead>Data</TableHead>
                <TableHead>Model</TableHead>
                <TableHead>Schedule</TableHead>
                <TableHead>Created</TableHead>
                <TableHead class="text-right">Actions</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              <For each={rows()}>
                {h => (
                  <TableRow>
                    <TableCell>
                      <a href={`/hunts/${h.id}`} class="font-medium hover:underline">{h.name}</a>
                    </TableCell>
                    <TableCell class="text-muted-foreground">
                      {h.config.data.source} · {h.config.data.symbols.slice(0, 3).join(", ")}
                      {h.config.data.symbols.length > 3 ? ` +${h.config.data.symbols.length - 3}` : ""}
                    </TableCell>
                    <TableCell class="text-muted-foreground">{h.config.llm.provider}</TableCell>
                    <TableCell>
                      <Show when={h.enabled && h.schedule_minutes} fallback={<Badge variant="outline">manual</Badge>}>
                        <Badge>every {h.schedule_minutes} min</Badge>
                      </Show>
                    </TableCell>
                    <TableCell class="text-muted-foreground">{date(h.created_at)}</TableCell>
                    <TableCell class="text-right">
                      <div class="flex justify-end gap-1">
                        <Button size="sm" variant="outline" disabled={run.isPending} onClick={() => run.mutate(h.id)}>
                          <Icon name="play" /> Run
                        </Button>
                        <Button size="icon-sm" variant="ghost" aria-label={`Delete ${h.name}`} onClick={() => setToDelete(h)}>
                          <Icon name="trash" />
                        </Button>
                      </div>
                    </TableCell>
                  </TableRow>
                )}
              </For>
            </TableBody>
          </Table>
        )}
      </QueryView>
      <ConfirmDialog
        open={toDelete() !== null}
        onOpenChange={o => !o && setToDelete(null)}
        title="Delete hunt?"
        description={<>“{toDelete()?.name}” and its schedule are removed. Past runs and strategies are kept.</>}
        confirmLabel="Delete"
        destructive
        pending={del.isPending}
        onConfirm={() => toDelete() && del.mutate(toDelete()!.id)}
      />
    </>
  )
}
