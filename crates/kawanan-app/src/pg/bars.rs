use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use kawanan_core::bars::Row;

use super::PgRepo;
use crate::data::BarCache;

fn at(ms: i64) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ms)
        .ok_or_else(|| anyhow::anyhow!("timestamp {ms} out of range"))
}

#[async_trait]
impl BarCache for PgRepo {
    async fn load(
        &self,
        source: &str,
        symbol: &str,
        interval: &str,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
    ) -> Result<Vec<Row>> {
        let (start, end) = (start_ms.map(at).transpose()?, end_ms.map(at).transpose()?);
        let rows: Vec<(i64, f64, f64, f64, f64, f64)> = sqlx::query_as(
            "SELECT (extract(epoch FROM ts) * 1000)::bigint, open, high, low, close, volume FROM bars
             WHERE source = $1 AND symbol = $2 AND interval = $3 AND ($4::timestamptz IS NULL OR ts >= $4) AND ($5::timestamptz IS NULL OR ts <= $5)
             ORDER BY ts",
        )
        .bind(source)
        .bind(symbol)
        .bind(interval)
        .bind(start)
        .bind(end)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(ts, open, high, low, close, volume)| Row {
                ts,
                open,
                high,
                low,
                close,
                volume,
            })
            .collect())
    }

    async fn upsert(&self, source: &str, symbol: &str, interval: &str, rows: &[Row]) -> Result<()> {
        // One statement cannot touch a key twice: normalise unsorted or duplicated input (last wins).
        let tidy: Vec<Row>;
        let rows = if rows.windows(2).all(|w| w[0].ts < w[1].ts) {
            rows
        } else {
            tidy = rows
                .iter()
                .map(|r| (r.ts, *r))
                .collect::<std::collections::BTreeMap<_, _>>()
                .into_values()
                .collect();
            &tidy
        };
        for chunk in rows.chunks(20_000) {
            let ts = chunk.iter().map(|r| at(r.ts)).collect::<Result<Vec<_>>>()?;
            let col = |f: fn(&Row) -> f64| chunk.iter().map(f).collect::<Vec<f64>>();
            sqlx::query(
                "INSERT INTO bars (source, symbol, interval, ts, open, high, low, close, volume)
                 SELECT $1, $2, $3, * FROM unnest($4::timestamptz[], $5::float8[], $6::float8[], $7::float8[], $8::float8[], $9::float8[])
                 ON CONFLICT (source, symbol, interval, ts) DO UPDATE SET
                   open = EXCLUDED.open, high = EXCLUDED.high, low = EXCLUDED.low, close = EXCLUDED.close, volume = EXCLUDED.volume",
            )
            .bind(source)
            .bind(symbol)
            .bind(interval)
            .bind(ts)
            .bind(col(|r| r.open))
            .bind(col(|r| r.high))
            .bind(col(|r| r.low))
            .bind(col(|r| r.close))
            .bind(col(|r| r.volume))
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }
}
