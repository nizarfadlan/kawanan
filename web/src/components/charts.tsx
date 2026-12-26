import {
  AreaSeries,
  CandlestickSeries,
  ColorType,
  HistogramSeries,
  createChart,
  type IChartApi,
  type ISeriesApi,
  type UTCTimestamp
} from "lightweight-charts"
import { createEffect, onSettled } from "solid-js"
import { isDark } from "~/lib/theme"
import { parseTime } from "~/lib/format"
import type { Schemas } from "~/api/client"

const UP = "#10b981"
const DOWN = "#f43f5e"
const DAY = 86400

function theme(dark: boolean) {
  return {
    layout: {
      background: { type: ColorType.Solid, color: "transparent" },
      textColor: dark ? "#a1a1aa" : "#52525b",
      fontFamily: "inherit"
    },
    grid: {
      vertLines: { color: dark ? "#ffffff0d" : "#0000000d" },
      horzLines: { color: dark ? "#ffffff0d" : "#0000000d" }
    },
    rightPriceScale: { borderVisible: false },
    timeScale: { borderVisible: false }
  }
}

export type EquityPoint = { time: number; value: number }

/** Normalises stored equity (bare values or {ts, equity}) to chart points; bare values get bar-index time. */
export function equityPoints(equity: Schemas["StrategyDetail"]["equity"]): { points: EquityPoint[]; indexed: boolean } {
  equity ??= []
  const first = equity[0]
  if (first !== undefined && typeof first === "object") {
    const points: EquityPoint[] = []
    let last = -Infinity
    for (const p of equity as { ts: string | number; equity: number }[]) {
      const ms = parseTime(p.ts)
      if (ms === null) continue
      const t = Math.floor(ms / 1000)
      if (t > last) {
        points.push({ time: t, value: p.equity })
        last = t
      }
    }
    return { points, indexed: false }
  }
  return { points: (equity as number[]).map((value, i) => ({ time: (i + 1) * DAY, value })), indexed: true }
}

export function EquityChart(props: { points: EquityPoint[]; indexed?: boolean; class?: string }) {
  let el!: HTMLDivElement
  let chart: IChartApi | undefined
  let series: ISeriesApi<"Area"> | undefined
  createEffect(
    () => ({ points: props.points, dark: isDark(), indexed: props.indexed }),
    ({ points, dark, indexed }) => {
      if (!chart) {
        chart = createChart(el, { autoSize: true, ...theme(dark) })
        series = chart.addSeries(AreaSeries, {
          lineColor: UP,
          topColor: "#10b98133",
          bottomColor: "#10b98100",
          lineWidth: 2,
          priceLineVisible: false
        })
      }
      chart.applyOptions({
        ...theme(dark),
        localization: { timeFormatter: indexed ? (t: number) => `bar ${t / DAY}` : undefined },
        timeScale: {
          borderVisible: false,
          tickMarkFormatter: indexed ? (t: number) => String(t / DAY) : undefined
        }
      })
      series!.setData(points.map(p => ({ time: p.time as UTCTimestamp, value: p.value })))
      chart.timeScale().fitContent()
    }
  )
  onSettled(() => () => chart?.remove())
  return <div ref={el} class={props.class ?? "h-64 w-full"} role="img" aria-label="Equity curve" />
}

export function CandleChart(props: { bars: Schemas["Bar"][]; class?: string }) {
  let el!: HTMLDivElement
  let chart: IChartApi | undefined
  let candles: ISeriesApi<"Candlestick"> | undefined
  let volume: ISeriesApi<"Histogram"> | undefined
  createEffect(
    () => ({ bars: props.bars, dark: isDark() }),
    ({ bars, dark }) => {
      if (!chart) {
        chart = createChart(el, { autoSize: true, ...theme(dark) })
        candles = chart.addSeries(CandlestickSeries, {
          upColor: UP,
          downColor: DOWN,
          wickUpColor: UP,
          wickDownColor: DOWN,
          borderVisible: false
        })
        volume = chart.addSeries(HistogramSeries, { priceFormat: { type: "volume" }, priceScaleId: "" })
        volume.priceScale().applyOptions({ scaleMargins: { top: 0.8, bottom: 0 } })
      }
      chart.applyOptions(theme(dark))
      const rows: { time: UTCTimestamp; b: Schemas["Bar"] }[] = []
      let last = -Infinity
      for (const b of bars) {
        const ms = parseTime(b.ts)
        if (ms === null) continue
        const t = Math.floor(ms / 1000)
        if (t > last) {
          rows.push({ time: t as UTCTimestamp, b })
          last = t
        }
      }
      candles!.setData(rows.map(({ time, b }) => ({ time, open: b.open, high: b.high, low: b.low, close: b.close })))
      volume!.setData(
        rows.map(({ time, b }) => ({ time, value: b.volume, color: b.close >= b.open ? "#10b98155" : "#f43f5e55" }))
      )
      chart.timeScale().fitContent()
    }
  )
  onSettled(() => () => chart?.remove())
  return <div ref={el} class={props.class ?? "h-96 w-full"} role="img" aria-label="Price chart" />
}
