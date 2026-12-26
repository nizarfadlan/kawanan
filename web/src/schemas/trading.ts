import * as v from "valibot"
import { optNum } from "./common"

export const VENUES = ["paper", "binance", "ajaib", "stockbit"] as const
export type Venue = (typeof VENUES)[number]

/** Which environments exist per venue; testnet on Ajaib/Stockbit is the internal simulator. */
export const ENVIRONMENTS: Record<Venue, readonly string[]> = {
  paper: ["paper"],
  binance: ["testnet", "demo", "live"],
  ajaib: ["testnet", "live"],
  stockbit: ["testnet", "live"]
}

/** Credential inputs shown for a venue + environment (a simulator needs none). */
export function credentialFields(venue: Venue, env: string): { name: string; label: string; secret: boolean; multiline?: boolean }[] {
  if (venue === "paper" || env === "paper") return []
  if (venue === "binance") return [{ name: "api_key", label: "API key", secret: false }, { name: "api_secret", label: "API secret", secret: true }]
  if (venue === "ajaib" && env === "live")
    return [
      { name: "api_key", label: "API key", secret: false },
      { name: "private_key_pem", label: "Ed25519 private key (PEM)", secret: true, multiline: true }
    ]
  if (venue === "stockbit" && env === "live") return [{ name: "pin", label: "Trading PIN", secret: true }]
  return []
}

type BrokerOut = { venue: Venue; environment: string; base_currency: "USDT" | "IDR"; label: string; initial_cash: number | null; api_key: string; api_secret: string; private_key_pem: string; pin: string }
const requires = (name: "api_key" | "api_secret" | "private_key_pem" | "pin") => (i: BrokerOut) =>
  !credentialFields(i.venue, i.environment).some(f => f.name === name) || i[name].trim() !== ""

export const BrokerSchema = v.pipe(
  v.object({
    venue: v.picklist(VENUES),
    environment: v.string(),
    base_currency: v.picklist(["USDT", "IDR"]),
    label: v.pipe(v.string(), v.trim(), v.nonEmpty("Give the account a label"), v.maxLength(60)),
    initial_cash: optNum("Initial cash", { gt: 0 }),
    api_key: v.string(),
    api_secret: v.string(),
    private_key_pem: v.string(),
    pin: v.string()
  }),
  v.forward(v.check(requires("api_key"), "API key is required"), ["api_key"]),
  v.forward(v.check(requires("api_secret"), "API secret is required"), ["api_secret"]),
  v.forward(v.check(requires("private_key_pem"), "Private key is required"), ["private_key_pem"]),
  v.forward(v.check(requires("pin"), "PIN is required"), ["pin"])
)
