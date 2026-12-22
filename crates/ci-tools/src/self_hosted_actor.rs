//! Every route to the self hosted runner requires Jeremy as the actor.
//!
//! The runner `ks-amd64` ([`RUNNER`]) has a job started hook that refuses
//! any job whose `GITHUB_ACTOR` is not `jeremyandrews` ([`ACTOR`]), on
//! purpose. A workflow that sends anyone else's job there gets a job that
//! always fails: before S25j, Build tests' `push` clause sent the advisory
//! pin bump bot's merges to `main` there, and `main` went red on each one.
//!
//! So every `runs-on` that names the runner must name it only inside an
//! expression, and every way that expression can come out as the runner must
//! require `github.actor == 'jeremyandrews'`. The check reads each
//! `${{ }}` expression of such a `runs-on`, works out the conditions under
//! which its value is the runner's name (one conjunction of conditions for
//! each way: a clause), and reports each clause that lacks the actor test.
//!
//! Strict on purpose: a `runs-on` naming the runner outside an expression
//! (`runs-on: ks-amd64`, a label list) is a finding, since it routes every
//! actor; so is an expression the reader cannot parse. A runner taken from a
//! context value (`runs-on: ${{ inputs.runner }}`) names no runner and is
//! not seen.

/// The self hosted runner's label.
pub const RUNNER: &str = "ks-amd64";

/// The only actor the runner's job started hook accepts.
pub const ACTOR: &str = "jeremyandrews";

/// Past this many clauses an expression is reported as too complex to check.
const MAX_CLAUSES: usize = 4096;

/// One condition of a clause: an operand or comparison as written, negated
/// or not.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Cond {
    text: String,
    negated: bool,
    /// The condition is `github.actor == 'jeremyandrews'` (either way round).
    actor: bool,
}

/// Conditions that all hold at once.
type Clause = Vec<Cond>;

/// A parsed expression.
#[derive(Debug)]
enum Expr {
    /// A literal: its value as a string, and whether it is truthy.
    Lit(Option<String>, bool),
    /// A context path, function call or comparison, by its text.
    Cond(String, bool),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Str(String),
    Word(String),
    Op(&'static str),
}

fn tokens(src: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '\'' {
            let mut s = String::new();
            i += 1;
            loop {
                match chars.get(i) {
                    None => return Err("an unterminated string".to_string()),
                    Some('\'') if chars.get(i + 1) == Some(&'\'') => {
                        s.push('\'');
                        i += 2;
                    }
                    Some('\'') => {
                        i += 1;
                        break;
                    }
                    Some(&ch) => {
                        s.push(ch);
                        i += 1;
                    }
                }
            }
            out.push(Tok::Str(s));
        } else if let Some(op) = ["&&", "||", "==", "!=", "<=", ">="]
            .into_iter()
            .find(|op| chars[i..].starts_with(&op.chars().collect::<Vec<_>>()))
        {
            out.push(Tok::Op(op));
            i += 2;
        } else if let Some(op) = ["!", "(", ")", ",", "<", ">"]
            .into_iter()
            .find(|op| op.starts_with(c))
        {
            out.push(Tok::Op(op));
            i += 1;
        } else if c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '*' | '[') {
            let mut w = String::new();
            let mut depth = 0usize;
            while let Some(&ch) = chars.get(i) {
                if ch == '[' {
                    depth += 1;
                } else if ch == ']' && depth > 0 {
                    depth -= 1;
                } else if depth == 0
                    && !(ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '*'))
                {
                    break;
                }
                w.push(ch);
                i += 1;
            }
            if depth > 0 {
                return Err("an unclosed [".to_string());
            }
            out.push(Tok::Word(w));
        } else {
            return Err(format!("an unexpected {c:?}"));
        }
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn eat(&mut self, op: &str) -> bool {
        if self.is_op(op) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn is_op(&self, op: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(o)) if *o == op)
    }

    fn or(&mut self) -> Result<Expr, String> {
        let mut left = self.and()?;
        while self.is_op("||") {
            self.at += 1;
            left = Expr::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut left = self.equality()?;
        while self.is_op("&&") {
            self.at += 1;
            left = Expr::And(Box::new(left), Box::new(self.equality()?));
        }
        Ok(left)
    }

    fn equality(&mut self) -> Result<Expr, String> {
        let (mut text, mut left) = self.unary()?;
        while let Some(Tok::Op(op @ ("==" | "!=" | "<" | "<=" | ">" | ">="))) = self.peek() {
            let op = *op;
            self.at += 1;
            let (rtext, _) = self.unary()?;
            // GitHub compares strings ignoring case.
            let actor = matches!(op, "==" | "!=")
                && [(&text, &rtext), (&rtext, &text)].iter().any(|(a, b)| {
                    a.as_str() == "github.actor"
                        && b.strip_prefix('\'')
                            .and_then(|b| b.strip_suffix('\''))
                            .is_some_and(|b| b.eq_ignore_ascii_case(ACTOR))
                });
            // `a != b` is `!(a == b)`, so the two read as one condition.
            left = if op == "!=" {
                Expr::Not(Box::new(Expr::Cond(format!("{text} == {rtext}"), actor)))
            } else {
                Expr::Cond(format!("{text} {op} {rtext}"), actor)
            };
            text = format!("({text} {op} {rtext})");
        }
        Ok(left)
    }

    /// An operand: its text, as a condition renders it, and its expression.
    fn unary(&mut self) -> Result<(String, Expr), String> {
        if self.is_op("!") {
            self.at += 1;
            let (text, e) = self.unary()?;
            return Ok((format!("!{text}"), Expr::Not(Box::new(e))));
        }
        if self.is_op("(") {
            let start = self.at;
            self.at += 1;
            let e = self.or()?;
            if !self.eat(")") {
                return Err("a ( without its )".to_string());
            }
            return Ok((render(&self.toks[start..self.at]), e));
        }
        match self.peek().cloned() {
            Some(Tok::Str(s)) => {
                self.at += 1;
                let truthy = !s.is_empty();
                Ok((quote(&s), Expr::Lit(Some(s), truthy)))
            }
            Some(Tok::Word(w)) => {
                self.at += 1;
                if self.is_op("(") {
                    let start = self.at - 1;
                    self.at += 1;
                    if !self.is_op(")") {
                        loop {
                            self.or()?;
                            if !self.eat(",") {
                                break;
                            }
                        }
                    }
                    if !self.eat(")") {
                        return Err(format!("a call of {w} without its )"));
                    }
                    let text = render(&self.toks[start..self.at]);
                    return Ok((text.clone(), Expr::Cond(text, false)));
                }
                let lit = match w.as_str() {
                    "true" => Some(true),
                    "false" | "null" => Some(false),
                    _ => w.parse::<f64>().ok().map(|n| n != 0.0 && !n.is_nan()),
                };
                match lit {
                    Some(truthy) => Ok((w, Expr::Lit(None, truthy))),
                    None => Ok((w.clone(), Expr::Cond(w, false))),
                }
            }
            Some(Tok::Op(op)) => Err(format!("an unexpected {op}")),
            None => Err("an expression that ends too soon".to_string()),
        }
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn render(toks: &[Tok]) -> String {
    toks.iter()
        .map(|t| match t {
            Tok::Str(s) => quote(s),
            Tok::Word(w) => w.clone(),
            Tok::Op(o) => (*o).to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse(src: &str) -> Result<Expr, String> {
    let mut p = Parser {
        toks: tokens(src)?,
        at: 0,
    };
    let e = p.or()?;
    match p.peek() {
        None => Ok(e),
        Some(t) => Err(format!("an unexpected {t:?} after the expression")),
    }
}

/// Every clause that is in both `a` and `b`'s sense: each pair joined,
/// those that contradict themselves dropped.
fn product(a: &[Clause], b: &[Clause]) -> Result<Vec<Clause>, String> {
    let mut out = Vec::new();
    for x in a {
        'pair: for y in b {
            let mut c = x.clone();
            for cond in y {
                if c.iter()
                    .any(|d| d.text == cond.text && d.negated != cond.negated)
                {
                    continue 'pair;
                }
                if !c.contains(cond) {
                    c.push(cond.clone());
                }
            }
            out.push(c);
            if out.len() > MAX_CLAUSES {
                return Err(format!("more than {MAX_CLAUSES} clauses"));
            }
        }
    }
    Ok(out)
}

/// The clauses under which `e` is truthy (`want`) or falsy.
fn holds(e: &Expr, want: bool) -> Result<Vec<Clause>, String> {
    Ok(match e {
        Expr::Lit(_, truthy) => {
            if *truthy == want {
                vec![Vec::new()]
            } else {
                Vec::new()
            }
        }
        Expr::Cond(text, actor) => vec![vec![Cond {
            text: text.clone(),
            negated: !want,
            actor: *actor,
        }]],
        Expr::Not(x) => holds(x, !want)?,
        Expr::And(a, b) | Expr::Or(a, b) => {
            // Truthy `&&` and falsy `||` need both sides; the others either.
            let both = matches!(e, Expr::And(..)) == want;
            let (x, y) = (holds(a, want)?, holds(b, want)?);
            if both {
                product(&x, &y)?
            } else {
                let mut out = x;
                out.extend(y);
                out
            }
        }
    })
}

/// The clauses under which the value of `e` is the runner's name.
fn routes(e: &Expr) -> Result<Vec<Clause>, String> {
    Ok(match e {
        Expr::Lit(Some(s), _) if s == RUNNER => vec![Vec::new()],
        Expr::Lit(..) | Expr::Cond(..) | Expr::Not(_) => Vec::new(),
        // `a && b` is `b` when `a` is truthy, else `a`.
        Expr::And(a, b) => {
            let mut out = Vec::new();
            let rb = routes(b)?;
            if !rb.is_empty() {
                out.extend(product(&holds(a, true)?, &rb)?);
            }
            out.extend(routes(a)?);
            out
        }
        // `a || b` is `a` when `a` is truthy, else `b`.
        Expr::Or(a, b) => {
            let mut out = routes(a)?;
            let rb = routes(b)?;
            if !rb.is_empty() {
                out.extend(product(&holds(a, false)?, &rb)?);
            }
            out
        }
    })
}

fn clause_text(c: &Clause) -> String {
    if c.is_empty() {
        return "always".to_string();
    }
    c.iter()
        .map(|d| {
            if d.negated {
                format!("!({})", d.text)
            } else {
                d.text.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" && ")
}

/// The problems of one expression's source (what is inside `${{ }}`), as
/// messages without a location.
fn expression_findings(src: &str) -> Vec<String> {
    let routed = parse(src).and_then(|e| routes(&e));
    match routed {
        Err(e) => vec![format!(
            "cannot read the runs-on expression naming {RUNNER} ({e}), so cannot tell who it routes there"
        )],
        Ok(clauses) => clauses
            .iter()
            .filter(|c| !c.iter().any(|d| d.actor && !d.negated))
            .map(|c| {
                format!(
                    "runs-on routes to {RUNNER} when {} without requiring github.actor == '{ACTOR}'; the runner's job started hook refuses every other actor, so such a job always fails",
                    clause_text(c)
                )
            })
            .collect(),
    }
}

/// The spaces a line starts with.
fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// The problems of one workflow, as `<name>:<line>: <message>`.
pub fn findings(name: &str, text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let Some(at) = line.find("runs-on:") else {
            continue;
        };
        if at > 0 && !line[..at].ends_with([' ', '{', ',', '-']) {
            continue;
        }
        // The value: the rest of this line, then every more indented line
        // that follows it (a block scalar, or a plain scalar running on).
        let mut value = line[at + "runs-on:".len()..].to_string();
        for next in lines.iter().skip(n + 1) {
            if !next.trim().is_empty() && indent(next) <= indent(line) {
                break;
            }
            if next.trim_start().starts_with('#') {
                continue;
            }
            value.push('\n');
            value.push_str(next);
        }
        let at_line = |m: String| format!("{name}:{}: {m}", n + 1);
        // Split into the text outside expressions and the expressions.
        let mut plain = String::new();
        let mut rest = value.as_str();
        while let Some(open) = rest.find("${{") {
            plain.push_str(&rest[..open]);
            let inner = &rest[open + 3..];
            let Some(close) = inner.find("}}") else {
                out.push(at_line(format!(
                    "a runs-on expression without its closing }}}} ({RUNNER} may be in it)"
                )));
                rest = "";
                break;
            };
            let src = &inner[..close];
            if src.contains(RUNNER) {
                out.extend(expression_findings(src).into_iter().map(at_line));
            }
            plain.push(' ');
            rest = &inner[close + 2..];
        }
        plain.push_str(rest);
        let uncommented = plain
            .lines()
            .map(|l| match l.find(" #") {
                Some(i) => &l[..i],
                None => l,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if uncommented.contains(RUNNER) {
            out.push(at_line(format!(
                "runs-on names {RUNNER} outside an expression, so it routes every actor there; route it with an expression that requires github.actor == '{ACTOR}', since the runner's job started hook refuses every other actor"
            )));
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::expect_used)] // a test fails by panicking
mod tests {
    use super::*;

    /// Build tests' expression as it stood before S25j.
    const UNFIXED: &str = "(github.repository == 'jeremyandrews/trovato'
           && (   (vars.TROVATO_SELF_HOSTED == 'on'
                   && (   (github.event_name == 'push' && github.ref == 'refs/heads/main')
                       || (github.event_name == 'workflow_dispatch' && github.actor == 'jeremyandrews')
                       || (github.event_name == 'pull_request'
                           && github.event.pull_request.head.repo.full_name == github.repository
                           && github.actor == 'jeremyandrews')))
               || (github.event_name == 'workflow_dispatch'
                   && github.actor == 'jeremyandrews'
                   && inputs.build_tests_runner == 'ks-amd64')))
          && 'ks-amd64' || 'ubuntu-latest'";

    fn fixed() -> String {
        UNFIXED.replace(
            "github.ref == 'refs/heads/main')",
            "github.ref == 'refs/heads/main'\n                        && github.actor == 'jeremyandrews')",
        )
    }

    fn wf(expr: &str) -> String {
        format!("jobs:\n  b:\n    runs-on: >-\n      ${{{{ {expr} }}}}\n    steps: []\n")
    }

    #[test]
    fn the_unfixed_push_clause_is_named() {
        let f = findings("ci.yml", &wf(UNFIXED));
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(
            f[0],
            "ci.yml:3: runs-on routes to ks-amd64 when github.repository == 'jeremyandrews/trovato' && vars.TROVATO_SELF_HOSTED == 'on' && github.event_name == 'push' && github.ref == 'refs/heads/main' without requiring github.actor == 'jeremyandrews'; the runner's job started hook refuses every other actor, so such a job always fails"
        );
    }

    #[test]
    fn the_fixed_expression_passes() {
        assert_eq!(findings("ci.yml", &wf(&fixed())), Vec::<String>::new());
    }

    #[test]
    fn the_committed_workflows_pass() {
        let dir = crate::paths::repo_root().join(".github/workflows");
        for entry in std::fs::read_dir(dir).expect("the workflows directory") {
            let path = entry.expect("an entry").path();
            let text = std::fs::read_to_string(&path).expect("a workflow");
            assert_eq!(findings("w", &text), Vec::<String>::new(), "{path:?}");
        }
    }

    #[test]
    fn a_plain_runner_fails() {
        for v in [
            "ks-amd64",
            "[self-hosted, ks-amd64]",
            "ks-amd64  # Jeremy only",
        ] {
            let f = findings("w", &format!("jobs:\n  b:\n    runs-on: {v}\n"));
            assert_eq!(f.len(), 1, "{v}: {f:?}");
            assert!(f[0].contains("outside an expression"), "{f:?}");
        }
        let f = findings(
            "w",
            "jobs:\n  b:\n    runs-on:\n      - self-hosted\n      - ks-amd64\n",
        );
        assert_eq!(f.len(), 1, "{f:?}");
        let f = findings("w", "jobs: {b: {runs-on: ks-amd64}}\n");
        assert_eq!(f.len(), 1, "{f:?}");
    }

    #[test]
    fn a_runner_in_a_comment_or_elsewhere_passes() {
        let text = "on:\n  workflow_dispatch:\n    inputs:\n      r:\n        options: [hosted, ks-amd64]\njobs:\n  b:\n    # not ks-amd64\n    runs-on: ubuntu-latest  # nor ks-amd64\n";
        assert_eq!(findings("w", text), Vec::<String>::new());
    }

    #[test]
    fn each_shape_of_route_is_checked() {
        let bad = [
            "github.event_name == 'push' && 'ks-amd64' || 'ubuntu-latest'",
            "github.actor != 'jeremyandrews' && 'ks-amd64' || 'ubuntu-latest'",
            "!(github.actor == 'jeremyandrews') && 'ks-amd64' || 'ubuntu-latest'",
            "github.actor == 'jeremyandrews' && 'ubuntu-latest' || 'ks-amd64'",
            "(github.actor == 'jeremyandrews' || github.event_name == 'push') && 'ks-amd64' || 'ubuntu-latest'",
            "startsWith(github.actor, 'jeremyandrews') && 'ks-amd64' || 'ubuntu-latest'",
            "github.triggering_actor == 'jeremyandrews' && 'ks-amd64' || 'ubuntu-latest'",
            "'ks-amd64'",
            "github.actor == 'someone' && 'ks-amd64'",
        ];
        for e in bad {
            assert!(!expression_findings(e).is_empty(), "{e} passed");
        }
        let good = [
            "github.actor == 'jeremyandrews' && 'ks-amd64' || 'ubuntu-latest'",
            "'jeremyandrews' == github.actor && 'ks-amd64' || 'ubuntu-latest'",
            "github.actor != 'jeremyandrews' && 'ubuntu-latest' || 'ks-amd64'",
            "!(github.actor != 'jeremyandrews') && 'ks-amd64' || 'ubuntu-latest'",
            "(github.event_name == 'push' || github.event_name == 'pull_request') && github.actor == 'jeremyandrews' && 'ks-amd64' || 'ubuntu-latest'",
            "inputs.r == 'ks-amd64' && 'ubuntu-latest' || 'ubuntu-22.04'",
            "github.event['x'] == 'y' && github.actor == 'jeremyandrews' && 'ks-amd64' || 'ubuntu-latest'",
        ];
        for e in good {
            assert_eq!(expression_findings(e), Vec::<String>::new(), "{e}");
        }
    }

    #[test]
    fn an_unreadable_expression_fails() {
        for e in [
            "(github.actor == 'jeremyandrews' && 'ks-amd64'",
            "github.actor == 'jeremyandrews && 'ks-amd64'",
            "github.actor == && 'ks-amd64'",
        ] {
            let f = expression_findings(e);
            assert!(
                f.len() == 1 && f[0].starts_with("cannot read"),
                "{e}: {f:?}"
            );
        }
        let f = findings(
            "w",
            "jobs:\n  b:\n    runs-on: ${{ github.actor == 'jeremyandrews' && 'ks-amd64'\n    steps: []\n",
        );
        assert_eq!(f.len(), 1, "{f:?}");
    }
}
