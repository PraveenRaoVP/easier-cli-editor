//! Dialect-aware SQL lexing: statement splitting and read-only/mutating
//! classification. The lexer only needs to know where strings, quoted
//! identifiers and comments start and end; it is not a parser.

use crate::DbKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokKind {
    Word,
    /// String literal (including Postgres dollar-quoted bodies).
    Str,
    /// Quoted identifier: `"x"`, `` `x` ``, `[x]`.
    Ident,
    Comment,
    Punct(char),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Tok {
    pub kind: TokKind,
    pub start: usize,
    pub end: usize,
}

pub(crate) struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pub pos: usize,
    dialect: DbKind,
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str, dialect: DbKind) -> Self {
        Lexer { src, bytes: src.as_bytes(), pos: 0, dialect }
    }

    fn peek(&self, off: usize) -> Option<u8> {
        self.bytes.get(self.pos + off).copied()
    }

    pub fn skip_ws(&mut self) {
        while let Some(b) = self.peek(0) {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    pub fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_line(&mut self) {
        while let Some(b) = self.peek(0) {
            if b == b'\n' {
                break;
            }
            self.pos += 1;
        }
    }

    /// Skip a quoted run that ends at `close`. Doubling `close` escapes it;
    /// `backslash` additionally enables `\x` escapes.
    fn quoted(&mut self, close: u8, backslash: bool) {
        self.pos += 1;
        while let Some(b) = self.peek(0) {
            if backslash && b == b'\\' {
                self.pos += 2;
                continue;
            }
            self.pos += 1;
            if b == close {
                if self.peek(0) == Some(close) {
                    self.pos += 1;
                } else {
                    return;
                }
            }
        }
        self.pos = self.pos.min(self.bytes.len());
    }

    /// Postgres `$tag$` opener at the current position, if any.
    fn dollar_tag(&self) -> Option<usize> {
        if self.pos > 0 && is_ident_byte(self.bytes[self.pos - 1]) {
            return None;
        }
        let mut i = self.pos + 1;
        if let Some(&b) = self.bytes.get(i)
            && (b.is_ascii_digit())
        {
            return None;
        }
        while let Some(&b) = self.bytes.get(i) {
            if b == b'$' {
                return Some(i + 1 - self.pos);
            }
            if !is_ident_byte(b) {
                return None;
            }
            i += 1;
        }
        None
    }

    pub fn next_tok(&mut self) -> Option<Tok> {
        self.skip_ws();
        let start = self.pos;
        let b = self.peek(0)?;
        let mysql = self.dialect == DbKind::MySql;
        let kind = match b {
            b'-' if self.peek(1) == Some(b'-') => {
                self.skip_line();
                TokKind::Comment
            }
            b'#' if mysql => {
                self.skip_line();
                TokKind::Comment
            }
            b'/' if self.peek(1) == Some(b'*') => {
                let nest = self.dialect == DbKind::Postgres;
                let mut depth = 0usize;
                while self.pos < self.bytes.len() {
                    if self.peek(0) == Some(b'/') && self.peek(1) == Some(b'*') && (nest || depth == 0) {
                        depth += 1;
                        self.pos += 2;
                    } else if self.peek(0) == Some(b'*') && self.peek(1) == Some(b'/') {
                        depth -= 1;
                        self.pos += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        self.pos += 1;
                    }
                }
                TokKind::Comment
            }
            b'\'' => {
                let e_prefix = self.pos > 0
                    && matches!(self.bytes[self.pos - 1], b'e' | b'E')
                    && (self.pos < 2 || !is_ident_byte(self.bytes[self.pos - 2]));
                let backslash = mysql || (self.dialect == DbKind::Postgres && e_prefix);
                self.quoted(b'\'', backslash);
                TokKind::Str
            }
            b'"' => {
                if mysql {
                    self.quoted(b'"', true);
                    TokKind::Str
                } else {
                    self.quoted(b'"', false);
                    TokKind::Ident
                }
            }
            b'`' if self.dialect != DbKind::Postgres => {
                self.quoted(b'`', false);
                TokKind::Ident
            }
            b'[' if self.dialect == DbKind::Sqlite => {
                while let Some(c) = self.peek(0) {
                    self.pos += 1;
                    if c == b']' {
                        break;
                    }
                }
                TokKind::Ident
            }
            b'$' if self.dialect == DbKind::Postgres && self.dollar_tag().is_some() => {
                let n = self.dollar_tag().unwrap_or(1);
                let tag = &self.src[self.pos..self.pos + n];
                self.pos += n;
                match self.src[self.pos..].find(tag) {
                    Some(i) => self.pos += i + n,
                    None => self.pos = self.bytes.len(),
                }
                TokKind::Str
            }
            b if is_ident_byte(b) || b == b'$' => {
                while let Some(c) = self.peek(0) {
                    if is_ident_byte(c) || c == b'$' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                TokKind::Word
            }
            _ => {
                let c = self.src[self.pos..].chars().next()?;
                self.pos += c.len_utf8();
                TokKind::Punct(c)
            }
        };
        Some(Tok { kind, start, end: self.pos })
    }
}

/// One statement of a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    /// The statement text without its terminating delimiter.
    pub text: String,
    /// Byte range of `text` within the script.
    pub range: std::ops::Range<usize>,
    /// 0-based line of the statement's first character.
    pub line: usize,
}

/// Split a script into statements. Respects quotes, comments, Postgres
/// dollar quoting, `BEGIN … END` bodies of `CREATE TRIGGER/PROCEDURE`
/// statements and the MySQL client `DELIMITER` directive. Statements that
/// contain only comments are dropped. MongoDB scripts are returned whole.
pub fn split_statements(script: &str, dialect: DbKind) -> Vec<Statement> {
    let mut out = Vec::new();
    let push = |out: &mut Vec<Statement>, s: usize, e: usize, has_code: bool| {
        if has_code && e > s {
            out.push(Statement {
                text: script[s..e].to_string(),
                range: s..e,
                line: script[..s].matches('\n').count(),
            });
        }
    };
    if dialect == DbKind::Mongo {
        let t = script.trim();
        let t = t.strip_suffix(';').unwrap_or(t).trim_end();
        if !t.is_empty() {
            let s = script.find(t).unwrap_or(0);
            push(&mut out, s, s + t.len(), true);
        }
        return out;
    }
    let mut lx = Lexer::new(script, dialect);
    let mut delimiter = ";".to_string();
    let mut start: Option<usize> = None;
    let mut end = 0;
    let mut has_code = false;
    let mut first_word: Option<String> = None;
    let mut depth: i32 = 0; // BEGIN/CASE … END nesting inside CREATE statements
    let mut parens: i32 = 0;
    let mut pending_end = false;
    loop {
        lx.skip_ws();
        if dialect == DbKind::MySql && start.is_none() {
            let rest = lx.rest();
            if rest.len() > 10 && rest[..10].eq_ignore_ascii_case("delimiter ") {
                let line = rest.lines().next().unwrap_or("");
                let d = line[10..].trim();
                if !d.is_empty() {
                    delimiter = d.to_string();
                }
                lx.pos += line.len();
                continue;
            }
        }
        if delimiter != ";" && lx.rest().starts_with(delimiter.as_str()) {
            if let Some(s) = start.take() {
                push(&mut out, s, end, has_code);
            }
            lx.pos += delimiter.len();
            (has_code, first_word, depth, parens, pending_end) = (false, None, 0, 0, false);
            continue;
        }
        let Some(tok) = lx.next_tok() else { break };
        let in_create = first_word.as_deref() == Some("CREATE");
        if pending_end {
            pending_end = false;
            let closes_uncounted = tok.kind == TokKind::Word
                && matches!(
                    script[tok.start..tok.end].to_ascii_uppercase().as_str(),
                    "IF" | "LOOP" | "WHILE" | "REPEAT" | "FOR"
                );
            if !closes_uncounted {
                depth = (depth - 1).max(0);
            }
        }
        if tok.kind == TokKind::Punct(';') && delimiter == ";" && depth == 0 && parens == 0 {
            if let Some(s) = start.take() {
                push(&mut out, s, end, has_code);
            }
            (has_code, first_word, depth, parens) = (false, None, 0, 0);
            continue;
        }
        if start.is_none() {
            start = Some(tok.start);
        }
        end = tok.end;
        if tok.kind != TokKind::Comment {
            has_code = true;
        }
        match tok.kind {
            TokKind::Word => {
                let w = script[tok.start..tok.end].to_ascii_uppercase();
                if first_word.is_none() {
                    first_word = Some(w);
                } else if in_create {
                    match w.as_str() {
                        "BEGIN" | "CASE" => depth += 1,
                        "END" => pending_end = true,
                        _ => {}
                    }
                }
            }
            TokKind::Punct('(') if in_create => parens += 1,
            TokKind::Punct(')') if in_create => parens = (parens - 1).max(0),
            _ => {}
        }
    }
    if let Some(s) = start {
        push(&mut out, s, end, has_code);
    }
    out
}

/// The statement that contains (or ends just before) byte offset `offset`.
pub fn statement_at(script: &str, offset: usize, dialect: DbKind) -> Option<Statement> {
    let stmts = split_statements(script, dialect);
    let mut best = None;
    for s in stmts {
        if s.range.start <= offset {
            best = Some(s);
        } else {
            return best.or(Some(s));
        }
    }
    best
}

/// The first `n` words of a statement in upper case, skipping comments.
pub(crate) fn leading_words(sql: &str, dialect: DbKind, n: usize) -> Vec<String> {
    let mut lx = Lexer::new(sql, dialect);
    let mut out = Vec::new();
    while out.len() < n {
        match lx.next_tok() {
            Some(t) if t.kind == TokKind::Word => out.push(sql[t.start..t.end].to_ascii_uppercase()),
            Some(t) if t.kind == TokKind::Comment => {}
            _ => break,
        }
    }
    out
}

/// Broad category of a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementClass {
    /// SELECT, SHOW, EXPLAIN, DESCRIBE, read-only PRAGMA, Mongo find/aggregate…
    Read,
    /// INSERT, UPDATE, DELETE, MERGE, REPLACE, COPY … FROM, CALL…
    Write,
    /// CREATE, ALTER, DROP, TRUNCATE, GRANT, VACUUM…
    Schema,
    /// BEGIN, COMMIT, ROLLBACK, SAVEPOINT…
    Transaction,
    /// SET, USE, LISTEN, PREPARE…
    Session,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub class: StatementClass,
    /// The leading keyword in upper case (`SELECT`, `DELETE`, …; the method name for Mongo).
    pub verb: String,
    /// UPDATE/DELETE without a WHERE clause (Mongo: updateMany/deleteMany with an empty filter).
    pub missing_where: bool,
    /// Irreversible or table-wide: DROP, TRUNCATE, ALTER … DROP, unfiltered UPDATE/DELETE.
    pub destructive: bool,
}

impl Classification {
    pub fn is_read_only(&self) -> bool {
        self.class == StatementClass::Read
    }

    /// A message the UI can show when asking for confirmation.
    pub fn warning(&self) -> Option<String> {
        if self.missing_where {
            Some(format!("{} without WHERE affects every row", self.verb))
        } else if self.destructive {
            Some(format!("{} cannot be undone", self.verb))
        } else {
            None
        }
    }
}

/// Classify one statement (use [`split_statements`] first for scripts).
pub fn classify(sql: &str, dialect: DbKind) -> Classification {
    if dialect == DbKind::Mongo {
        return classify_mongo(sql);
    }
    let mut lx = Lexer::new(sql, dialect);
    // (UPPERCASE word, paren depth); punctuation that matters is kept as one-char words.
    let mut words: Vec<(String, i32)> = Vec::new();
    let mut depth = 0;
    while let Some(t) = lx.next_tok() {
        match t.kind {
            TokKind::Word => words.push((sql[t.start..t.end].to_ascii_uppercase(), depth)),
            TokKind::Punct('(') => depth += 1,
            TokKind::Punct(')') => depth -= 1,
            TokKind::Punct('=') => words.push(("=".into(), depth)),
            _ => {}
        }
    }
    classify_words(&words)
}

fn classify_words(words: &[(String, i32)]) -> Classification {
    use StatementClass::*;
    let verb = words.first().map(|w| w.0.clone()).unwrap_or_default();
    let mk =
        |class, verb: &str| Classification { class, verb: verb.to_string(), missing_where: false, destructive: false };
    let top = |w: &str| words.iter().any(|(x, d)| x == w && *d == 0);
    match verb.as_str() {
        "" => mk(Unknown, ""),
        "SELECT" => {
            if top("INTO") {
                mk(Write, "SELECT")
            } else {
                mk(Read, "SELECT")
            }
        }
        "WITH" => {
            let main = words
                .iter()
                .position(|(w, d)| {
                    *d == 0 && matches!(w.as_str(), "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "VALUES")
                })
                .map(|i| classify_words(&words[i..]));
            let nested_dml = words.iter().enumerate().any(|(i, (w, d))| {
                *d > 0
                    && match w.as_str() {
                        "INSERT" | "DELETE" | "MERGE" => true,
                        "UPDATE" => {
                            !matches!(words.get(i.wrapping_sub(1)).map(|p| p.0.as_str()), Some("FOR" | "ON" | "KEY"))
                        }
                        _ => false,
                    }
            });
            match main {
                Some(mut c) => {
                    if nested_dml && c.class == Read {
                        c.class = Write;
                    }
                    c
                }
                None => mk(Unknown, "WITH"),
            }
        }
        "EXPLAIN" | "DESCRIBE" | "DESC" => {
            let analyze = words.get(1).is_some_and(|w| w.0 == "ANALYZE" || w.0 == "ANALYSE")
                || words.iter().any(|(w, d)| *d == 1 && (w == "ANALYZE" || w == "ANALYSE"));
            if analyze
                && let Some(i) = words.iter().position(|(w, d)| {
                    *d == 0 && matches!(w.as_str(), "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "WITH")
                })
            {
                let mut c = classify_words(&words[i..]);
                c.verb = format!("EXPLAIN ANALYZE {}", c.verb);
                return c;
            }
            mk(Read, &verb)
        }
        "SHOW" | "VALUES" | "TABLE" | "HELP" => mk(Read, &verb),
        "PRAGMA" => {
            if top("=") {
                mk(Session, "PRAGMA")
            } else {
                mk(Read, "PRAGMA")
            }
        }
        "UPDATE" | "DELETE" => {
            let missing = !top("WHERE");
            Classification { class: Write, verb, missing_where: missing, destructive: missing }
        }
        "INSERT" | "MERGE" | "REPLACE" | "UPSERT" | "LOAD" | "CALL" | "EXEC" | "EXECUTE" | "DO" => mk(Write, &verb),
        "COPY" => {
            if top("FROM") {
                mk(Write, "COPY")
            } else {
                mk(Read, "COPY")
            }
        }
        "DROP" | "TRUNCATE" => Classification { class: Schema, verb, missing_where: false, destructive: true },
        "ALTER" => Classification { class: Schema, verb, missing_where: false, destructive: top("DROP") },
        "CREATE" | "RENAME" | "GRANT" | "REVOKE" | "COMMENT" | "REINDEX" | "VACUUM" | "ANALYZE" | "ANALYSE"
        | "CLUSTER" | "REFRESH" | "ATTACH" | "DETACH" | "OPTIMIZE" | "SECURITY" | "IMPORT" => mk(Schema, &verb),
        "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "END" | "ABORT" | "SAVEPOINT" | "RELEASE" | "XA" => {
            mk(Transaction, &verb)
        }
        "SET" | "RESET" | "USE" | "LISTEN" | "UNLISTEN" | "NOTIFY" | "DISCARD" | "LOCK" | "UNLOCK" | "PREPARE"
        | "DEALLOCATE" | "DECLARE" | "FETCH" | "CLOSE" | "MOVE" | "CHECKPOINT" | "FLUSH" | "KILL" => mk(Session, &verb),
        _ => mk(Unknown, &verb),
    }
}

const MONGO_WRITE: &[&str] = &[
    "insert",
    "insertOne",
    "insertMany",
    "update",
    "updateOne",
    "updateMany",
    "replaceOne",
    "deleteOne",
    "deleteMany",
    "remove",
    "bulkWrite",
    "findOneAndUpdate",
    "findOneAndReplace",
    "findOneAndDelete",
    "findAndModify",
    "save",
];
const MONGO_SCHEMA: &[&str] = &[
    "drop",
    "dropDatabase",
    "dropIndex",
    "dropIndexes",
    "createIndex",
    "createIndexes",
    "createCollection",
    "createView",
    "renameCollection",
];

/// Method names called in a mongosh snippet, in order (`db.a.find().limit(1)` → find, limit).
pub(crate) fn mongo_methods(js: &str) -> Vec<(String, usize)> {
    let b = js.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'"' | b'\'' | b'`') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'.' => {
                let s = i + 1;
                let mut e = s;
                while e < b.len() && (b[e].is_ascii_alphanumeric() || b[e] == b'_' || b[e] == b'$') {
                    e += 1;
                }
                let mut p = e;
                while p < b.len() && b[p].is_ascii_whitespace() {
                    p += 1;
                }
                if e > s && b.get(p) == Some(&b'(') {
                    out.push((js[s..e].to_string(), p + 1));
                }
                i = e.max(i + 1);
            }
            _ => i += 1,
        }
    }
    out
}

fn classify_mongo(js: &str) -> Classification {
    let methods = mongo_methods(js);
    let mut c = Classification {
        class: StatementClass::Read,
        verb: methods.first().map(|m| m.0.clone()).unwrap_or_default(),
        missing_where: false,
        destructive: false,
    };
    for (m, arg_start) in &methods {
        if MONGO_SCHEMA.contains(&m.as_str()) {
            c.class = StatementClass::Schema;
            c.verb = m.clone();
            c.destructive |= m.starts_with("drop");
        } else if MONGO_WRITE.contains(&m.as_str()) {
            if c.class != StatementClass::Schema {
                c.class = StatementClass::Write;
                c.verb = m.clone();
            }
            if matches!(m.as_str(), "deleteMany" | "updateMany" | "remove" | "update") {
                let args: String = js[*arg_start..].chars().filter(|c| !c.is_whitespace()).take(3).collect();
                if args.starts_with(')') || args.starts_with("{})") || args.starts_with("{},") {
                    c.missing_where = true;
                    c.destructive = true;
                    c.verb = m.clone();
                }
            }
        } else if m == "aggregate" && (js.contains("$out") || js.contains("$merge")) {
            c.class = StatementClass::Write;
            c.verb = m.clone();
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(s: &str, d: DbKind) -> Vec<String> {
        split_statements(s, d).into_iter().map(|s| s.text).collect()
    }

    #[test]
    fn splits_simple_and_drops_empty() {
        assert_eq!(texts("select 1; select 2;;  -- c\n", DbKind::Postgres), vec!["select 1", "select 2"]);
        assert_eq!(texts("select 1", DbKind::Sqlite), vec!["select 1"]);
        assert!(texts("  -- only a comment\n/* x */ ;", DbKind::Sqlite).is_empty());
    }

    #[test]
    fn respects_quotes_and_comments() {
        let s = "insert into t values ('a;b', \"c;d\"); -- x;y\nselect 2 /* ; */;";
        assert_eq!(
            texts(s, DbKind::Postgres),
            vec!["insert into t values ('a;b', \"c;d\")", "-- x;y\nselect 2 /* ; */"]
        );
        // '' escapes and E'' backslash escapes
        assert_eq!(texts("select 'it''s;'; select E'\\';'; select 3", DbKind::Postgres).len(), 3);
        // MySQL backslash escapes in strings, # comments and backticks
        assert_eq!(
            texts("select 'a\\';b'; # c;\nselect `x;y`", DbKind::MySql),
            vec!["select 'a\\';b'", "# c;\nselect `x;y`"]
        );
        // nested comments in Postgres
        assert_eq!(texts("select /* a /* ; */ ; */ 1; select 2", DbKind::Postgres).len(), 2);
        // SQLite [brackets]
        assert_eq!(texts("select [a;b] from t; select 1", DbKind::Sqlite).len(), 2);
    }

    #[test]
    fn dollar_quoting() {
        let s = "create function f() returns int as $$ begin; return 1; end $$ language plpgsql;\nselect $1, $tag$ ; $$ ; $tag$;";
        let t = texts(s, DbKind::Postgres);
        assert_eq!(t.len(), 2, "{t:?}");
        assert!(t[0].ends_with("language plpgsql"));
        assert_eq!(t[1], "select $1, $tag$ ; $$ ; $tag$");
    }

    #[test]
    fn trigger_bodies() {
        let s = "CREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE c SET n = CASE WHEN 1 THEN 2 END; INSERT INTO l VALUES (1); END; SELECT 1;";
        let t = texts(s, DbKind::Sqlite);
        assert_eq!(t.len(), 2, "{t:?}");
        assert!(t[0].ends_with("END"));
        let p = "CREATE PROCEDURE p() BEGIN IF 1 THEN SELECT 1; END IF; SELECT 2; END; CALL p()";
        assert_eq!(texts(p, DbKind::MySql).len(), 2);
    }

    #[test]
    fn mysql_delimiter() {
        let s = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END//\nDELIMITER ;\nCALL p();";
        let t = texts(s, DbKind::MySql);
        assert_eq!(t, vec!["CREATE PROCEDURE p() BEGIN SELECT 1; END", "CALL p()"]);
    }

    #[test]
    fn ranges_and_lines() {
        let s = "select 1;\n\nselect 2;";
        let st = split_statements(s, DbKind::Sqlite);
        assert_eq!(st[1].range, 11..19);
        assert_eq!(st[1].line, 2);
        assert_eq!(statement_at(s, 12, DbKind::Sqlite).unwrap().text, "select 2");
        assert_eq!(statement_at(s, 9, DbKind::Sqlite).unwrap().text, "select 1");
    }

    fn cls(s: &str) -> Classification {
        classify(s, DbKind::Postgres)
    }

    #[test]
    fn classification() {
        use StatementClass::*;
        assert_eq!(cls("SELECT * FROM t").class, Read);
        assert_eq!(cls("  -- hi\n select 1").class, Read);
        assert_eq!(cls("show tables").class, Read);
        assert_eq!(cls("explain select 1").class, Read);
        assert_eq!(cls("with a as (select 1) select * from a").class, Read);
        assert_eq!(cls("with a as (delete from t returning *) select * from a").class, Write);
        assert_eq!(cls("with a as (select 1 for update) select * from a").class, Read);
        assert_eq!(cls("with a as (select 1) delete from t where id in (select * from a)").class, Write);
        assert_eq!(cls("select * into t2 from t").class, Write);
        assert_eq!(cls("insert into t values (1)").class, Write);
        assert_eq!(cls("explain analyze delete from t").class, Write);
        assert_eq!(cls("explain (analyze, buffers) select 1").class, Read);
        assert_eq!(cls("drop table t").class, Schema);
        assert!(cls("drop table t").destructive);
        assert!(cls("truncate t").destructive);
        assert!(cls("alter table t drop column c").destructive);
        assert!(!cls("alter table t add column c int").destructive);
        assert_eq!(cls("begin").class, Transaction);
        assert_eq!(cls("set search_path = x").class, Session);
        assert_eq!(classify("PRAGMA table_info(t)", DbKind::Sqlite).class, Read);
        assert_eq!(classify("PRAGMA foreign_keys = ON", DbKind::Sqlite).class, Session);
        assert_eq!(cls("copy t to stdout").class, Read);
        assert_eq!(cls("copy t from stdin").class, Write);
        assert!(cls("select 1").is_read_only());
    }

    #[test]
    fn missing_where() {
        assert!(cls("DELETE FROM t").missing_where);
        assert!(cls("update t set a = 1").missing_where);
        assert!(cls("update t set a = 1").warning().unwrap().contains("without WHERE"));
        assert!(!cls("delete from t where id = 1").missing_where);
        // WHERE inside a subquery does not count
        assert!(cls("update t set a = (select 1 from u where u.x = 1)").missing_where);
        assert!(!cls("update t set a = 'where'  where id = 2").missing_where);
        assert!(cls("with x as (select 1) delete from t").missing_where);
    }

    #[test]
    fn mongo_classification() {
        use StatementClass::*;
        let m = |s| classify(s, DbKind::Mongo);
        assert_eq!(m("db.users.find({a: 1}).limit(5)").class, Read);
        assert_eq!(m("db.users.aggregate([{$match: {}}])").class, Read);
        assert_eq!(m("db.users.aggregate([{$out: 'x'}])").class, Write);
        assert_eq!(m("db.users.insertOne({a: '.drop()'})").class, Write);
        assert_eq!(m("db.users.drop()").class, Schema);
        assert!(m("db.users.drop()").destructive);
        assert!(m("db.users.deleteMany({})").missing_where);
        assert!(m("db.users.updateMany( { }, {$set: {a: 1}})").missing_where);
        assert!(!m("db.users.deleteMany({a: 1})").missing_where);
        assert_eq!(m("db.getCollection('a').find()").verb, "getCollection");
    }
}
