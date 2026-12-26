//! Numeric and Python-compat helpers shared by the backtest modules (numpy pairwise sums,
//! Python float repr / `json.dumps` output, `np.array_split` bounds).
use serde_json::Value;
use sha2::{Digest, Sha256};

/// numpy's `pairwise_sum_DOUBLE`, so means/variances round like `np.mean`/`np.std`.
pub fn psum(a: &[f64]) -> f64 {
    let n = a.len();
    if n < 8 {
        let mut r = 0.0;
        for x in a {
            r += *x;
        }
        r
    } else if n <= 128 {
        let mut r = [a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]];
        let mut i = 8;
        while i < n - (n % 8) {
            for j in 0..8 {
                r[j] += a[i + j];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        while i < n {
            res += a[i];
            i += 1;
        }
        res
    } else {
        let mut n2 = n / 2;
        n2 -= n2 % 8;
        psum(&a[..n2]) + psum(&a[n2..])
    }
}

pub fn mean(a: &[f64]) -> f64 {
    psum(a) / a.len() as f64
}

/// `np.var(a, ddof)`.
pub fn var(a: &[f64], ddof: usize) -> f64 {
    let m = mean(a);
    let sq: Vec<f64> = a.iter().map(|x| (x - m) * (x - m)).collect();
    psum(&sq) / (a.len() as f64 - ddof as f64)
}

pub fn std(a: &[f64], ddof: usize) -> f64 {
    var(a, ddof).sqrt()
}

/// `np.dot` of two equal-length vectors.
pub fn dot(a: &[f64], b: &[f64]) -> f64 {
    let p: Vec<f64> = a.iter().zip(b).map(|(x, y)| x * y).collect();
    psum(&p)
}

pub fn median(values: &[f64]) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if n == 0 {
        f64::NAN
    } else if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// Python `round(x, nd)` (correctly rounded, half-even on the exact binary value).
pub fn round_to(x: f64, nd: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.nd$}").parse().unwrap_or(x)
}

/// `np.array_split(np.arange(n), k)` as `(start, stop)` pairs.
pub fn array_split(n: usize, k: usize) -> Vec<(usize, usize)> {
    let (q, r) = (n / k, n % k);
    let mut out = Vec::with_capacity(k);
    let mut s = 0;
    for i in 0..k {
        let len = q + usize::from(i < r);
        out.push((s, s + len));
        s += len;
    }
    out
}

/// Python `repr(float)`.
pub fn py_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        };
    }
    let sci = format!("{:e}", x.abs());
    let (mant, exp) = sci.split_once('e').unwrap();
    let e: i32 = exp.parse().unwrap();
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let sign = if x < 0.0 { "-" } else { "" };
    if (-4..16).contains(&e) {
        if e >= 0 {
            let int_len = e as usize + 1;
            let mut d = digits.clone();
            while d.len() < int_len {
                d.push('0');
            }
            let (i, f) = d.split_at(int_len);
            format!("{sign}{i}.{}", if f.is_empty() { "0" } else { f })
        } else {
            format!("{sign}0.{}{digits}", "0".repeat((-e - 1) as usize))
        }
    } else {
        let (d0, rest) = digits.split_at(1);
        let m = if rest.is_empty() {
            d0.to_string()
        } else {
            format!("{d0}.{rest}")
        };
        format!("{sign}{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
    }
}

fn dump_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            _ => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out.push('"');
}

fn dump(v: &Value, compact: bool, out: &mut String) -> Result<(), String> {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else {
                let f = n.as_f64().unwrap();
                if !f.is_finite() {
                    return Err("Out of range float values are not JSON compliant".into());
                }
                out.push_str(&py_repr(f));
            }
        }
        Value::String(s) => dump_str(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(if compact { "," } else { ", " });
                }
                dump(x, compact, out)?;
            }
            out.push(']');
        }
        Value::Object(m) => {
            out.push('{');
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(if compact { "," } else { ", " });
                }
                dump_str(k, out);
                out.push_str(if compact { ":" } else { ": " });
                dump(&m[k], compact, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// `json.dumps(v, sort_keys=True[, separators=(",", ":")])` with `ensure_ascii` and no NaN.
pub fn py_dumps_sorted(v: &Value, compact: bool) -> Result<String, String> {
    let mut s = String::new();
    dump(v, compact, &mut s)?;
    Ok(s)
}

/// sha256 hex of the canonical compact JSON (`portfolio._digest`).
pub fn digest(v: &Value) -> Result<String, String> {
    let s = py_dumps_sorted(v, true)?;
    Ok(format!("{:x}", Sha256::digest(s.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repr_matches_python() {
        for (x, s) in [
            (0.5, "0.5"),
            (100.0, "100.0"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (1e16, "1e+16"),
            (1234567890123456.0, "1234567890123456.0"),
            (1.5e-7, "1.5e-07"),
            (-2.25, "-2.25"),
            (0.1, "0.1"),
        ] {
            assert_eq!(py_repr(x), s);
        }
    }

    #[test]
    fn array_split_matches_numpy() {
        assert_eq!(array_split(7, 3), vec![(0, 3), (3, 5), (5, 7)]);
    }

    #[test]
    fn dumps_escapes_non_ascii() {
        let v = serde_json::json!({"b": "é", "a": [1, 2.0]});
        assert_eq!(
            py_dumps_sorted(&v, true).unwrap(),
            r#"{"a":[1,2.0],"b":"\u00e9"}"#
        );
        assert_eq!(
            py_dumps_sorted(&v, false).unwrap(),
            r#"{"a": [1, 2.0], "b": "\u00e9"}"#
        );
    }
}
