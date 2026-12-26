import { createSignal, For } from "solid-js"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "~/components/ui/tabs"
import { ImpactBadge } from "~/components/bits"
import { SimpleSelect } from "~/components/simple-select"
import { Empty, PageHeader, QueryView, TableSkeleton } from "~/components/states"
import { useCalendar } from "~/api/queries"
import { date, dateTime } from "~/lib/format"

const IMPACT = [
  { value: "", label: "All impact" },
  { value: "High", label: "High" },
  { value: "Medium", label: "Medium" },
  { value: "Low", label: "Low" }
]

function Economic() {
  const [impact, setImpact] = createSignal("")
  const events = useCalendar(() => ({ kind: "economic", impact: impact() }))
  return (
    <div class="space-y-3">
      <SimpleSelect class="w-40" aria-label="Impact" value={impact()} options={IMPACT} onChange={setImpact} />
      <QueryView query={events} skeleton={<TableSkeleton />} empty={<Empty title="No economic events" hint="The Forex Factory feed refreshes hourly." icon="calendar" />}>
        {rows => (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>When</TableHead>
                <TableHead>Region</TableHead>
                <TableHead>Event</TableHead>
                <TableHead>Impact</TableHead>
                <TableHead class="text-right">Previous</TableHead>
                <TableHead class="text-right">Forecast</TableHead>
                <TableHead class="text-right">Actual</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              <For each={rows()}>
                {e => (
                  <TableRow>
                    <TableCell class="whitespace-nowrap">{dateTime(e.event_at)}</TableCell>
                    <TableCell>{e.region}</TableCell>
                    <TableCell>{e.title}</TableCell>
                    <TableCell><ImpactBadge impact={e.impact} /></TableCell>
                    <TableCell class="text-right tabular-nums text-muted-foreground">{e.previous || "—"}</TableCell>
                    <TableCell class="text-right tabular-nums text-muted-foreground">{e.forecast || "—"}</TableCell>
                    <TableCell class="text-right tabular-nums">{e.actual || "—"}</TableCell>
                  </TableRow>
                )}
              </For>
            </TableBody>
          </Table>
        )}
      </QueryView>
    </div>
  )
}

function Actions() {
  const events = useCalendar(() => ({ kind: "corporate_action", region: "IDX" }))
  return (
    <QueryView query={events} skeleton={<TableSkeleton />} empty={<Empty title="No IDX corporate actions" hint="idx.co.id is behind Cloudflare; set a proxy in Settings if the fetch fails." icon="calendar" />}>
      {rows => (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Date</TableHead>
              <TableHead>Symbol</TableHead>
              <TableHead>Action</TableHead>
              <TableHead>Source</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <For each={rows()}>
              {e => (
                <TableRow>
                  <TableCell class="whitespace-nowrap">{date(e.event_at)}</TableCell>
                  <TableCell class="font-medium">{e.symbol ?? "—"}</TableCell>
                  <TableCell>{e.title}</TableCell>
                  <TableCell class="text-muted-foreground">{e.source}</TableCell>
                </TableRow>
              )}
            </For>
          </TableBody>
        </Table>
      )}
    </QueryView>
  )
}

function Holidays() {
  const events = useCalendar(() => ({ kind: "holiday", region: "IDX" }))
  return (
    <QueryView query={events} skeleton={<TableSkeleton rows={5} />} empty={<Empty title="No holidays loaded" icon="calendar" />}>
      {rows => (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Date</TableHead>
              <TableHead>Holiday</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <For each={rows()}>
              {e => (
                <TableRow>
                  <TableCell class="whitespace-nowrap">{date(e.event_at)}</TableCell>
                  <TableCell>{e.title}</TableCell>
                </TableRow>
              )}
            </For>
          </TableBody>
        </Table>
      )}
    </QueryView>
  )
}

export default function Calendar() {
  return (
    <>
      <PageHeader title="Calendar" description="World economic releases, IDX corporate actions and exchange holidays." />
      <Tabs defaultValue="economic">
        <TabsList>
          <TabsTrigger value="economic">World economic</TabsTrigger>
          <TabsTrigger value="actions">IDX corporate actions</TabsTrigger>
          <TabsTrigger value="holidays">IDX holidays</TabsTrigger>
        </TabsList>
        <TabsContent value="economic" class="pt-3"><Economic /></TabsContent>
        <TabsContent value="actions" class="pt-3"><Actions /></TabsContent>
        <TabsContent value="holidays" class="pt-3"><Holidays /></TabsContent>
      </Tabs>
    </>
  )
}
