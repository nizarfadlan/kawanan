// One EventSource per session; HuntEvents reduce into a store the live panel and overview read.
import { createContext, createSignal, createStore, onSettled, useContext, type ParentProps } from "solid-js"
import type { Schemas } from "~/api/client"

export type HuntEvent = Schemas["HuntEvent"]
type Of<T extends HuntEvent["type"]> = Extract<HuntEvent, { type: T }>

export const FUNNEL_LABELS = [
  "Strategies tested",
  "20+ trades",
  "Sharpe in-sample",
  "Sharpe dev validation",
  "Drawdown cap",
  "Walk-forward stable",
  "Survives 2x costs",
  "CPCV paths",
  "Deflated Sharpe"
]

export interface LiveState {
  runId: number | null
  huntId: string | null
  status: "idle" | "running" | "finished"
  finalStatus: string | null
  symbols: string[]
  prices: Record<string, { price: number; prev: number }>
  agents: Record<string, Of<"AgentState">>
  feed: Of<"Evaluated">[]
  funnel: Record<string, number[]>
  winners: Of<"Winner">[]
  briefs: Record<string, Of<"Brief">["brief"]>
  tested: number
  winnerCount: number
  events: number
}

const initial = (): LiveState => ({
  runId: null,
  huntId: null,
  status: "idle",
  finalStatus: null,
  symbols: [],
  prices: {},
  agents: {},
  feed: [],
  funnel: {},
  winners: [],
  briefs: {},
  tested: 0,
  winnerCount: 0,
  events: 0
})

const FEED_CAP = 200

function reduce(s: LiveState, e: HuntEvent & { hunt_id?: string | null }) {
  s.events++
  switch (e.type) {
    case "RunStarted": {
      Object.assign(s, initial(), {
        runId: e.run_id,
        huntId: e.hunt_id ?? null,
        status: "running" as const,
        symbols: e.symbols,
        events: 1
      })
      break
    }
    case "MarketTick": {
      const prev = s.prices[e.symbol]?.price ?? e.price
      s.prices[e.symbol] = { price: e.price, prev }
      break
    }
    case "AgentState":
      s.agents[`${e.symbol}:${e.agent}`] = e
      break
    case "Evaluated":
      s.feed.unshift(e)
      if (s.feed.length > FEED_CAP) s.feed.length = FEED_CAP
      break
    case "GateFunnel":
      s.funnel[e.symbol] = e.counts
      break
    case "Winner": {
      const i = s.winners.findIndex(w => w.symbol === e.symbol && w.strategy_id === e.strategy_id)
      if (i >= 0) s.winners[i] = e
      else s.winners.push(e)
      s.winners.sort((a, b) => b.score - a.score)
      break
    }
    case "Brief":
      s.briefs[e.symbol] = e.brief
      break
    case "RunFinished":
      s.status = "finished"
      s.finalStatus = e.status
      s.tested = e.tested
      s.winnerCount = e.winners
      break
  }
}

function createLive() {
  const [state, setState] = createStore<LiveState>(initial())
  const [connected, setConnected] = createSignal(false)
  onSettled(() => {
    const es = new EventSource("/api/v1/events")
    es.onopen = () => setConnected(true)
    es.onerror = () => setConnected(false)
    es.addEventListener("hunt", ev => {
      try {
        const e = JSON.parse((ev as MessageEvent).data) as HuntEvent
        setState(s => {
          reduce(s, e)
        })
      } catch {
        /* ignore malformed frame */
      }
    })
    return () => es.close()
  })
  return { state, connected, reset: () => setState(() => initial()) }
}

const LiveContext = createContext<ReturnType<typeof createLive>>()
export const LiveProvider = (props: ParentProps) => <LiveContext value={createLive()}>{props.children}</LiveContext>
export const useLive = () => useContext(LiveContext)

/** Funnel counts summed across symbols. */
export function totalFunnel(s: LiveState): number[] {
  const out = new Array(FUNNEL_LABELS.length).fill(0)
  for (const counts of Object.values(s.funnel)) counts.forEach((c, i) => (out[i] += c))
  return out
}
