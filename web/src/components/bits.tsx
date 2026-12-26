import type { JSX } from "@solidjs/web"
import { buttonVariants, type ButtonProps } from "~/components/ui/button"
import { Badge } from "~/components/ui/badge"
import { Card, CardContent } from "~/components/ui/card"

export function StatCard(props: { label: string; value: JSX.Element; hint?: JSX.Element; class?: string }) {
  return (
    <Card size="sm" class={props.class}>
      <CardContent class="space-y-1">
        <p class="text-xs font-medium text-muted-foreground">{props.label}</p>
        <p class="text-2xl font-semibold tabular-nums tracking-tight">{props.value}</p>
        {props.hint && <p class="text-xs text-muted-foreground">{props.hint}</p>}
      </CardContent>
    </Card>
  )
}

const STATUS: Record<string, "default" | "secondary" | "destructive" | "outline"> = {
  running: "default", finished: "secondary", completed: "secondary", success: "secondary", filled: "secondary", done: "secondary",
  partial: "outline", failed: "destructive", error: "destructive", rejected: "destructive", halted: "destructive", unknown: "destructive", cancelled: "outline"
}

export const StatusBadge = (props: { status: string }) => (
  <Badge variant={STATUS[props.status.toLowerCase()] ?? "outline"}>{props.status}</Badge>
)

export const PassBadge = (props: { passed: boolean }) => (
  <Badge variant={props.passed ? "default" : "outline"} class={props.passed ? "bg-emerald-600 text-white dark:bg-emerald-500" : ""}>
    {props.passed ? "PASS" : "FAIL"}
  </Badge>
)

export const ImpactBadge = (props: { impact?: string | null }) => {
  const i = () => (props.impact ?? "").toLowerCase()
  return (
    <Badge
      variant={i() === "high" ? "destructive" : "outline"}
      class={i() === "medium" ? "border-amber-500/50 text-amber-600 dark:text-amber-400" : ""}
    >
      {props.impact || "—"}
    </Badge>
  )
}

export const Mono = (props: { children: JSX.Element; class?: string }) => (
  <span class={["font-mono text-xs", props.class]}>{props.children}</span>
)

export function Section(props: { title: string; action?: JSX.Element; children: JSX.Element; class?: string }) {
  return (
    <section class={props.class}>
      <div class="mb-2 flex items-center justify-between">
        <h2 class="text-sm font-semibold">{props.title}</h2>
        {props.action}
      </div>
      {props.children}
    </section>
  )
}

export const LinkButton = (props: { href: string; children: JSX.Element; variant?: ButtonProps["variant"]; size?: ButtonProps["size"]; class?: string }) => (
  <a href={props.href} class={[buttonVariants({ variant: props.variant, size: props.size }), props.class]}>
    {props.children}
  </a>
)
