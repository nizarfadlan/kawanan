import createClient from "openapi-fetch"
import type { components, paths } from "./schema"

type Gen = components["schemas"]
// Endpoints whose bodies are free-form JSON in the OpenAPI spec get loose local types (checked against the live server).
// eslint-disable-next-line @typescript-eslint/no-explicit-any
type Loose = Record<string, any>
export type Schemas = Gen & {
  Credentials: Gen["LoginIn"] & { display_name?: string | null }
  PasswordChange: Gen["PasswordIn"]
  ApiTokenCreated: Gen["TokenOut"]
  Hunt: Omit<Gen["HuntOut"], "config"> & { config: Loose }
  HuntInput: Omit<Gen["HuntIn"], "config"> & { config: Loose }
  BacktestInput: Omit<Gen["BacktestIn"], "strategies"> & { strategies: Loose[] }
  WatchItem: Gen["WatchItemIO"]
  BrokerAccount: Gen["BrokerOut"]
  BrokerInput: Omit<Gen["BrokerIn"], "credentials" | "initial_cash"> & { credentials?: Record<string, string>; initial_cash?: string | number | null }
  ExecuteInput: Gen["ExecuteIn"]
  User: Gen["UserOut"]
  Bar: Gen["Candle"]
  StrategyDetail: Omit<Gen["StrategyOut"], "result" | "spec" | "equity"> & { result: Loose; spec: Loose; equity: Loose[] | number[] | null }
  StockbitSession: Gen["StockbitStatus"]
  Settings: Loose
  Metrics: Loose
  PortfolioRecord: Loose & { id: string }
  ExecuteOutcome: Loose
  Intent: Loose
  BrokerState: Loose
}

export const api = createClient<paths>({ baseUrl: "/", credentials: "include" })

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number
  ) {
    super(message)
  }
}

/** Fired on a 401 from any call but the auth endpoints; the app shell redirects to /login. */
export const UNAUTHORIZED_EVENT = "kwn:unauthorized"

api.use({
  onResponse({ response, schemaPath }) {
    if (response.status === 401 && !schemaPath.startsWith("/api/v1/auth/")) {
      window.dispatchEvent(new Event(UNAUTHORIZED_EVENT))
    }
  }
})

type Result<T> = { data?: T; error?: { error?: string } | undefined; response: Response }

/** Unwrap an openapi-fetch result: return `data` or throw an ApiError carrying the server's message. */
export async function unwrap<T>(request: Promise<Result<T>>): Promise<T> {
  let result: Result<T>
  try {
    result = await request
  } catch (e) {
    throw new ApiError(e instanceof Error ? e.message : "network error", 0)
  }
  if (result.response.ok) return result.data as T
  const body = result.error
  const message =
    typeof body === "object" && body && typeof body.error === "string" ? body.error : result.response.statusText || "request failed"
  throw new ApiError(message, result.response.status)
}

export const errorMessage = (e: unknown) => (e instanceof Error ? e.message : String(e))
