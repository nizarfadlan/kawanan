-- Test-only copy of plan step 3 tables for news/calendar (PgAgent owns the real migration).
CREATE TABLE IF NOT EXISTS news_items (
  id bigserial PRIMARY KEY, source text NOT NULL, url text UNIQUE NOT NULL, title text NOT NULL,
  summary text, lang text, market text NOT NULL, symbols text[] NOT NULL DEFAULT '{}',
  published_at timestamptz NOT NULL, fetched_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX IF NOT EXISTS news_items_published ON news_items (published_at DESC);
CREATE INDEX IF NOT EXISTS news_items_symbols ON news_items USING gin (symbols);
CREATE TABLE IF NOT EXISTS calendar_events (
  id bigserial PRIMARY KEY, kind text NOT NULL CHECK (kind IN ('economic','corporate_action','holiday')),
  source text NOT NULL, region text NOT NULL, symbol text, title text NOT NULL, impact text,
  forecast text, previous text, actual text, event_at timestamptz NOT NULL, raw jsonb);
CREATE UNIQUE INDEX IF NOT EXISTS calendar_events_uniq
  ON calendar_events (source, kind, title, event_at, (coalesce(symbol, '')));
CREATE TABLE IF NOT EXISTS watchlist (user_id uuid NOT NULL, source text NOT NULL, symbol text NOT NULL,
  PRIMARY KEY (user_id, source, symbol));
