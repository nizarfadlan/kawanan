import { createRouter } from "@solidjs/router"
import { lazy } from "solid-js"

export const Router = createRouter({
  routes: [
    { path: "/login", component: lazy(() => import("~/pages/login")) },
    { path: "/register", component: lazy(() => import("~/pages/register")) },
    { path: "/", component: lazy(() => import("~/pages/overview")) },
    { path: "/hunts", component: lazy(() => import("~/pages/hunts")) },
    { path: "/hunts/new", component: lazy(() => import("~/pages/hunt-detail")) },
    { path: "/hunts/:id", component: lazy(() => import("~/pages/hunt-detail")) },
    { path: "/strategies", component: lazy(() => import("~/pages/strategies")) },
    { path: "/strategies/:key", component: lazy(() => import("~/pages/strategy-detail")) },
    { path: "/portfolios", component: lazy(() => import("~/pages/portfolios")) },
    { path: "/portfolios/:id", component: lazy(() => import("~/pages/portfolio-detail")) },
    { path: "/markets", component: lazy(() => import("~/pages/markets")) },
    { path: "/trading", component: lazy(() => import("~/pages/trading")) },
    { path: "/trading/:id", component: lazy(() => import("~/pages/trading-detail")) },
    { path: "/news", component: lazy(() => import("~/pages/news")) },
    { path: "/calendar", component: lazy(() => import("~/pages/calendar")) },
    { path: "/settings", component: lazy(() => import("~/pages/settings")) },
    { path: "/admin/users", component: lazy(() => import("~/pages/admin-users")) },
    { path: "*404", component: lazy(() => import("~/pages/not-found")) }
  ]
})
