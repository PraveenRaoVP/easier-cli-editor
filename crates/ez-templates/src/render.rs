//! The placeholder engine.
//!
//! Syntax (shown with the default `{{ }}` delimiters):
//!
//! * `{{name}}` / `{{name|snake|upper}}`: a variable with optional filters. Only the *tight* form
//!   is a placeholder: the delimiters must touch an identifier and the whole thing must match
//!   `{{ident(|filter)*}}`. A tight placeholder naming an unknown variable or filter is an error.
//! * Anything else that starts with `{{` is literal text: `{{ title }}` (Angular, Vue, Jinja),
//!   `${{ github.ref }}`, `style={{color: 'red'}}` and `{{.Name}}` all pass through untouched.
//! * `\{{` is always a literal `{{` and is never parsed, so `\{{title}}` yields `{{title}}`.
//! * `{{#if expr}}`, `{{else if expr}}`, `{{else}}`, `{{/if}}`: conditional blocks. A line that
//!   holds nothing but one such tag (plus whitespace) vanishes entirely, newline included.
//! * `{{!-- comment --}}`: removed; may span lines. A standalone comment line vanishes too.
//!
//! Conditions: `var` (truthy unless empty or `false`), `!expr`, `var == "x"`, `var != 'x'`,
//! `&&`, `||` and parentheses.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow, bail};

/// Variable values. Bools are stored as `"true"` / `"false"`.
pub type Vars = BTreeMap<String, String>;

pub const FILTERS: &[&str] = &["snake", "kebab", "camel", "pascal", "upper", "lower", "path"];

/// Placeholder delimiters, `{{` `}}` by default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delimiters {
    pub open: String,
    pub close: String,
}

impl Default for Delimiters {
    fn default() -> Self {
        Delimiters { open: "{{".into(), close: "}}".into() }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Text(String),
    Var { name: String, filters: Vec<String> },
    If(String),
    ElseIf(String),
    Else,
    EndIf,
}

#[derive(Debug)]
enum Node {
    Text(String),
    Var { name: String, filters: Vec<String> },
    If { branches: Vec<(Expr, Vec<Node>)>, otherwise: Vec<Node> },
}

/// Render `src`. Every variable and condition in every branch is checked, so a template error is
/// reported whatever the answers are.
pub fn render(src: &str, vars: &Vars, d: &Delimiters) -> Result<String> {
    let toks = tokenize(&strip_standalone(src, d), d)?;
    let mut iter = toks.into_iter();
    let nodes = parse(&mut iter, false)?.0;
    let mut unknown = BTreeSet::new();
    check(&nodes, vars, &mut unknown)?;
    if !unknown.is_empty() {
        bail!("unknown variable(s): {}", unknown.into_iter().collect::<Vec<_>>().join(", "));
    }
    let mut out = String::with_capacity(src.len());
    emit(&nodes, vars, &mut out)?;
    Ok(out)
}

/// Evaluate a condition expression such as `use_docker && db == "postgres"`.
pub fn eval_condition(expr: &str, vars: &Vars) -> Result<bool> {
    let e = parse_expr(expr)?;
    let mut unknown = BTreeSet::new();
    e.idents(&mut |n| {
        if !vars.contains_key(n) {
            unknown.insert(n.to_string());
        }
    });
    if !unknown.is_empty() {
        bail!("unknown variable(s) in condition {expr:?}: {}", unknown.into_iter().collect::<Vec<_>>().join(", "));
    }
    Ok(e.eval(vars))
}

/// Apply one filter.
pub fn apply_filter(filter: &str, value: &str) -> Result<String> {
    Ok(match filter {
        "lower" => value.to_lowercase(),
        "upper" => value.to_uppercase(),
        "snake" => words(value).iter().map(|w| w.to_lowercase()).collect::<Vec<_>>().join("_"),
        "kebab" => words(value).iter().map(|w| w.to_lowercase()).collect::<Vec<_>>().join("-"),
        "pascal" => words(value).iter().map(|w| capitalize(w)).collect(),
        "camel" => {
            let mut out = String::new();
            for (i, w) in words(value).iter().enumerate() {
                if i == 0 {
                    out.push_str(&w.to_lowercase());
                } else {
                    out.push_str(&capitalize(w));
                }
            }
            out
        }
        "path" => value.replace('.', "/"),
        other => bail!("unknown filter {other:?} (expected one of: {})", FILTERS.join(", ")),
    })
}

fn capitalize(w: &str) -> String {
    let lower = w.to_lowercase();
    let mut c = lower.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Split into words at non-alphanumerics and camel-case boundaries (`HTTPServer2go` →
/// `HTTP`, `Server2go`).
fn words(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if c.is_uppercase() && !cur.is_empty() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase() || prev.is_ascii_digit() || (prev.is_uppercase() && next_lower) {
                out.push(std::mem::take(&mut cur));
            }
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Tokenizing

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// What a tag at the start of `rest` (just after the open delimiter) is, if it is a directive.
enum Directive {
    Comment,
    If,
    Else,
    EndIf,
}

fn directive(rest: &str, close: &str) -> Option<Directive> {
    if rest.starts_with("!--") {
        Some(Directive::Comment)
    } else if rest.starts_with("#if") && rest[3..].starts_with(|c: char| c.is_whitespace()) {
        Some(Directive::If)
    } else if rest.starts_with("else") && (rest[4..].starts_with(char::is_whitespace) || rest[4..].starts_with(close)) {
        Some(Directive::Else)
    } else if rest.starts_with("/if") {
        Some(Directive::EndIf)
    } else {
        None
    }
}

/// Remove lines that contain only a block tag or a comment (and whitespace), keeping the tag.
fn strip_standalone(src: &str, d: &Delimiters) -> String {
    let mut out = String::with_capacity(src.len());
    let mut lines = src.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(d.open.as_str()) else {
            out.push_str(line);
            continue;
        };
        match directive(rest, &d.close) {
            Some(Directive::Comment) => {
                let end = format!("--{}", d.close);
                if let Some(pos) = rest.find(&end) {
                    if rest[pos + end.len()..].trim().is_empty() {
                        continue; // whole-line comment
                    }
                    out.push_str(line);
                } else {
                    // Multi-line comment: drop it whole if it ends a line.
                    let mut buf = vec![line];
                    let mut closed_alone = false;
                    for l in lines.by_ref() {
                        buf.push(l);
                        if let Some(pos) = l.find(&end) {
                            closed_alone = l[pos + end.len()..].trim().is_empty();
                            break;
                        }
                    }
                    if !closed_alone {
                        buf.iter().for_each(|l| out.push_str(l));
                    }
                }
            }
            Some(_) => {
                // A single tag filling the whole line.
                let close_count = trimmed.matches(d.close.as_str()).count();
                if trimmed.ends_with(d.close.as_str()) && close_count == 1 {
                    out.push_str(trimmed);
                } else {
                    out.push_str(line);
                }
            }
            None => out.push_str(line),
        }
    }
    out
}

fn tokenize(src: &str, d: &Delimiters) -> Result<Vec<Tok>> {
    let mut toks = Vec::new();
    let mut text = String::new();
    let escaped_open = format!("\\{}", d.open);
    let mut i = 0;
    while i < src.len() {
        let rest = &src[i..];
        if rest.starts_with(&escaped_open) {
            text.push_str(&d.open);
            i += escaped_open.len();
            continue;
        }
        if !rest.starts_with(&d.open) {
            let c = rest.chars().next().unwrap();
            text.push(c);
            i += c.len_utf8();
            continue;
        }
        let inner = &rest[d.open.len()..];
        let line = src[..i].matches('\n').count() + 1;
        let tag = match directive(inner, &d.close) {
            Some(Directive::Comment) => {
                let end = format!("--{}", d.close);
                let Some(pos) = inner.find(&end) else { bail!("line {line}: unterminated comment") };
                i += d.open.len() + pos + end.len();
                continue;
            }
            Some(kind) => {
                let Some(pos) = inner.find(&d.close) else { bail!("line {line}: unterminated tag") };
                let body = inner[..pos].trim();
                i += d.open.len() + pos + d.close.len();
                match kind {
                    Directive::If => Tok::If(body[3..].trim().to_string()),
                    Directive::Else => {
                        let after = body[4..].trim();
                        if after.is_empty() {
                            Tok::Else
                        } else if let Some(cond) =
                            after.strip_prefix("if").filter(|c| c.starts_with(char::is_whitespace))
                        {
                            Tok::ElseIf(cond.trim().to_string())
                        } else {
                            bail!("line {line}: malformed else tag {body:?}")
                        }
                    }
                    _ => {
                        if body != "/if" {
                            bail!("line {line}: malformed tag {body:?}");
                        }
                        Tok::EndIf
                    }
                }
            }
            None => match tight_var(inner, &d.close) {
                Some((name, filters, len)) => {
                    i += d.open.len() + len;
                    Tok::Var { name, filters }
                }
                None => {
                    text.push_str(&d.open);
                    i += d.open.len();
                    continue;
                }
            },
        };
        if !text.is_empty() {
            toks.push(Tok::Text(std::mem::take(&mut text)));
        }
        toks.push(tag);
    }
    if !text.is_empty() {
        toks.push(Tok::Text(text));
    }
    Ok(toks)
}

/// Match `ident(|ident)*` + close at the start of `s`; returns the byte length including close.
fn tight_var(s: &str, close: &str) -> Option<(String, Vec<String>, usize)> {
    let ident = |s: &str| -> Option<usize> {
        let mut chars = s.char_indices();
        let (_, c) = chars.next()?;
        if !is_ident_start(c) {
            return None;
        }
        Some(chars.find(|(_, c)| !is_ident(*c)).map(|(i, _)| i).unwrap_or(s.len()))
    };
    let mut pos = ident(s)?;
    let name = s[..pos].to_string();
    let mut filters = Vec::new();
    while s[pos..].starts_with('|') {
        let len = ident(&s[pos + 1..])?;
        filters.push(s[pos + 1..pos + 1 + len].to_string());
        pos += 1 + len;
    }
    s[pos..].starts_with(close).then(|| (name, filters, pos + close.len()))
}

// ---------------------------------------------------------------------------------------------
// Parsing and evaluation

/// Parse until EOF (top level) or the end of an if-branch. Returns the nodes and the token that
/// ended them (`ElseIf`, `Else` or `EndIf`) when nested.
fn parse(toks: &mut impl Iterator<Item = Tok>, nested: bool) -> Result<(Vec<Node>, Option<Tok>)> {
    let mut nodes = Vec::new();
    while let Some(t) = toks.next() {
        match t {
            Tok::Text(s) => nodes.push(Node::Text(s)),
            Tok::Var { name, filters } => nodes.push(Node::Var { name, filters }),
            Tok::If(cond) => {
                let mut branches = Vec::new();
                let mut otherwise = Vec::new();
                let mut cond = parse_expr(&cond)?;
                loop {
                    let (body, end) = parse(toks, true)?;
                    match end {
                        Some(Tok::ElseIf(next)) => {
                            branches.push((cond, body));
                            cond = parse_expr(&next)?;
                        }
                        Some(Tok::Else) => {
                            branches.push((cond, body));
                            let (body, end) = parse(toks, true)?;
                            if end != Some(Tok::EndIf) {
                                bail!("{{{{else}}}} must be followed by {{{{/if}}}}");
                            }
                            otherwise = body;
                            break;
                        }
                        Some(Tok::EndIf) => {
                            branches.push((cond, body));
                            break;
                        }
                        _ => bail!("{{{{#if}}}} without matching {{{{/if}}}}"),
                    }
                }
                nodes.push(Node::If { branches, otherwise });
            }
            end @ (Tok::ElseIf(_) | Tok::Else | Tok::EndIf) => {
                if nested {
                    return Ok((nodes, Some(end)));
                }
                bail!("{{{{else}}}} or {{{{/if}}}} without {{{{#if}}}}");
            }
        }
    }
    Ok((nodes, None))
}

fn check(nodes: &[Node], vars: &Vars, unknown: &mut BTreeSet<String>) -> Result<()> {
    for n in nodes {
        match n {
            Node::Text(_) => {}
            Node::Var { name, filters } => {
                if !vars.contains_key(name) {
                    unknown.insert(name.clone());
                }
                for f in filters {
                    if !FILTERS.contains(&f.as_str()) {
                        bail!("unknown filter {f:?} on {name:?} (expected one of: {})", FILTERS.join(", "));
                    }
                }
            }
            Node::If { branches, otherwise } => {
                for (cond, body) in branches {
                    cond.idents(&mut |id| {
                        if !vars.contains_key(id) {
                            unknown.insert(id.to_string());
                        }
                    });
                    check(body, vars, unknown)?;
                }
                check(otherwise, vars, unknown)?;
            }
        }
    }
    Ok(())
}

fn emit(nodes: &[Node], vars: &Vars, out: &mut String) -> Result<()> {
    for n in nodes {
        match n {
            Node::Text(s) => out.push_str(s),
            Node::Var { name, filters } => {
                let mut v = vars.get(name).cloned().unwrap_or_default();
                for f in filters {
                    v = apply_filter(f, &v)?;
                }
                out.push_str(&v);
            }
            Node::If { branches, otherwise } => match branches.iter().find(|(c, _)| c.eval(vars)) {
                Some((_, body)) => emit(body, vars, out)?,
                None => emit(otherwise, vars, out)?,
            },
        }
    }
    Ok(())
}

#[derive(Debug)]
enum Expr {
    Var(String),
    Not(Box<Expr>),
    Eq(String, String, bool),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

pub(crate) fn truthy(v: &str) -> bool {
    !v.is_empty() && v != "false"
}

impl Expr {
    fn eval(&self, vars: &Vars) -> bool {
        match self {
            Expr::Var(n) => vars.get(n).is_some_and(|v| truthy(v)),
            Expr::Not(e) => !e.eval(vars),
            Expr::Eq(n, lit, eq) => (vars.get(n).map(String::as_str).unwrap_or("") == lit) == *eq,
            Expr::And(a, b) => a.eval(vars) && b.eval(vars),
            Expr::Or(a, b) => a.eval(vars) || b.eval(vars),
        }
    }

    fn idents(&self, f: &mut impl FnMut(&str)) {
        match self {
            Expr::Var(n) | Expr::Eq(n, _, _) => f(n),
            Expr::Not(e) => e.idents(f),
            Expr::And(a, b) | Expr::Or(a, b) => {
                a.idents(f);
                b.idents(f);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum ETok {
    Ident(String),
    Str(String),
    Not,
    EqEq,
    NotEq,
    And,
    Or,
    LParen,
    RParen,
}

fn lex_expr(s: &str) -> Result<Vec<ETok>> {
    let mut out = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let two: String = chars[i..chars.len().min(i + 2)].iter().collect();
        match c {
            c if c.is_whitespace() => i += 1,
            '(' => {
                out.push(ETok::LParen);
                i += 1
            }
            ')' => {
                out.push(ETok::RParen);
                i += 1
            }
            _ if two == "==" => {
                out.push(ETok::EqEq);
                i += 2
            }
            _ if two == "!=" => {
                out.push(ETok::NotEq);
                i += 2
            }
            _ if two == "&&" => {
                out.push(ETok::And);
                i += 2
            }
            _ if two == "||" => {
                out.push(ETok::Or);
                i += 2
            }
            '!' => {
                out.push(ETok::Not);
                i += 1
            }
            '"' | '\'' => {
                let end = chars[i + 1..]
                    .iter()
                    .position(|&q| q == c)
                    .ok_or_else(|| anyhow!("unterminated string in condition {s:?}"))?;
                out.push(ETok::Str(chars[i + 1..i + 1 + end].iter().collect()));
                i += end + 2;
            }
            c if is_ident_start(c) => {
                let start = i;
                while i < chars.len() && is_ident(chars[i]) {
                    i += 1;
                }
                out.push(ETok::Ident(chars[start..i].iter().collect()));
            }
            c => bail!("unexpected {c:?} in condition {s:?}"),
        }
    }
    Ok(out)
}

/// Parse a condition expression.
fn parse_expr(s: &str) -> Result<Expr> {
    let toks = lex_expr(s)?;
    if toks.is_empty() {
        bail!("empty condition");
    }
    let mut p = ExprParser { toks, pos: 0, src: s };
    let e = p.or()?;
    if p.pos != p.toks.len() {
        bail!("unexpected {:?} in condition {s:?}", p.toks[p.pos]);
    }
    Ok(e)
}

struct ExprParser<'a> {
    toks: Vec<ETok>,
    pos: usize,
    src: &'a str,
}

impl ExprParser<'_> {
    fn peek(&self) -> Option<&ETok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<ETok> {
        let t = self.toks.get(self.pos).cloned();
        self.pos += 1;
        t
    }

    fn or(&mut self) -> Result<Expr> {
        let mut e = self.and()?;
        while self.peek() == Some(&ETok::Or) {
            self.pos += 1;
            e = Expr::Or(Box::new(e), Box::new(self.and()?));
        }
        Ok(e)
    }

    fn and(&mut self) -> Result<Expr> {
        let mut e = self.unary()?;
        while self.peek() == Some(&ETok::And) {
            self.pos += 1;
            e = Expr::And(Box::new(e), Box::new(self.unary()?));
        }
        Ok(e)
    }

    fn unary(&mut self) -> Result<Expr> {
        match self.next() {
            Some(ETok::Not) => Ok(Expr::Not(Box::new(self.unary()?))),
            Some(ETok::LParen) => {
                let e = self.or()?;
                if self.next() != Some(ETok::RParen) {
                    bail!("missing ')' in condition {:?}", self.src);
                }
                Ok(e)
            }
            Some(ETok::Ident(name)) => {
                let eq = match self.peek() {
                    Some(ETok::EqEq) => true,
                    Some(ETok::NotEq) => false,
                    _ => return Ok(Expr::Var(name)),
                };
                self.pos += 1;
                match self.next() {
                    Some(ETok::Str(lit)) => Ok(Expr::Eq(name, lit, eq)),
                    _ => bail!("expected a quoted string after comparison in condition {:?}", self.src),
                }
            }
            t => bail!("unexpected {t:?} in condition {:?}", self.src),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> Vars {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn r(src: &str, pairs: &[(&str, &str)]) -> String {
        render(src, &vars(pairs), &Delimiters::default()).unwrap()
    }

    #[test]
    fn substitutes_and_filters() {
        let v = [("name", "My cool-App"), ("pkg", "com.example.demo")];
        assert_eq!(r("{{name}}", &v), "My cool-App");
        assert_eq!(r("{{name|snake}}", &v), "my_cool_app");
        assert_eq!(r("{{name|kebab}}", &v), "my-cool-app");
        assert_eq!(r("{{name|camel}}", &v), "myCoolApp");
        assert_eq!(r("{{name|pascal}}", &v), "MyCoolApp");
        assert_eq!(r("{{name|upper}}", &v), "MY COOL-APP");
        assert_eq!(r("{{name|snake|upper}}", &v), "MY_COOL_APP");
        assert_eq!(r("{{name|lower}}", &v), "my cool-app");
        assert_eq!(r("src/{{pkg|path}}/A.java", &v), "src/com/example/demo/A.java");
    }

    #[test]
    fn word_splitting() {
        assert_eq!(apply_filter("snake", "HTTPServer").unwrap(), "http_server");
        assert_eq!(apply_filter("kebab", "myApp2Go").unwrap(), "my-app2-go");
        assert_eq!(apply_filter("pascal", "hello_world").unwrap(), "HelloWorld");
        assert_eq!(apply_filter("camel", "Hello World").unwrap(), "helloWorld");
        assert_eq!(apply_filter("snake", "v2").unwrap(), "v2");
    }

    #[test]
    fn foreign_braces_survive() {
        let v = [("title", "x")];
        // Angular / Vue / Jinja interpolation with spaces, GitHub expressions, JSX objects.
        assert_eq!(r("<h1>{{ title }}</h1>", &v), "<h1>{{ title }}</h1>");
        assert_eq!(r("<p>{{ count() | number }}</p>", &[]), "<p>{{ count() | number }}</p>");
        assert_eq!(r("${{ github.ref }}", &[]), "${{ github.ref }}");
        assert_eq!(r("style={{color: 'red'}}", &[]), "style={{color: 'red'}}");
        assert_eq!(r("{{.Name}} {{}} {{ }}", &[]), "{{.Name}} {{}} {{ }}");
        assert_eq!(r("a {{ b", &[]), "a {{ b");
    }

    #[test]
    fn escape_produces_literal_braces() {
        assert_eq!(r("\\{{title}}", &[]), "{{title}}");
        assert_eq!(r("\\{{name}} is {{name}}", &[("name", "x")]), "{{name}} is x");
        assert_eq!(r("\\{{#if x}}", &[]), "{{#if x}}");
    }

    #[test]
    fn unknown_variable_is_an_error_listing_all() {
        let err = render("{{a}} {{b}} {{a}}", &vars(&[]), &Delimiters::default()).unwrap_err();
        assert_eq!(err.to_string(), "unknown variable(s): a, b");
        let err = render("{{#if zz}}x{{/if}}", &vars(&[]), &Delimiters::default()).unwrap_err();
        assert!(err.to_string().contains("zz"));
        let err = render("{{a|shout}}", &vars(&[("a", "1")]), &Delimiters::default()).unwrap_err();
        assert!(err.to_string().contains("unknown filter"));
    }

    #[test]
    fn if_else_blocks_line_oriented() {
        let src = "a\n{{#if docker}}\nDocker\n{{else}}\nNo docker\n{{/if}}\nb\n";
        assert_eq!(r(src, &[("docker", "true")]), "a\nDocker\nb\n");
        assert_eq!(r(src, &[("docker", "false")]), "a\nNo docker\nb\n");
        // Indented tag lines vanish too.
        let src = "x:\n    {{#if docker}}\n    image: y\n    {{/if}}\nz\n";
        assert_eq!(r(src, &[("docker", "")]), "x:\nz\n");
    }

    #[test]
    fn if_comparisons_and_else_if() {
        let src = "{{#if db == \"postgres\"}}pg{{else if db == 'mysql'}}my{{else}}none{{/if}}";
        assert_eq!(r(src, &[("db", "postgres")]), "pg");
        assert_eq!(r(src, &[("db", "mysql")]), "my");
        assert_eq!(r(src, &[("db", "sqlite")]), "none");
        let src = "{{#if !a && (b || c != \"x\")}}yes{{/if}}";
        assert_eq!(r(src, &[("a", "false"), ("b", "false"), ("c", "y")]), "yes");
        assert_eq!(r(src, &[("a", "true"), ("b", "true"), ("c", "y")]), "");
    }

    #[test]
    fn nested_ifs() {
        let src = "{{#if a}}\nA\n{{#if b}}\nB\n{{/if}}\n{{/if}}\nend\n";
        assert_eq!(r(src, &[("a", "true"), ("b", "true")]), "A\nB\nend\n");
        assert_eq!(r(src, &[("a", "true"), ("b", "false")]), "A\nend\n");
        assert_eq!(r(src, &[("a", "false"), ("b", "true")]), "end\n");
    }

    #[test]
    fn comments() {
        assert_eq!(r("a{{!-- note --}}b", &[]), "ab");
        assert_eq!(r("a\n{{!-- whole line --}}\nb\n", &[]), "a\nb\n");
        assert_eq!(r("a\n{{!-- multi\nline {{x}} --}}\nb\n", &[]), "a\nb\n");
    }

    #[test]
    fn unbalanced_blocks_error() {
        let d = Delimiters::default();
        assert!(render("{{#if a}}x", &vars(&[("a", "1")]), &d).is_err());
        assert!(render("x{{/if}}", &vars(&[]), &d).is_err());
        assert!(render("{{!-- open", &vars(&[]), &d).is_err());
    }

    #[test]
    fn alternative_delimiters() {
        let d = Delimiters { open: "[[".into(), close: "]]".into() };
        let v = vars(&[("name", "demo"), ("on", "true")]);
        let src = "{{name}} [[name|upper]]\n[[#if on]]\nyes\n[[/if]]\n\\[[x]]";
        assert_eq!(render(src, &v, &d).unwrap(), "{{name}} DEMO\nyes\n[[x]]");
    }

    #[test]
    fn conditions() {
        let v = vars(&[("a", "true"), ("db", "pg")]);
        assert!(eval_condition("a", &v).unwrap());
        assert!(!eval_condition("!a", &v).unwrap());
        assert!(eval_condition("db == \"pg\" && a", &v).unwrap());
        assert!(eval_condition("missing", &v).is_err());
        assert!(eval_condition("a ==", &v).is_err());
    }
}
