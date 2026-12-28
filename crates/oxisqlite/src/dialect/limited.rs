//! `UPDATE` and `DELETE` with `LIMIT`, as SQLite takes them when it is built with `SQLITE_ENABLE_UPDATE_DELETE_LIMIT`, and as earlier
//! versions of OxiSQL did:
//!
//! ```sql
//! UPDATE job SET state = 'running' WHERE state = 'ready' RETURNING id ORDER BY due LIMIT 1
//! ```
//!
//! The parser of the engine does not know them. It gets what SQLite makes of them, too:
//!
//! ```sql
//! UPDATE job SET state = 'running' WHERE _rowid_ IN (SELECT job._rowid_ FROM job WHERE state = 'ready' ORDER BY due LIMIT 1) RETURNING id
//! ```
//!
//! A `?` counts by its place in the text, and that is another one afterwards. So each gets its number.

use super::grammar::{is, one_of};
use crate::sql::{Token, Tokens};
use std::iter::once;
use std::ops::Range;

/// The column by which the rows are found. A table with a column of its own that is called so cannot be changed this way.
pub(crate) const ROWID: &str = "_rowid_";

type Part<'a> = (Token<'a>, Range<usize>);

/// The other form of the first statement, and how much of the text that is without a semicolon behind it. `None`: it has no `LIMIT`,
/// or is something that nobody would run.
pub(crate) fn rewritten(sql: &str) -> Option<(String, usize)> {
    let limit = |five: &[u8]| five.eq_ignore_ascii_case(b"limit");
    if !sql.as_bytes().windows(5).any(limit) {
        return None;
    }
    let all = parts(sql);
    let begin = verb(&all)?;
    let word = |at: usize, word: &str| all.get(at).is_some_and(|(token, _)| is(*token, word));
    let deletes = word(begin, "delete");
    // The table: `UPDATE OR IGNORE main.t AS q INDEXED BY i SET ..`, `DELETE FROM t ..`.
    let mut at = begin + 1;
    if deletes {
        at += usize::from(word(at, "from"));
    } else if word(at, "or") {
        at += 2;
    }
    let first = at;
    let mut name = at;
    at += 1;
    if all
        .get(at)
        .is_some_and(|(token, _)| *token == Token::Sign('.'))
    {
        name = at + 1;
        at += 2;
    }
    if word(at, "as") {
        name = at + 1;
        at += 2;
    }
    if word(at, "indexed") && word(at + 1, "by") {
        at += 3;
    } else if word(at, "not") && word(at + 1, "indexed") {
        at += 2;
    }
    let (table, called) = (
        text(sql, &all, first..at)?,
        text(sql, &all, name..name + 1)?,
    );
    if !deletes && !word(at, "set") {
        return None;
    }
    // Its clauses, each from its word on. They stand in this order.
    let end = all.len();
    let (mut depth, mut starts) = (0_usize, [None; 5]);
    let clauses = ["from", "where", "returning", "order", "limit"];
    for (place, (token, _)) in all.iter().enumerate().skip(at) {
        match token {
            Token::Sign('(') => depth += 1,
            Token::Sign(')') => depth = depth.checked_sub(1)?,
            _ if depth > 0 => {}
            // `a IS DISTINCT FROM b` is a value.
            _ if is(*token, "from") && word(place - 1, "distinct") => {}
            _ => {
                if let Some(clause) = clauses.iter().position(|clause| is(*token, clause)) {
                    if starts[clause..].iter().any(Option::is_some) {
                        return None;
                    }
                    starts[clause] = Some(place);
                }
            }
        }
    }
    let [None, condition, results, order, Some(limit)] = starts else {
        return None;
    };
    let until = |next: &[Option<usize>]| next.iter().flatten().next().copied().unwrap_or(end);
    let tail = order.unwrap_or(limit);
    let condition = condition.map(|place| place..until(&[results, Some(tail)]));
    let results = results.map(|place| place..tail);
    let head = 0..condition
        .as_ref()
        .or(results.as_ref())
        .map_or(tail, |part| part.start);
    let numbers = numbers(&all, results.as_ref(), tail)?;
    let numbered = |part: Range<usize>| with_numbers(sql, &all, part, &numbers);
    let mut new = numbered(head)?;
    new.push_str(&format!(
        " WHERE {ROWID} IN (SELECT {called}.{ROWID} FROM {table}"
    ));
    for part in condition.into_iter().chain(once(tail..end)) {
        new.push(' ');
        new.push_str(&numbered(part)?);
    }
    new.push(')');
    if let Some(results) = results {
        new.push(' ');
        new.push_str(&numbered(results)?);
    }
    Some((new, all.last()?.1.end))
}

/// The parts of the first statement.
fn parts(sql: &str) -> Vec<Part<'_>> {
    let mut rest = Tokens::of(sql);
    let mut all = Vec::new();
    while let Some(token) = rest.next() {
        if token == Token::Sign(';') {
            break;
        }
        let end = sql.len() - rest.rest().len();
        all.push((token, end - token.length()..end));
    }
    all
}

/// Where `UPDATE` or `DELETE` stands, behind `EXPLAIN QUERY PLAN` and a `WITH`, if the statement is one of them with a `LIMIT`.
fn verb(all: &[Part]) -> Option<usize> {
    let before = ["explain", "query", "plan"];
    let first = all.iter().position(|(token, _)| !one_of(*token, &before))?;
    let changes = ["update", "delete"];
    let (mut depth, mut found) = (0_usize, None);
    for (place, (token, _)) in all.iter().enumerate().skip(first) {
        match token {
            Token::Sign('(') => depth += 1,
            Token::Sign(')') => depth = depth.checked_sub(1)?,
            _ if depth > 0 => {}
            _ if found.is_none() && one_of(*token, &changes) => found = Some(place),
            _ if found.is_none() && (place == first && !is(*token, "with")) => return None,
            _ if found.is_none() && one_of(*token, &["select", "insert", "replace"]) => {
                return None
            }
            _ if is(*token, "limit") => return found,
            _ => {}
        }
    }
    None
}

fn text<'a>(sql: &'a str, all: &[Part], part: Range<usize>) -> Option<&'a str> {
    let (first, last) = (all.get(part.start)?, all.get(part.end.checked_sub(1)?)?);
    sql.get(first.1.start..last.1.end)
}

/// The numbers of all `?` without one, by their places. `None`: the order of the other parameters would be another one.
fn numbers(
    all: &[Part],
    results: Option<&Range<usize>>,
    tail: usize,
) -> Option<Vec<(usize, usize)>> {
    let (mut most, mut names, mut numbers) = (0_usize, Vec::new(), Vec::new());
    let (mut in_results, mut in_tail) = (false, false);
    for (place, (token, at)) in all.iter().enumerate() {
        let next = all.get(place + 1).filter(|(_, next)| next.start == at.end);
        let name = match (token, next) {
            (Token::Sign('?'), Some((Token::Word(number), _))) => {
                most = most.max(number.parse().ok()?);
                continue;
            }
            (Token::Sign('?'), _) => None,
            (Token::Sign(sign @ (':' | '@')), Some((Token::Word(name), _))) => {
                Some(format!("{sign}{name}"))
            }
            (Token::Word(name), _) if name.starts_with('$') => Some((*name).to_owned()),
            _ => continue,
        };
        match name {
            None => {
                most += 1;
                numbers.push((place, most));
            }
            Some(name) if !names.contains(&name) => {
                most += 1;
                names.push(name);
                in_results |= results.is_some_and(|results| results.contains(&place));
                in_tail |= place >= tail;
            }
            Some(_) => {}
        }
    }
    (!(in_results && in_tail)).then_some(numbers)
}

fn with_numbers(
    sql: &str,
    all: &[Part],
    part: Range<usize>,
    numbers: &[(usize, usize)],
) -> Option<String> {
    if part.is_empty() {
        return Some(String::new());
    }
    let whole = text(sql, all, part.clone())?;
    let begin = all.get(part.start)?.1.start;
    let (mut new, mut from) = (String::with_capacity(whole.len()), 0);
    for (place, number) in numbers.iter().filter(|(place, _)| part.contains(place)) {
        let end = all.get(*place)?.1.end - begin;
        new.push_str(whole.get(from..end)?);
        new.push_str(&number.to_string());
        from = end;
    }
    new.push_str(whole.get(from..)?);
    Some(new)
}

#[cfg(test)]
mod tests {
    use super::rewritten;

    #[test]
    fn the_rows_are_chosen_first() {
        for (sql, wanted) in [
            (
                "UPDATE job SET a = ?, b = :b WHERE c = ? RETURNING id, ? ORDER BY due -- the oldest\n LIMIT ? ; SELECT 1",
                "UPDATE job SET a = ?1, b = :b WHERE _rowid_ IN (SELECT job._rowid_ FROM job WHERE c = ?3 ORDER BY due -- the oldest\n \
                 LIMIT ?5) RETURNING id, ?4",
            ),
            (
                "DELETE FROM main.\"my t\" AS [q] NOT INDEXED WHERE a IS DISTINCT FROM ?7 LIMIT ?, 2",
                "DELETE FROM main.\"my t\" AS [q] NOT INDEXED WHERE _rowid_ IN (SELECT [q]._rowid_ FROM main.\"my t\" AS [q] \
                 NOT INDEXED WHERE a IS DISTINCT FROM ?7 LIMIT ?8, 2)",
            ),
            (
                "explain query plan with l (i) as (select 1 limit 3) update or ignore t set a = (select 1 limit 1) limit 2",
                "explain query plan with l (i) as (select 1 limit 3) update or ignore t set a = (select 1 limit 1) \
                 WHERE _rowid_ IN (SELECT t._rowid_ FROM t limit 2)",
            ),
        ] {
            let found = rewritten(sql).map(|(text, end)| (text, sql[end..].to_owned()));
            let rest = if sql.contains(';') { " ; SELECT 1" } else { "" };
            assert_eq!(found, Some((wanted.to_owned(), rest.to_owned())), "{sql}");
        }
        for sql in [
            "SELECT 1 LIMIT 1",
            "UPDATE t SET a = 1 ORDER BY a",
            "UPDATE t SET a = (SELECT 1 LIMIT 1)",
            "UPDATE t SET a = 1 FROM u LIMIT 1",
            "DELETE FROM t WHERE a = 'limit'",
            "DELETE FROM t LIMIT 1 ORDER BY a",
            "INSERT INTO t SELECT 1 LIMIT 1",
            "WITH a AS (SELECT 1) SELECT * FROM a LIMIT 1",
            "CREATE TRIGGER g AFTER INSERT ON t BEGIN DELETE FROM t WHERE a IN (SELECT 1 LIMIT 1); END",
            "UPDATE t SET a = 1 RETURNING :a LIMIT :b",
            "UPDATE",
            "DELETE LIMIT",
            "UPDATE OR limit",
        ] {
            assert_eq!(rewritten(sql), None, "{sql}");
        }
    }
}
