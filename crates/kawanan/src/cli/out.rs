//! Terminal output helpers: ANSI colour (only on a TTY) and an aligned text table.
use std::io::IsTerminal;

pub fn color_on() -> bool {
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

fn paint(s: &str, code: &str) -> String {
    if color_on() {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

pub fn bold(s: &str) -> String {
    paint(s, "1")
}
pub fn dim(s: &str) -> String {
    paint(s, "2")
}
pub fn red(s: &str) -> String {
    paint(s, "31")
}
pub fn green(s: &str) -> String {
    paint(s, "32")
}
pub fn yellow(s: &str) -> String {
    paint(s, "33")
}
pub fn cyan(s: &str) -> String {
    paint(s, "36")
}
pub fn magenta(s: &str) -> String {
    paint(s, "1;35")
}

pub fn err_line(msg: &str) {
    eprintln!("{}", red(msg));
}

pub fn pos(p: i64) -> String {
    match p {
        1 => green("LONG"),
        -1 => red("SHORT"),
        _ => dim("FLAT"),
    }
}

/// Width of `s` on screen: ANSI escapes do not count.
fn visible_width(s: &str) -> usize {
    let mut n = 0;
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            for c in it.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            n += 1;
        }
    }
    n
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
    }
}

pub struct Table {
    title: Option<String>,
    headers: Vec<String>,
    right: Vec<bool>,
    rows: Vec<Vec<String>>,
}

impl Table {
    pub fn new(headers: &[&str]) -> Self {
        Table {
            title: None,
            headers: headers.iter().map(|h| h.to_string()).collect(),
            right: vec![false; headers.len()],
            rows: vec![],
        }
    }

    pub fn title(mut self, t: impl Into<String>) -> Self {
        self.title = Some(t.into());
        self
    }

    /// Right-align the columns at these indexes.
    pub fn right(mut self, cols: &[usize]) -> Self {
        for c in cols {
            self.right[*c] = true;
        }
        self
    }

    pub fn row(&mut self, cells: Vec<String>) {
        debug_assert_eq!(cells.len(), self.headers.len());
        self.rows.push(cells);
    }

    pub fn render(&self) -> String {
        let mut w: Vec<usize> = self.headers.iter().map(|h| visible_width(h)).collect();
        for r in &self.rows {
            for (i, c) in r.iter().enumerate() {
                w[i] = w[i].max(visible_width(c));
            }
        }
        let cell = |s: &str, i: usize| {
            let pad = " ".repeat(w[i] - visible_width(s));
            if self.right[i] {
                format!("{pad}{s}")
            } else {
                format!("{s}{pad}")
            }
        };
        let mut out = String::new();
        if let Some(t) = &self.title {
            out += &bold(t);
            out.push('\n');
        }
        let head: Vec<String> = self
            .headers
            .iter()
            .enumerate()
            .map(|(i, h)| cyan(&bold(&cell(h, i))))
            .collect();
        out += &head.join("  ");
        out.push('\n');
        out += &dim(&w
            .iter()
            .map(|n| "─".repeat(*n))
            .collect::<Vec<_>>()
            .join("  "));
        out.push('\n');
        for r in &self.rows {
            out += &r
                .iter()
                .enumerate()
                .map(|(i, c)| cell(c, i))
                .collect::<Vec<_>>()
                .join("  ");
            out.push('\n');
        }
        out
    }

    pub fn print(&self) {
        print!("{}", self.render());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_does_not_count_towards_width() {
        assert_eq!(visible_width("\x1b[32mLONG\x1b[0m"), 4);
        let mut t = Table::new(&["a", "b"]).right(&[1]);
        t.row(vec!["xx".into(), "1".into()]);
        t.row(vec!["y".into(), "22".into()]);
        let s = t.render();
        assert!(
            s.lines().nth(2).unwrap().ends_with(" 1") && s.lines().nth(3).unwrap().ends_with("22")
        );
    }
}
