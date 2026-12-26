use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, QueryBuilder};

use super::CalendarEvent;
use crate::news::normalize_symbol;

const COLS: &str = "id::text AS id, kind, source, region, symbol, title, impact, forecast, previous, actual, event_at, raw";

/// Inserts new events and refreshes forecast/previous/actual/impact of known ones.
pub async fn upsert_events(pool: &PgPool, events: &[CalendarEvent]) -> anyhow::Result<usize> {
    let mut tx = pool.begin().await?;
    let mut n = 0;
    for e in events {
        n += sqlx::query(
            "INSERT INTO calendar_events (kind, source, region, symbol, title, impact, forecast, previous, actual, event_at, raw)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
             ON CONFLICT (source, kind, title, event_at, (coalesce(symbol, ''))) DO UPDATE SET
               impact = EXCLUDED.impact, forecast = EXCLUDED.forecast, previous = EXCLUDED.previous,
               actual = EXCLUDED.actual, raw = EXCLUDED.raw",
        )
        .bind(&e.kind)
        .bind(&e.source)
        .bind(&e.region)
        .bind(&e.symbol)
        .bind(&e.title)
        .bind(&e.impact)
        .bind(&e.forecast)
        .bind(&e.previous)
        .bind(&e.actual)
        .bind(e.event_at)
        .bind(&e.raw)
        .execute(&mut *tx)
        .await?
        .rows_affected() as usize;
    }
    tx.commit().await?;
    Ok(n)
}

#[derive(Debug, Default, Clone)]
pub struct CalendarFilter {
    pub kind: Option<String>,
    pub region: Option<String>,
    pub symbol: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub impact: Option<String>,
    pub limit: Option<i64>,
}

/// `GET /calendar` filters; soonest first.
pub async fn list_events(pool: &PgPool, f: &CalendarFilter) -> anyhow::Result<Vec<CalendarEvent>> {
    let mut qb =
        QueryBuilder::<Postgres>::new(format!("SELECT {COLS} FROM calendar_events WHERE true"));
    if let Some(v) = &f.kind {
        qb.push(" AND kind = ").push_bind(v.clone());
    }
    if let Some(v) = &f.region {
        qb.push(" AND upper(region) = ")
            .push_bind(v.to_ascii_uppercase());
    }
    if let Some(v) = &f.symbol {
        qb.push(" AND upper(symbol) = ")
            .push_bind(normalize_symbol(v));
    }
    if let Some(v) = f.from {
        qb.push(" AND event_at >= ").push_bind(v);
    }
    if let Some(v) = f.to {
        qb.push(" AND event_at <= ").push_bind(v);
    }
    if let Some(v) = &f.impact {
        qb.push(" AND lower(impact) = ")
            .push_bind(v.to_ascii_lowercase());
    }
    qb.push(" ORDER BY event_at ASC LIMIT ")
        .push_bind(f.limit.unwrap_or(200).clamp(1, 1000));
    Ok(qb.build_query_as::<CalendarEvent>().fetch_all(pool).await?)
}
