import { For, Show } from "solid-js"
import { Badge } from "~/components/ui/badge"
import { Switch } from "~/components/ui/switch"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "~/components/ui/table"
import { SimpleSelect } from "~/components/simple-select"
import { Boundary, Empty, ErrorState, PageHeader, QueryView, TableSkeleton } from "~/components/states"
import { useAdminUsers, useMe, useUpdateUser } from "~/api/queries"
import { date } from "~/lib/format"

const ROLES = [{ value: "user", label: "user" }, { value: "admin", label: "admin" }]

export default function AdminUsers() {
  const me = useMe()
  const users = useAdminUsers()
  const update = useUpdateUser()
  return (
    <Boundary fallback={<TableSkeleton />}>
      <Show when={me.data.role === "admin"} fallback={<ErrorState error={new Error("Admins only")} />}>
        <PageHeader title="Users" description="Everyone with an account on this server. Disabled users cannot sign in." />
        <QueryView query={users} skeleton={<TableSkeleton />} empty={<Empty title="No users" icon="users" />}>
          {rows => (
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Email</TableHead>
                  <TableHead>Name</TableHead>
                  <TableHead>Joined</TableHead>
                  <TableHead>Role</TableHead>
                  <TableHead>Disabled</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                <For each={rows()}>
                  {u => (
                    <TableRow>
                      <TableCell>{u.email} <Show when={u.id === me.data.id}><Badge variant="outline">you</Badge></Show></TableCell>
                      <TableCell class="text-muted-foreground">{u.display_name || "—"}</TableCell>
                      <TableCell class="text-muted-foreground">{date(u.created_at)}</TableCell>
                      <TableCell>
                        <SimpleSelect size="sm" class="w-28" aria-label={`Role of ${u.email}`} value={u.role} options={ROLES} onChange={r => update.mutate({ id: u.id, role: r as "admin" | "user" })} />
                      </TableCell>
                      <TableCell>
                        <Switch
                          aria-label={`Disable ${u.email}`}
                          checked={u.disabled}
                          disabled={u.id === me.data.id}
                          onCheckedChange={(c: boolean) => update.mutate({ id: u.id, disabled: c })}
                        />
                      </TableCell>
                    </TableRow>
                  )}
                </For>
              </TableBody>
            </Table>
          )}
        </QueryView>
      </Show>
    </Boundary>
  )
}
