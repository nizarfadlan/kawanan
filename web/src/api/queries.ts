// Every API call of the app lives here: openapi-fetch + TanStack Query. Query key = [path, params].
import { useMutation, useQuery, useQueryClient } from "@tanstack/solid-query"
import { toast } from "solid-sonner"
import { api, unwrap, type Schemas } from "./client"
import type { paths } from "./schema"

// eslint-disable-next-line @typescript-eslint/no-explicit-any
type Loose = Record<string, any>
type Path = keyof paths
const key = (path: Path, params?: unknown) => [path, params] as const
const P = {
  me: "/api/v1/auth/me",
  tokens: "/api/v1/tokens",
  secrets: "/api/v1/secrets",
  hunts: "/api/v1/hunts",
  runs: "/api/v1/runs",
  strategies: "/api/v1/strategies",
  portfolios: "/api/v1/portfolios",
  bars: "/api/v1/markets/bars",
  quote: "/api/v1/markets/quote",
  watchlist: "/api/v1/watchlist",
  brokers: "/api/v1/brokers",
  stockbit: "/api/v1/stockbit/session",
  news: "/api/v1/news",
  calendar: "/api/v1/calendar",
  adminUsers: "/api/v1/admin/users",
  research: "/api/v1/research/{source}/{symbol}"
} as const satisfies Record<string, Path>

const clean = <T extends object>(o: T): T =>
  Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined && v !== "" && v !== null)) as T

// ---------- generic mutation helper ----------

function useApiMutation<V, R>(
  fn: (v: V) => Promise<R>,
  opts: { invalidate?: string[]; success?: string | ((r: R, v: V) => string); onSuccess?: (r: R, v: V) => void } = {}
) {
  const qc = useQueryClient()
  return useMutation(() => ({
    mutationFn: fn,
    onSuccess: async (r: R, v: V) => {
      await Promise.all((opts.invalidate ?? []).map(p => qc.invalidateQueries({ queryKey: [p] })))
      if (opts.success) toast.success(typeof opts.success === "function" ? opts.success(r, v) : opts.success)
      opts.onSuccess?.(r, v)
    }
  }))
}

// ---------- auth ----------

export const useMe = () =>
  useQuery(() => ({
    queryKey: key(P.me),
    queryFn: () => unwrap(api.GET(P.me)),
    retry: false,
    staleTime: 60_000
  }))

export const useLogin = (onSuccess?: () => void) =>
  useApiMutation((body: Schemas["Credentials"]) => unwrap(api.POST("/api/v1/auth/login", { body })), {
    invalidate: [P.me],
    onSuccess
  })

export const useRegister = (onSuccess?: () => void) =>
  useApiMutation((body: Schemas["Credentials"]) => unwrap(api.POST("/api/v1/auth/register", { body })), {
    invalidate: [P.me],
    onSuccess
  })

export function useLogout(onSuccess?: () => void) {
  const qc = useQueryClient()
  return useApiMutation(() => unwrap(api.POST("/api/v1/auth/logout", { body: {} as never })), {
    onSuccess: () => {
      qc.clear()
      onSuccess?.()
    }
  })
}

export const useChangePassword = () =>
  useApiMutation((body: Schemas["PasswordChange"]) => unwrap(api.POST("/api/v1/auth/password", { body })), {
    success: "Password changed"
  })

// ---------- tokens & secrets ----------

export const useTokens = () => useQuery(() => ({ queryKey: key(P.tokens), queryFn: () => unwrap(api.GET(P.tokens)) }))

export const useCreateToken = (onSuccess?: (t: Schemas["ApiTokenCreated"]) => void) =>
  useApiMutation((name: string) => unwrap(api.POST(P.tokens, { body: { name } })), {
    invalidate: [P.tokens],
    onSuccess: t => onSuccess?.(t)
  })

export const useDeleteToken = () =>
  useApiMutation((id: string) => unwrap(api.DELETE("/api/v1/tokens/{id}", { params: { path: { id } } })), {
    invalidate: [P.tokens],
    success: "Token revoked"
  })

export const useSecrets = () => useQuery(() => ({ queryKey: key(P.secrets), queryFn: () => unwrap(api.GET(P.secrets)) }))

export const usePutSecret = () =>
  useApiMutation(
    (v: { name: string; value: string }) =>
      unwrap(api.PUT("/api/v1/secrets/{name}", { params: { path: { name: v.name } }, body: { value: v.value } })),
    { invalidate: [P.secrets], success: (_, v) => `Saved ${v.name}` }
  )

export const useDeleteSecret = () =>
  useApiMutation(
    (name: string) => unwrap(api.DELETE("/api/v1/secrets/{name}", { params: { path: { name } } })),
    { invalidate: [P.secrets], success: (_, n) => `Removed ${n}` }
  )

// ---------- hunts & runs ----------

export const useHunts = () => useQuery(() => ({ queryKey: key(P.hunts), queryFn: () => unwrap(api.GET(P.hunts)) as Promise<Schemas["Hunt"][]> }))

export const useHunt = (id: () => string) =>
  useQuery(() => ({
    queryKey: key("/api/v1/hunts/{id}", { id: id() }),
    queryFn: () => unwrap(api.GET("/api/v1/hunts/{id}", { params: { path: { id: id() } } })) as Promise<Schemas["Hunt"]>
  }))

export const useCreateHunt = (onSuccess?: (h: Schemas["Hunt"]) => void) =>
  useApiMutation((body: Schemas["HuntInput"]) => unwrap(api.POST(P.hunts, { body })) as Promise<Schemas["Hunt"]>, {
    invalidate: [P.hunts],
    success: "Hunt created",
    onSuccess: h => onSuccess?.(h)
  })

export const useUpdateHunt = () =>
  useApiMutation(
    (v: { id: string; body: Schemas["HuntInput"] }) =>
      unwrap(api.PUT("/api/v1/hunts/{id}", { params: { path: { id: v.id } }, body: v.body })),
    { invalidate: [P.hunts, "/api/v1/hunts/{id}"], success: "Hunt saved" }
  )

export const useDeleteHunt = (onSuccess?: () => void) =>
  useApiMutation((id: string) => unwrap(api.DELETE("/api/v1/hunts/{id}", { params: { path: { id } } })), {
    invalidate: [P.hunts],
    success: "Hunt deleted",
    onSuccess
  })

export const useRunHunt = () =>
  useApiMutation(
    (id: string) => unwrap(api.POST("/api/v1/hunts/{id}/run", { params: { path: { id } }, body: {} as never })),
    { invalidate: [P.runs], success: "Run started" }
  )

export const useRuns = (params: () => { hunt_id?: string; limit?: number } = () => ({}), poll = false) =>
  useQuery(() => ({
    queryKey: key(P.runs, params()),
    queryFn: () => unwrap(api.GET(P.runs, { params: { query: clean(params()) } })),
    refetchInterval: poll ? 5000 : false
  }))

export const useRun = (id: () => number) =>
  useQuery(() => ({
    queryKey: key("/api/v1/runs/{id}", { id: id() }),
    queryFn: () => unwrap(api.GET("/api/v1/runs/{id}", { params: { path: { id: id() } } }))
  }))

// ---------- strategies, portfolios, research, backtest ----------

export const useStrategies = (params: () => { symbol?: string; passed?: boolean; top?: number }) =>
  useQuery(() => ({
    queryKey: key(P.strategies, params()),
    queryFn: () => unwrap(api.GET(P.strategies, { params: { query: clean(params()) } }))
  }))

export const useStrategy = (k: () => string) =>
  useQuery(() => ({
    queryKey: key("/api/v1/strategies/{key}", { key: k() }),
    queryFn: () => unwrap(api.GET("/api/v1/strategies/{key}", { params: { path: { key: k() } } })) as Promise<Schemas["StrategyDetail"]>
  }))

export const usePortfolios = () =>
  useQuery(() => ({ queryKey: key(P.portfolios), queryFn: () => unwrap(api.GET(P.portfolios)) as Promise<Schemas["PortfolioRecord"][]> }))

export const useLatestPortfolio = () =>
  useQuery(() => ({
    queryKey: key("/api/v1/portfolios/latest"),
    queryFn: () => unwrap(api.GET("/api/v1/portfolios/latest")) as Promise<Schemas["PortfolioRecord"]>,
    retry: false
  }))

export const usePortfolio = (id: () => string) =>
  useQuery(() => ({
    queryKey: key("/api/v1/portfolios/{id}", { id: id() }),
    queryFn: () => unwrap(api.GET("/api/v1/portfolios/{id}", { params: { path: { id: id() } } })) as Promise<Schemas["PortfolioRecord"]>
  }))

export const usePortfolioSignals = (id: () => string) =>
  useQuery(() => ({
    queryKey: key("/api/v1/portfolios/{id}/signals", { id: id() }),
    queryFn: () => unwrap(api.GET("/api/v1/portfolios/{id}/signals", { params: { path: { id: id() } } })).then(r =>
        Object.entries((r as { target_weights?: Record<string, number> }).target_weights ?? {}).map(([symbol, target_weight]) => ({ symbol, target_weight }))
      )
  }))

export const useResearch = (p: () => { source: string; symbol: string; interval?: string }) =>
  useQuery(() => ({
    queryKey: key(P.research, p()),
    queryFn: () =>
      unwrap(
        api.GET(P.research, {
          params: { path: { source: p().source, symbol: p().symbol }, query: clean({ interval: p().interval }) }
        })
      ),
    retry: false
  }))

export const useBacktest = () =>
  useApiMutation((body: Schemas["BacktestInput"]) => unwrap(api.POST("/api/v1/backtest", { body })))

// ---------- markets ----------

export const useBars = (p: () => { source: string; symbol: string; interval: string; start?: string; end?: string }) =>
  useQuery(() => ({
    queryKey: key(P.bars, p()),
    queryFn: () => unwrap(api.GET(P.bars, { params: { query: clean(p()) } })),
    enabled: !!p().symbol,
    retry: false
  }))

export const useQuote = (p: () => { source: string; symbol: string }) =>
  useQuery(() => ({
    queryKey: key(P.quote, p()),
    queryFn: () => unwrap(api.GET(P.quote, { params: { query: p() } })),
    enabled: !!p().symbol,
    refetchInterval: 15_000,
    retry: false
  }))

export const useWatchlist = () =>
  useQuery(() => ({ queryKey: key(P.watchlist), queryFn: () => unwrap(api.GET(P.watchlist)) }))

export const useAddWatch = () =>
  useApiMutation((body: Schemas["WatchItem"]) => unwrap(api.PUT(P.watchlist, { body })), {
    invalidate: [P.watchlist],
    success: (_, v) => `Watching ${v.symbol}`
  })

export const useRemoveWatch = () =>
  useApiMutation((query: Schemas["WatchItem"]) => unwrap(api.DELETE(P.watchlist, { params: { query } })), {
    invalidate: [P.watchlist]
  })

// ---------- brokers & execution ----------

export const useBrokers = () => useQuery(() => ({ queryKey: key(P.brokers), queryFn: () => unwrap(api.GET(P.brokers)) }))

export const useCreateBroker = (onSuccess?: (b: Schemas["BrokerAccount"]) => void) =>
  useApiMutation((body: Schemas["BrokerInput"]) => unwrap(api.POST(P.brokers, { body: body as never })), {
    invalidate: [P.brokers],
    success: "Account added",
    onSuccess: b => onSuccess?.(b)
  })

export const useDeleteBroker = (onSuccess?: () => void) =>
  useApiMutation((id: string) => unwrap(api.DELETE("/api/v1/brokers/{id}", { params: { path: { id } } })), {
    invalidate: [P.brokers],
    success: "Account removed",
    onSuccess
  })

export const useEnableLive = () =>
  useApiMutation(
    (v: { id: string; password: string }) =>
      unwrap(api.POST("/api/v1/brokers/{id}/enable-live", { params: { path: { id: v.id } }, body: { password: v.password } })),
    { invalidate: [P.brokers], success: "Live trading enabled for this account" }
  )

export const useDisableLive = () =>
  useApiMutation(
    (id: string) => unwrap(api.POST("/api/v1/brokers/{id}/disable-live", { params: { path: { id } }, body: {} as never })),
    { invalidate: [P.brokers], success: "Live trading disabled" }
  )

export const useBrokerState = (id: () => string) =>
  useQuery(() => ({
    queryKey: key("/api/v1/brokers/{id}/state", { id: id() }),
    queryFn: () => unwrap(api.GET("/api/v1/brokers/{id}/state", { params: { path: { id: id() } } })) as Promise<Schemas["BrokerState"]>,
    refetchInterval: 10_000,
    retry: false
  }))

export const useExecute = (id: () => string) =>
  useApiMutation(
    (body: Schemas["ExecuteInput"]) =>
      unwrap(api.POST("/api/v1/brokers/{id}/execute", { params: { path: { id: id() } }, body })) as Promise<Schemas["ExecuteOutcome"]>,
    {
      invalidate: [
        "/api/v1/brokers/{id}/state",
        "/api/v1/brokers/{id}/batches",
        "/api/v1/brokers/{id}/intents",
        "/api/v1/brokers/{id}/fills"
      ],
      success: r => `Execution: ${r.status}`
    }
  )

export const useBatches = (id: () => string) =>
  useQuery(() => ({
    queryKey: key("/api/v1/brokers/{id}/batches", { id: id() }),
    queryFn: () => unwrap(api.GET("/api/v1/brokers/{id}/batches", { params: { path: { id: id() } } })) as Promise<Loose[]>
  }))

export const useIntents = (id: () => string, batchId: () => string | undefined) =>
  useQuery(() => ({
    queryKey: key("/api/v1/brokers/{id}/intents", { id: id(), batch_id: batchId() }),
    queryFn: () =>
      unwrap(
        api.GET("/api/v1/brokers/{id}/intents", {
          params: { path: { id: id() }, query: clean({ batch_id: batchId() }) }
        })
      ) as Promise<Schemas["Intent"][]>
  }))

export const useFills = (id: () => string) =>
  useQuery(() => ({
    queryKey: key("/api/v1/brokers/{id}/fills", { id: id() }),
    queryFn: () => unwrap(api.GET("/api/v1/brokers/{id}/fills", { params: { path: { id: id() } } })) as Promise<Loose[]>
  }))

// ---------- stockbit session ----------

export const useStockbit = () =>
  useQuery(() => ({ queryKey: key(P.stockbit), queryFn: () => unwrap(api.GET(P.stockbit)), retry: false }))

export const usePasteStockbit = () =>
  useApiMutation((paste: string) => unwrap(api.POST(P.stockbit, { body: { paste } })), {
    invalidate: [P.stockbit],
    success: "Stockbit session saved"
  })

export const useDeleteStockbit = () =>
  useApiMutation(() => unwrap(api.DELETE(P.stockbit)), { invalidate: [P.stockbit], success: "Stockbit session removed" })

// ---------- news & calendar ----------

export const useNews = (p: () => { market?: string; symbol?: string; q?: string; limit?: number }) =>
  useQuery(() => ({
    queryKey: key(P.news, p()),
    queryFn: () => unwrap(api.GET(P.news, { params: { query: clean(p()) } }))
  }))

export const useCalendar = (p: () => { kind?: string; region?: string; symbol?: string; from?: string; to?: string; impact?: string }) =>
  useQuery(() => ({
    queryKey: key(P.calendar, p()),
    queryFn: () => unwrap(api.GET(P.calendar, { params: { query: clean(p()) } }))
  }))

// ---------- admin ----------

export const useAdminUsers = () =>
  useQuery(() => ({ queryKey: key(P.adminUsers), queryFn: () => unwrap(api.GET(P.adminUsers)) }))

export const useUpdateUser = () =>
  useApiMutation(
    (v: { id: string; role?: "admin" | "user"; disabled?: boolean }) =>
      unwrap(api.PATCH("/api/v1/admin/users/{id}", { params: { path: { id: v.id } }, body: { role: v.role, disabled: v.disabled } })),
    { invalidate: [P.adminUsers], success: "User updated" }
  )
