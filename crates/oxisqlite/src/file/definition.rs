//! What the text of a definition says by the rules of SQLite: which columns a table has, how it stores their values, which
//! indexes come with it by themselves.
//!
//! The engine has a reader of its own for these texts. This one is for files that the engine cannot open, and it follows
//! SQLite where the engine does not: `INTEGER(11) PRIMARY KEY` is no other name for the rowid.

use crate::sql::{Change, Token, Tokens};
use std::ops::Range;

/// How a column stores a value that is given in another type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Affinity {
    /// As it is.
    Blob,
    Text,
    Numeric,
    Integer,
    Real,
}

impl Affinity {
    /// By the declared type, without quotes around it.
    pub(crate) fn of(declared: &str) -> Self {
        let declared = declared.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| declared.contains(word));
        if declared.is_empty() {
            Affinity::Blob
        } else if has(&["int"]) {
            Affinity::Integer
        } else if has(&["char", "clob", "text"]) {
            Affinity::Text
        } else if has(&["blob"]) {
            Affinity::Blob
        } else if has(&["real", "floa", "doub"]) {
            Affinity::Real
        } else {
            Affinity::Numeric
        }
    }

    pub(crate) fn is_numeric(self) -> bool {
        matches!(self, Affinity::Numeric | Affinity::Integer | Affinity::Real)
    }
}

/// The rules for the order of texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Collation {
    Binary,
    /// The letters of ASCII without regard to capitals.
    NoCase,
    /// Without the blanks at the end.
    RTrim,
}

impl Collation {
    pub(crate) fn of(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "binary" => Some(Collation::Binary),
            "nocase" => Some(Collation::NoCase),
            "rtrim" => Some(Collation::RTrim),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Generated {
    /// Computed when it is read, and not in the row.
    Virtual,
    Stored,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Column {
    pub(crate) name: String,
    /// From its name up to the comma or the bracket behind it.
    place: Range<usize>,
    /// Where the type stands in the text; empty right behind the name if there is none.
    pub(crate) declared: Range<usize>,
    pub(crate) affinity: Affinity,
    pub(crate) collation: Collation,
    pub(crate) not_null: bool,
    pub(crate) generated: Option<Generated>,
    /// Where its clauses `COLLATE`, `DEFAULT` and `AS` stand: what a value of the column depends on.
    pub(crate) clauses: Vec<Range<usize>>,
    /// The `DESC` of `PRIMARY KEY DESC`.
    descending: Option<Range<usize>>,
}

/// A column of an index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Part {
    pub(crate) term: Term,
    pub(crate) collation: Collation,
    pub(crate) descending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Term {
    /// The number of a column in the table.
    Column(usize),
    /// Where an expression stands in the text. Only the engine can work it out.
    Expression(Range<usize>),
}

impl Part {
    pub(crate) fn column(&self) -> Option<usize> {
        match self.term {
            Term::Column(column) => Some(column),
            Term::Expression(_) => None,
        }
    }
}

/// An index that belongs to a `PRIMARY KEY` or a `UNIQUE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Key {
    pub(crate) parts: Vec<Part>,
    pub(crate) primary: bool,
    /// Where the word behind `ON CONFLICT` stands.
    pub(crate) conflict: Option<Range<usize>>,
}

/// The `UNIQUE`s of a table. OxiSQL up to 0.4.1 left out only some of those over the same columns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Uniques {
    /// How many there are, and over how many different sets of columns.
    pub(crate) all: usize,
    pub(crate) different: usize,
}

/// `CREATE TABLE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Table {
    /// Where its name stands, without the one of the database.
    pub(crate) name: Range<usize>,
    /// Where the bracket behind its columns ends, and where the options behind it do.
    pub(crate) end: Range<usize>,
    pub(crate) columns: Vec<Column>,
    /// The column that is another name for the rowid.
    pub(crate) rowid: Option<usize>,
    /// The `PRIMARY KEY` over one column whose declared type begins with the word INTEGER, whatever stands behind it: OxiSQL
    /// up to 0.4.1 took it for the rowid.
    pub(crate) integer_key: Option<usize>,
    /// The indexes that it has by itself, in the order of their numbers.
    pub(crate) keys: Vec<Key>,
    pub(crate) uniques: Uniques,
    /// The key of a table `WITHOUT ROWID`. Its number among the others is that of its place in `keys`.
    pub(crate) without_rowid: bool,
    pub(crate) strict: bool,
    pub(crate) autoincrement: bool,
    pub(crate) extras: Vec<Extra>,
}

/// A clause that the parser of the engine does not read where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Extra {
    pub(crate) place: Range<usize>,
    pub(crate) meaning: Meaning,
}

/// What such a clause says. Foreign keys are counted from the beginning of the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Meaning {
    /// Nothing: `CONSTRAINT name` that names none, `ON CONFLICT ..` behind the `CHECK` of a table, `NULL` behind `NOT NULL`.
    Nothing,
    /// `DEFERRABLE ..` that does not stand right behind a foreign key: `email TEXT UNIQUE DEFERRABLE INITIALLY DEFERRED`. It belongs
    /// to the last one before it all the same. Whether that is only checked at the end of a transaction.
    Deferral(Option<usize>, bool),
    /// `NOT NULL ..` right behind this foreign key, and the place of the last word of its `ON CONFLICT ..`.
    NotNull(usize, Option<Range<usize>>),
    /// The column with this number is called `without`, and the parser waits for `WITHOUT ROWID`.
    Name(usize),
}

/// `CREATE INDEX`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Index {
    pub(crate) unique: bool,
    pub(crate) parts: Vec<Part>,
    /// Where the condition behind `WHERE` stands.
    pub(crate) condition: Option<Range<usize>>,
}

struct Reader<'a> {
    sql: &'a str,
    tokens: Vec<(Token<'a>, Range<usize>)>,
    at: usize,
}

/// These words begin a constraint, so they end the type of a column.
const CONSTRAINTS: [&str; 11] = [
    "constraint",
    "default",
    "null",
    "not",
    "primary",
    "unique",
    "check",
    "references",
    "collate",
    "as",
    "deferrable",
];

impl<'a> Reader<'a> {
    fn new(sql: &'a str) -> Self {
        let mut rest = Tokens::of(sql);
        let mut tokens = Vec::new();
        while let Some(token) = rest.next() {
            let end = sql.len() - rest.rest().len();
            tokens.push((token, end - token.length()..end));
        }
        Self { sql, tokens, at: 0 }
    }

    fn peek(&self) -> Option<Token<'a>> {
        self.tokens.get(self.at).map(|(token, _)| *token)
    }

    fn next(&mut self) -> Option<Token<'a>> {
        let token = self.peek()?;
        self.at += 1;
        Some(token)
    }

    fn is_word(&self, ahead: usize, word: &str) -> bool {
        matches!(self.tokens.get(self.at + ahead), Some((Token::Word(w), _)) if w.eq_ignore_ascii_case(word))
    }

    fn word(&mut self, word: &str) -> bool {
        let is = self.is_word(0, word);
        self.at += usize::from(is);
        is
    }

    fn one_of(&mut self, words: &[&str]) -> bool {
        words.iter().any(|word| self.word(word))
    }

    fn sign(&mut self, sign: char) -> bool {
        let is = self.peek() == Some(Token::Sign(sign));
        self.at += usize::from(is);
        is
    }

    /// A name, with or without quotes.
    fn name(&mut self) -> Option<String> {
        self.next()?.text()
    }

    /// Where the next token begins.
    fn start(&self) -> usize {
        self.tokens
            .get(self.at)
            .map_or(self.sql.len(), |(_, place)| place.start)
    }

    /// Where the last token ended.
    fn end(&self) -> usize {
        self.at
            .checked_sub(1)
            .and_then(|last| self.tokens.get(last))
            .map_or(0, |(_, place)| place.end)
    }

    /// Everything up to the bracket that closes the one that opens here.
    fn brackets(&mut self) -> Option<()> {
        if !self.sign('(') {
            return None;
        }
        let mut depth = 1;
        while depth > 0 {
            match self.next()? {
                Token::Sign('(') => depth += 1,
                Token::Sign(')') => depth -= 1,
                _ => {}
            }
        }
        Some(())
    }

    /// `CREATE .. (`, up to the bracket; the words before the name. The name is the last token before it.
    fn head(&mut self, what: &str) -> Option<Vec<String>> {
        if !self.word("create") {
            return None;
        }
        let mut words = Vec::new();
        while !self.word(what) {
            match self.next()? {
                Token::Word(word) => words.push(word.to_ascii_lowercase()),
                _ => return None,
            }
        }
        if self.is_word(0, "if") && self.is_word(1, "not") {
            self.at += 3;
        }
        self.name()?;
        if self.sign('.') {
            self.name()?;
        }
        Some(words)
    }

    /// `ON CONFLICT ..`, which has no part in the form of the file: where its last word stands.
    fn conflict(&mut self) -> Option<Option<Range<usize>>> {
        if !(self.is_word(0, "on") && self.is_word(1, "conflict")) {
            return Some(None);
        }
        self.at += 2;
        let start = self.start();
        self.one_of(&["abort", "fail", "ignore", "replace", "rollback"])
            .then(|| Some(start..self.end()))
    }

    /// The type of a column.
    fn declared(&mut self) -> Option<Range<usize>> {
        let start = self.start();
        let before = self.at;
        loop {
            match self.peek() {
                Some(Token::Word(word)) => {
                    let computed =
                        word.eq_ignore_ascii_case("generated") && self.is_word(1, "always");
                    if computed || CONSTRAINTS.iter().any(|c| word.eq_ignore_ascii_case(c)) {
                        break;
                    }
                }
                Some(Token::Quoted(_)) => {}
                _ => break,
            }
            self.at += 1;
        }
        if self.at == before {
            let end = self.end();
            return Some(end..end);
        }
        if self.peek() == Some(Token::Sign('(')) {
            self.brackets()?;
        }
        Some(start..self.end())
    }

    /// The value of `DEFAULT`.
    fn default(&mut self) -> Option<()> {
        if self.peek() == Some(Token::Sign('(')) {
            return self.brackets();
        }
        let signed = self.sign('-') || self.sign('+');
        let start = self.start();
        let first = self.next()?;
        let text = self.sql.get(start..)?;
        let length = match first {
            Token::Word(word) if word.eq_ignore_ascii_case("x") && text[1..].starts_with('\'') => {
                self.next()?; // x'00ff'
                return Some(());
            }
            Token::Word(word) if word.starts_with(|c: char| c.is_ascii_digit()) => {
                number_length(text)
            }
            Token::Sign('.') => number_length(text),
            Token::Sign(_) => return None,
            // Behind a sign stands a value, and `"x"` is a name.
            Token::Quoted(quoted) if signed && !quoted.starts_with('\'') => return None,
            _ => return Some(()),
        };
        // The tokens know no fractions.
        while self
            .tokens
            .get(self.at)
            .is_some_and(|(_, place)| place.start < start + length)
        {
            self.at += 1;
        }
        Some(())
    }

    /// `REFERENCES ..`, up to its end: whether that is `DEFERRABLE ..`.
    fn reference(&mut self) -> Option<bool> {
        self.name()?;
        if self.peek() == Some(Token::Sign('(')) {
            self.brackets()?;
        }
        loop {
            if self.word("on") {
                self.next()?;
                match self.one_of(&["set", "no"]) {
                    true => self.next()?,
                    false => self.next()?,
                };
            } else if self.word("match") {
                self.name()?;
            } else {
                break;
            }
        }
        let is = self.is_deferrable();
        self.deferrable().map(|_| is)
    }

    fn is_deferrable(&self) -> bool {
        self.is_word(0, "deferrable") || self.is_word(0, "not") && self.is_word(1, "deferrable")
    }

    /// `[NOT] DEFERRABLE [INITIALLY ..]`, if it stands here: whether something is deferred by it.
    fn deferrable(&mut self) -> Option<bool> {
        let not = self.is_deferrable() && self.word("not");
        if !(self.word("deferrable") && self.word("initially")) {
            return Some(false);
        }
        let deferred = self.word("deferred");
        (deferred || self.word("immediate")).then_some(deferred && !not)
    }

    /// `COLLATE ..`, if it stands here.
    fn collation(&mut self) -> Option<Option<Collation>> {
        match self.word("collate") {
            true => Some(Some(Collation::of(&self.name()?)?)),
            false => Some(None),
        }
    }

    /// The columns of an index in brackets.
    fn parts(&mut self, columns: &[Column]) -> Option<Vec<Part>> {
        if !self.sign('(') {
            return None;
        }
        let mut parts = Vec::new();
        loop {
            parts.push(self.part(columns)?);
            match self.next()? {
                Token::Sign(',') => {}
                Token::Sign(')') => return Some(parts),
                _ => return None,
            }
        }
    }

    fn part(&mut self, columns: &[Column]) -> Option<Part> {
        let (begin, start) = (self.at, self.start());
        let mut term = match self.name_in_brackets() {
            Some(name) => columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(&name))
                .map(Term::Column),
            None => None,
        };
        if term.is_none() {
            // Anything else that `COLLATE` can belong to: one value, or a call.
            self.at = begin;
            match self.peek()? {
                Token::Sign('(') => self.brackets()?,
                _ => {
                    self.at += 1;
                    if self.peek() == Some(Token::Sign('(')) {
                        self.brackets()?;
                    }
                }
            }
            term = Some(Term::Expression(start..self.end()));
        }
        let mut collation = self.collation()?;
        if !self.ends_part() {
            // An expression of several values. A `COLLATE` in it belongs to its last one.
            self.at = begin;
            while !self.ends_part() {
                match self.peek()? {
                    Token::Sign('(') => self.brackets()?,
                    _ => self.at += 1,
                }
            }
            term = Some(Term::Expression(start..self.end()));
            collation = None;
        }
        let term = term?;
        let descending = !self.word("asc") && self.word("desc");
        let own = match &term {
            Term::Column(column) => columns[*column].collation,
            Term::Expression(_) => Collation::Binary,
        };
        Some(Part {
            term,
            collation: collation.unwrap_or(own),
            descending,
        })
    }

    /// Behind here stands no more of an expression.
    fn ends_part(&self) -> bool {
        let order = |ahead| {
            matches!(
                self.tokens.get(self.at + ahead),
                None | Some((Token::Sign(',' | ')'), _))
            )
        };
        order(0) || (self.is_word(0, "asc") || self.is_word(0, "desc")) && order(1)
    }

    /// A name, perhaps with brackets around it.
    fn name_in_brackets(&mut self) -> Option<String> {
        let mut depth = 0;
        while self.sign('(') {
            depth += 1;
        }
        // These are values, also where a column has such a name.
        let values = ["null", "current_date", "current_time", "current_timestamp"];
        let is_value = |word: &str| {
            word.starts_with(|c: char| c.is_ascii_digit() || c == '$')
                || values.iter().any(|value| word.eq_ignore_ascii_case(value))
        };
        if matches!(self.peek(), Some(Token::Word(word)) if is_value(word)) {
            return None;
        }
        let name = self.name()?;
        (0..depth).all(|_| self.sign(')')).then_some(name)
    }
}

/// The length of the number at the beginning of the text.
fn number_length(text: &str) -> usize {
    let bytes = text.as_bytes();
    let run = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
            .count()
    };
    let mut length = run(0);
    if bytes.get(length) == Some(&b'.') {
        length += 1;
        length += run(length);
    }
    let hexadecimal = text.starts_with("0x") || text.starts_with("0X");
    let exponent = !hexadecimal && length > 0 && matches!(bytes[length - 1], b'e' | b'E');
    if exponent && matches!(bytes.get(length), Some(b'+' | b'-')) {
        length += 1;
        length += run(length);
    }
    length
}

/// A name of a type without its quotes.
fn dequoted(text: &str) -> &str {
    let closing = match text.as_bytes().first() {
        Some(quote @ (b'\'' | b'"' | b'`')) => *quote as char,
        Some(b'[') => ']',
        _ => return text,
    };
    text[1..].split(closing).next().unwrap_or_default()
}

impl Table {
    /// `None`: the text is not one that SQLite would have taken, or it uses something that only its writer knew.
    pub(crate) fn of(sql: &str) -> Option<Self> {
        let (making, places, without_rowid, strict) = Self::read(sql)?;
        making.table(sql, places, without_rowid, strict)
    }

    /// What stands in the text, where its name and its options are, and whether these are `WITHOUT ROWID` and `STRICT`.
    fn read(sql: &str) -> Option<(Making, Places, bool, bool)> {
        let mut reader = Reader::new(sql);
        reader.head("table")?;
        let name = reader.tokens.get(reader.at.checked_sub(1)?)?.1.clone();
        if !reader.sign('(') {
            return None;
        }
        let mut making = Making::default();
        loop {
            let constraint = ["constraint", "primary", "unique", "check", "foreign"];
            if !constraint.iter().any(|word| reader.is_word(0, word)) {
                if !making.keys_of_table.is_empty() {
                    return None;
                }
                making.column(&mut reader)?;
            } else {
                while constraint.iter().any(|word| reader.is_word(0, word)) {
                    making.constraint(&mut reader)?;
                }
            }
            match reader.next()? {
                Token::Sign(',') => {}
                Token::Sign(')') => break,
                _ => return None,
            }
        }
        let (mut without_rowid, mut strict) = (false, false);
        let mut end = reader.end()..reader.end();
        while let Some(token) = reader.next() {
            match token {
                Token::Sign(',' | ';') => continue,
                Token::Word(word) if word.eq_ignore_ascii_case("without") => {
                    without_rowid = reader.word("rowid").then_some(true)?;
                }
                Token::Word(word) if word.eq_ignore_ascii_case("strict") => strict = true,
                _ => return None,
            }
            end.end = reader.end();
        }
        Some((making, (name, end), without_rowid, strict))
    }

    /// The text with one key over several columns, if it has a `PRIMARY KEY` behind each of them. OxiSQL up to 0.4.1 wrote it
    /// so at an `ADD COLUMN` or `DROP COLUMN`, and SQLite refuses such a file.
    pub(crate) fn with_one_key(sql: &str) -> Option<String> {
        let (making, ..) = Self::read(sql)?;
        let keys: Vec<_> = making.keys.iter().filter(|key| key.primary).collect();
        if keys.len() < 2 || keys.iter().any(|key| key.of_table) || making.autoincrement {
            return None;
        }
        let (mut text, mut at, mut names) = (String::new(), 0, Vec::new());
        for key in &keys {
            text.push_str(sql.get(at..key.place.start)?.trim_end());
            at = key.place.end;
            let (name, ..) = key.names.first()?;
            let column = making.columns.iter().find(|column| column.name == *name)?;
            let written = sql.get(column.place.start..column.declared.start)?;
            names.push(written.trim());
        }
        let end = making.columns.last()?.place.end.max(at);
        text.push_str(sql.get(at..end)?.trim_end());
        let conflict = keys.iter().find_map(|key| key.conflict.clone());
        let conflict = match conflict {
            Some(place) => format!(" ON CONFLICT {}", sql.get(place)?.trim()),
            None => String::new(),
        };
        text.push_str(&format!(", PRIMARY KEY ({}){conflict}", names.join(", ")));
        text.push_str(sql.get(end..)?);
        Some(text)
    }

    /// The columns of the `PRIMARY KEY`.
    pub(crate) fn primary_key(&self) -> Vec<usize> {
        let key = self.keys.iter().find(|key| key.primary);
        let of_key = key
            .into_iter()
            .flat_map(|key| key.parts.iter().filter_map(Part::column));
        self.rowid.into_iter().chain(of_key).collect()
    }

    /// The text of the same table with a rowid. Its key takes the same values, and has an index.
    pub(crate) fn with_rowid(&self, sql: &str) -> Option<String> {
        let key = self.primary_key();
        if !self.without_rowid || self.autoincrement || key.is_empty() {
            return None;
        }
        let mut changes: Vec<(Range<usize>, String)> = Vec::new();
        for number in &key {
            let column = self.columns.get(*number)?;
            let declared = dequoted(self.declared(sql, *number));
            if key.len() == 1 && declared.eq_ignore_ascii_case("integer") {
                changes.push((column.declared.clone(), "INT".to_owned())); // no other name for the rowid
            }
            if !column.not_null {
                changes.push((
                    column.declared.end..column.declared.end,
                    " NOT NULL".to_owned(),
                ));
            }
        }
        changes.push((
            self.end.clone(),
            if self.strict { " STRICT" } else { "" }.to_owned(),
        ));
        changes.sort_by_key(|(place, _)| (place.start, place.end));
        let (mut text, mut at) = (String::new(), 0);
        for (place, new) in changes {
            text.push_str(sql.get(at..place.start)?);
            text.push_str(&new);
            at = place.end;
        }
        text.push_str(sql.get(at..)?);
        Some(text)
    }

    /// The text with the comma between `WITHOUT ROWID` and `STRICT`, if it lacks it: OxiSQL up to 0.4.1 wrote none.
    pub(crate) fn with_comma(&self, sql: &str) -> Option<String> {
        let options = sql.get(self.end.clone())?;
        if !(self.without_rowid && self.strict) || options.contains(',') {
            return None;
        }
        Some(format!(
            "{} WITHOUT ROWID, STRICT{}",
            sql.get(..self.end.start)?,
            sql.get(self.end.end..)?
        ))
    }

    /// What SQLite writes into the schema for this statement.
    pub(crate) fn stored(&self, sql: &str) -> Option<String> {
        Some(format!(
            "CREATE TABLE {}",
            sql.get(self.name.start..self.end.end)?
        ))
    }

    /// The text after `ALTER TABLE .. ADD COLUMN` or `DROP COLUMN`, as SQLite writes it: the rest stays as it is.
    pub(crate) fn changed(sql: &str, change: &Change) -> Option<String> {
        let mut table = Self::of(sql)?;
        let place = |number: usize| table.columns.get(number).map(|column| column.place.clone());
        let (cut, more) = match change {
            Change::Add(definition) => {
                let end = table.columns.last()?.place.end;
                (end..end, format!(", {definition}"))
            }
            Change::Drop(name) => {
                let number = table
                    .columns
                    .iter()
                    .position(|column| column.name.eq_ignore_ascii_case(name))?;
                let cut = match place(number + 1) {
                    Some(next) => place(number)?.start..next.start,
                    None => place(number.checked_sub(1)?)?.end..place(number)?.end,
                };
                (cut, String::new())
            }
            // Its name can be in many places of the text.
            Change::Rename(_) => return None,
        };
        let text = format!("{}{more}{}", sql.get(..cut.start)?, sql.get(cut.end..)?);
        // Whoever reads the new text has to find the same keys in the same order.
        let new = Self::of(&text)?;
        if let Change::Drop(name) = change {
            let number = table
                .columns
                .iter()
                .position(|column| column.name.eq_ignore_ascii_case(name))?;
            table.columns.remove(number);
            for part in table.keys.iter_mut().flat_map(|key| &mut key.parts) {
                match &mut part.term {
                    Term::Column(column) if *column == number => return None,
                    Term::Column(column) => *column -= usize::from(*column > number),
                    Term::Expression(_) => return None,
                }
            }
            table.rowid = table
                .rowid
                .map(|column| column - usize::from(column > number));
        }
        let count = table.columns.len() + usize::from(matches!(change, Change::Add(_)));
        let same = |(old, new): (&Key, &Key)| old.parts == new.parts && old.primary == new.primary;
        let all = new.columns.len() == count
            && new
                .columns
                .iter()
                .zip(&table.columns)
                .all(|(new, old)| new.name == old.name)
            && new.keys.len() == table.keys.len()
            && table.keys.iter().zip(&new.keys).all(same)
            && (new.rowid, new.strict, new.without_rowid)
                == (table.rowid, table.strict, table.without_rowid);
        all.then_some(text)
    }

    /// The text with another type for one column.
    pub(crate) fn with_type(&self, sql: &str, column: usize, declared: &str) -> Option<String> {
        let place = &self.columns.get(column)?.declared;
        let blank = if place.is_empty() { " " } else { "" };
        Some(format!(
            "{}{blank}{declared}{}",
            sql.get(..place.start)?,
            sql.get(place.end..)?
        ))
    }

    /// The text without the `DESC` of `PRIMARY KEY DESC`.
    pub(crate) fn without_descending(&self, sql: &str, column: usize) -> Option<String> {
        let place = self.columns.get(column)?.descending.as_ref()?;
        let before = sql.get(..place.start)?.trim_end();
        Some(format!("{before}{}", sql.get(place.end..)?))
    }

    /// The declared type of a column, as it is written.
    pub(crate) fn declared<'a>(&self, sql: &'a str, column: usize) -> &'a str {
        let place = self
            .columns
            .get(column)
            .map(|column| column.declared.clone());
        place.and_then(|place| sql.get(place)).unwrap_or_default()
    }
}

/// Where the name of a table stands, and its options.
type Places = (Range<usize>, Range<usize>);

/// A key before it is known which columns there are.
struct Wanted {
    names: Vec<(String, Option<Collation>, bool)>,
    primary: bool,
    conflict: Option<Range<usize>>,
    /// It stands behind the columns, and not in one.
    of_table: bool,
    /// The whole clause.
    place: Range<usize>,
}

#[derive(Default)]
struct Making {
    columns: Vec<Column>,
    keys: Vec<Wanted>,
    keys_of_table: Vec<()>,
    autoincrement: bool,
    foreign_keys: usize,
    extras: Vec<Extra>,
}

impl Making {
    fn column(&mut self, reader: &mut Reader) -> Option<()> {
        let begin = reader.start();
        let name = reader.name()?;
        let place = begin..reader.end();
        // The parser takes the one for `WITHOUT ROWID` behind a comma, the other for a clause of the column if `ALWAYS` follows.
        let is = |word: &str| {
            reader
                .sql
                .get(place.clone())
                .is_some_and(|name| name.eq_ignore_ascii_case(word))
        };
        if is("generated") || is("without") && !self.columns.is_empty() {
            self.extras.push(Extra {
                place,
                meaning: Meaning::Name(self.columns.len()),
            });
        }
        let declared = reader.declared()?;
        let affinity = Affinity::of(dequoted(reader.sql.get(declared.clone())?));
        let mut column = Column {
            name,
            place: begin..begin,
            declared,
            affinity,
            collation: Collation::Binary,
            not_null: false,
            generated: None,
            clauses: Vec::new(),
            descending: None,
        };
        // Behind `REFERENCES ..` the parser of the engine takes every `NOT` for the first word of `NOT DEFERRABLE`.
        let mut refers = false;
        loop {
            let start = reader.start();
            let mut meaning = None;
            let referred = std::mem::take(&mut refers);
            if reader.word("constraint") {
                reader.name()?;
                meaning = (reader.is_word(0, "constraint") || reader.is_deferrable())
                    .then_some(Meaning::Nothing);
            } else if reader.word("default") {
                reader.default()?;
                column.clauses.push(start..reader.end());
            } else if reader.is_deferrable() {
                let deferred = reader.deferrable()?;
                meaning = Some(Meaning::Deferral(
                    self.foreign_keys.checked_sub(1),
                    deferred,
                ));
            } else if reader.word("not") {
                reader.word("null").then_some(())?;
                column.not_null = true;
                let conflict = reader.conflict()?;
                meaning = self
                    .foreign_keys
                    .checked_sub(1)
                    .filter(|_| referred)
                    .map(|key| Meaning::NotNull(key, conflict));
            } else if reader.word("null") {
                reader.conflict()?;
                // It takes no `NOT NULL` back.
                meaning = column.not_null.then_some(Meaning::Nothing);
            } else if reader.word("primary") {
                reader.word("key").then_some(())?;
                let place = reader.start();
                let descending = !reader.word("asc") && reader.word("desc");
                if descending {
                    column.descending = Some(place..reader.end());
                }
                let conflict = reader.conflict()?;
                self.autoincrement |= reader.word("autoincrement");
                self.want(
                    &column.name,
                    true,
                    descending,
                    conflict,
                    start..reader.end(),
                );
            } else if reader.word("unique") {
                let conflict = reader.conflict()?;
                self.want(&column.name, false, false, conflict, start..reader.end());
            } else if reader.word("check") {
                reader.brackets()?;
                reader.conflict()?;
            } else if reader.word("references") {
                refers = !reader.reference()?;
                self.foreign_keys += 1;
            } else if let Some(collation) = reader.collation()? {
                column.collation = collation;
                column.clauses.push(start..reader.end());
            } else if reader.is_word(0, "generated") || reader.is_word(0, "as") {
                if reader.word("generated") && !reader.word("always") {
                    return None;
                }
                reader.word("as").then_some(())?;
                reader.brackets()?;
                column.generated = Some(match reader.word("stored") {
                    true => Generated::Stored,
                    false => Generated::Virtual,
                });
                reader.word("virtual");
                column.clauses.push(start..reader.end());
            } else {
                break;
            }
            if let Some(meaning) = meaning {
                refers = referred;
                self.extras.push(Extra {
                    place: start..reader.end(),
                    meaning,
                });
            }
        }
        column.place.end = reader.start();
        self.columns.push(column);
        Some(())
    }

    fn want(
        &mut self,
        column: &str,
        primary: bool,
        descending: bool,
        conflict: Option<Range<usize>>,
        place: Range<usize>,
    ) {
        let names = vec![(column.to_owned(), None, descending)];
        self.keys.push(Wanted {
            names,
            primary,
            conflict,
            of_table: false,
            place,
        });
    }

    fn constraint(&mut self, reader: &mut Reader) -> Option<()> {
        self.keys_of_table.push(());
        let comma = reader
            .at
            .checked_sub(1)
            .and_then(|at| reader.tokens.get(at))
            .filter(|(token, _)| *token == Token::Sign(','));
        let comma = comma.map(|(_, place)| place.start);
        let start = reader.start();
        if reader.is_word(0, "constraint") {
            let mut last = start;
            while reader.is_word(0, "constraint") {
                last = reader.start();
                reader.at += 1;
                reader.name()?;
            }
            // Only the last one can be the name of anything. Without it one of the commas around it is too many.
            let place = match reader.peek() {
                Some(Token::Sign(',' | ')')) => comma.unwrap_or(start)..reader.end(),
                _ => start..last,
            };
            if !place.is_empty() {
                self.extras.push(Extra {
                    place,
                    meaning: Meaning::Nothing,
                });
            }
            return Some(());
        }
        if reader.word("check") {
            reader.brackets()?;
            let start = reader.start();
            if reader.conflict()?.is_some() {
                self.extras.push(Extra {
                    place: start..reader.end(),
                    meaning: Meaning::Nothing,
                });
            }
            return Some(());
        }
        if reader.word("foreign") {
            reader.word("key").then_some(())?;
            reader.brackets()?;
            reader.word("references").then_some(())?;
            self.foreign_keys += 1;
            return reader.reference().map(|_| ());
        }
        let primary = reader.word("primary");
        if primary {
            reader.word("key").then_some(())?;
        } else {
            reader.word("unique").then_some(())?;
        }
        if !reader.sign('(') {
            return None;
        }
        let mut names = Vec::new();
        loop {
            let name = reader.name()?;
            let collation = reader.collation()?;
            let descending = !reader.word("asc") && reader.word("desc");
            names.push((name, collation, descending));
            self.autoincrement |= reader.word("autoincrement");
            match reader.next()? {
                Token::Sign(',') => {}
                Token::Sign(')') => break,
                _ => return None,
            }
        }
        let conflict = reader.conflict()?;
        self.keys.push(Wanted {
            names,
            primary,
            conflict,
            of_table: true,
            place: start..reader.end(),
        });
        Some(())
    }

    fn table(
        self,
        sql: &str,
        (name, end): (Range<usize>, Range<usize>),
        without_rowid: bool,
        strict: bool,
    ) -> Option<Table> {
        let Self {
            mut columns,
            keys: wanted,
            autoincrement,
            extras,
            ..
        } = self;
        if strict {
            // A column of the type ANY keeps every value as it is.
            for column in &mut columns {
                if sql
                    .get(column.declared.clone())?
                    .eq_ignore_ascii_case("any")
                {
                    column.affinity = Affinity::Blob;
                }
            }
        }
        if wanted.iter().filter(|key| key.primary).count() > 1 {
            return None;
        }
        let (mut rowid, mut integer_key) = (None, None);
        let mut keys: Vec<Key> = Vec::new();
        let (mut sets, mut uniques) = (Vec::new(), 0);
        let mut late = None;
        for Wanted {
            names,
            primary,
            conflict,
            of_table,
            ..
        } in wanted
        {
            let mut parts = Vec::new();
            for (name, collation, descending) in names {
                let column = columns
                    .iter()
                    .position(|c| c.name.eq_ignore_ascii_case(&name))?;
                let collation = collation.unwrap_or(columns[column].collation);
                parts.push(Part {
                    term: Term::Column(column),
                    collation,
                    descending,
                });
            }
            if !primary {
                let mut set: Vec<_> = parts.iter().filter_map(Part::column).collect();
                set.sort_unstable();
                set.dedup();
                uniques += 1;
                if !sets.contains(&set) {
                    sets.push(set);
                }
            }
            if let (true, [part]) = (primary, parts.as_slice()) {
                let column = part.column()?;
                let declared = sql.get(columns[column].declared.clone())?;
                let first = Reader::new(declared).next();
                if matches!(first, Some(Token::Word(word)) if word.eq_ignore_ascii_case("integer"))
                {
                    integer_key = Some(column);
                }
                if dequoted(declared).eq_ignore_ascii_case("integer")
                    && (of_table || !part.descending)
                {
                    if without_rowid {
                        late = Some(Key {
                            parts,
                            primary,
                            conflict,
                        });
                    } else {
                        rowid = Some(column);
                    }
                    continue;
                }
            }
            add(
                &mut keys,
                Key {
                    parts,
                    primary,
                    conflict,
                },
            );
        }
        if let Some(key) = late {
            add(&mut keys, key);
        }
        Some(Table {
            name,
            end,
            columns,
            rowid,
            integer_key,
            keys,
            uniques: Uniques {
                all: uniques,
                different: sets.len(),
            },
            without_rowid,
            strict,
            autoincrement,
            extras,
        })
    }
}

/// The same columns once more need no index of their own.
fn add(keys: &mut Vec<Key>, new: Key) {
    let same = |old: &&mut Key| {
        let pairs = old.parts.iter().zip(&new.parts);
        old.parts.len() == new.parts.len()
            && pairs
                .into_iter()
                .all(|(a, b)| a.term == b.term && a.collation == b.collation)
    };
    match keys.iter_mut().find(same) {
        Some(old) => {
            old.primary |= new.primary;
            old.conflict = old.conflict.take().or(new.conflict);
        }
        None => keys.push(new),
    }
}

impl Index {
    /// `None`: the text is not one of an index.
    pub(crate) fn of(sql: &str, columns: &[Column]) -> Option<Self> {
        let mut reader = Reader::new(sql);
        let words = reader.head("index")?;
        reader.word("on").then_some(())?;
        reader.name()?;
        let parts = reader.parts(columns)?;
        let condition = match reader.next() {
            None | Some(Token::Sign(';')) => None,
            Some(Token::Word(word)) if word.eq_ignore_ascii_case("where") => {
                let start = reader.start();
                while !matches!(reader.peek(), None | Some(Token::Sign(';'))) {
                    reader.at += 1;
                }
                Some(start..reader.end())
            }
            _ => return None,
        };
        Some(Self {
            unique: words.iter().any(|word| word == "unique"),
            parts,
            condition,
        })
    }
}

/// What the text says between the brackets of `CREATE INDEX name ON table (..)`, if it begins exactly so, without any quotes:
/// this is how OxiSQL up to 0.4.1 has written it, also where a name needs quotes.
pub(crate) fn bare_columns<'a>(sql: &'a str, name: &str, table: &str) -> Option<&'a str> {
    let rest = sql.strip_prefix("CREATE ")?;
    let rest = rest.strip_prefix("UNIQUE ").unwrap_or(rest);
    let rest = rest.strip_prefix("INDEX ")?.strip_prefix(name)?;
    let rest = rest.strip_prefix(" ON ")?.strip_prefix(table)?;
    rest.strip_prefix(" (")?.strip_suffix(')')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(sql: &str) -> Option<(Option<usize>, Vec<Vec<usize>>)> {
        let table = Table::of(sql)?;
        let columns = |key: &Key| key.parts.iter().filter_map(Part::column).collect();
        Some((table.rowid, table.keys.iter().map(columns).collect()))
    }

    #[test]
    fn the_indexes_of_a_table_are_those_of_sqlite() {
        for (body, rowid, wanted) in [
            ("(a INTEGER PRIMARY KEY, b)", Some(0), vec![]),
            (
                "(a integer primary key asc on conflict replace autoincrement, b)",
                Some(0),
                vec![],
            ),
            ("(a \"INTEGER\" PRIMARY KEY, b)", Some(0), vec![]),
            ("(a INTEGER, b, PRIMARY KEY (A DESC))", Some(0), vec![]),
            ("(a INTEGER PRIMARY KEY DESC, b)", None, vec![vec![0]]),
            ("(a INTEGER(11) PRIMARY KEY, b)", None, vec![vec![0]]),
            ("(a INT PRIMARY KEY, b)", None, vec![vec![0]]),
            ("(a INTEGER UNSIGNED PRIMARY KEY, b)", None, vec![vec![0]]),
            ("(a INTEGER PRIMARY KEY UNIQUE, b)", Some(0), vec![vec![0]]),
            ("(a UNIQUE, b PRIMARY KEY, c)", None, vec![vec![0], vec![1]]),
            (
                "(a, b, c, UNIQUE (b), PRIMARY KEY (a))",
                None,
                vec![vec![1], vec![0]],
            ),
            (
                "(a, b UNIQUE, c, UNIQUE (b, a), PRIMARY KEY (c, b))",
                None,
                vec![vec![1], vec![1, 0], vec![2, 1]],
            ),
            (
                "(a UNIQUE, b, UNIQUE (a), UNIQUE (a COLLATE NOCASE), UNIQUE (a DESC))",
                None,
                vec![vec![0], vec![0]],
            ),
            ("(a UNIQUE PRIMARY KEY, b)", None, vec![vec![0]]),
            (
                "(a, b CONSTRAINT x UNIQUE CONSTRAINT y UNIQUE UNIQUE (a) CHECK (a > 0))",
                None,
                vec![vec![1]],
            ),
        ] {
            let sql = format!("CREATE TABLE t {body}");
            let answer = keys(&sql);
            if body.contains("UNIQUE UNIQUE") {
                assert_eq!(answer, None, "{sql}");
                continue;
            }
            assert_eq!(answer, Some((rowid, wanted)), "{sql}");
        }
    }

    #[test]
    fn everything_that_can_stand_in_a_table_is_read() {
        let sql = "CREATE TABLE IF NOT EXISTS main.\"T 1\" (\n  id INTEGER PRIMARY KEY NOT NULL, -- the key, really\n  \
                   \"two words\" VARCHAR (20) COLLATE NOCASE NOT NULL DEFAULT 'it''s, (well)' CHECK (length(\"two words\") > 1),\n  \
                   n DECIMAL(10,2) DEFAULT -1.5e+3 REFERENCES o (n) ON DELETE SET NULL ON UPDATE NO ACTION MATCH FULL NOT DEFERRABLE,\n  \
                   d DEFAULT CURRENT_TIMESTAMP, x BLOB DEFAULT x'00ff' UNIQUE, y REAL DEFAULT (1 + (2)) NULL,\n  \
                   g INT GENERATED ALWAYS AS (id * 2) STORED, h AS (n + 1), z DOUBLE PRECISION DEFAULT .5,\n  \
                   CONSTRAINT k UNIQUE (n, \"two words\" COLLATE BINARY DESC) ON CONFLICT IGNORE,\n  \
                   FOREIGN KEY (n, x) REFERENCES o ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED CHECK (n > 0)\n) STRICT;";
        let table = Table::of(sql).unwrap();
        let columns: Vec<_> = table
            .columns
            .iter()
            .map(|c| {
                (
                    c.name.as_str(),
                    sql.get(c.declared.clone()).unwrap(),
                    c.affinity,
                )
            })
            .collect();
        assert_eq!(
            columns,
            [
                ("id", "INTEGER", Affinity::Integer),
                ("two words", "VARCHAR (20)", Affinity::Text),
                ("n", "DECIMAL(10,2)", Affinity::Numeric),
                ("d", "", Affinity::Blob),
                ("x", "BLOB", Affinity::Blob),
                ("y", "REAL", Affinity::Real),
                ("g", "INT", Affinity::Integer),
                ("h", "", Affinity::Blob),
                ("z", "DOUBLE PRECISION", Affinity::Real),
            ]
        );
        let clauses: Vec<_> = table
            .columns
            .iter()
            .flat_map(|c| &c.clauses)
            .map(|c| sql.get(c.clone()).unwrap())
            .collect();
        assert_eq!(
            clauses,
            [
                "COLLATE NOCASE",
                "DEFAULT 'it''s, (well)'",
                "DEFAULT -1.5e+3",
                "DEFAULT CURRENT_TIMESTAMP",
                "DEFAULT x'00ff'",
                "DEFAULT (1 + (2))",
                "GENERATED ALWAYS AS (id * 2) STORED",
                "AS (n + 1)",
                "DEFAULT .5",
            ]
        );
        assert_eq!(
            (
                table.rowid,
                table.strict,
                table.without_rowid,
                table.autoincrement
            ),
            (Some(0), true, false, false)
        );
        assert_eq!(
            table.columns.iter().map(|c| c.not_null).collect::<Vec<_>>()[..3],
            [true, true, false]
        );
        assert_eq!(table.columns[6].generated, Some(Generated::Stored));
        assert_eq!(table.columns[7].generated, Some(Generated::Virtual));
        let part = |column, collation, descending| Part {
            term: Term::Column(column),
            collation,
            descending,
        };
        let ignore = sql.find("IGNORE").map(|at| at..at + "IGNORE".len());
        assert_eq!(
            table.keys,
            [
                Key {
                    parts: vec![part(4, Collation::Binary, false)],
                    primary: false,
                    conflict: None
                },
                Key {
                    parts: vec![
                        part(2, Collation::Binary, false),
                        part(1, Collation::Binary, true)
                    ],
                    primary: false,
                    conflict: ignore
                },
            ]
        );
    }

    #[test]
    fn a_text_that_nobody_can_read_is_refused() {
        for sql in [
            "",
            "CREATE TABLE t",
            "CREATE TABLE t AS SELECT 1",
            "CREATE TABLE t (a",
            "CREATE TABLE t (a, )",
            "CREATE TABLE t (a PRIMARY KEY, b PRIMARY KEY)",
            "CREATE TABLE t (a COLLATE mine)",
            "CREATE TABLE t (a, UNIQUE (b))",
            "CREATE TABLE t (a, UNIQUE (a + 1))",
            "CREATE TABLE t (a, UNIQUE (a), b)",
            "CREATE TABLE t (a) WITH ROWID",
            "CREATE VIRTUAL TABLE t USING fts5(a)",
            "CREATE INDEX i ON t (a)",
        ] {
            assert_eq!(Table::of(sql), None, "{sql}");
        }
    }

    #[test]
    fn a_definition_can_be_changed_in_one_place() {
        let sql =
            "CREATE TABLE \"t\" (id INTEGER PRIMARY KEY  DESC NOT NULL, code STRING UNIQUE, z)";
        let table = Table::of(sql).unwrap();
        assert_eq!(table.integer_key, Some(0));
        assert_eq!(table.rowid, None);
        let changed = table.without_descending(sql, 0).unwrap();
        assert_eq!(
            changed,
            "CREATE TABLE \"t\" (id INTEGER PRIMARY KEY NOT NULL, code STRING UNIQUE, z)"
        );
        assert_eq!(Table::of(&changed).unwrap().rowid, Some(0));
        assert_eq!(
            table.with_type(sql, 1, "TEXT").unwrap(),
            "CREATE TABLE \"t\" (id INTEGER PRIMARY KEY  DESC NOT NULL, code TEXT UNIQUE, z)"
        );
        assert_eq!(
            table.with_type(sql, 2, "TEXT").unwrap(),
            "CREATE TABLE \"t\" (id INTEGER PRIMARY KEY  DESC NOT NULL, code STRING UNIQUE, z TEXT)"
        );
        assert_eq!(table.without_descending(sql, 1), None);
    }

    #[test]
    fn an_index_says_which_columns_it_has() {
        let table = Table::of("CREATE TABLE t (a, \"b c\" COLLATE NOCASE, \"a-b\", b)").unwrap();
        // The columns as numbers, the expressions as they are written, and the condition.
        let of = |sql: &str| {
            let index = Index::of(sql, &table.columns)?;
            let part = |part: &Part| {
                let term = match &part.term {
                    Term::Column(column) => column.to_string(),
                    Term::Expression(place) => sql[place.clone()].to_owned(),
                };
                format!(
                    "{term}/{:?}/{}",
                    part.collation,
                    if part.descending { "desc" } else { "asc" }
                )
            };
            let parts: Vec<String> = index.parts.iter().map(part).collect();
            Some((
                index.unique,
                parts.join(" "),
                index.condition.map(|place| sql[place].to_owned()),
            ))
        };
        for (sql, unique, parts, condition) in [
            ("CREATE INDEX i ON t (A)", false, "0/Binary/asc", None),
            (
                "CREATE UNIQUE INDEX IF NOT EXISTS main.i ON \"t\"(\"b c\" COLLATE BINARY DESC, `a-b` ASC, \"B C\");",
                true,
                "1/Binary/desc 2/Binary/asc 1/NoCase/asc",
                None,
            ),
            ("CREATE INDEX i ON t (((\"b c\")) desc) WHERE b > 5 AND a", false, "1/NoCase/desc", Some("b > 5 AND a")),
            ("CREATE INDEX i ON t (a, lower(b) COLLATE NOCASE DESC)", false, "0/Binary/asc lower(b)/NoCase/desc", None),
            ("CREATE INDEX i ON t (a || b COLLATE NOCASE DESC, a-b)", false, "a || b COLLATE NOCASE/Binary/desc a-b/Binary/asc", None),
            ("CREATE INDEX i ON t ((a + 1) COLLATE RTRIM, cast(a AS text))", false, "(a + 1)/RTrim/asc cast(a AS text)/Binary/asc", None),
            ("CREATE INDEX i ON t (CASE WHEN a THEN b ELSE (a, b) END, 'x')", false, "CASE WHEN a THEN b ELSE (a, b) END/Binary/asc 'x'/Binary/asc", None),
            ("CREATE INDEX i ON t (b c)", false, "b c/Binary/asc", None),
        ] {
            assert_eq!(of(sql), Some((unique, parts.to_owned(), condition.map(str::to_owned))), "{sql}");
        }
        for sql in [
            "CREATE INDEX i ON t (a",
            "CREATE INDEX i ON t (a COLLATE mine)",
            "CREATE INDEX i ON t (a) USING b",
            "CREATE INDEX i ON t ()",
            "CREATE INDEX i ON t",
            "CREATE TABLE t (a)",
        ] {
            assert_eq!(of(sql), None, "{sql}");
        }
    }

    #[test]
    fn the_form_of_earlier_versions_is_known() {
        assert_eq!(
            bare_columns("CREATE INDEX i 4 ON t (a)", "i 4", "t"),
            Some("a")
        );
        assert_eq!(
            bare_columns(
                "CREATE UNIQUE INDEX i ON my t (two words, b DESC)",
                "i",
                "my t"
            ),
            Some("two words, b DESC")
        );
        assert_eq!(bare_columns("CREATE INDEX i ON t(a)", "i", "t"), None);
        assert_eq!(
            bare_columns("CREATE INDEX \"i 4\" ON t (a)", "i 4", "t"),
            None
        );
    }

    #[test]
    fn numbers_are_read_to_their_end() {
        for (text, length) in [
            ("1.5, b", 3),
            ("1e-5)", 4),
            (".5 NOT", 2),
            ("0x1F-2", 4),
            ("5", 1),
            ("1.e+3x", 6),
            ("7-1", 1),
        ] {
            assert_eq!(number_length(text), length, "{text}");
        }
    }
}
