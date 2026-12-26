# LLM providers

The registry lives in [`crates/kawanan-app/src/llm/providers.rs`](../crates/kawanan-app/src/llm/providers.rs). Every
provider implements the `LlmProvider` trait (`crates/kawanan-app/src/llm/base.rs`):

```rust
async fn complete(&self, system: &str, user: &str, meta: &Meta) -> LlmResult<String>;
async fn tool_turn(&self, system: &str, transcript: &[ToolMessage], tools: &[ToolSpec]) -> LlmResult<ToolTurn>; // optional, native tools
```

Retries (statuses 408, 409, 429, 500, 502, 503, 504, 529, with exponential backoff) are handled in the HTTP layer.

## Configure

```yaml
llm:
  provider: gemini          # see the table in the README
  model: gemini-4-neon
  temperature: 0.8
  thinking_level: medium    # Gemini 4 only (low | medium | high | xhigh)
  base_url: null            # override the endpoint (proxies, gateways, local servers)
  api_key_env: null         # read the key from a different env var
  json_mode: null           # force JSON mode on/off (null = provider default)
```

Or use flags (`kwn run --provider openrouter --model <vendor/model>`) or env vars (`KWN_PROVIDER`, `KWN_MODEL`,
`KWN_BASE_URL`, `KWN_THINKING_LEVEL`). `kwn providers` lists which keys are configured.

Where keys come from: the CLI reads the process environment (and `.env`). The server reads each user's own secret
`llm.<ENV_NAME>` (for example `llm.GEMINI_API_KEY`, set in the web UI under Settings), and falls back to the process
environment only when `KWN_ALLOW_ENV_KEYS=true`.

## Registered providers

| Provider | Default model | Key env | Default base URL |
|---|---|---|---|
| `gemini` | `gemini-4-neon` | `GEMINI_API_KEY`, `GOOGLE_API_KEY` | `https://generativelanguage.googleapis.com/v1beta` |
| `openai` | none, pass `--model` | `OPENAI_API_KEY` | `https://api.openai.com/v1` |
| `anthropic` | `claude-opus-5-5` | `ANTHROPIC_API_KEY` | `https://api.anthropic.com` |
| `openrouter` | none | `OPENROUTER_API_KEY` | `https://openrouter.ai/api/v1` |
| `vercel` | `google/gemini-4-neon` | `AI_GATEWAY_API_KEY` | `https://ai-gateway.vercel.sh/v1` |
| `groq` | none | `GROQ_API_KEY` | `https://api.groq.com/openai/v1` |
| `deepseek` | none | `DEEPSEEK_API_KEY` | `https://api.deepseek.com/v1` |
| `xai` | none | `XAI_API_KEY` | `https://api.x.ai/v1` |
| `together` | none | `TOGETHER_API_KEY` | `https://api.together.xyz/v1` |
| `mistral` | none | `MISTRAL_API_KEY` | `https://api.mistral.ai/v1` |
| `ollama` | none | `OLLAMA_API_KEY` (optional) | `http://localhost:11434/v1` |
| `lmstudio` | none | `LMSTUDIO_API_KEY` (optional) | `http://localhost:1234/v1` |
| `custom` | none | `CUSTOM_LLM_API_KEY` (optional) | `http://localhost:8000/v1` (set `llm.base_url`) |
| `offline` | n/a | none | no network; quant templates (`llm/offline.rs`) |

### Local models

```bash
ollama pull <model>
kwn run --provider ollama --model <model>
```

Smaller local models work. Invalid strategies are dropped and counted, never crash the run. Bigger models produce more
valid and more creative ideas per call.

## Add a provider

OpenAI-compatible endpoint: add one `compat(...)` line to `SPECS` in `providers.rs` (name, base URL, key env names,
whether a key is required, default model) and bump the array length. No code is needed beyond that, and a one-off
endpoint works without any change through `provider: custom` with `llm.base_url`.

A different wire format needs a new `Family` variant and a request/response mapping next to the Gemini and Anthropic
ones in the same file.

## Cost control

* `swarm.agents × swarm.strategies_per_agent × swarm.generations × symbols` = strategies per cycle.
* `(agents + 1 evolver) × generations × symbols` = LLM calls per cycle (e.g. 7 × 3 × 3 = 63).
* `runtime.interval_minutes` sets how often a `--forever` loop hunts; hunts scheduled in the server use `schedule_minutes`.
* Gemini 4 Neon: lower `thinking_level` to spend fewer thinking tokens per call.
