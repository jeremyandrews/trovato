//! Every route to the self hosted runner requires Jeremy as the actor.
//!
//! The runner `ks-amd64` ([`RUNNER`]) has a job started hook that refuses
//! any job whose `GITHUB_ACTOR` is not `jeremyandrews` ([`ACTOR`]), on
//! purpose. A workflow that sends anyone else's job there gets a job that
//! always fails: before S25j, Build tests' `push` clause sent the advisory
//! pin bump bot's merges to `main` there, and `main` went red on each one.
//!
//! So every `runs-on` that names the runner must name it only inside an
//! expression, and that expression must not be able to come out as the
//! runner's name unless `github.actor == 'jeremyandrews'`. The check reads
//! each `${{ }}` expression of such a `runs-on`, takes every actor test in
//! it as false and every other condition as unknown, and when the value can
//! still be the runner's name reports one set of conditions under which it
//! is (a clause). A function whose value may be a string, such as
//! `format('{0}', 'ks-amd64')`, counts as possibly the runner's name when
//! its call names the runner.
//!
//! Strict on purpose: a `runs-on` naming the runner outside an expression
//! (`runs-on: ks-amd64`, a label list) is a finding, since it routes every
//! actor; so is an expression the reader cannot parse. A runner taken from a
//! context value alone (`runs-on: ${{ inputs.runner }}`) names no runner and
//! is not seen.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::pystr::re;

/// The self hosted runner's label.
pub const RUNNER: &str = "ks-amd64";

/// The only actor the runner's job started hook accepts.
pub const ACTOR: &str = "jeremyandrews";

/// The functions whose value is always a boolean, never a runner's name.
const BOOLEAN_FUNCTIONS: [&str; 7] = [
    "contains",
    "startsWith",
    "endsWith",
    "success",
    "always",
    "cancelled",
    "failure",
];

/// One condition of a clause: an operand or comparison as written, negated
/// or not.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Cond {
    text: String,
    negated: bool,
}

/// Conditions that all hold at once.
type Clause = Vec<Cond>;

/// A parsed expression.
#[derive(Debug)]
enum Expr {
    /// A literal: its value as a string, and whether it is truthy.
    Lit(Option<String>, bool),
    /// A context path or comparison, by its text, and whether it is
    /// `github.actor == 'jeremyandrews'` (either way round).
    Cond(String, bool),
    /// A function call, by its text, and whether its value may be the
    /// runner's name: it is not a boolean function and names the runner, as
    /// `format('{0}', 'ks-amd64')` does.
    Call(String, bool),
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
                    // GitHub matches function names ignoring case.
                    let boolean = BOOLEAN_FUNCTIONS.iter().any(|f| f.eq_ignore_ascii_case(&w));
                    let runner = !boolean && text.contains(RUNNER);
                    return Ok((text.clone(), Expr::Call(text, runner)));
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

/// What an expression can come out as when the actor is not Jeremy: for
/// each outcome, one clause under which it can (a witness), or `None` when
/// it cannot.
///
/// Every actor test is taken as false and every other condition as either
/// value, each on its own: two conditions that cannot hold together still
/// can here. That can only report a route that cannot occur, never miss
/// one, and it keeps the work linear in the expression's size: there is
/// one witness per outcome, not one clause per way.
struct Outcomes {
    truthy: Option<Clause>,
    falsy: Option<Clause>,
    runner: Option<Clause>,
}

/// Both witnesses at once, when there are both.
fn join(a: &Option<Clause>, b: &Option<Clause>) -> Option<Clause> {
    let (a, b) = (a.as_ref()?, b.as_ref()?);
    let mut c = a.clone();
    for d in b {
        if !c.contains(d) {
            c.push(d.clone());
        }
    }
    Some(c)
}

fn cond(text: &str, negated: bool) -> Option<Clause> {
    Some(vec![Cond {
        text: text.to_string(),
        negated,
    }])
}

fn outcomes(e: &Expr) -> Outcomes {
    match e {
        Expr::Lit(s, truthy) => Outcomes {
            truthy: truthy.then(Vec::new),
            falsy: (!truthy).then(Vec::new),
            runner: (s.as_deref() == Some(RUNNER)).then(Vec::new),
        },
        Expr::Cond(_, true) => Outcomes {
            truthy: None,
            falsy: Some(Vec::new()),
            runner: None,
        },
        Expr::Cond(text, false) => Outcomes {
            truthy: cond(text, false),
            falsy: cond(text, true),
            runner: None,
        },
        Expr::Call(text, runner) => Outcomes {
            truthy: cond(text, false),
            falsy: cond(text, true),
            runner: runner
                .then(|| cond(&format!("{text} == {}", quote(RUNNER)), false))
                .flatten(),
        },
        Expr::Not(x) => {
            let x = outcomes(x);
            Outcomes {
                truthy: x.falsy,
                falsy: x.truthy,
                runner: None,
            }
        }
        // `a && b` is `b` when `a` is truthy, else `a`, which is then falsy
        // and so not the runner's name.
        Expr::And(a, b) => {
            let (a, b) = (outcomes(a), outcomes(b));
            Outcomes {
                truthy: join(&a.truthy, &b.truthy),
                falsy: a.falsy.clone().or_else(|| join(&a.truthy, &b.falsy)),
                runner: join(&a.truthy, &b.runner),
            }
        }
        // `a || b` is `a` when `a` is truthy, else `b`.
        Expr::Or(a, b) => {
            let (a, b) = (outcomes(a), outcomes(b));
            Outcomes {
                truthy: a.truthy.clone().or_else(|| join(&a.falsy, &b.truthy)),
                falsy: join(&a.falsy, &b.falsy),
                runner: a.runner.clone().or_else(|| join(&a.falsy, &b.runner)),
            }
        }
    }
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
    match parse(src) {
        Err(e) => vec![format!(
            "cannot read the runs-on expression naming {RUNNER} ({e}), so cannot tell who it routes there"
        )],
        Ok(e) => outcomes(&e)
            .runner
            .map(|c| {
                format!(
                    "runs-on routes to {RUNNER} when {} without requiring github.actor == '{ACTOR}'; the runner's job started hook refuses every other actor, so such a job always fails",
                    clause_text(&c)
                )
            })
            .into_iter()
            .collect(),
    }
}

/// Every workflow file (`*.yml`, `*.yaml`) under `dir`, recursively.
///
/// A symbolic link to a directory is not followed, so the walk stays inside
/// `dir` and ends even when a link points back up the tree.
///
/// # Errors
///
/// A directory that cannot be read.
pub fn workflows(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for entry in std::fs::read_dir(&d)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                dirs.push(path);
            } else if path.is_file() && path.extension().is_some_and(|e| e == "yml" || e == "yaml")
            {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// The spaces a line starts with.
fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// The `runs-on` key, plain or quoted, and its colon.
const KEY: &str = r#"(?:runs-on|'runs-on'|"runs-on")[ \t]*:"#;

/// A `runs-on` key at the start of a block mapping's line, after any `- `.
static BLOCK_KEY: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"^[ \t]*(?:-[ \t]+)*{KEY}(?:[ \t]|$)")));

/// A `runs-on` key in a flow mapping (`{b: {runs-on: x}}`).
static FLOW_KEY: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"[{{,][ \t]*{KEY}")));

/// A line whose value is a block scalar (`run: |`, `- >-`): the more
/// indented lines after it are its text, such as a shell script, not keys.
static BLOCK_SCALAR: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"^[ \t]*(?:-[ \t]+)*(?:(?:'[^']*'|"[^"]*"|[^ \t#'"][^:#]*?)[ \t]*:[ \t]+)?[|>][-+0-9]*[ \t]*(?:#.*)?$"#,
    )
});

/// Whether byte `at` of `line` is outside every quoted string.
fn unquoted(line: &str, at: usize) -> bool {
    let mut quote = None;
    for c in line[..at].chars() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            _ => {}
        }
    }
    quote.is_none()
}

/// Where the value of a `runs-on` key on `line` starts, if `line` has one.
fn runs_on_value(line: &str) -> Option<usize> {
    if let Some(m) = BLOCK_KEY.find(line) {
        return Some(m.end());
    }
    FLOW_KEY
        .find_iter(line)
        .find(|m| line[..m.start()].contains('{') && unquoted(line, m.start()))
        .map(|m| m.end())
}

/// The problems of one workflow, as `<name>:<line>: <message>`.
///
/// It reads the workflow's lines rather than parsing its YAML: a `runs-on`
/// key is one at the start of a line (after any `- `) or inside a flow
/// mapping, written plain or quoted, and never one inside a comment, a
/// quoted string or a block scalar's text.
pub fn findings(name: &str, text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    // While inside a block scalar's text: the indent of the line it is on.
    let mut scalar: Option<usize> = None;
    for (n, line) in lines.iter().enumerate() {
        if let Some(i) = scalar {
            if line.trim().is_empty() || indent(line) > i {
                continue;
            }
            scalar = None;
        }
        if line.trim_start().starts_with('#') {
            continue;
        }
        if BLOCK_SCALAR.is_match(line) {
            scalar = Some(indent(line));
        }
        let Some(at) = runs_on_value(line) else {
            continue;
        };
        // The value: the rest of this line, then every more indented line
        // that follows it (a block scalar, or a plain scalar running on).
        let mut value = line[at..].to_string();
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
        let files = workflows(&dir).expect("the workflows directory");
        assert!(!files.is_empty());
        for path in files {
            let text = std::fs::read_to_string(&path).expect("a workflow");
            assert_eq!(findings("w", &text), Vec::<String>::new(), "{path:?}");
        }
    }

    #[test]
    fn the_walk_finds_nested_workflows_and_skips_links_and_other_files() {
        let d = tempfile::tempdir().expect("a temporary directory");
        let sub = d.path().join("sub");
        std::fs::create_dir(&sub).expect("sub");
        for f in ["a.yml", "README.md", "sub/b.yaml"] {
            std::fs::write(d.path().join(f), "on: push\n").expect(f);
        }
        // A link back up the tree: following it would never end.
        std::os::unix::fs::symlink(d.path(), sub.join("up")).expect("a link");
        let outside = tempfile::tempdir().expect("another directory");
        std::fs::write(outside.path().join("c.yml"), "on: push\n").expect("c.yml");
        std::os::unix::fs::symlink(outside.path(), d.path().join("out")).expect("a link");
        assert_eq!(
            workflows(d.path()).expect("the walk"),
            vec![d.path().join("a.yml"), sub.join("b.yaml")]
        );
    }

    #[test]
    fn a_runner_returned_by_a_function_fails() {
        for e in [
            "format('{0}', 'ks-amd64')",
            "github.event_name == 'push' && format('{0}', 'ks-amd64') || 'ubuntu-latest'",
            "fromJSON('\"ks-amd64\"')",
            "join(fromJSON('[\"ks-amd64\"]'))",
        ] {
            let f = expression_findings(e);
            assert_eq!(f.len(), 1, "{e}: {f:?}");
        }
        for e in [
            "github.actor == 'jeremyandrews' && format('{0}', 'ks-amd64') || 'ubuntu-latest'",
            "contains(inputs.r, 'ks-amd64') && 'ubuntu-latest' || 'ubuntu-22.04'",
            "StartsWith(inputs.r, 'ks-amd64') && 'ubuntu-latest' || 'ubuntu-22.04'",
        ] {
            assert_eq!(expression_findings(e), Vec::<String>::new(), "{e}");
        }
    }

    #[test]
    fn a_runner_that_cannot_be_the_value_passes() {
        // `a && b` is `a` only when `a` is falsy, and the runner's name is not.
        for e in [
            "'ks-amd64' && 'ubuntu-latest'",
            "(github.event_name == 'push' || 'ks-amd64') && 'ubuntu-latest'",
            "!'ks-amd64' || 'ubuntu-latest'",
        ] {
            assert_eq!(expression_findings(e), Vec::<String>::new(), "{e}");
        }
    }

    #[test]
    fn every_spelling_of_the_key_is_read() {
        for line in [
            "    'runs-on': ks-amd64",
            "    \"runs-on\": ks-amd64",
            "    runs-on : ks-amd64",
            "    runs-on:\tks-amd64",
        ] {
            let f = findings("w", &format!("jobs:\n  b:\n{line}\n"));
            assert_eq!(f.len(), 1, "{line}: {f:?}");
        }
        let f = findings("w", "jobs: {b: {'runs-on' : ks-amd64}}\n");
        assert_eq!(f.len(), 1, "{f:?}");
    }

    #[test]
    fn runs_on_in_a_script_or_a_string_passes() {
        let text = "jobs:
  b:
    runs-on: ubuntu-latest
    steps:
      - run: |
          echo runs-on: ks-amd64
          echo '{x, runs-on: ks-amd64}'
      - run: >-
          runs-on: ks-amd64
      - name: 'a {b, runs-on: ks-amd64}'
        run: echo 'runs-on: ks-amd64'
  c:
    runs-on: ks-amd64
";
        let f = findings("w", text);
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(f[0].starts_with("w:13: "), "{f:?}");
    }

    #[test]
    fn a_long_expression_is_checked_whole() {
        // One witness per outcome, not every combination of the conditions.
        let side = |n: usize| {
            (0..n)
                .map(|i| format!("(x{i} == 'a' || y{i} == 'b')"))
                .collect::<Vec<_>>()
                .join(" && ")
        };
        let e = format!(
            "{} && {} && 'ks-amd64' || 'ubuntu-latest'",
            side(200),
            side(200)
        );
        let f = expression_findings(&e);
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(
            f[0].starts_with("runs-on routes to ks-amd64 when x0"),
            "{f:?}"
        );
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
