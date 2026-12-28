//! Where SQLite reads a text in another way than the parser of the engine does.
//!
//! The parser takes brackets behind a value for the number of an element in an array, and `[]` behind a type for an array of it. For
//! SQLite both are a name in quotes: `SELECT sum(x) [total]`, `a INT[]`. The parser knows no `NOT NULL` right behind a foreign key,
//! `DEFERRABLE` only there, no column called `without` behind another one, none called `generated` with the type `always`, and no
//! keyword as the name of a transaction, as in `BEGIN TRANSACTION IMMEDIATE`. So it gets a text of the same length without all this,
//! and what it said comes into the statement afterwards: see [`read`].
//!
//! It also takes much that SQLite does not know. SQLite cannot open a file any more that has a definition with something of that in
//! it, so this is an error: see [`check`]. The engine knows the order of every language, too, by names such as `COLLATE de`, `ja` or
//! `key`. For SQLite they are nothing, or the collation of the program that has made the file: see [`other_collations`].

use super::limited;
use crate::file::definition::{Collation, Meaning, Table};
use crate::sql::{self, Change, Token, Tokens};
use std::ops::Range;
use turso_core::ast::{
    AlterTable, AlterTableBody, Cmd, ColumnConstraint, ColumnDefinition, CreateTableBody,
    DeferSubclause, InitDeferredPred, Name, NamedColumnConstraint, NamedTableConstraint,
    NullsOrder, ResolveType, SortedColumn, Stmt, TableConstraint, TransactionType, TriggerCmd,
};
use turso_core::{Dialect, LimboError, Result};
use turso_sqlite::SqliteDialect;

/// The first statement of a text, and where it ends.
pub(super) fn read(sql: &str) -> Result<(Option<Cmd>, usize)> {
    let Some((mut text, end)) = limited::rewritten(sql) else {
        return read_one(sql);
    };
    let length = text.len();
    text.push_str(sql.get(end..).unwrap_or_default());
    let (command, used) = read_one(&text)?;
    Ok((command, used.saturating_sub(length) + end))
}

fn read_one(sql: &str) -> Result<(Option<Cmd>, usize)> {
    let mut changes = names_in_brackets(sql);
    changes.extend(name_of_transaction(sql));
    let defined = if word(sql, 0).is_some_and(|first| one_of(first, &["create", "alter"])) {
        Defined::of(sql)
    } else {
        None
    };
    if let Some(defined) = &defined {
        for extra in &defined.table.extras {
            let byte = if matches!(extra.meaning, Meaning::Name(_)) {
                b'x'
            } else {
                b' '
            };
            changes.extend(extra.place.clone().map(|at| (at + defined.shift, byte)));
        }
    }
    if changes.is_empty() {
        return SqliteDialect.parse(sql);
    }
    let mut text = sql.as_bytes().to_vec();
    for (at, byte) in changes {
        if let Some(old) = text.get_mut(at) {
            *old = byte;
        }
    }
    let Ok(text) = String::from_utf8(text) else {
        return SqliteDialect.parse(sql);
    };
    let (mut command, used) = SqliteDialect.parse(&text)?;
    if let (
        Some(
            Cmd::Stmt(statement)
            | Cmd::Explain(statement)
            | Cmd::ExplainQueryPlan {
                stmt: statement, ..
            },
        ),
        Some(defined),
    ) = (&mut command, defined)
    {
        defined.give_back(statement);
    }
    Ok((command, used))
}

#[derive(Default)]
struct Place {
    /// A value or a name has just ended. Then brackets can only be another name.
    ended: bool,
    number: bool,
    /// `OVER (` or `w AS (` stands before this place, and the parser takes no brackets for the name of a window.
    window: bool,
    before_window: bool,
}

/// The words of SQLite that are never names, without those that end a value themselves. Something begins behind them.
const NEVER_NAMES: [&str; 55] = [
    "add",
    "all",
    "alter",
    "and",
    "as",
    "autoincrement",
    "between",
    "case",
    "check",
    "collate",
    "commit",
    "constraint",
    "create",
    "default",
    "deferrable",
    "delete",
    "distinct",
    "drop",
    "else",
    "escape",
    "except",
    "exists",
    "foreign",
    "from",
    "having",
    "in",
    "index",
    "insert",
    "intersect",
    "into",
    "is",
    "join",
    "limit",
    "not",
    "nothing",
    "on",
    "or",
    "primary",
    "raise",
    "references",
    "returning",
    "select",
    "set",
    "table",
    "then",
    "to",
    "transaction",
    "union",
    "unique",
    "update",
    "using",
    "values",
    "when",
    "where",
    "cast",
];

/// The words that are operators behind a value, and names everywhere else.
const OPERATORS: [&str; 5] = ["by", "glob", "like", "match", "regexp"];

impl Place {
    fn after(&mut self, token: Token) {
        self.window = self.before_window && token == Token::Sign('(');
        self.before_window = one_of(token, &["as", "over"]);
        self.ended = match token {
            Token::Quoted(_) => true,
            // `5.` is a number, too.
            Token::Sign('.') => self.number,
            Token::Sign(sign) => matches!(sign, ')' | '?') || !sign.is_ascii(),
            Token::Word(_) => {
                // Behind a value these are operators; `ORDER BY`, `GROUP BY` and `PARTITION BY` end up here, too.
                let between = self.ended && one_of(token, &OPERATORS);
                !between && !one_of(token, &NEVER_NAMES)
            }
        };
        self.number =
            matches!(token, Token::Word(word) if word.starts_with(|c: char| c.is_ascii_digit()));
    }
}

pub(super) fn is(token: Token, word: &str) -> bool {
    matches!(token, Token::Word(w) if w.eq_ignore_ascii_case(word))
}

pub(super) fn one_of(token: Token, words: &[&str]) -> bool {
    words.iter().any(|word| is(token, word))
}

/// Other quotes for the names in brackets that the parser would take for something else: where, and which.
fn names_in_brackets(sql: &str) -> Vec<(usize, u8)> {
    let mut changes: Vec<(usize, u8)> = Vec::new();
    if !sql.contains('[') {
        return changes;
    }
    let mut place = Place::default();
    let mut tokens = Tokens::of(sql);
    while let Some(token) = tokens.next() {
        // The parser takes no brackets for the name of a function either.
        let called = || Tokens::of(tokens.rest()).next() == Some(Token::Sign('('));
        if let (true, Token::Quoted(name)) = (
            token.is_in_brackets() && (place.ended || place.window || called()),
            token,
        ) {
            let end = sql.len() - tokens.rest().len();
            let start = end - name.len();
            // Two quotes beside each other would be one in a name.
            let before = match changes.last() {
                Some((at, quote)) if at + 1 == start => Some(*quote),
                _ => start.checked_sub(1).map(|at| sql.as_bytes()[at]),
            };
            let behind = sql.as_bytes().get(end).copied();
            let fits = |quote: &u8| {
                !name.as_bytes().contains(quote) && before != Some(*quote) && behind != Some(*quote)
            };
            if let Some(quote) = [b'`', b'"'].into_iter().find(fits) {
                changes.extend([(start, quote), (end - 1, quote)]);
            }
        }
        place.after(token);
    }
    changes
}

/// Another name for a transaction, which says nothing to anybody. For SQLite `BEGIN TRANSACTION IMMEDIATE` is one that is `DEFERRED`
/// and has a name.
fn name_of_transaction(sql: &str) -> Vec<(usize, u8)> {
    let mut tokens = Tokens::of(sql);
    let mut next = || {
        tokens
            .next()
            .map(|token| (token, sql.len() - tokens.rest().len()))
    };
    let mut first = next();
    while first.is_some_and(|(word, _)| one_of(word, &EXPLAIN)) {
        first = next();
    }
    let Some((first, _)) =
        first.filter(|(first, _)| one_of(*first, &["begin", "commit", "end", "rollback"]))
    else {
        return Vec::new();
    };
    let mut word = next();
    if is(first, "begin")
        && word.is_some_and(|(word, _)| one_of(word, &["deferred", "exclusive", "immediate"]))
    {
        word = next();
    }
    match word
        .filter(|(word, _)| is(*word, "transaction"))
        .and_then(|_| next())
    {
        Some((Token::Word(name), end))
            if !name.starts_with(|c: char| c.is_ascii_digit() || c == '$') =>
        {
            let names = !one_of(Token::Word(name), &NEVER_NAMES)
                || one_of(Token::Word(name), &["cast", "raise"]);
            (end - name.len()..end)
                .filter(|_| names)
                .map(|at| (at, b'x'))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// The columns that a statement defines.
struct Defined {
    table: Table,
    /// The text of the table.
    sql: String,
    /// How much further back everything stands in the text of the statement.
    shift: usize,
}

impl Defined {
    /// `None`: it defines none, or not as SQLite wants it.
    fn of(sql: &str) -> Option<Self> {
        let mut tokens = Tokens::of(sql);
        let (mut start, mut end) = (None, sql.len());
        while let Some(token) = tokens.next() {
            let ends = sql.len() - tokens.rest().len();
            if start.is_none() && !one_of(token, &EXPLAIN) {
                start = Some(ends - token.length());
            }
            if token == Token::Sign(';') {
                end = ends;
                break;
            }
        }
        let begin = start?;
        let sql = sql.get(begin..end)?;
        let Some((_, _, Change::Add(column))) = sql::changes_columns(sql) else {
            return Some(Self {
                table: Table::of(sql)?,
                sql: sql.to_owned(),
                shift: begin,
            });
        };
        // It is the last thing in the statement, so the text before it is long enough for this.
        let made = "CREATE TABLE t(";
        let shift = begin + sql.rfind(&column)?.checked_sub(made.len())?;
        let sql = format!("{made}{column})");
        Some(Self {
            table: Table::of(&sql)?,
            sql,
            shift,
        })
    }

    /// The statement gets back what the parser has seen in another form.
    fn give_back(&self, statement: &mut Stmt) {
        let (columns, constraints): (&mut [ColumnDefinition], &mut [NamedTableConstraint]) =
            match statement {
                Stmt::CreateTable {
                    body:
                        CreateTableBody::ColumnsAndConstraints {
                            columns,
                            constraints,
                            ..
                        },
                    ..
                } => (columns, constraints),
                Stmt::AlterTable(AlterTable {
                    body: AlterTableBody::AddColumn(column),
                    ..
                }) => (std::slice::from_mut(column), &mut []),
                _ => return,
            };
        for (number, column) in columns.iter_mut().enumerate() {
            let named = self
                .table
                .extras
                .iter()
                .find(|extra| extra.meaning == Meaning::Name(number));
            if let Some(name) = named.and_then(|extra| self.sql.get(extra.place.clone())) {
                column.col_name = Name::exact(name.to_owned());
            }
            let written = self.table.declared(&self.sql, number);
            if let Some(declared) = &mut column.col_type {
                if let Some(name) = written.get(..declared.name.len()) {
                    declared.name = name.to_owned();
                }
            }
        }
        let of_columns = columns
            .iter_mut()
            .flat_map(|column| &mut column.constraints)
            .filter_map(|c| match &mut c.constraint {
                ColumnConstraint::ForeignKey { defer_clause, .. } => Some(defer_clause),
                _ => None,
            });
        let of_table = constraints
            .iter_mut()
            .filter_map(|c| match &mut c.constraint {
                TableConstraint::ForeignKey { defer_clause, .. } => Some(defer_clause),
                _ => None,
            });
        let mut keys: Vec<_> = of_columns.chain(of_table).collect();
        for extra in &self.table.extras {
            if let Meaning::Deferral(Some(key), deferred) = extra.meaning {
                if let Some(clause) = keys.get_mut(key) {
                    let init_deferred = Some(InitDeferredPred::InitiallyDeferred);
                    **clause = deferred.then_some(DeferSubclause {
                        deferrable: true,
                        init_deferred,
                    });
                }
            }
        }
        for extra in &self.table.extras {
            if let Meaning::NotNull(key, conflict) = &extra.meaning {
                let word = conflict.clone().and_then(|place| self.sql.get(place));
                let conflict_clause =
                    word.and_then(|word| match word.to_ascii_lowercase().as_str() {
                        "abort" => Some(ResolveType::Abort),
                        "fail" => Some(ResolveType::Fail),
                        "ignore" => Some(ResolveType::Ignore),
                        "replace" => Some(ResolveType::Replace),
                        "rollback" => Some(ResolveType::Rollback),
                        _ => None,
                    });
                let constraint = ColumnConstraint::NotNull {
                    nullable: false,
                    conflict_clause,
                };
                stand_behind(
                    columns,
                    *key,
                    NamedColumnConstraint {
                        name: None,
                        constraint,
                    },
                );
            }
        }
    }
}

/// Puts another constraint right behind the foreign key with this number.
fn stand_behind(columns: &mut [ColumnDefinition], key: usize, new: NamedColumnConstraint) {
    let mut left = key;
    for column in columns {
        for at in 0..column.constraints.len() {
            if matches!(
                column.constraints[at].constraint,
                ColumnConstraint::ForeignKey { .. }
            ) {
                match left.checked_sub(1) {
                    Some(fewer) => left = fewer,
                    None => return column.constraints.insert(at + 1, new),
                }
            }
        }
    }
}

/// The names behind `COLLATE` that are none of the three that SQLite knows by itself: where, and which.
fn other_collations(sql: &str) -> Vec<(Range<usize>, String)> {
    let mut found = Vec::new();
    // Nearly no text has one.
    if !sql
        .as_bytes()
        .windows(7)
        .any(|part| part.eq_ignore_ascii_case(b"collate"))
    {
        return found;
    }
    let mut tokens = Tokens::of(sql);
    while tokens.any(|token| is(token, "collate")) {
        let Some(name) = tokens.next() else {
            break;
        };
        let end = sql.len() - tokens.rest().len();
        if let Some(text) = name.text().filter(|text| Collation::of(text).is_none()) {
            found.push((end - name.length()..end, text));
        }
    }
    found
}

/// A definition out of a file with such names in it: with a blank at the end of each the engine does not know them either.
pub(super) fn without_other_collations(sql: &str) -> Option<String> {
    let found = other_collations(sql);
    let mut text = sql.to_owned();
    for (place, name) in found.iter().rev() {
        text.replace_range(place.clone(), &sql::quoted(&format!("{name} ")));
    }
    (!found.is_empty()).then_some(text)
}

/// Refuses a statement of the user that only the engine knows. `sql` is its text.
pub(super) fn check(statement: &Stmt, sql: &str) -> Result<()> {
    let wrong = match statement {
        Stmt::Begin {
            typ: Some(TransactionType::Concurrent),
            ..
        } => word(sql, 1),
        Stmt::AlterTable(AlterTable { body, .. }) => match body {
            AlterTableBody::AddColumn(_) => unknown(sql),
            AlterTableBody::RenameTo(_)
            | AlterTableBody::RenameColumn { .. }
            | AlterTableBody::DropColumn(_) => None,
            _ => Tokens::of(sql)
                .find(|token| is(*token, "to"))
                .or_else(|| word(sql, 2)),
        },
        Stmt::CreateTable {
            body: CreateTableBody::ColumnsAndConstraints { .. },
            ..
        }
        | Stmt::CreateIndex { .. }
        | Stmt::CreateTrigger { .. }
        | Stmt::CreateView { .. } => unknown(sql),
        Stmt::Analyze { .. }
        | Stmt::Attach { .. }
        | Stmt::Begin { .. }
        | Stmt::Commit { .. }
        | Stmt::CreateTable { .. }
        | Stmt::CreateVirtualTable(_)
        | Stmt::Delete { .. }
        | Stmt::Detach { .. }
        | Stmt::DropIndex { .. }
        | Stmt::DropTable { .. }
        | Stmt::DropTrigger { .. }
        | Stmt::DropView { .. }
        | Stmt::Insert { .. }
        | Stmt::Pragma { .. }
        | Stmt::Reindex { .. }
        | Stmt::Release { .. }
        | Stmt::Rollback { .. }
        | Stmt::Savepoint { .. }
        | Stmt::Select(_)
        | Stmt::Update(_)
        | Stmt::Vacuum { .. } => None,
        _ => word(sql, 1)
            .filter(|_| !word(sql, 0).is_some_and(|token| is(token, "optimize")))
            .or_else(|| word(sql, 0)),
    };
    let text = match wrong {
        None => match (forbidden(statement, sql), other_collations(sql).first()) {
            (None, None) => return Ok(()),
            (Some(text), _) => text,
            (None, Some((_, name))) => format!("no such collation sequence: {name}"),
        },
        Some(Token::Sign('@')) => "unrecognized token: \"@\"".to_owned(),
        Some(Token::Sign(sign)) => format!("near \"{sign}\": syntax error"),
        Some(Token::Word(text) | Token::Quoted(text)) => format!("near \"{text}\": syntax error"),
    };
    Err(LimboError::ParseError(text))
}

/// What SQLite can read, but does not allow in a definition. It says so again when it opens the file.
fn forbidden(statement: &Stmt, sql: &str) -> Option<String> {
    let has_parameter = || {
        Tokens::of(sql).any(|token| match token {
            Token::Sign(sign) => matches!(sign, '?' | ':' | '@'),
            Token::Word(word) => word.starts_with('$'),
            Token::Quoted(_) => false,
        })
    };
    let sorted: Vec<&SortedColumn> = match statement {
        Stmt::CreateView { .. } if has_parameter() => {
            return Some("parameters are not allowed in views".to_owned())
        }
        Stmt::CreateTrigger { .. } if has_parameter() => {
            return Some("trigger cannot use variables".to_owned())
        }
        Stmt::CreateTrigger { commands, .. } => {
            let targets = commands.iter().filter_map(|command| match command {
                TriggerCmd::Insert {
                    upsert: Some(upsert),
                    ..
                } => upsert.index.as_ref(),
                _ => None,
            });
            targets.flat_map(|index| &index.targets).collect()
        }
        Stmt::CreateIndex { columns, .. } => columns.iter().collect(),
        Stmt::CreateTable {
            body: CreateTableBody::ColumnsAndConstraints { constraints, .. },
            ..
        } => {
            let keys = constraints
                .iter()
                .filter_map(|named| match &named.constraint {
                    TableConstraint::PrimaryKey { columns, .. }
                    | TableConstraint::Unique { columns, .. } => Some(columns),
                    _ => None,
                });
            keys.flatten().collect()
        }
        _ => return None,
    };
    let nulls = sorted.into_iter().find_map(|column| column.nulls)?;
    let place = if nulls == NullsOrder::First {
        "FIRST"
    } else {
        "LAST"
    };
    Some(format!("unsupported use of NULLS {place}"))
}

const EXPLAIN: [&str; 3] = ["explain", "query", "plan"];

/// The word with this number, those of `EXPLAIN` not counted.
fn word(sql: &str, number: usize) -> Option<Token<'_>> {
    Tokens::of(sql)
        .skip_while(|token| one_of(*token, &EXPLAIN))
        .nth(number)
}

/// The first token in a definition at which SQLite would stop, among those that the parser reads. None of this is right anywhere
/// in the language of SQLite.
fn unknown(sql: &str) -> Option<Token<'_>> {
    let tokens: Vec<Token> = Tokens::of(sql).collect();
    let mut place = Place::default();
    // How many brackets are open in the value behind DEFAULT.
    let mut value = 0_usize;
    for (at, token) in tokens.iter().copied().enumerate() {
        let next = |ahead: usize| tokens.get(at + ahead).copied();
        let before = |back: usize| at.checked_sub(back).and_then(|at| tokens.get(at)).copied();
        let then =
            |ahead: usize, words: &[&str]| next(ahead).is_some_and(|token| one_of(token, words));
        let opens = next(1) == Some(Token::Sign('('));
        match token {
            Token::Sign('(') if value > 0 || before(1).is_some_and(|b| is(b, "default")) => {
                value += 1
            }
            Token::Sign(')') => value = value.saturating_sub(1),
            _ => {}
        }
        let wrong = match token {
            Token::Sign(',') => {
                next(1).filter(|next| *next == Token::Sign(')') || is(*next, "order"))
            }
            Token::Sign('&') => next(1).filter(|next| *next == Token::Sign('&')),
            Token::Sign('@') => Some(token).filter(|_| next(1) == Some(Token::Sign('>'))),
            Token::Sign(_) | Token::Quoted(_) => None,
            Token::Word(_) if is(token, "distinct") => next(1).filter(|next| is(*next, "on")),
            // `DEFAULT (f(x) IN ())`: the parser leaves away what stands before an empty list, and with it what is not constant.
            Token::Word(_) if is(token, "in") && value > 0 && opens => {
                next(2).filter(|next| *next == Token::Sign(')'))
            }
            Token::Word(_) if is(token, "group") => {
                next(1).filter(|next| *next == Token::Sign('('))
            }
            Token::Word(_) if is(token, "lateral") && opens => {
                next(2).filter(|_| then(2, &["select", "values", "with"]))
            }
            Token::Word(_) if is(token, "raise") && opens => {
                next(2).filter(|next| matches!(next, Token::Quoted(text) if text.starts_with('\'')))
            }
            Token::Word(_)
                if is(token, "union") && !then(1, &["all", "select", "values"])
                    || one_of(token, &["except", "intersect"])
                        && !then(1, &["select", "values"]) =>
            {
                next(1).filter(|_| place.ended).or(Some(token))
            }
            Token::Word(_) if is(token, "default") && !place.ended => {
                // `ON DELETE SET DEFAULT`, or the value of a column behind one of its other clauses.
                let clauses = ["autoincrement", "deferrable", "set", "unique"];
                let sets = before(1).is_some_and(|b| is(b, "default"))
                    && before(2).is_some_and(|b| is(b, "set"));
                // `a glob DEFAULT 5`: a type can have the name of an operator.
                let typed = before(1).is_some_and(|b| one_of(b, &OPERATORS))
                    && !matches!(next(1), None | Some(Token::Sign(',' | ')')));
                Some(token)
                    .filter(|_| !sets && !typed && !before(1).is_some_and(|b| one_of(b, &clauses)))
            }
            Token::Word(_) => None,
        };
        if wrong.is_some() {
            return wrong;
        }
        place.after(token);
    }
    None
}
