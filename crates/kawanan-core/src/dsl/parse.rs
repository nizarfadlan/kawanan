//! Expression parser + validator (port of `dsl/expr.py` parse/validation).
//!
//! A small Python-expression parser builds a generic node tree with Python `ast` node names, so
//! the validator (a BFS like `ast.walk`) reports the same errors in the same order as Python.
//! Validated trees are lowered to the typed [`Expr`].
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex};

use super::eval::{FnSpec, lookup};

pub const MAX_EXPR_LEN: usize = 600;
pub const MAX_CALLS: usize = 40;
pub const MAX_PERIOD: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ExprError(pub String);

fn err<T>(s: impl Into<String>) -> Result<T, ExprError> {
    Err(ExprError(s.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Var {
    Open,
    High,
    Low,
    Close,
    Volume,
    Hl2,
    Hlc3,
    Ret,
    Dow,
    Hour,
    Month,
}

/// (name, doc, variant) in Python's `VARIABLES` order.
pub const VARIABLES: [(&str, &str, Var); 11] = [
    ("open", "bar open", Var::Open),
    ("high", "bar high", Var::High),
    ("low", "bar low", Var::Low),
    ("close", "bar close", Var::Close),
    ("volume", "bar volume", Var::Volume),
    ("hl2", "(high+low)/2", Var::Hl2),
    ("hlc3", "(high+low+close)/3", Var::Hlc3),
    ("ret", "1-bar close-to-close return", Var::Ret),
    ("dow", "day of week 0=Mon..6=Sun", Var::Dow),
    ("hour", "hour of day UTC 0-23", Var::Hour),
    ("month", "month 1-12", Var::Month),
];

impl Var {
    pub fn from_name(n: &str) -> Option<Var> {
        VARIABLES.iter().find(|v| v.0 == n).map(|v| v.2)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Const(f64),
    Var(Var),
    BoolOp { and: bool, vals: Vec<Expr> },
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Pos(Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    Cmp(Box<Expr>, Vec<(Cmp, Expr)>),
    Call(CallExpr),
}

#[derive(Debug, Clone)]
pub enum ArgExpr {
    S(Expr),
    I(usize),
    F(f64),
}

#[derive(Clone)]
pub struct CallExpr {
    pub spec: &'static FnSpec,
    pub args: Vec<ArgExpr>,
    /// Canonical cache key (function + arguments), like `ast.dump` in Python.
    pub key: String,
}

impl fmt::Debug for CallExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.key)
    }
}

#[derive(Debug, Clone)]
pub struct Parsed {
    pub expr: Expr,
    pub lookback: usize,
}

static CACHE: LazyLock<Mutex<HashMap<String, Arc<Parsed>>>> = LazyLock::new(Default::default);

/// Parse + validate an expression (memoised). Errors carry Python's messages.
pub fn parse(expr: &str) -> Result<Arc<Parsed>, ExprError> {
    if expr.trim().is_empty() {
        return err("empty expression");
    }
    if let Some(p) = CACHE.lock().unwrap().get(expr) {
        return Ok(p.clone());
    }
    let p = Arc::new(parse_uncached(expr)?);
    let mut c = CACHE.lock().unwrap();
    if c.len() >= 16384 {
        c.clear();
    }
    c.insert(expr.to_string(), p.clone());
    Ok(p)
}

/// Rough warm-up estimate: sum of periods along the deepest nesting (0 if the expression is invalid).
pub fn max_lookback(expr: &str) -> usize {
    parse(expr).map(|p| p.lookback).unwrap_or(0)
}

fn parse_uncached(expr: &str) -> Result<Parsed, ExprError> {
    let src = expr.trim().replace("&&", " and ").replace("||", " or ");
    if src.chars().count() > MAX_EXPR_LEN {
        return err(format!("expression longer than {MAX_EXPR_LEN} chars"));
    }
    let tree = parse_python(&src).map_err(|m| ExprError(format!("syntax error: {m}")))?;
    validate(&tree)?;
    let expr = lower(&tree.ch[0]);
    let lookback = lookback(&expr);
    Ok(Parsed { expr, lookback })
}

fn lookback(e: &Expr) -> usize {
    match e {
        Expr::Const(_) | Expr::Var(_) => 0,
        Expr::BoolOp { vals, .. } => vals.iter().map(lookback).max().unwrap_or(0),
        Expr::Not(a) | Expr::Neg(a) | Expr::Pos(a) => lookback(a),
        Expr::Bin(_, a, b) => lookback(a).max(lookback(b)),
        Expr::Cmp(a, r) => r
            .iter()
            .map(|(_, x)| lookback(x))
            .fold(lookback(a), usize::max),
        Expr::Call(c) => {
            let own: usize = c
                .args
                .iter()
                .map(|a| if let ArgExpr::I(i) = a { *i } else { 0 })
                .sum();
            let inner = c
                .args
                .iter()
                .filter_map(|a| {
                    if let ArgExpr::S(e) = a {
                        Some(lookback(e))
                    } else {
                        None
                    }
                })
                .max()
                .unwrap_or(0);
            own + inner
        }
    }
}

// ---------------------------------------------------------------- generic tree

#[derive(Debug)]
enum P {
    None,
    Num(f64),
    OtherConst,
    Name(String),
    Call { nargs: usize },
    Cmp { nops: usize },
}

#[derive(Debug)]
struct Node {
    kind: &'static str,
    ch: Vec<Node>,
    p: P,
}

fn nd(kind: &'static str, ch: Vec<Node>) -> Node {
    Node {
        kind,
        ch,
        p: P::None,
    }
}

const ALLOWED: [&str; 24] = [
    "Expression",
    "BoolOp",
    "And",
    "Or",
    "UnaryOp",
    "Not",
    "USub",
    "UAdd",
    "BinOp",
    "Add",
    "Sub",
    "Mult",
    "Div",
    "Compare",
    "Lt",
    "LtE",
    "Gt",
    "GtE",
    "Eq",
    "NotEq",
    "Call",
    "Name",
    "Load",
    "Constant",
];

fn validate(root: &Node) -> Result<(), ExprError> {
    let mut calls = 0usize;
    let mut funcs: HashSet<*const Node> = HashSet::new();
    let mut q: VecDeque<&Node> = VecDeque::from([root]);
    while let Some(node) = q.pop_front() {
        q.extend(node.ch.iter());
        if funcs.contains(&(node as *const Node)) {
            continue;
        }
        if !ALLOWED.contains(&node.kind) {
            return err(format!("'{}' is not allowed", node.kind));
        }
        match (&node.p, node.kind) {
            (P::OtherConst, _) => return err("only numeric constants are allowed"),
            (P::Name(id), "Name") if Var::from_name(id).is_none() => {
                let all: Vec<&str> = VARIABLES.iter().map(|v| v.0).collect();
                return err(format!(
                    "unknown variable '{id}'. Allowed: {}",
                    all.join(", ")
                ));
            }
            (P::Call { nargs }, _) => {
                calls += 1;
                let func = &node.ch[0];
                funcs.insert(func as *const Node);
                let name = match &func.p {
                    P::Name(n) if func.kind == "Name" => n.as_str(),
                    _ => "?",
                };
                let Some(spec) = (if name == "?" { None } else { lookup(name) }) else {
                    return err(format!("unknown function '{name}'"));
                };
                if node.ch.len() > 1 + nargs {
                    return err("keyword arguments are not supported");
                }
                if *nargs != spec.args.len() {
                    return err(format!(
                        "{name}() takes {} args ({}), got {nargs}",
                        spec.args.len(),
                        spec.args
                    ));
                }
                for (a, kind) in node.ch[1..].iter().zip(spec.args.chars()) {
                    let num = if let P::Num(v) = a.p { Some(v) } else { None };
                    match kind {
                        'i' => {
                            let Some(v) = num.filter(|v| v.is_finite() && v.fract() == 0.0) else {
                                return err(format!(
                                    "{name}(): period must be an integer constant"
                                ));
                            };
                            if !(1.0..=MAX_PERIOD as f64).contains(&v) {
                                return err(format!("{name}(): period must be in 1..{MAX_PERIOD}"));
                            }
                        }
                        'f' if num.is_none() => {
                            return err(format!("{name}(): expected a numeric constant"));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if calls > MAX_CALLS {
        return err(format!("too many function calls (>{MAX_CALLS})"));
    }
    Ok(())
}

fn lower(n: &Node) -> Expr {
    let l = |i: usize| lower(&n.ch[i]);
    match n.kind {
        "Constant" => match n.p {
            P::Num(v) => Expr::Const(v),
            _ => unreachable!("validated"),
        },
        "Name" => match &n.p {
            P::Name(id) => Expr::Var(Var::from_name(id).expect("validated")),
            _ => unreachable!(),
        },
        "BoolOp" => Expr::BoolOp {
            and: n.ch[0].kind == "And",
            vals: n.ch[1..].iter().map(lower).collect(),
        },
        "UnaryOp" => {
            let x = Box::new(l(1));
            match n.ch[0].kind {
                "Not" => Expr::Not(x),
                "USub" => Expr::Neg(x),
                _ => Expr::Pos(x),
            }
        }
        "BinOp" => {
            let op = match n.ch[1].kind {
                "Add" => BinOp::Add,
                "Sub" => BinOp::Sub,
                "Mult" => BinOp::Mul,
                _ => BinOp::Div,
            };
            Expr::Bin(op, Box::new(l(0)), Box::new(l(2)))
        }
        "Compare" => {
            let P::Cmp { nops } = n.p else { unreachable!() };
            let rest = (0..nops)
                .map(|i| {
                    let op = match n.ch[1 + i].kind {
                        "Lt" => Cmp::Lt,
                        "LtE" => Cmp::Le,
                        "Gt" => Cmp::Gt,
                        "GtE" => Cmp::Ge,
                        "Eq" => Cmp::Eq,
                        _ => Cmp::Ne,
                    };
                    (op, l(1 + nops + i))
                })
                .collect();
            Expr::Cmp(Box::new(l(0)), rest)
        }
        "Call" => {
            let P::Name(name) = &n.ch[0].p else {
                unreachable!()
            };
            let spec = lookup(name).expect("validated");
            let args: Vec<ArgExpr> = n.ch[1..]
                .iter()
                .zip(spec.args.chars())
                .map(|(a, k)| match (k, &a.p) {
                    ('i', P::Num(v)) => ArgExpr::I(*v as usize),
                    ('f', P::Num(v)) => ArgExpr::F(*v),
                    _ => ArgExpr::S(lower(a)),
                })
                .collect();
            let key = format!("{}{:?}", spec.name, args);
            Expr::Call(CallExpr { spec, args, key })
        }
        k => unreachable!("validated {k}"),
    }
}

// ---------------------------------------------------------------- tokenizer

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Complex,
    Str { f: bool },
    Name(String),
    Op(&'static str),
    End,
}

const OPS3: [&str; 2] = ["**", "//"];
const OPS2: [&str; 6] = ["<<", ">>", "<=", ">=", "==", "!="];
const OPS1: &str = "+-*/%@&|^~<>()[]{},:.=;";

fn tokenize(s: &str) -> Result<(Vec<Tok>, Option<char>), String> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = vec![];
    let mut stack: Vec<char> = vec![];
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        let digit_start =
            ch.is_ascii_digit() || (ch == '.' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit()));
        if digit_start {
            let st = i;
            let mut complex = false;
            let val;
            if ch == '0' && matches!(c.get(i + 1), Some('x' | 'X' | 'o' | 'O' | 'b' | 'B')) {
                let radix = match c[i + 1].to_ascii_lowercase() {
                    'x' => 16,
                    'o' => 8,
                    _ => 2,
                };
                i += 2;
                let mut digits = String::new();
                while i < c.len() && (c[i].is_digit(radix) || c[i] == '_') {
                    if c[i] != '_' {
                        digits.push(c[i]);
                    }
                    i += 1;
                }
                val = u128::from_str_radix(&digits, radix)
                    .map_err(|_| "invalid syntax".to_string())? as f64;
            } else {
                while i < c.len() && (c[i].is_ascii_digit() || c[i] == '_') {
                    i += 1;
                }
                if i < c.len() && c[i] == '.' {
                    i += 1;
                    while i < c.len() && (c[i].is_ascii_digit() || c[i] == '_') {
                        i += 1;
                    }
                }
                if i < c.len() && matches!(c[i], 'e' | 'E') {
                    let mut j = i + 1;
                    if j < c.len() && matches!(c[j], '+' | '-') {
                        j += 1;
                    }
                    if j < c.len() && c[j].is_ascii_digit() {
                        while j < c.len() && c[j].is_ascii_digit() {
                            j += 1;
                        }
                        i = j;
                    }
                }
                let txt: String = c[st..i].iter().filter(|x| **x != '_').collect();
                val = txt
                    .parse::<f64>()
                    .map_err(|_| "invalid syntax".to_string())?;
                if i < c.len() && matches!(c[i], 'j' | 'J') {
                    complex = true;
                    i += 1;
                }
            }
            if i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                return Err("invalid decimal literal".into());
            }
            out.push(if complex { Tok::Complex } else { Tok::Num(val) });
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let st = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            let word: String = c[st..i].iter().collect();
            // string prefixes
            if i < c.len()
                && (c[i] == '"' || c[i] == '\'')
                && word.len() <= 2
                && word.chars().all(|x| "rRbBuUfF".contains(x))
            {
                let f = word.to_ascii_lowercase().contains('f');
                i = skip_string(&c, i)?;
                out.push(Tok::Str { f });
            } else {
                out.push(Tok::Name(word));
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            i = skip_string(&c, i)?;
            out.push(Tok::Str { f: false });
            continue;
        }
        let two: String = c[i..(i + 2).min(c.len())].iter().collect();
        if let Some(op) = OPS3.iter().chain(OPS2.iter()).find(|o| **o == two) {
            out.push(Tok::Op(op));
            i += 2;
            continue;
        }
        if let Some(p) = OPS1.find(ch) {
            let op: &'static str = &OPS1[p..p + 1];
            match ch {
                '(' | '[' | '{' => stack.push(ch),
                ')' | ']' | '}' => {
                    let want = match ch {
                        ')' => '(',
                        ']' => '[',
                        _ => '{',
                    };
                    match stack.pop() {
                        None => return Err(format!("unmatched '{ch}'")),
                        Some(o) if o != want => {
                            return Err(format!(
                                "closing parenthesis '{ch}' does not match opening parenthesis '{o}'"
                            ));
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            out.push(Tok::Op(op));
            i += 1;
            continue;
        }
        return Err("invalid syntax".into());
    }
    out.push(Tok::End);
    Ok((out, stack.last().copied()))
}

fn skip_string(c: &[char], mut i: usize) -> Result<usize, String> {
    let q = c[i];
    i += 1;
    while i < c.len() {
        match c[i] {
            '\\' => i += 2,
            x if x == q => return Ok(i + 1),
            _ => i += 1,
        }
    }
    Err("unterminated string literal (detected at line 1)".into())
}

// ---------------------------------------------------------------- parser

const RESERVED: [&str; 31] = [
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with",
];

struct Parser {
    t: Vec<Tok>,
    pos: usize,
    open: Option<char>,
    depth: usize,
}

type R = Result<Node, String>;

fn parse_python(src: &str) -> R {
    let (t, open) = tokenize(src)?;
    let mut p = Parser {
        t,
        pos: 0,
        open,
        depth: 0,
    };
    let body = p.tuple_or_expr()?;
    if p.peek() != &Tok::End {
        return Err(p.fail());
    }
    Ok(nd("Expression", vec![body]))
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.t[self.pos]
    }
    fn next(&mut self) -> Tok {
        let t = self.t[self.pos].clone();
        if self.pos + 1 < self.t.len() {
            self.pos += 1;
        }
        t
    }
    fn is_op(&self, o: &str) -> bool {
        matches!(self.peek(), Tok::Op(x) if *x == o)
    }
    fn is_kw(&self, k: &str) -> bool {
        matches!(self.peek(), Tok::Name(x) if x == k)
    }
    fn eat_op(&mut self, o: &str) -> bool {
        let y = self.is_op(o);
        if y {
            self.next();
        }
        y
    }
    fn eat_kw(&mut self, k: &str) -> bool {
        let y = self.is_kw(k);
        if y {
            self.next();
        }
        y
    }
    fn fail(&self) -> String {
        match (self.peek(), self.open) {
            (Tok::End, Some(c)) => format!("'{c}' was never closed"),
            _ => "invalid syntax".into(),
        }
    }
    fn starts_expr(&self) -> bool {
        match self.peek() {
            Tok::Num(_) | Tok::Complex | Tok::Str { .. } => true,
            Tok::Name(n) => {
                !RESERVED.contains(&n.as_str()) || matches!(n.as_str(), "not" | "lambda")
            }
            Tok::Op(o) => matches!(*o, "(" | "[" | "{" | "-" | "+" | "~"),
            Tok::End => false,
        }
    }
    /// Expect `close` after an element inside brackets.
    fn close(&mut self, close: &str) -> Result<(), String> {
        if self.eat_op(close) {
            return Ok(());
        }
        if self.depth > 0
            && matches!(self.peek(), Tok::Num(_) | Tok::Str { .. } | Tok::Name(_))
            && self.starts_expr()
        {
            return Err("invalid syntax. Perhaps you forgot a comma?".into());
        }
        Err(self.fail())
    }

    fn tuple_or_expr(&mut self) -> R {
        let first = self.test()?;
        if !self.is_op(",") {
            return Ok(first);
        }
        let mut elts = vec![first];
        while self.eat_op(",") {
            if !self.starts_expr() {
                break;
            }
            elts.push(self.test()?);
        }
        elts.push(nd("Load", vec![]));
        Ok(nd("Tuple", elts))
    }

    fn test(&mut self) -> R {
        if self.eat_kw("lambda") {
            let mut params = vec![];
            while let Tok::Name(n) = self.peek().clone() {
                if RESERVED.contains(&n.as_str()) {
                    break;
                }
                self.next();
                params.push(nd("arg", vec![]));
                if !self.eat_op(",") {
                    break;
                }
            }
            if !self.eat_op(":") {
                return Err(self.fail());
            }
            let body = self.test()?;
            return Ok(nd("Lambda", vec![nd("arguments", params), body]));
        }
        let body = self.or()?;
        if self.eat_kw("if") {
            let test = self.or()?;
            if !self.eat_kw("else") {
                return Err(self.fail());
            }
            let orelse = self.test()?;
            return Ok(nd("IfExp", vec![test, body, orelse]));
        }
        Ok(body)
    }

    fn or(&mut self) -> R {
        let first = self.and()?;
        if !self.is_kw("or") {
            return Ok(first);
        }
        let mut ch = vec![nd("Or", vec![]), first];
        while self.eat_kw("or") {
            ch.push(self.and()?);
        }
        Ok(nd("BoolOp", ch))
    }

    fn and(&mut self) -> R {
        let first = self.not()?;
        if !self.is_kw("and") {
            return Ok(first);
        }
        let mut ch = vec![nd("And", vec![]), first];
        while self.eat_kw("and") {
            ch.push(self.not()?);
        }
        Ok(nd("BoolOp", ch))
    }

    fn not(&mut self) -> R {
        if self.eat_kw("not") {
            let x = self.not()?;
            return Ok(nd("UnaryOp", vec![nd("Not", vec![]), x]));
        }
        self.compare()
    }

    fn compare(&mut self) -> R {
        let left = self.binary(0)?;
        let mut ops = vec![];
        let mut comps = vec![];
        loop {
            let kind = match self.peek() {
                Tok::Op("<") => "Lt",
                Tok::Op("<=") => "LtE",
                Tok::Op(">") => "Gt",
                Tok::Op(">=") => "GtE",
                Tok::Op("==") => "Eq",
                Tok::Op("!=") => "NotEq",
                Tok::Name(n) if n == "in" => "In",
                Tok::Name(n) if n == "is" => "Is",
                Tok::Name(n)
                    if n == "not"
                        && matches!(self.t.get(self.pos + 1), Some(Tok::Name(m)) if m == "in") =>
                {
                    "NotIn"
                }
                _ => break,
            };
            self.next();
            let kind = match kind {
                "NotIn" => {
                    self.next();
                    kind
                }
                "Is" if self.eat_kw("not") => "IsNot",
                k => k,
            };
            ops.push(nd(kind, vec![]));
            comps.push(self.binary(0)?);
        }
        if ops.is_empty() {
            return Ok(left);
        }
        let nops = ops.len();
        let mut ch = vec![left];
        ch.extend(ops);
        ch.extend(comps);
        Ok(Node {
            kind: "Compare",
            ch,
            p: P::Cmp { nops },
        })
    }

    fn binary(&mut self, level: usize) -> R {
        const LEVELS: [&[(&str, &str)]; 6] = [
            &[("|", "BitOr")],
            &[("^", "BitXor")],
            &[("&", "BitAnd")],
            &[("<<", "LShift"), (">>", "RShift")],
            &[("+", "Add"), ("-", "Sub")],
            &[
                ("*", "Mult"),
                ("/", "Div"),
                ("//", "FloorDiv"),
                ("%", "Mod"),
                ("@", "MatMult"),
            ],
        ];
        if level == LEVELS.len() {
            return self.unary();
        }
        let mut left = self.binary(level + 1)?;
        while let Some(k) = LEVELS[level]
            .iter()
            .find(|(o, _)| self.is_op(o))
            .map(|x| x.1)
        {
            self.next();
            let right = self.binary(level + 1)?;
            left = nd("BinOp", vec![left, nd(k, vec![]), right]);
        }
        Ok(left)
    }

    fn unary(&mut self) -> R {
        for (o, k) in [("+", "UAdd"), ("-", "USub"), ("~", "Invert")] {
            if self.eat_op(o) {
                let x = self.unary()?;
                return Ok(nd("UnaryOp", vec![nd(k, vec![]), x]));
            }
        }
        let base = self.primary()?;
        if self.eat_op("**") {
            let e = self.unary()?;
            return Ok(nd("BinOp", vec![base, nd("Pow", vec![]), e]));
        }
        Ok(base)
    }

    fn primary(&mut self) -> R {
        let mut x = self.atom()?;
        loop {
            if self.eat_op("(") {
                self.depth += 1;
                let (mut args, mut kws) = (vec![], vec![]);
                while !self.is_op(")") {
                    if let (Tok::Name(n), Some(Tok::Op("="))) =
                        (self.peek().clone(), self.t.get(self.pos + 1))
                    {
                        if !RESERVED.contains(&n.as_str()) {
                            self.next();
                            self.next();
                            kws.push(nd("keyword", vec![self.test()?]));
                        } else {
                            return Err(self.fail());
                        }
                    } else {
                        args.push(self.test()?);
                    }
                    if !self.eat_op(",") {
                        break;
                    }
                }
                self.close(")")?;
                self.depth -= 1;
                let nargs = args.len();
                let mut ch = vec![x];
                ch.extend(args);
                ch.extend(kws);
                x = Node {
                    kind: "Call",
                    ch,
                    p: P::Call { nargs },
                };
            } else if self.eat_op("[") {
                self.depth += 1;
                let s = self.tuple_or_expr()?;
                self.close("]")?;
                self.depth -= 1;
                x = nd("Subscript", vec![x, s, nd("Load", vec![])]);
            } else if self.eat_op(".") {
                match self.next() {
                    Tok::Name(n) if !RESERVED.contains(&n.as_str()) => {}
                    _ => return Err("invalid syntax".into()),
                }
                x = nd("Attribute", vec![x, nd("Load", vec![])]);
            } else {
                return Ok(x);
            }
        }
    }

    fn atom(&mut self) -> R {
        let c = |p| Node {
            kind: "Constant",
            ch: vec![],
            p,
        };
        match self.peek().clone() {
            Tok::Num(v) => {
                self.next();
                Ok(c(P::Num(v)))
            }
            Tok::Complex => {
                self.next();
                Ok(c(P::OtherConst))
            }
            Tok::Str { f } => {
                self.next();
                let mut f = f;
                while let Tok::Str { f: g } = self.peek() {
                    f |= *g;
                    self.next();
                }
                Ok(if f {
                    nd("JoinedStr", vec![])
                } else {
                    c(P::OtherConst)
                })
            }
            Tok::Name(n) => match n.as_str() {
                "True" | "False" => {
                    self.next();
                    Ok(c(P::Num(if n == "True" { 1.0 } else { 0.0 })))
                }
                "None" => {
                    self.next();
                    Ok(c(P::OtherConst))
                }
                _ if RESERVED.contains(&n.as_str()) => Err(self.fail()),
                _ => {
                    self.next();
                    Ok(Node {
                        kind: "Name",
                        ch: vec![nd("Load", vec![])],
                        p: P::Name(n),
                    })
                }
            },
            Tok::Op("(") => {
                self.next();
                self.depth += 1;
                let r = if self.is_op(")") {
                    nd("Tuple", vec![nd("Load", vec![])])
                } else {
                    self.tuple_or_expr()?
                };
                self.close(")")?;
                self.depth -= 1;
                Ok(r)
            }
            Tok::Op("[") => {
                self.next();
                self.depth += 1;
                let mut ch = vec![];
                while !self.is_op("]") {
                    ch.push(self.test()?);
                    if !self.eat_op(",") {
                        break;
                    }
                }
                self.close("]")?;
                self.depth -= 1;
                ch.push(nd("Load", vec![]));
                Ok(nd("List", ch))
            }
            Tok::Op("{") => {
                self.next();
                self.depth += 1;
                let (mut keys, mut vals, mut set) = (vec![], vec![], vec![]);
                let mut dict = false;
                while !self.is_op("}") {
                    let k = self.test()?;
                    if self.eat_op(":") {
                        dict = true;
                        keys.push(k);
                        vals.push(self.test()?);
                    } else {
                        set.push(k);
                    }
                    if !self.eat_op(",") {
                        break;
                    }
                }
                self.close("}")?;
                self.depth -= 1;
                if dict || set.is_empty() {
                    keys.extend(vals);
                    Ok(nd("Dict", keys))
                } else {
                    Ok(nd("Set", set))
                }
            }
            _ => Err(self.fail()),
        }
    }
}
