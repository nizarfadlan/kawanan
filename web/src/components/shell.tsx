import { For, Show, type ParentProps } from "solid-js"
import { useLocation } from "@solidjs/router"
import { Button } from "~/components/ui/button"
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarInset,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarProvider,
  SidebarTrigger
} from "~/components/ui/sidebar"
import { Icon, type IconName } from "~/components/icon"
import { isDark, toggleTheme } from "~/lib/theme"
import { useLogout } from "~/api/queries"
import type { Schemas } from "~/api/client"

const NAV: { group: string; items: { href: string; label: string; icon: IconName }[] }[] = [
  {
    group: "Research",
    items: [
      { href: "/", label: "Overview", icon: "home" },
      { href: "/hunts", label: "Hunts", icon: "target" },
      { href: "/strategies", label: "Strategies", icon: "chart" },
      { href: "/portfolios", label: "Portfolios", icon: "briefcase" }
    ]
  },
  {
    group: "Markets",
    items: [
      { href: "/markets", label: "Markets", icon: "candles" },
      { href: "/news", label: "News", icon: "news" },
      { href: "/calendar", label: "Calendar", icon: "calendar" }
    ]
  },
  { group: "Execution", items: [{ href: "/trading", label: "Trading", icon: "wallet" }] }
]

export function Shell(props: ParentProps<{ user: Schemas["User"] }>) {
  const loc = useLocation()
  const logout = useLogout(() => window.location.assign("/login"))
  const active = (href: string) => (href === "/" ? loc.pathname === "/" : loc.pathname.startsWith(href))
  const items = () => [
    ...NAV,
    {
      group: "Account",
      items: [
        { href: "/settings", label: "Settings", icon: "settings" as IconName },
        ...(props.user.role === "admin" ? [{ href: "/admin/users", label: "Users", icon: "users" as IconName }] : [])
      ]
    }
  ]
  return (
    <SidebarProvider>
      <Sidebar collapsible="icon">
        <SidebarHeader>
          <a href="/" class="flex items-center gap-2 px-2 py-1.5 font-semibold tracking-tight">
            <span class="grid size-6 place-items-center rounded-md bg-primary text-xs text-primary-foreground">K</span>
            <span class="group-data-[collapsible=icon]:hidden">Kawanan</span>
          </a>
        </SidebarHeader>
        <SidebarContent>
          <For each={items()}>
            {g => (
              <SidebarGroup>
                <SidebarGroupLabel>{g.group}</SidebarGroupLabel>
                <SidebarMenu>
                  <For each={g.items}>
                    {item => (
                      <SidebarMenuItem>
                        <SidebarMenuButton as="a" href={item.href} isActive={active(item.href)} tooltip={item.label}>
                          <Icon name={item.icon} />
                          <span>{item.label}</span>
                        </SidebarMenuButton>
                      </SidebarMenuItem>
                    )}
                  </For>
                </SidebarMenu>
              </SidebarGroup>
            )}
          </For>
        </SidebarContent>
        <SidebarFooter>
          <div class="flex items-center justify-between gap-1 px-2 group-data-[collapsible=icon]:flex-col">
            <span class="truncate text-xs text-muted-foreground group-data-[collapsible=icon]:hidden" title={props.user.email}>
              {props.user.display_name || props.user.email}
            </span>
            <div class="flex">
              <Button variant="ghost" size="icon-sm" onClick={toggleTheme} aria-label="Toggle theme">
                <Icon name={isDark() ? "sun" : "moon"} />
              </Button>
              <Button variant="ghost" size="icon-sm" onClick={() => logout.mutate()} aria-label="Sign out">
                <Icon name="logout" />
              </Button>
            </div>
          </div>
        </SidebarFooter>
      </Sidebar>
      <SidebarInset>
        <header class="flex h-12 items-center gap-2 border-b px-4">
          <SidebarTrigger />
          <Show when={props.user.role === "admin"}>
            <span class="rounded-full bg-muted px-2 py-0.5 text-xs text-muted-foreground">admin</span>
          </Show>
        </header>
        <div class="mx-auto w-full max-w-7xl p-4 md:p-6">{props.children}</div>
      </SidebarInset>
    </SidebarProvider>
  )
}
