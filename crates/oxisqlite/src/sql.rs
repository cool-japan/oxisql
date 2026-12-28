//! The little that has to be known about a statement before the engine runs it.

use std::borrow::Cow;

/// What a statement is, as far as it is treated in a way of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    Plain,
    /// `BEGIN`; with `IMMEDIATE` or `EXCLUSIVE` it writes at once.
    Begin {
        write: bool,
    },
    /// `COMMIT`, `END`, `ROLLBACK`, `SAVEPOINT`, `RELEASE`.
    Transaction,
    Attach(Target),
    Detach,
    Pragma(Pragma),
    /// `VACUUM`, or `VACUUM INTO` with its file.
    Vacuum(Option<Target>),
    /// `EXPLAIN` before any other: it does nothing of what it explains.
    Explain,
}

/// The file of `ATTACH` or `VACUUM INTO`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    Name(String),
    /// Something to be worked out first, as it is written.
    Expression(String),
}

/// A statement that does nothing, also where nothing may be written: a pragma that the engine does not know.
pub(crate) const NOTHING: &str = "PRAGMA \"oxisql: nothing\"";

/// The pragmas of SQLite.
const PRAGMAS: [&str; 67] = [
    "analysis_limit",
    "application_id",
    "auto_vacuum",
    "automatic_index",
    "busy_timeout",
    "cache_size",
    "cache_spill",
    "case_sensitive_like",
    "cell_size_check",
    "checkpoint_fullfsync",
    "collation_list",
    "compile_options",
    "count_changes",
    "data_version",
    "database_list",
    "default_cache_size",
    "defer_foreign_keys",
    "empty_result_callbacks",
    "encoding",
    "foreign_key_check",
    "foreign_key_list",
    "foreign_keys",
    "freelist_count",
    "full_column_names",
    "fullfsync",
    "function_list",
    "hard_heap_limit",
    "ignore_check_constraints",
    "incremental_vacuum",
    "index_info",
    "index_list",
    "index_xinfo",
    "integrity_check",
    "journal_mode",
    "journal_size_limit",
    "legacy_alter_table",
    "lock_proxy_file",
    "locking_mode",
    "max_page_count",
    "mmap_size",
    "module_list",
    "optimize",
    "page_count",
    "page_size",
    "pragma_list",
    "query_only",
    "quick_check",
    "read_uncommitted",
    "recursive_triggers",
    "reverse_unordered_selects",
    "schema_version",
    "secure_delete",
    "short_column_names",
    "shrink_memory",
    "soft_heap_limit",
    "synchronous",
    "table_info",
    "table_list",
    "table_xinfo",
    "temp_store",
    "temp_store_directory",
    "threads",
    "trusted_schema",
    "user_version",
    "wal_autocheckpoint",
    "wal_checkpoint",
    "writable_schema",
];

/// Settings of SQLite that have only this one value here. SQLite answers with the value also when some of them are set.
const FIXED: [(&str, i64, bool); 17] = [
    ("analysis_limit", 0, true),
    ("cell_size_check", 0, false),
    ("checkpoint_fullfsync", 0, false),
    ("default_cache_size", -2000, false),
    ("empty_result_callbacks", 0, false),
    ("hard_heap_limit", 0, true),
    ("journal_size_limit", -1, true),
    ("legacy_alter_table", 0, false),
    ("mmap_size", 0, true),
    ("read_uncommitted", 0, false),
    ("recursive_triggers", 0, false),
    ("reverse_unordered_selects", 0, false),
    ("secure_delete", 0, true),
    ("soft_heap_limit", 0, true),
    ("threads", 0, true),
    ("trusted_schema", 1, false),
    ("writable_schema", 0, false),
];

/// Settings that are a whole number. The engine does not take one in quotes, SQLite does.
const NUMBERS: [&str; 6] = [
    "application_id",
    "busy_timeout",
    "cache_size",
    "page_size",
    "user_version",
    "wal_autocheckpoint",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pragma {
    pub(crate) schema: Option<String>,
    pub(crate) name: String,
    pub(crate) value: Option<String>,
    in_quotes: bool,
}

impl Pragma {
    /// The statement that the engine gets instead, where it does not do what SQLite does. An error: nothing does it.
    pub(crate) fn instead(&self) -> Result<Option<Cow<'static, str>>, String> {
        let sets = self.value.is_some();
        let value = self
            .value
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let on = match value.as_str() {
            "on" | "yes" | "true" | "fast" => true,
            // Another word is `off` for SQLite.
            number => {
                let end = number.find(|c: char| !c.is_ascii_digit());
                let digits = &number[..end.unwrap_or(number.len())];
                digits.bytes().any(|digit| digit != b'0')
            }
        };
        Ok(Some(match self.name.as_str() {
            // Answered by us: the engine knows only one mode.
            "journal_mode" => "SELECT ?1 AS journal_mode".into(),
            // Who has written a file keeps it as long as it is open.
            "locking_mode" => "SELECT 'exclusive' AS locking_mode".into(),
            // The engine takes other words than `on` for `off`.
            "query_only" if sets => format!("PRAGMA query_only = {}", i32::from(on)).into(),
            // Only Apple systems have it, and the engine knows it only there. It takes other words than `on` for `off` as well.
            "fullfsync" if !cfg!(target_vendor = "apple") => match sets {
                true => NOTHING.into(),
                false => "SELECT 0 AS fullfsync".into(),
            },
            "fullfsync" if sets => format!("PRAGMA fullfsync = {}", i32::from(on)).into(),
            "encoding" if matches!(value.as_str(), "utf-8" | "utf8") => NOTHING.into(),
            "encoding" if sets => return Err("OxiSQL writes texts only in UTF-8".to_owned()),
            // The engine would not keep the map of the pages right that belongs to it.
            "auto_vacuum" if sets => NOTHING.into(),
            // SQLite does nothing for a pragma that it does not know, and the engine does the same. Without these, answers would
            // be others, or what was deleted would still be in the file.
            "data_version" => return Err("OxiSQL does not have PRAGMA data_version".to_owned()),
            "case_sensitive_like"
            | "legacy_alter_table"
            | "recursive_triggers"
            | "secure_delete"
            | "writable_schema"
                if on =>
            {
                return Err(format!("OxiSQL does not have PRAGMA {}", self.name))
            }
            // SQLite does nothing for these either, unless it was built with a module for them. Nobody should have to find that out
            // from the file.
            "key" | "rekey" | "hexkey" | "hexrekey" | "textkey" | "textrekey" => {
                return Err(format!(
                    "OxiSQL does not have PRAGMA {}: it does not encrypt databases",
                    self.name
                ))
            }
            name => match FIXED.iter().find(|(fixed, ..)| *fixed == name) {
                Some((_, value, answers)) if !sets || *answers => {
                    format!("SELECT {value} AS {name}").into()
                }
                Some(_) => NOTHING.into(),
                // The engine has some of its own, and they make tables in the file.
                None if PRAGMAS.binary_search(&name).is_err() => NOTHING.into(),
                None if self.in_quotes && NUMBERS.contains(&name) => match whole(&value) {
                    Some(number) => {
                        let schema = self.schema.as_deref().unwrap_or("main");
                        format!("PRAGMA {}.{name} = {number}", quoted(schema)).into()
                    }
                    None => return Ok(None),
                },
                None => return Ok(None),
            },
        }))
    }

    /// It sets something, instead of only asking.
    fn sets(&self) -> bool {
        // These take the name of what they are asked about.
        let asks = [
            "table_info",
            "table_xinfo",
            "table_list",
            "index_list",
            "index_info",
            "index_xinfo",
            "foreign_key_list",
            "foreign_key_check",
            "integrity_check",
            "quick_check",
        ];
        self.value.is_some() && !asks.contains(&self.name.as_str())
    }
}

/// A whole number, as SQLite reads it out of a text.
fn whole(text: &str) -> Option<i64> {
    match text.strip_prefix("0x") {
        Some(digits) => i64::from_str_radix(digits, 16).ok(),
        None => text.parse().ok(),
    }
}

impl Kind {
    pub(crate) fn of(sql: &str) -> Self {
        let mut tokens = Tokens(sql);
        let mut word = || match tokens.next() {
            Some(Token::Word(word)) => word.to_ascii_lowercase(),
            _ => String::new(),
        };
        match word().as_str() {
            "begin" => Kind::Begin {
                write: matches!(word().as_str(), "immediate" | "exclusive"),
            },
            "commit" | "end" | "rollback" | "savepoint" | "release" => Kind::Transaction,
            "detach" => Kind::Detach,
            "explain" => Kind::Explain,
            "attach" => Kind::Attach(Attach::of(tokens).file.target()),
            "vacuum" => {
                let into = |token: Token| matches!(token, Token::Word(w) if w.eq_ignore_ascii_case("into"));
                let file = tokens.any(into).then(|| {
                    let part = Part::until(tokens.0, |_| false);
                    match part.single {
                        // What is no text can be the name of a column. The engine knows.
                        Some(Token::Quoted(text)) if text.starts_with('\'') => part.target(),
                        _ => Target::Expression(part.text.to_owned()),
                    }
                });
                Kind::Vacuum(file)
            }
            "pragma" => {
                let mut name = tokens.next().and_then(Token::text).unwrap_or_default();
                let mut next = tokens.next();
                let mut schema = None;
                if next == Some(Token::Sign('.')) {
                    schema = Some(name.to_ascii_lowercase());
                    name = tokens.next().and_then(Token::text).unwrap_or_default();
                    next = tokens.next();
                }
                let mut in_quotes = false;
                let value = match next {
                    Some(Token::Sign('=' | '(')) => match tokens.next() {
                        Some(Token::Sign(sign @ ('-' | '+'))) => tokens
                            .next()
                            .and_then(Token::text)
                            .map(|number| format!("{sign}{number}")),
                        token => {
                            in_quotes = matches!(token, Some(Token::Quoted(_)));
                            token.and_then(Token::text)
                        }
                    },
                    _ => None,
                };
                Kind::Pragma(Pragma {
                    schema,
                    name: name.to_ascii_lowercase(),
                    value,
                    in_quotes,
                })
            }
            _ => Kind::Plain,
        }
    }

    /// The engine acts while it compiles the statement.
    pub(crate) fn acts_at_once(&self) -> bool {
        match self {
            Kind::Attach(_) | Kind::Detach => true,
            Kind::Pragma(pragma) => pragma.sets(),
            _ => false,
        }
    }
}

impl Target {
    /// What the engine has to work out to get the name as SQLite does: every value is one, and NULL is that of a temporary file.
    pub(crate) fn as_text(expression: &str) -> String {
        // The end of the line ends a comment.
        format!("coalesce(CAST(({expression}\n) AS TEXT), '')")
    }
}

/// A part of `ATTACH`, `DETACH` or `VACUUM INTO`: a name or an expression.
#[derive(Debug, Clone, Copy)]
struct Part<'a> {
    text: &'a str,
    /// The only thing in it, also within parentheses.
    single: Option<Token<'a>>,
}

impl<'a> Part<'a> {
    /// What stands in front of the token that `ends` knows, or of the end of the statement.
    fn until(text: &'a str, mut ends: impl FnMut(Token<'a>) -> bool) -> Self {
        let mut tokens = Tokens(text);
        let mut inside = Vec::new();
        let length = loop {
            let before = tokens.0;
            match tokens.next() {
                Some(token) if token != Token::Sign(';') && !ends(token) => inside.push(token),
                Some(_) => break text.len() - before.len(),
                None => break text.len(),
            }
        };
        let mut inside = inside.as_slice();
        while let [Token::Sign('('), within @ .., Token::Sign(')')] = inside {
            inside = within;
        }
        let single = match inside {
            [single] => Some(*single),
            _ => None,
        };
        Self {
            text: text[..length].trim(),
            single,
        }
    }

    /// The name, if it is one and nothing has to be worked out: no number, and no parameter as `$1`. SQLite takes a word and what
    /// is in any quotes for a text here.
    fn name(self) -> Option<String> {
        let values = ["null", "current_date", "current_time", "current_timestamp"];
        match self.single? {
            Token::Word(word)
                if word.starts_with(|c: char| c.is_ascii_digit() || c == '$')
                    || values.iter().any(|value| word.eq_ignore_ascii_case(value)) =>
            {
                None
            }
            token => token.text(),
        }
    }

    fn target(self) -> Target {
        match self.name() {
            Some(name) => Target::Name(name),
            None => Target::Expression(self.text.to_owned()),
        }
    }

    /// It is a word without quotes that stands for itself.
    fn word(self) -> Option<&'a str> {
        match self.single {
            Some(Token::Word(word)) if self.name().is_some() => Some(word),
            _ => None,
        }
    }

    /// The name of a file for the engine, which would take one that is no text in small letters.
    fn as_file(self) -> String {
        match self.name() {
            Some(name) => format!("'{}'", name.replace('\'', "''")),
            None => Target::as_text(self.text),
        }
    }

    /// The name of a database for the engine, which looks for it in small letters and takes a text as it is.
    fn as_database(self) -> String {
        match self.name() {
            Some(name) => quoted(&name),
            None => format!("lower({}\n)", self.text),
        }
    }
}

/// `ATTACH`, without the word itself.
struct Attach<'a> {
    file: Part<'a>,
    database: Part<'a>,
    /// `KEY` and what follows it.
    rest: &'a str,
}

impl<'a> Attach<'a> {
    fn of(tokens: Tokens<'a>) -> Self {
        let is = |token: Token, word: &str| matches!(token, Token::Word(w) if w.eq_ignore_ascii_case(word));
        let text = behind_database(tokens);
        // The last `AS` counts: `CAST(x AS TEXT)` has one, too.
        let (mut depth, mut count, mut last) = (0, 0, None);
        for token in Tokens(text) {
            match token {
                Token::Sign('(') => depth += 1,
                Token::Sign(')') => depth -= 1,
                token if depth == 0 && is(token, "as") => last = Some(count),
                _ => {}
            }
            count += 1;
        }
        let mut place = 0;
        let mut behind = "";
        let file = Part::until(text, |token| {
            let ends = Some(place) == last;
            if let (true, Token::Word(word)) = (ends, token) {
                behind = after(text, word);
            }
            place += 1;
            ends
        });
        let mut rest = "";
        let database = Part::until(behind, |token| {
            let ends = is(token, "key");
            if let (true, Token::Word(word)) = (ends, token) {
                rest = &behind[behind.len() - word.len() - after(behind, word).len()..];
            }
            ends
        });
        Self {
            file,
            database,
            rest,
        }
    }
}

/// What follows `part` in `text`, of which it is a part.
fn after<'a>(text: &'a str, part: &str) -> &'a str {
    let end = (part.as_ptr() as usize + part.len()).saturating_sub(text.as_ptr() as usize);
    text.get(end..).unwrap_or_default()
}

/// The text behind `ATTACH` or `DETACH`, without the word `DATABASE`.
fn behind_database(tokens: Tokens<'_>) -> &str {
    let mut next = Tokens(tokens.0);
    match next.next() {
        Some(Token::Word(word)) if word.eq_ignore_ascii_case("database") => next.0,
        _ => tokens.0,
    }
}

/// `ATTACH` or `DETACH` for the engine, which takes names of files in small letters, and does not find a database again whose
/// name was a text with capitals. Also the words in it that stand for themselves: they must not be keywords.
pub(crate) fn with_names_as_they_are(sql: &str) -> Option<(String, Vec<&str>)> {
    let mut tokens = Tokens(sql);
    let Some(Token::Word(first)) = tokens.next() else {
        return None;
    };
    if first.eq_ignore_ascii_case("detach") {
        let database = Part::until(behind_database(tokens), |_| false);
        // Nobody can read it. The engine says why.
        if database.text.is_empty() {
            return None;
        }
        return Some((
            format!("DETACH DATABASE {}", database.as_database()),
            database.word().into_iter().collect(),
        ));
    }
    if !first.eq_ignore_ascii_case("attach") {
        return None;
    }
    let Attach {
        file,
        database,
        rest,
    } = Attach::of(tokens);
    if file.text.is_empty() || database.text.is_empty() {
        return None;
    }
    let text = format!(
        "ATTACH DATABASE {} AS {} {rest}",
        file.as_file(),
        database.as_database()
    );
    Some((
        text,
        file.word().into_iter().chain(database.word()).collect(),
    ))
}

/// The file that a name of the form `file:..` stands for.
pub(crate) fn path_of(name: &str) -> Cow<'_, str> {
    let Some(rest) = name.strip_prefix("file:") else {
        return Cow::Borrowed(name);
    };
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let path = match rest.strip_prefix("//") {
        Some(place) => place.find('/').map_or("", |start| &place[start..]),
        None => rest,
    };
    let mut bytes = Vec::new();
    let mut left = path.as_bytes();
    while let [first, others @ ..] = left {
        let code = others.get(..2).filter(|_| *first == b'%');
        let code = code.and_then(|code| std::str::from_utf8(code).ok());
        match code.and_then(|code| u8::from_str_radix(code, 16).ok()) {
            Some(byte) => {
                bytes.push(byte);
                left = &others[2..];
            }
            None => {
                bytes.push(*first);
                left = others;
            }
        }
    }
    Cow::Owned(String::from_utf8_lossy(&bytes).into_owned())
}

/// A name as SQL takes it.
pub(crate) fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The name can stand without quotes, unless it is a keyword.
pub(crate) fn is_bare(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_digit() || c == '$')
        && !name.is_empty()
        && name.chars().all(in_word)
}

/// It creates a table with AUTOINCREMENT, perhaps.
pub(crate) fn creates_a_counter(sql: &str) -> bool {
    let counts =
        |token| matches!(token, Token::Word(word) if word.eq_ignore_ascii_case("autoincrement"));
    first_word(sql) == "create" && Tokens(sql).any(counts)
}

/// There can be a `RIGHT JOIN` or a `FULL JOIN` in it.
pub(crate) fn joins_right(sql: &str) -> bool {
    let is = |word: &str| word.eq_ignore_ascii_case("right") || word.eq_ignore_ascii_case("full");
    Tokens(sql).any(|token| matches!(token, Token::Word(word) if is(word)))
}

/// It gives something that is there another name.
pub(crate) fn renames(sql: &str) -> bool {
    alters(sql)
        && Tokens(sql)
            .any(|token| matches!(token, Token::Word(word) if word.eq_ignore_ascii_case("rename")))
}

/// It changes a definition that is there.
pub(crate) fn alters(sql: &str) -> bool {
    let word = |token| match token {
        Token::Word(word) => Some(word.to_ascii_lowercase()),
        _ => None,
    };
    let mut words = Tokens(sql)
        .map_while(word)
        .skip_while(|word| matches!(word.as_str(), "explain" | "query" | "plan"));
    words.next().is_some_and(|word| word == "alter")
}

/// The first word of a statement, in small letters.
pub(crate) fn first_word(sql: &str) -> String {
    match Tokens(sql).next() {
        Some(Token::Word(word)) => word.to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// What `ALTER TABLE` does to the columns of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// `ADD COLUMN`, with the definition as it is written.
    Add(String),
    /// `DROP COLUMN`, with the name.
    Drop(String),
    /// `RENAME COLUMN`, with the old name.
    Rename(String),
}

/// The database, if the text names one, and the table of an `ALTER TABLE` that adds, drops or renames a column.
pub(crate) fn changes_columns(sql: &str) -> Option<(Option<String>, String, Change)> {
    let is =
        |token: Token, word: &str| matches!(token, Token::Word(w) if w.eq_ignore_ascii_case(word));
    let mut tokens = Tokens(sql);
    if !(is(tokens.next()?, "alter") && is(tokens.next()?, "table")) {
        return None;
    }
    let (mut database, mut table, mut does) = (None, tokens.next()?, tokens.next()?);
    if does == Token::Sign('.') {
        database = table.text();
        (table, does) = (tokens.next()?, tokens.next()?);
    }
    let table = table.text()?;
    if !is(does, "add") && !is(does, "drop") && !is(does, "rename") {
        return None;
    }
    let mut column = tokens.next()?;
    if is(does, "rename") && is(column, "to") {
        return None;
    }
    if is(column, "column") {
        column = tokens.next()?;
    }
    if is(does, "rename") {
        return Some((database, table, Change::Rename(column.text()?)));
    }
    if is(does, "drop") {
        return Some((database, table, Change::Drop(column.text()?)));
    }
    let mut end = sql.len() - tokens.0.len();
    let start = end - column.length();
    while let Some(token) = tokens.next() {
        if token != Token::Sign(';') {
            end = sql.len() - tokens.0.len();
        }
    }
    Some((
        database,
        table,
        Change::Add(sql.get(start..end)?.to_owned()),
    ))
}

/// The text of a trigger names the table, and the column in a subquery or behind an `ON CONFLICT`.
pub(crate) fn names_inside(trigger: &str, table: &str, column: &str) -> bool {
    let is = |token: Token, name: &str| {
        token
            .text()
            .is_some_and(|text| text.eq_ignore_ascii_case(name))
    };
    // For every parenthesis that is open: it is one of a query.
    let (mut open, mut opened) = (Vec::new(), false);
    let (mut conflict, mut named, mut inside) = (false, false, false);
    for token in Tokens(trigger) {
        if opened
            && ["select", "values", "with"]
                .iter()
                .any(|word| is(token, word))
        {
            open.pop();
            open.push(true);
        }
        opened = token == Token::Sign('(');
        match token {
            Token::Sign('(') => open.push(false),
            Token::Sign(')') => {
                open.pop();
            }
            Token::Sign(';') => conflict = false,
            _ => {
                conflict |= is(token, "conflict");
                named |= is(token, table);
                inside |= is(token, column) && (conflict || open.contains(&true));
            }
        }
    }
    named && inside
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum What {
    Table,
    View,
    Index,
    Trigger,
}

/// The names in the text of a definition.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Definition<'a> {
    pub(crate) what: What,
    /// As it is written, with its quotes.
    pub(crate) name: Token<'a>,
    /// The table of an index or a trigger.
    pub(crate) table: Option<Token<'a>>,
}

impl<'a> Definition<'a> {
    /// `None`: the text is not one of a table, a view, an index or a trigger.
    pub(crate) fn of(sql: &'a str) -> Option<Self> {
        let is = |token: &Token, word: &str| matches!(token, Token::Word(w) if w.eq_ignore_ascii_case(word));
        let mut tokens = Tokens(sql).peekable();
        tokens.next_if(|token| is(token, "create"))?;
        let what = loop {
            let Token::Word(word) = tokens.next()? else {
                return None;
            };
            match word.to_ascii_lowercase().as_str() {
                "table" => break What::Table,
                "view" => break What::View,
                "index" => break What::Index,
                "trigger" => break What::Trigger,
                "temp" | "temporary" | "unique" | "virtual" => {}
                _ => return None,
            }
        };
        let mut name = tokens.next()?;
        if is(&name, "if") && tokens.next_if(|token| is(token, "not")).is_some() {
            tokens.next()?;
            name = tokens.next()?;
        }
        let dot = |token: &Token| *token == Token::Sign('.');
        if tokens.next_if(dot).is_some() {
            name = tokens.next()?;
        }
        let mut table = None;
        if matches!(what, What::Index | What::Trigger) {
            tokens.find(|token| is(token, "on"))?;
            table = tokens.next();
            if tokens.next_if(dot).is_some() {
                table = tokens.next();
            }
        }
        Some(Self { what, name, table })
    }
}

/// Where the first statement of the text ends, right behind its semicolon. `None`: there is certainly only one, or it is not a
/// statement at all.
pub fn first_statement(sql: &str) -> Option<usize> {
    let body = sql.trim_end_matches(|c: char| c == ';' || c.is_whitespace());
    // Most texts have no semicolon but at their end.
    if !body.contains(';') {
        return None;
    }
    let (_, end) = crate::dialect::parse(sql).ok()?;
    let first = sql.get(..end)?;
    // For the parser the comments behind the semicolon belong to it.
    let mut tokens = Tokens(first);
    let mut last = end;
    while let Some(token) = tokens.next() {
        last = match token {
            Token::Sign(';') => first.len() - tokens.0.len(),
            _ => end,
        };
    }
    Some(last)
}

/// Two forms of names that SQLite has for parameters and the engine has not, `#name` and `:1`, and what stands for their
/// first character in the text for the engine.
const NAMES: [(char, &str); 2] = [('#', ":\u{ff03}"), (':', ":\u{ff1a}")];

/// The text with names of parameters that the engine can read. [`parameter_name`] gives back the names of the user.
pub(crate) fn with_readable_names(sql: &str) -> Cow<'_, str> {
    if !sql.contains(['#', ':']) {
        return Cow::Borrowed(sql);
    }
    let mut readable = String::new();
    let mut copied = 0;
    let mut tokens = Tokens(sql);
    while let Some(token) = tokens.next() {
        let Token::Sign(sign @ ('#' | ':')) = token else {
            continue;
        };
        let after = sql.len() - tokens.0.len();
        let at = after - 1;
        let next = tokens.0.chars().next().unwrap_or(' ');
        // `::` is a part of some names.
        let inside = sql[..at].ends_with(|c: char| in_word(c) || c == ':');
        let name = if sign == '#' {
            in_word(next)
        } else {
            next.is_ascii_digit() && !inside
        };
        if let Some((_, stands)) = NAMES.iter().find(|(first, _)| name && *first == sign) {
            readable.push_str(&sql[copied..at]);
            readable.push_str(stands);
            copied = after;
        }
    }
    if copied == 0 {
        return Cow::Borrowed(sql);
    }
    readable.push_str(&sql[copied..]);
    Cow::Owned(readable)
}

/// The name of a parameter as the user has written it.
pub(crate) fn parameter_name(name: String) -> String {
    let mut names = NAMES.iter();
    let changed =
        names.find_map(|(first, stands)| Some(format!("{first}{}", name.strip_prefix(stands)?)));
    changed.unwrap_or(name)
}

/// `true` if the text holds nothing but blanks, comments and semicolons.
pub(crate) fn is_empty(sql: &str) -> bool {
    let mut tokens = Tokens(sql);
    tokens.all(|token| token == Token::Sign(';'))
}

/// The name stands in the text by itself, without that of a database before it or that of a column behind it.
pub(crate) fn names_alone(sql: &str, name: &str) -> bool {
    let point = Some(Token::Sign('.'));
    let mut tokens = Tokens(sql).peekable();
    let mut before = None;
    while let Some(token) = tokens.next() {
        let is_name = token
            .text()
            .is_some_and(|text| text.eq_ignore_ascii_case(name));
        if is_name && before != point && tokens.peek().copied() != point {
            return true;
        }
        before = Some(token);
    }
    false
}

/// Behind the first word stands no name, or `main`.
pub(crate) fn is_about_main(sql: &str) -> bool {
    let name = Tokens::of(sql).nth(1).and_then(Token::text);
    name.is_none_or(|name| name.eq_ignore_ascii_case("main"))
}

/// The statement asks which columns a table or view has.
pub(crate) fn asks_for_columns(sql: &str) -> bool {
    let is_one = |name: String| {
        let name = name.to_ascii_lowercase();
        matches!(
            name.strip_prefix("pragma_").unwrap_or(&name),
            "table_info" | "table_xinfo"
        )
    };
    Tokens::of(sql).filter_map(Token::text).any(is_one)
}

/// The pragmas that the text uses as tables, such as `pragma_table_info('t')`, each with what it is asked, if that is a text.
pub(crate) fn pragma_tables(sql: &str) -> Vec<(String, Option<String>)> {
    let mut found = Vec::new();
    let mut tokens = Tokens(sql).peekable();
    while let Some(token) = tokens.next() {
        let name = token.text().map(|name| name.to_ascii_lowercase());
        let Some(pragma) = name
            .as_deref()
            .and_then(|name| name.strip_prefix("pragma_"))
        else {
            continue;
        };
        let mut about = None;
        if tokens.next_if_eq(&Token::Sign('(')).is_some() {
            about = tokens
                .next_if(|token| matches!(token, Token::Quoted(_)))
                .and_then(Token::text);
            if !matches!(tokens.peek(), Some(Token::Sign(')' | ','))) {
                about = None;
            }
        }
        found.push((pragma.to_owned(), about));
    }
    found
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Token<'a> {
    Word(&'a str),
    /// With its quotes: `'`, `"`, `` ` `` or `[`.
    Quoted(&'a str),
    Sign(char),
}

impl Token<'_> {
    /// How many bytes of the text it is.
    pub(crate) fn length(self) -> usize {
        match self {
            Token::Word(text) | Token::Quoted(text) => text.len(),
            Token::Sign(sign) => sign.len_utf8(),
        }
    }

    /// It is `[..]`.
    pub(crate) fn is_in_brackets(self) -> bool {
        matches!(self, Token::Quoted(quoted) if quoted.starts_with('['))
    }

    /// The name or text that it stands for.
    pub(crate) fn text(self) -> Option<String> {
        match self {
            Token::Word(word) => Some(word.to_owned()),
            Token::Quoted(quoted) => {
                let inner = &quoted[1..quoted.len() - 1];
                let quote = &quoted[quoted.len() - 1..];
                Some(inner.replace(&format!("{quote}{quote}"), quote))
            }
            Token::Sign(_) => None,
        }
    }

    /// `sql`, of which this is a part, with another name in its place.
    pub(crate) fn replaced(self, sql: &str, name: &str) -> Option<String> {
        let (old, new) = match self {
            Token::Word(old) => (old, name.to_owned()),
            Token::Quoted(old) => (old, quoted(name)),
            Token::Sign(_) => return None,
        };
        let start = (old.as_ptr() as usize).checked_sub(sql.as_ptr() as usize)?;
        let end = start.checked_add(old.len())?;
        Some(format!("{}{new}{}", sql.get(..start)?, sql.get(end..)?))
    }
}

fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The parts of a text in SQL, without comments and blanks.
pub(crate) struct Tokens<'a>(&'a str);

impl<'a> Tokens<'a> {
    pub(crate) fn of(sql: &'a str) -> Self {
        Self(sql)
    }

    /// What has not been read yet.
    pub(crate) fn rest(&self) -> &'a str {
        self.0
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            self.0 = self
                .0
                .trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\u{feff}');
            let comment = if self.0.starts_with("--") {
                self.0.find('\n').map(|end| end + 1)
            } else if self.0.starts_with("/*") {
                self.0[2..].find("*/").map(|end| end + 4)
            } else {
                break;
            };
            self.0 = &self.0[comment.unwrap_or(self.0.len())..];
        }
        let first = self.0.chars().next()?;
        let closing = match first {
            '\'' | '"' | '`' => Some(first),
            '[' => Some(']'),
            _ => None,
        };
        let length = match closing {
            Some(closing) => {
                let mut end = 1;
                loop {
                    let Some(at) = self.0[end..].find(closing) else {
                        // Without its end it is nothing that anybody can read.
                        self.0 = "";
                        return Some(Token::Sign(first));
                    };
                    end += at + 1;
                    if closing == ']' || !self.0[end..].starts_with(closing) {
                        break end;
                    }
                    end += 1;
                }
            }
            None => self.0.find(|c: char| !in_word(c)).unwrap_or(self.0.len()),
        };
        let (token, rest) = self.0.split_at(length.max(first.len_utf8()));
        self.0 = rest;
        Some(match closing {
            Some(_) => Token::Quoted(token),
            None if length > 0 => Token::Word(token),
            None => Token::Sign(first),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `value` as it stands in the statement, with quotes or without.
    fn pragma(schema: Option<&str>, name: &str, value: Option<&str>) -> Kind {
        Kind::Pragma(Pragma {
            schema: schema.map(str::to_owned),
            name: name.to_owned(),
            value: value.map(|value| value.trim_matches('\'').to_owned()),
            in_quotes: value.is_some_and(|value| value.starts_with('\'')),
        })
    }

    #[test]
    fn the_names_in_a_definition_are_found() {
        let names = |sql| {
            Definition::of(sql).map(|d| {
                let table = d.table.map(|t| t.text().unwrap_or_default());
                (d.what, d.name.text().unwrap_or_default(), table)
            })
        };
        let table = |name: &str| Some((What::Table, name.to_owned(), None));
        for (sql, name) in [
            ("CREATE TABLE Users (a)", "Users"),
            (
                "create table if not exists \"My \"\"Table\" (a)",
                "My \"Table",
            ),
            ("CREATE TEMP TABLE [x y](a)", "x y"),
            ("CREATE /* TABLE no */ TABLE main . `T` AS SELECT 1", "T"),
            ("CREATE TABLE if (a)", "if"),
            ("CREATE VIRTUAL TABLE Docs USING fts5(x)", "Docs"),
        ] {
            assert_eq!(names(sql), table(name), "{sql}");
        }
        assert_eq!(
            names("CREATE VIEW V(a) AS SELECT 1"),
            Some((What::View, "V".to_owned(), None))
        );
        let on =
            |what, name: &str, table: &str| Some((what, name.to_owned(), Some(table.to_owned())));
        for (sql, answer) in [
            ("CREATE UNIQUE INDEX I ON T(a) WHERE a > 1", on(What::Index, "I", "T")),
            ("CREATE INDEX IF NOT EXISTS aux.\"on\" ON \"T 1\" (\"on\")", on(What::Index, "on", "T 1")),
            (
                "CREATE TRIGGER Trg AFTER UPDATE OF \"on\", b ON main.T BEGIN UPDATE x SET a = 1; END",
                on(What::Trigger, "Trg", "T"),
            ),
            ("CREATE TEMPORARY TRIGGER t INSTEAD OF DELETE ON V BEGIN SELECT 1; END", on(What::Trigger, "t", "V")),
        ] {
            assert_eq!(names(sql), answer, "{sql}");
        }
        for sql in [
            "",
            "CREATE",
            "CREATE TABLE",
            "CREATE INDEX i",
            "DROP TABLE t",
            "CREATE SEQUENCE s",
            "create 'table' x",
        ] {
            assert_eq!(names(sql), None, "{sql}");
        }
    }

    #[test]
    fn a_change_of_the_columns_is_found() {
        let add = |definition: &str| Change::Add(definition.to_owned());
        let drop = |name: &str| Change::Drop(name.to_owned());
        let rename = |name: &str| Change::Rename(name.to_owned());
        for (sql, database, table, change) in [
            (
                "ALTER TABLE t ADD COLUMN a INT DEFAULT 5 ; ",
                None,
                "t",
                add("a INT DEFAULT 5"),
            ),
            (
                "alter table \"T 1\" add \"b c\" TEXT -- the end",
                None,
                "T 1",
                add("\"b c\" TEXT"),
            ),
            (
                "ALTER TABLE main.t /* it */ DROP COLUMN [a b]",
                Some("main"),
                "t",
                drop("a b"),
            ),
            (
                "ALTER TABLE \"x y\".add DROP drop;",
                Some("x y"),
                "add",
                drop("drop"),
            ),
            ("ALTER TABLE t RENAME COLUMN a TO b", None, "t", rename("a")),
            (
                "ALTER TABLE x.t RENAME [a b] TO \"to\"",
                Some("x"),
                "t",
                rename("a b"),
            ),
            ("ALTER TABLE t RENAME \"to\" TO b", None, "t", rename("to")),
        ] {
            let expected = Some((database.map(str::to_owned), table.to_owned(), change));
            assert_eq!(changes_columns(sql), expected, "{sql}");
        }
        for sql in [
            "",
            "ALTER",
            "ALTER TABLE t",
            "ALTER TABLE t ADD",
            "ALTER TABLE t RENAME TO add",
            "ALTER TABLE t DROP COLUMN",
        ] {
            assert_eq!(changes_columns(sql), None, "{sql}");
        }
    }

    #[test]
    fn a_column_that_a_trigger_names_in_a_query_is_found() {
        let inside = |body: &str| {
            names_inside(
                &format!("CREATE TRIGGER g AFTER INSERT ON u BEGIN {body}; END"),
                "t",
                "a",
            )
        };
        for body in [
            "DELETE FROM t WHERE b IN (SELECT 1 FROM v WHERE a = 5)",
            "UPDATE \"T\" SET b = ( select max(\"A\") from v )",
            "SELECT 1 FROM t WHERE EXISTS (WITH c AS (SELECT 1) SELECT (t.a + 1) FROM c)",
            "INSERT INTO t VALUES (1) ON CONFLICT (a) DO NOTHING",
            "INSERT INTO t VALUES (1) ON CONFLICT DO UPDATE SET b = excluded.a",
            "DELETE FROM v; SELECT 1 FROM (VALUES (1, a)); DELETE FROM t",
        ] {
            assert!(inside(body), "{body}");
        }
        for body in [
            "DELETE FROM t WHERE a = 5 AND (a + 1) IN (6)",
            "UPDATE t SET a = max(a, (b)) WHERE b IN (SELECT b FROM v)",
            "INSERT INTO t (a) VALUES (1) ON CONFLICT DO NOTHING; UPDATE t SET a = 5",
            "DELETE FROM v WHERE b IN (SELECT a FROM w)",
            "DELETE FROM t WHERE b IN (SELECT ' a' || aa /* a */ FROM v)",
        ] {
            assert!(!inside(body), "{body}");
        }
    }

    #[test]
    fn statements_are_told_apart_by_their_first_words() {
        let of = Kind::of;
        assert_eq!(of("begin"), Kind::Begin { write: false });
        assert_eq!(
            of(" /* a; */ -- b\n BEGIN Immediate;"),
            Kind::Begin { write: true }
        );
        assert_eq!(of("BEGIN CONCURRENT"), Kind::Begin { write: false });
        assert_eq!(of("rollback to x"), Kind::Transaction);
        assert_eq!(of("COMMIT"), Kind::Transaction);
        assert_eq!(of("begins"), Kind::Plain);
        assert_eq!(of("SELECT 'begin'"), Kind::Plain);
        assert_eq!(of("EXPLAIN QUERY PLAN DELETE FROM t"), Kind::Explain);
        assert_eq!(of("vacuum;"), Kind::Vacuum(None));
        assert_eq!(of("VACUUM main"), Kind::Vacuum(None));
        assert_eq!(
            of("VACUUM main INTO 'it''s.db'"),
            Kind::Vacuum(Some(Target::Name("it's.db".to_owned())))
        );
        assert_eq!(of(""), Kind::Plain);
        assert_eq!(of("/* open"), Kind::Plain);
    }

    #[test]
    fn a_pragma_is_read_in_every_form() {
        let of = Kind::of;
        assert_eq!(
            of("PRAGMA journal_mode"),
            pragma(None, "journal_mode", None)
        );
        assert_eq!(
            of("pragma Main.Journal_Mode = 'WAL';"),
            pragma(Some("main"), "journal_mode", Some("'WAL'"))
        );
        assert_eq!(
            of("PRAGMA cache_size(-64000)"),
            pragma(None, "cache_size", Some("-64000"))
        );
        assert_eq!(
            of("PRAGMA \"user_version\"=7"),
            pragma(None, "user_version", Some("7"))
        );
        assert!(of("PRAGMA foreign_keys = ON").acts_at_once());
        assert!(!of("PRAGMA foreign_keys").acts_at_once());
        assert!(!of("PRAGMA table_info(t)").acts_at_once());
    }

    #[test]
    fn the_file_of_attach_is_a_name_or_has_to_be_worked_out() {
        let of = |sql: &str| match Kind::of(sql) {
            Kind::Attach(target) => target,
            other => panic!("{other:?}"),
        };
        let name = |name: &str| Target::Name(name.to_owned());
        let expression = |text: &str| Target::Expression(text.to_owned());
        assert_eq!(of("ATTACH 'it''s.db' AS a"), name("it's.db"));
        assert_eq!(of("attach database \"日本.db\" as b;"), name("日本.db"));
        assert_eq!(of("ATTACH other AS b"), name("other"));
        assert_eq!(of("ATTACH ? AS b"), expression("?"));
        assert_eq!(of("ATTACH DATABASE :file AS b"), expression(":file"));
        assert_eq!(of("ATTACH 'a' || '.db' AS b"), expression("'a' || '.db'"));
        assert_eq!(
            of("ATTACH CAST(?1 AS TEXT) AS b"),
            expression("CAST(?1 AS TEXT)")
        );
        assert_eq!(of("ATTACH 'open"), expression("'open"));
        assert_eq!(of("ATTACH [x \"y] AS b"), name("x \"y"));
        assert_eq!(of("ATTACH `a``b` AS b"), name("a`b"));
        assert_eq!(of("ATTACH ((True)) AS b"), name("True"));
        assert_eq!(of("ATTACH NULL AS b"), expression("NULL"));
        assert_eq!(of("ATTACH $1 AS b"), expression("$1"));
        assert_eq!(of("ATTACH \"$1\" AS b"), name("$1"));
        assert_eq!(of("ATTACH 0x5 AS b"), expression("0x5"));
        assert_eq!(of("ATTACH current_Date AS b"), expression("current_Date"));
        assert_eq!(
            of("ATTACH (SELECT 1 AS n) AS b"),
            expression("(SELECT 1 AS n)")
        );
    }

    #[test]
    fn names_of_files_and_databases_reach_the_engine_as_they_are() {
        let of = |sql| {
            super::with_names_as_they_are(sql)
                .map(|(text, words)| (text.trim_end().to_owned(), words.join(" ")))
        };
        let to = |text: &str, words: &str| Some((text.to_owned(), words.to_owned()));
        assert_eq!(
            of("ATTACH \"/Tmp/It's\" AS 'My\"Db';"),
            to("ATTACH DATABASE '/Tmp/It''s' AS \"My\"\"Db\"", "")
        );
        assert_eq!(
            of("attach Abc -- AS x\n as Db key 'k' -- end"),
            to("ATTACH DATABASE 'Abc' AS \"Db\" key 'k' -- end", "Abc Db")
        );
        assert_eq!(
            of("ATTACH ?1 AS :name"),
            to(
                "ATTACH DATABASE coalesce(CAST((?1\n) AS TEXT), '') AS lower(:name\n)",
                ""
            )
        );
        assert_eq!(of("DETACH DATABASE Db"), to("DETACH DATABASE \"Db\"", "Db"));
        assert_eq!(of("detach 'Db'"), to("DETACH DATABASE \"Db\"", ""));
        for other in [
            "SELECT 1",
            "ATTACH 'a'",
            "ATTACH AS b",
            "DETACH",
            "",
            "EXPLAIN DETACH a",
        ] {
            assert_eq!(of(other), None, "{other}");
        }
    }

    #[test]
    fn a_name_that_begins_with_file_stands_for_a_path() {
        assert_eq!(path_of("Dir/a b.db"), "Dir/a b.db");
        assert_eq!(
            path_of("file:Dir/a%20%C3%A9%2.db?mode=rwc#x"),
            "Dir/a é%2.db"
        );
        assert_eq!(path_of("file:///Dir/a.db"), "/Dir/a.db");
        assert_eq!(path_of("file://localhost/Dir/a.db"), "/Dir/a.db");
    }

    #[test]
    fn pragmas_that_the_engine_does_differently() {
        let instead = |sql: &str| match Kind::of(sql) {
            Kind::Pragma(pragma) => pragma.instead().map(|text| text.map(Cow::into_owned)),
            other => panic!("{sql}: {other:?}"),
        };
        for (sql, text) in [
            ("PRAGMA journal_mode", "SELECT ?1 AS journal_mode"),
            (
                "PRAGMA main.journal_mode = WAL",
                "SELECT ?1 AS journal_mode",
            ),
            (
                "PRAGMA locking_mode = NORMAL",
                "SELECT 'exclusive' AS locking_mode",
            ),
            ("PRAGMA query_only = On", "PRAGMA query_only = 1"),
            ("PRAGMA query_only('yes')", "PRAGMA query_only = 1"),
            ("PRAGMA query_only = 2", "PRAGMA query_only = 1"),
            ("PRAGMA query_only = off", "PRAGMA query_only = 0"),
            ("PRAGMA query_only = 0", "PRAGMA query_only = 0"),
            ("PRAGMA query_only = maybe", "PRAGMA query_only = 0"),
            ("PRAGMA secure_delete", "SELECT 0 AS secure_delete"),
            ("PRAGMA secure_delete = off", "SELECT 0 AS secure_delete"),
            (
                "PRAGMA Journal_Size_Limit = 1000",
                "SELECT -1 AS journal_size_limit",
            ),
            (
                "PRAGMA recursive_triggers",
                "SELECT 0 AS recursive_triggers",
            ),
            ("PRAGMA recursive_triggers = 0", NOTHING),
            (
                "PRAGMA user_version = '-7'",
                "PRAGMA \"main\".user_version = -7",
            ),
            (
                "PRAGMA aux.application_id(\"0x1F\")",
                "PRAGMA \"aux\".application_id = 31",
            ),
            ("PRAGMA encoding = \"UTF-8\"", NOTHING),
            ("PRAGMA nobody_knows_it = 1", NOTHING),
            ("PRAGMA main.Capture_Data_Changes_Conn('full')", NOTHING),
        ] {
            assert_eq!(instead(sql), Ok(Some(text.to_owned())), "{sql}");
        }
        for same in [
            "PRAGMA query_only",
            "PRAGMA encoding",
            "PRAGMA user_version = 7",
            "PRAGMA user_version = 'seven'",
            "PRAGMA foreign_keys = on",
            "PRAGMA Table_Info('t')",
        ] {
            assert_eq!(instead(same), Ok(None), "{same}");
        }
        for (sql, error) in [
            (
                "PRAGMA encoding = 'UTF-16le'",
                "OxiSQL writes texts only in UTF-8",
            ),
            (
                "PRAGMA secure_delete = FAST",
                "OxiSQL does not have PRAGMA secure_delete",
            ),
            (
                "PRAGMA Recursive_Triggers = ON",
                "OxiSQL does not have PRAGMA recursive_triggers",
            ),
            (
                "PRAGMA writable_schema(1)",
                "OxiSQL does not have PRAGMA writable_schema",
            ),
            (
                "PRAGMA data_version",
                "OxiSQL does not have PRAGMA data_version",
            ),
            (
                "PRAGMA key = 'secret'",
                "OxiSQL does not have PRAGMA key: it does not encrypt databases",
            ),
        ] {
            assert_eq!(instead(sql), Err(error.to_owned()), "{sql}");
        }
    }

    #[test]
    fn the_first_statement_ends_where_the_parser_says_so() {
        assert_eq!(first_statement("SELECT 1;"), None);
        assert_eq!(first_statement("SELECT 1; ;\n"), None);
        assert_eq!(first_statement("SELECT ';'"), Some("SELECT ';'".len()));
        let both = "SELECT 'é;'; SELECT 2";
        assert_eq!(
            first_statement(both).map(|end| both[end..].trim()),
            Some("SELECT 2")
        );
        let trigger =
            "CREATE TRIGGER a AFTER INSERT ON t BEGIN DELETE FROM u; DELETE FROM v; END; SELECT 1";
        assert_eq!(
            first_statement(trigger).map(|end| trigger[end..].trim()),
            Some("SELECT 1")
        );
        for end in [
            "END",
            "END -- of it; all",
            "END;",
            "END;;",
            "END; /* of it; */",
        ] {
            let one = format!(
                "CREATE TRIGGER a AFTER INSERT ON t BEGIN DELETE FROM u; DELETE FROM v; {end}"
            );
            assert!(
                first_statement(&one).is_none_or(|end| is_empty(&one[end..])),
                "{one}"
            );
        }
        assert_eq!(first_statement("SELEC 1; SELECT 2"), None);
        let comment = "SELECT 1 /* ; */; -- a;\nSELECT 2";
        assert_eq!(
            first_statement(comment).map(|end| &comment[end..]),
            Some(" -- a;\nSELECT 2")
        );
    }

    #[test]
    fn names_of_parameters_that_the_engine_does_not_know() {
        for same in [
            "SELECT 1",
            "SELECT :name, @1, $a::b, $a::1, ?1",
            "SELECT '#id', \"#id\", `:1`, [#1] /* #id */ -- :1",
            "SELECT '$[#-1]' -> '$[#-1]', # , : ",
        ] {
            assert!(
                matches!(with_readable_names(same), Cow::Borrowed(_)),
                "{same}"
            );
        }
        let changed = with_readable_names("SELECT #id,:1,'#id',(#é2) -- #id");
        assert_eq!(changed, "SELECT :＃id,:：1,'#id',(:＃é2) -- #id");
        for name in ["#id", ":1", ":id", "@1", "$a::b", "?7", "?"] {
            let readable = with_readable_names(name).into_owned();
            assert_eq!(parameter_name(readable), name);
        }
    }

    #[test]
    fn tables_with_autoincrement() {
        assert!(creates_a_counter(
            "create table t(id integer primary key AutoIncrement)"
        ));
        assert!(!creates_a_counter("CREATE TABLE t(id INTEGER PRIMARY KEY)"));
        assert!(!creates_a_counter(
            "CREATE TABLE t(a DEFAULT 'autoincrement')"
        ));
        assert!(!creates_a_counter("SELECT 1 AS autoincrement"));
    }

    #[test]
    fn a_text_without_a_statement_is_recognised() {
        assert!(is_empty(""));
        assert!(is_empty(" ;; -- SELECT 1\n/* SELECT 2; */ ;"));
        assert!(is_empty("-- only a comment"));
        assert!(!is_empty("SELECT 1"));
        assert!(!is_empty("é"));
        assert!(!is_empty("'"));
    }
}
