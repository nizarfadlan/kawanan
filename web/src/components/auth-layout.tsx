import type { ParentProps } from "solid-js"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "~/components/ui/card"

export function AuthLayout(props: ParentProps<{ title: string; description: string }>) {
  return (
    <main class="grid min-h-svh place-items-center bg-muted/30 p-4">
      <div class="w-full max-w-sm space-y-6">
        <div class="flex items-center justify-center gap-2 font-semibold tracking-tight">
          <span class="grid size-8 place-items-center rounded-lg bg-primary text-sm text-primary-foreground">K</span>
          <span class="text-lg">Kawanan</span>
        </div>
        <Card>
          <CardHeader>
            <CardTitle>{props.title}</CardTitle>
            <CardDescription>{props.description}</CardDescription>
          </CardHeader>
          <CardContent>{props.children}</CardContent>
        </Card>
      </div>
    </main>
  )
}
