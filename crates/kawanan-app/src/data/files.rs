//! CSV / Parquet OHLCV files (port of `read_ohlcv_file` / `load_csv` in `data/sources.py`).
use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use arrow_array::{Array, Float64Array, Int64Array, StringArray};
use arrow_schema::{DataType, TimeUnit};
use chrono::{NaiveDate, NaiveDateTime};
use kawanan_core::bars::{Bars, Row};

const TS_CANDIDATES: [&str; 7] = [
    "ts",
    "timestamp",
    "time",
    "date",
    "datetime",
    "open_time",
    "opentime",
];

enum Col {
    Num(Vec<f64>),
    Str(Vec<Option<String>>),
    /// epoch milliseconds
    Ts(Vec<i64>),
}

/// Normalised (`strip().lower()`, spaces -> `_`) column name -> column.
type Table = HashMap<String, Col>;

fn norm(name: &str) -> String {
    name.trim().to_lowercase().replace(' ', "_")
}

fn read_csv(path: &Path) -> Result<Table> {
    let mut rdr = csv::ReaderBuilder::new()
        .flexible(true)
        .from_path(path)
        .with_context(|| format!("{}: cannot read", path.display()))?;
    let names: Vec<String> = rdr.headers()?.iter().map(norm).collect();
    let mut cells: Vec<Vec<Option<String>>> = vec![vec![]; names.len()];
    for rec in rdr.records() {
        let rec = rec?;
        for (i, col) in cells.iter_mut().enumerate() {
            col.push(
                rec.get(i)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            );
        }
    }
    let mut table = Table::new();
    for (name, col) in names.into_iter().zip(cells) {
        let nums: Option<Vec<f64>> = col
            .iter()
            .map(|c| {
                c.as_deref()
                    .map_or(Some(f64::NAN), |s| s.parse::<f64>().ok())
            })
            .collect();
        table.insert(name, nums.map_or(Col::Str(col), Col::Num));
    }
    Ok(table)
}

fn read_parquet(path: &Path) -> Result<Table> {
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    let file =
        std::fs::File::open(path).with_context(|| format!("{}: cannot read", path.display()))?;
    let reader = ParquetRecordBatchReaderBuilder::try_new(file)?.build()?;
    let mut table = Table::new();
    for batch in reader {
        let batch = batch?;
        for (field, array) in batch.schema().fields().iter().zip(batch.columns()) {
            let incoming = match field.data_type() {
                DataType::Timestamp(..) | DataType::Date32 | DataType::Date64 => {
                    let ms =
                        arrow_cast::cast(array, &DataType::Timestamp(TimeUnit::Millisecond, None))?;
                    let ms = arrow_cast::cast(&ms, &DataType::Int64)?;
                    let a = ms.as_any().downcast_ref::<Int64Array>().expect("int64");
                    Col::Ts(a.iter().map(|v| v.unwrap_or(i64::MIN)).collect())
                }
                DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => {
                    let s = arrow_cast::cast(array, &DataType::Utf8)?;
                    let a = s.as_any().downcast_ref::<StringArray>().expect("utf8");
                    Col::Str(a.iter().map(|v| v.map(str::to_string)).collect())
                }
                _ => {
                    let f = arrow_cast::cast(array, &DataType::Float64)
                        .map_err(|_| anyhow!("unsupported column type {}", field.data_type()))?;
                    let a = f.as_any().downcast_ref::<Float64Array>().expect("f64");
                    Col::Num(a.iter().map(|v| v.unwrap_or(f64::NAN)).collect())
                }
            };
            match (table.get_mut(&norm(field.name())), incoming) {
                (Some(Col::Num(a)), Col::Num(b)) => a.extend(b),
                (Some(Col::Str(a)), Col::Str(b)) => a.extend(b),
                (Some(Col::Ts(a)), Col::Ts(b)) => a.extend(b),
                (None, c) => {
                    table.insert(norm(field.name()), c);
                }
                _ => bail!("column {:?} changes type between row groups", field.name()),
            }
        }
    }
    Ok(table)
}

fn parse_text_ts(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(d.timestamp_millis());
    }
    for f in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
        "%Y/%m/%d %H:%M:%S",
    ] {
        if let Ok(d) = NaiveDateTime::parse_from_str(s, f) {
            return Some(d.and_utc().timestamp_millis());
        }
    }
    for f in ["%Y-%m-%d", "%Y/%m/%d", "%d-%m-%Y"] {
        if let Ok(d) = NaiveDate::parse_from_str(s, f) {
            return Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
        }
    }
    None
}

fn epoch_ms(col: &Col, name: &str) -> Result<Vec<Option<i64>>> {
    Ok(match col {
        Col::Num(v) => {
            let max = v
                .iter()
                .copied()
                .filter(|x| x.is_finite())
                .fold(0.0_f64, f64::max);
            let mult = if max > 1e11 { 1.0 } else { 1000.0 }; // milliseconds vs seconds
            v.iter()
                .map(|x| x.is_finite().then(|| (x * mult) as i64))
                .collect()
        }
        Col::Str(v) => v
            .iter()
            .map(|s| s.as_deref().and_then(parse_text_ts))
            .collect(),
        Col::Ts(v) => v.iter().map(|x| (*x != i64::MIN).then_some(*x)).collect(),
    })
    .and_then(|v: Vec<Option<i64>>| {
        if v.iter().all(Option::is_none) {
            Err(anyhow!("Cannot interpret timestamp column {name:?}"))
        } else {
            Ok(v)
        }
    })
}

fn numbers(table: &Table, name: &str, n: usize) -> Option<Vec<f64>> {
    match table.get(name)? {
        Col::Num(v) => Some(v.clone()),
        Col::Str(_) | Col::Ts(_) => Some(vec![f64::NAN; n]),
    }
}

pub fn read_ohlcv_file(path: &Path, symbol: &str, interval: &str) -> Result<Bars> {
    let is_parquet = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("parquet"));
    let mut table = if is_parquet {
        read_parquet(path)?
    } else {
        read_csv(path)?
    };
    if !table.contains_key("close")
        && let Some(adj) = table.remove("adj_close")
    {
        table.insert("close".into(), adj);
    }
    let ts_col = TS_CANDIDATES
        .iter()
        .find(|c| table.contains_key(**c))
        .ok_or_else(|| {
            anyhow!(
                "{}: no timestamp column (expected one of {TS_CANDIDATES:?})",
                path.display()
            )
        })?;
    let ts = epoch_ms(&table[*ts_col], ts_col)?;
    let n = ts.len();
    let close = numbers(&table, "close", n)
        .ok_or_else(|| anyhow!("{}: no 'close' column", path.display()))?;
    let col = |name: &str| numbers(&table, name, n).unwrap_or_else(|| close.clone());
    let (open, high, low) = (col("open"), col("high"), col("low"));
    let volume = numbers(&table, "volume", n).unwrap_or_else(|| vec![0.0; n]);
    let rows = (0..n)
        .filter_map(|i| {
            Some(Row {
                ts: ts[i]?,
                open: open[i],
                high: high[i],
                low: low[i],
                close: close[i],
                volume: volume[i],
            })
        })
        .collect();
    Ok(Bars::from_rows(symbol, interval, "csv", rows))
}

/// `data.path` is one file, or a folder of `SYMBOL.csv` / `SYMBOL.parquet` files.
pub fn load_csv(symbol: &str, interval: &str, path: Option<&str>) -> Result<Bars> {
    let path = path.filter(|p| !p.is_empty()).ok_or_else(|| {
        anyhow!(
            "data.path is required for the csv source (a file, or a folder of SYMBOL.csv files)"
        )
    })?;
    let p = Path::new(path);
    if p.is_dir() {
        for ext in ["parquet", "csv"] {
            let f = p.join(format!("{symbol}.{ext}"));
            if f.exists() {
                return read_ohlcv_file(&f, symbol, interval);
            }
        }
        bail!("No {symbol}.csv or {symbol}.parquet in {}", p.display());
    }
    read_ohlcv_file(p, symbol, interval)
}
