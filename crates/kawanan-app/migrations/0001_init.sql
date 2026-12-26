-- Kawanan schema. Every user-owned row carries user_id; cross-table references include it
-- (composite FKs) so one tenant can never point at another tenant's run or broker account.

CREATE TABLE users (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  email text NOT NULL UNIQUE,                       -- stored lowercased
  password_hash text NOT NULL,
  display_name text,
  role text NOT NULL CHECK (role IN ('admin', 'user')),
  disabled boolean NOT NULL DEFAULT false,
  created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE sessions (
  token_hash bytea PRIMARY KEY,
  user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
  created_at timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL
);
CREATE INDEX sessions_user ON sessions (user_id);

CREATE TABLE api_tokens (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
  name text NOT NULL,
  token_hash bytea NOT NULL UNIQUE,
  created_at timestamptz NOT NULL DEFAULT now(),
  last_used_at timestamptz,
  revoked_at timestamptz
);
CREATE INDEX api_tokens_user ON api_tokens (user_id);

CREATE TABLE user_secrets (
  user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
  name text NOT NULL,
  nonce bytea NOT NULL,
  ciphertext bytea NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (user_id, name)
);

CREATE TABLE hunts (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
  name text NOT NULL,
  config jsonb NOT NULL,
  schedule_minutes integer CHECK (schedule_minutes IS NULL OR schedule_minutes > 0),
  enabled boolean NOT NULL DEFAULT false,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX hunts_user ON hunts (user_id);

CREATE TABLE runs (
  id bigserial PRIMARY KEY,
  user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
  hunt_id uuid REFERENCES hunts ON DELETE SET NULL,
  started_at timestamptz NOT NULL DEFAULT now(),
  finished_at timestamptz,
  provider text NOT NULL,
  model text NOT NULL,
  source text NOT NULL,
  symbols text[] NOT NULL DEFAULT '{}',
  tested integer NOT NULL DEFAULT 0,
  winners integer NOT NULL DEFAULT 0,
  status text NOT NULL,
  usage jsonb,
  report_md text,
  UNIQUE (id, user_id)
);
CREATE INDEX runs_user_started ON runs (user_id, id DESC);
CREATE INDEX runs_hunt ON runs (hunt_id);

CREATE TABLE strategies (
  user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
  key text NOT NULL,
  id text NOT NULL,
  symbol text NOT NULL,
  run_id bigint NOT NULL,
  name text NOT NULL,
  agent text NOT NULL,
  generation integer NOT NULL,
  kind text NOT NULL DEFAULT 'single' CHECK (kind IN ('single', 'pair')),
  spec jsonb NOT NULL,
  result jsonb NOT NULL,
  equity jsonb NOT NULL,
  passed boolean NOT NULL,
  score float8 NOT NULL,
  sharpe_oos float8 NOT NULL,
  dsr float8 NOT NULL,
  first_seen timestamptz NOT NULL,
  updated_at timestamptz NOT NULL,
  times_validated integer NOT NULL DEFAULT 1,
  PRIMARY KEY (user_id, key),
  FOREIGN KEY (run_id, user_id) REFERENCES runs (id, user_id) ON DELETE CASCADE
);
CREATE INDEX strategies_rank ON strategies (user_id, passed, score DESC);
CREATE INDEX strategies_symbol ON strategies (user_id, symbol);

CREATE TABLE portfolios (
  user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
  id text NOT NULL,
  run_id bigint NOT NULL,
  payload jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  seq bigserial NOT NULL,                           -- creation order (created_at ties inside one transaction)
  PRIMARY KEY (user_id, id),
  FOREIGN KEY (run_id, user_id) REFERENCES runs (id, user_id) ON DELETE CASCADE
);
CREATE INDEX portfolios_user_seq ON portfolios (user_id, seq DESC);

-- Frozen portfolios are immutable.
CREATE FUNCTION portfolios_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'A frozen portfolio cannot be changed'; END $$;
CREATE TRIGGER portfolios_no_update BEFORE UPDATE ON portfolios
  FOR EACH ROW EXECUTE FUNCTION portfolios_immutable();

-- Market data is public and shared by all users.
CREATE TABLE bars (
  source text NOT NULL,
  symbol text NOT NULL,
  interval text NOT NULL,
  ts timestamptz NOT NULL,
  open float8 NOT NULL, high float8 NOT NULL, low float8 NOT NULL, close float8 NOT NULL, volume float8 NOT NULL,
  PRIMARY KEY (source, symbol, interval, ts)
);

CREATE TABLE broker_accounts (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
  venue text NOT NULL CHECK (venue IN ('paper', 'binance', 'ajaib', 'stockbit')),
  environment text NOT NULL CHECK (environment IN ('paper', 'testnet', 'demo', 'live')),
  label text NOT NULL,
  base_currency text NOT NULL,
  nonce bytea NOT NULL,
  ciphertext bytea NOT NULL,
  live_enabled boolean NOT NULL DEFAULT false,
  created_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (id, user_id)
);
CREATE INDEX broker_accounts_user ON broker_accounts (user_id);

CREATE TABLE exec_sessions (
  user_id uuid NOT NULL,
  account_id uuid NOT NULL,
  session_date date NOT NULL,
  baseline_equity numeric NOT NULL CHECK (baseline_equity > 0),
  halted boolean NOT NULL DEFAULT false,
  reason text,
  PRIMARY KEY (account_id, session_date),
  FOREIGN KEY (account_id, user_id) REFERENCES broker_accounts (id, user_id) ON DELETE CASCADE
);

CREATE TABLE exec_batches (
  id text NOT NULL,
  user_id uuid NOT NULL,
  account_id uuid NOT NULL,
  portfolio_id text NOT NULL,
  signal_session date NOT NULL,
  state text NOT NULL CHECK (state IN ('prepared', 'executing', 'compensating', 'unhedged', 'complete', 'failed')),
  pre_positions jsonb NOT NULL DEFAULT '{}',
  error text,
  created_at timestamptz NOT NULL DEFAULT now(),
  seq bigserial NOT NULL,
  PRIMARY KEY (user_id, id),
  UNIQUE (account_id, signal_session),
  FOREIGN KEY (account_id, user_id) REFERENCES broker_accounts (id, user_id) ON DELETE CASCADE
);

CREATE TABLE exec_intents (
  client_order_id text NOT NULL,
  user_id uuid NOT NULL,
  batch_id text NOT NULL,
  account_id uuid NOT NULL,
  symbol text NOT NULL,
  side text NOT NULL CHECK (side IN ('buy', 'sell')),
  qty numeric NOT NULL CHECK (qty > 0),
  state text NOT NULL CHECK (state IN ('prepared', 'submitting', 'accepted', 'partially_filled', 'filled',
                                       'cancel_pending', 'canceled', 'rejected', 'unknown')),
  broker_order_id text,
  filled_qty numeric NOT NULL DEFAULT 0 CHECK (filled_qty >= 0),
  filled_avg_price numeric,
  updated_at timestamptz NOT NULL DEFAULT now(),
  error text,
  seq bigserial NOT NULL,
  PRIMARY KEY (user_id, client_order_id),
  FOREIGN KEY (user_id, batch_id) REFERENCES exec_batches (user_id, id) ON DELETE CASCADE
);
CREATE INDEX exec_intents_account ON exec_intents (account_id, seq);

CREATE TABLE exec_fills (
  activity_id text NOT NULL,
  user_id uuid NOT NULL,
  account_id uuid NOT NULL,
  client_order_id text,
  broker_order_id text,
  symbol text NOT NULL,
  side text NOT NULL CHECK (side IN ('buy', 'sell')),
  qty numeric NOT NULL CHECK (qty > 0),
  price numeric NOT NULL CHECK (price > 0),
  fee_base numeric NOT NULL DEFAULT 0,
  occurred_at timestamptz NOT NULL,
  seq bigserial NOT NULL,
  PRIMARY KEY (account_id, activity_id),
  FOREIGN KEY (account_id, user_id) REFERENCES broker_accounts (id, user_id) ON DELETE CASCADE
);
CREATE INDEX exec_fills_account ON exec_fills (account_id, occurred_at, seq);

-- Internal simulator state (PaperBroker).
CREATE TABLE paper_ledger (
  account_id uuid NOT NULL REFERENCES broker_accounts ON DELETE CASCADE,
  asset text NOT NULL,
  qty numeric NOT NULL,
  avg_price numeric,
  PRIMARY KEY (account_id, asset)
);

CREATE TABLE paper_orders (
  account_id uuid NOT NULL REFERENCES broker_accounts ON DELETE CASCADE,
  client_order_id text NOT NULL,
  id text NOT NULL,
  symbol text NOT NULL,
  side text NOT NULL CHECK (side IN ('buy', 'sell')),
  qty numeric NOT NULL,
  price numeric NOT NULL,
  fee numeric NOT NULL DEFAULT 0,
  status text NOT NULL,
  created_at timestamptz NOT NULL,
  filled_at timestamptz,
  seq bigserial NOT NULL,
  PRIMARY KEY (account_id, client_order_id)
);

CREATE TABLE news_items (
  id bigserial PRIMARY KEY,
  source text NOT NULL,
  url text NOT NULL UNIQUE,
  title text NOT NULL,
  summary text,
  lang text,
  market text NOT NULL,
  symbols text[] NOT NULL DEFAULT '{}',
  published_at timestamptz NOT NULL,
  fetched_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX news_items_published ON news_items (published_at DESC);
CREATE INDEX news_items_symbols ON news_items USING gin (symbols);

CREATE TABLE calendar_events (
  id bigserial PRIMARY KEY,
  kind text NOT NULL CHECK (kind IN ('economic', 'corporate_action', 'holiday')),
  source text NOT NULL,
  region text NOT NULL,                             -- currency code or 'IDX'
  symbol text,
  title text NOT NULL,
  impact text,
  forecast text,
  previous text,
  actual text,
  event_at timestamptz NOT NULL,
  raw jsonb
);
CREATE UNIQUE INDEX calendar_events_uniq
  ON calendar_events (source, kind, title, event_at, (coalesce(symbol, '')));
CREATE INDEX calendar_events_at ON calendar_events (event_at);

CREATE TABLE watchlist (
  user_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
  source text NOT NULL,
  symbol text NOT NULL,
  PRIMARY KEY (user_id, source, symbol)
);
