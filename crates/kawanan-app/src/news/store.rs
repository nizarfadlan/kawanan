use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, QueryBuilder};

use super::{NewsItem, normalize_symbol};

const COLS: &str =
    "id::text AS id, source, url, title, summary, lang, market, symbols, published_at";

/// Inserts or refreshes items keyed by `url`; returns the number of rows written.
pub async fn upsert_news(pool: &PgPool, items: &[NewsItem]) -> anyhow::Result<usize> {
    let mut tx = pool.begin().await?;
    let mut n = 0;
    for it in items {
        n += sqlx::query(
            "INSERT INTO news_items (source, url, title, summary, lang, market, symbols, published_at, fetched_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8, now())
             ON CONFLICT (url) DO UPDATE SET title = EXCLUDED.title, summary = EXCLUDED.summary,
               symbols = EXCLUDED.symbols, market = EXCLUDED.market, fetched_at = now()",
        )
        .bind(&it.source)
        .bind(&it.url)
        .bind(&it.title)
        .bind(&it.summary)
        .bind(&it.lang)
        .bind(&it.market)
        .bind(&it.symbols)
        .bind(it.published_at)
        .execute(&mut *tx)
        .await?
        .rows_affected() as usize;
    }
    tx.commit().await?;
    Ok(n)
}

#[derive(Debug, Default, Clone)]
pub struct NewsFilter {
    pub market: Option<String>,
    pub symbol: Option<String>,
    pub q: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub limit: Option<i64>,
}

fn like(t: &str) -> String {
    format!(
        "%{}%",
        t.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

fn clamp_limit(l: Option<i64>) -> i64 {
    l.unwrap_or(50).clamp(1, 500)
}

/// `GET /news` filters; newest first.
pub async fn list_news(pool: &PgPool, f: &NewsFilter) -> anyhow::Result<Vec<NewsItem>> {
    let mut qb = QueryBuilder::<Postgres>::new(format!("SELECT {COLS} FROM news_items WHERE true"));
    if let Some(m) = &f.market {
        qb.push(" AND market = ").push_bind(m.clone());
    }
    if let Some(s) = &f.symbol {
        qb.push(" AND ")
            .push_bind(normalize_symbol(s))
            .push(" = ANY(symbols)");
    }
    if let Some(q) = f.q.as_deref().filter(|q| !q.trim().is_empty()) {
        let p = like(q.trim());
        qb.push(" AND (title ILIKE ")
            .push_bind(p.clone())
            .push(" OR summary ILIKE ")
            .push_bind(p)
            .push(")");
    }
    if let Some(t) = f.since {
        qb.push(" AND published_at >= ").push_bind(t);
    }
    qb.push(" ORDER BY published_at DESC LIMIT ")
        .push_bind(clamp_limit(f.limit));
    Ok(qb.build_query_as::<NewsItem>().fetch_all(pool).await?)
}

/// News-sentiment agent tool. Matches items tagged with any of `symbols` or containing any word of
/// `query`; only items with `published_at <= until` (default: now) are visible, so replays stay point-in-time.
pub async fn search_news(
    pool: &PgPool,
    query: &str,
    symbols: &[String],
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    limit: i64,
) -> anyhow::Result<Vec<NewsItem>> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {COLS} FROM news_items WHERE published_at <= "
    ));
    qb.push_bind(until.unwrap_or_else(Utc::now));
    if let Some(t) = since {
        qb.push(" AND published_at >= ").push_bind(t);
    }
    let syms: Vec<String> = symbols.iter().map(|s| normalize_symbol(s)).collect();
    let words: Vec<&str> = query.split_whitespace().collect();
    if !syms.is_empty() || !words.is_empty() {
        qb.push(" AND (false");
        if !syms.is_empty() {
            qb.push(" OR symbols && ").push_bind(syms);
        }
        for w in words {
            let p = like(w);
            qb.push(" OR title ILIKE ")
                .push_bind(p.clone())
                .push(" OR summary ILIKE ")
                .push_bind(p);
        }
        qb.push(")");
    }
    qb.push(" ORDER BY published_at DESC LIMIT ")
        .push_bind(clamp_limit(Some(limit)));
    Ok(qb.build_query_as::<NewsItem>().fetch_all(pool).await?)
}
