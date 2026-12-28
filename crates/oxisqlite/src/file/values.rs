//! The values in the entries of a tree: how they are stored, and how SQLite would store and compare them.

use super::definition::{Affinity, Collation, Part};
use super::pages::number;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use turso_core::{exec_printf_values, Numeric, Value};

/// A value as it stands in the file. A text is not looked at, so it can be one that is no UTF-8.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Raw<'a> {
    Null,
    Integer(i64),
    Real(f64),
    Text(Cow<'a, [u8]>),
    Blob(Cow<'a, [u8]>),
}

/// A number of one to nine bytes, and the number of the bytes.
pub(crate) fn varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0;
    for (i, byte) in bytes.iter().take(9).enumerate() {
        if i == 8 {
            return Some((value << 8 | u64::from(*byte), 9));
        }
        value = value << 7 | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

/// The values of an entry. `None`: it is damaged.
pub(crate) fn decode<'a>(entry: &'a [u8], values: &mut Vec<Raw<'a>>) -> Option<()> {
    values.clear();
    let (length, mut at) = varint(entry)?;
    let length = usize::try_from(length).ok()?;
    let mut body = entry.get(length..)?;
    while at < length {
        let (kind, size) = varint(entry.get(at..length)?)?;
        at += size;
        let size = match kind {
            0 | 8 | 9 => 0,
            1..=4 => kind as usize,
            5 => 6,
            6 | 7 => 8,
            10 | 11 => return None,
            _ => usize::try_from((kind - 12) / 2).ok()?,
        };
        let bytes = body.get(..size)?;
        body = &body[size..];
        values.push(match kind {
            0 => Raw::Null,
            8 => Raw::Integer(0),
            9 => Raw::Integer(1),
            1..=6 => {
                let negative = bytes[0] & 0x80 != 0;
                let start = if negative { -1 } else { 0 };
                Raw::Integer(
                    bytes
                        .iter()
                        .fold(start, |number: i64, byte| number << 8 | i64::from(*byte)),
                )
            }
            7 => {
                let high = u64::from(number::<4>(bytes, 0)?);
                let real = f64::from_bits(high << 32 | u64::from(number::<4>(bytes, 4)?));
                if real.is_nan() {
                    Raw::Null
                } else {
                    Raw::Real(real)
                }
            }
            _ if kind % 2 == 0 => Raw::Blob(Cow::Borrowed(bytes)),
            _ => Raw::Text(Cow::Borrowed(bytes)),
        });
    }
    Some(())
}

/// What SQLite does with a value that is given for a column.
#[derive(Debug, PartialEq)]
pub(crate) enum Stored<'a> {
    AsItIs,
    /// It becomes this one, which tells the same.
    Changed(Raw<'a>),
    /// It becomes this one, and what it was cannot be told from it: `'007'` becomes 7.
    Lossy(Raw<'a>),
}

/// The value as SQLite would store it in a column with this affinity.
pub(crate) fn stored<'a>(value: &Raw<'a>, affinity: Affinity) -> Stored<'a> {
    match (affinity, value) {
        (Affinity::Text, Raw::Integer(number)) => Stored::Changed(text(number.to_string())),
        (Affinity::Text, Raw::Real(number)) => {
            // As SQLite writes it, always with a point, and with as many digits as are needed to get the number back.
            let mut lossy = Stored::AsItIs;
            for digits in ["%!.15g", "%!.16g", "%!.17g"] {
                let new =
                    exec_printf_values(&Value::build_text(digits), &[&Value::from_f64(*number)]);
                let Ok(Value::Text(new)) = new else {
                    return Stored::AsItIs;
                };
                let new = text(new.as_str().to_owned());
                match numeric(&new, Affinity::Real) {
                    Some(Raw::Real(back)) if back == *number => return Stored::Changed(new),
                    _ => lossy = Stored::Lossy(new),
                }
            }
            lossy
        }
        (Affinity::Real, Raw::Integer(number)) if whole(*number as f64) != Some(*number) => {
            Stored::Lossy(Raw::Real(*number as f64))
        }
        (_, Raw::Text(old)) if affinity.is_numeric() => match numeric(value, affinity) {
            Some(new) => match stored(&new, Affinity::Text) {
                Stored::Changed(Raw::Text(back)) if back == *old => Stored::Changed(new),
                _ => Stored::Lossy(new),
            },
            None => Stored::AsItIs,
        },
        _ => Stored::AsItIs,
    }
}

fn text(text: String) -> Raw<'static> {
    Raw::Text(Cow::Owned(text.into_bytes()))
}

/// The number that a text stands for, if it is nothing but a number.
fn numeric(value: &Raw, affinity: Affinity) -> Option<Raw<'static>> {
    let Raw::Text(bytes) = value else {
        return None;
    };
    // Most texts are not numbers, and that can be seen at once.
    let first = bytes.iter().find(|byte| !byte.is_ascii_whitespace())?;
    if !matches!(first, b'0'..=b'9' | b'+' | b'-' | b'.') {
        return None;
    }
    let value = Value::build_text(std::str::from_utf8(bytes).ok()?.to_owned());
    Some(match Numeric::from_value_strict(&value)? {
        Numeric::Integer(number) if affinity == Affinity::Real => Raw::Real(number as f64),
        Numeric::Integer(number) => Raw::Integer(number),
        Numeric::Float(number) => match whole(f64::from(number)) {
            Some(number) if affinity != Affinity::Real => Raw::Integer(number),
            _ => Raw::Real(f64::from(number)),
        },
    })
}

/// The integer that is the same number.
fn whole(number: f64) -> Option<i64> {
    // 2 to the power of 63 is the first one that has no place.
    let fits = number >= i64::MIN as f64 && number < i64::MAX as f64;
    (fits && number == number.trunc()).then_some(number as i64)
}

impl<'a> Raw<'a> {
    /// A value of the engine.
    pub(crate) fn of(value: &'a Value) -> Self {
        match value {
            Value::Null => Raw::Null,
            Value::Numeric(Numeric::Integer(number)) => Raw::Integer(*number),
            Value::Numeric(Numeric::Float(number)) => Raw::Real(f64::from(*number)),
            Value::Text(text) => Raw::Text(Cow::Borrowed(text.as_str().as_bytes())),
            Value::Blob(bytes) => Raw::Blob(Cow::Borrowed(bytes)),
        }
    }
}

impl Raw<'_> {
    /// The value for the engine. `None`: a text that is no UTF-8.
    pub(crate) fn to_value(&self) -> Option<Value> {
        Some(match self {
            Raw::Null => Value::Null,
            Raw::Integer(number) => Value::from_i64(*number),
            Raw::Real(number) => Value::from_f64(*number),
            Raw::Text(bytes) => Value::build_text(std::str::from_utf8(bytes).ok()?.to_owned()),
            Raw::Blob(bytes) => Value::from_blob(bytes.to_vec()),
        })
    }

    /// Feeds the value to a hash that is the same for equal values. 1 and 1.0 are equal.
    pub(crate) fn hash(&self, state: &mut impl Hasher) {
        match self {
            Raw::Null => state.write_u8(0),
            Raw::Integer(number) => (1u8, number).hash(state),
            Raw::Real(real) => match whole(*real) {
                Some(number) => (1u8, number).hash(state),
                None => (2u8, real.to_bits()).hash(state),
            },
            Raw::Text(bytes) => (3u8, bytes).hash(state),
            Raw::Blob(bytes) => (4u8, bytes).hash(state),
        }
    }

    /// The same hash for all values that a `UNIQUE` with this collation takes for equal.
    pub(crate) fn hash_as_key(&self, collation: Collation, state: &mut impl Hasher) {
        match self {
            Raw::Text(bytes) => match collation {
                Collation::Binary => self.hash(state),
                Collation::NoCase => (3u8, bytes.to_ascii_lowercase()).hash(state),
                Collation::RTrim => (3u8, without_blanks(bytes)).hash(state),
            },
            _ => self.hash(state),
        }
    }

    /// The order of SQLite: nothing, numbers, texts, blobs.
    pub(crate) fn compare(&self, other: &Raw, collation: Collation) -> Ordering {
        let class = |value: &Raw| match value {
            Raw::Null => 0,
            Raw::Integer(_) | Raw::Real(_) => 1,
            Raw::Text(_) => 2,
            Raw::Blob(_) => 3,
        };
        match (self, other) {
            (Raw::Integer(a), Raw::Integer(b)) => a.cmp(b),
            (Raw::Real(a), Raw::Real(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
            (Raw::Integer(a), Raw::Real(b)) => compare_mixed(*a, *b),
            (Raw::Real(a), Raw::Integer(b)) => compare_mixed(*b, *a).reverse(),
            (Raw::Text(a), Raw::Text(b)) => match collation {
                Collation::Binary => a.cmp(b),
                Collation::NoCase => compare_without_capitals(a, b),
                Collation::RTrim => without_blanks(a).cmp(without_blanks(b)),
            },
            (Raw::Blob(a), Raw::Blob(b)) => a.cmp(b),
            _ => class(self).cmp(&class(other)),
        }
    }
}

/// As SQLite does it: behind a zero byte in both only the lengths count.
fn compare_without_capitals(a: &[u8], b: &[u8]) -> Ordering {
    for (a, b) in a.iter().zip(b) {
        match a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()) {
            Ordering::Equal if *a == 0 => break,
            Ordering::Equal => {}
            order => return order,
        }
    }
    a.len().cmp(&b.len())
}

fn without_blanks(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|byte| *byte != b' ')
        .map_or(0, |last| last + 1);
    &bytes[..end]
}

fn compare_mixed(integer: i64, real: f64) -> Ordering {
    if real >= i64::MAX as f64 {
        return Ordering::Less;
    }
    if real < i64::MIN as f64 {
        return Ordering::Greater;
    }
    let below = real.floor();
    integer.cmp(&(below as i64)).then(match real > below {
        true => Ordering::Less,
        false => Ordering::Equal,
    })
}

/// The order of two entries of an index. What stands behind its own columns (the rowid) ascends.
pub(crate) fn compare_entries(a: &[Raw], b: &[Raw], parts: &[Part]) -> Ordering {
    let pairs = a.iter().zip(b).enumerate();
    let mut orders = pairs.map(|(i, (a, b))| match parts.get(i) {
        Some(part) if part.descending => b.compare(a, part.collation),
        Some(part) => a.compare(b, part.collation),
        None => a.compare(b, Collation::Binary),
    });
    orders
        .find(|order| order.is_ne())
        .unwrap_or_else(|| a.len().cmp(&b.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(text: &str) -> Raw<'_> {
        Raw::Text(Cow::Borrowed(text.as_bytes()))
    }

    #[test]
    fn numbers_of_all_lengths_are_read() {
        for (bytes, value) in [
            (&[0x00][..], (0, 1)),
            (&[0x7f], (127, 1)),
            (&[0x81, 0x00], (128, 2)),
            (&[0x82, 0x2c, 9], (300, 2)),
            (&[0xff; 9], (u64::MAX, 9)),
            (
                &[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01],
                (1, 9),
            ),
        ] {
            assert_eq!(varint(bytes), Some(value), "{bytes:?}");
        }
        assert_eq!(varint(&[0x81]), None);
        assert_eq!(varint(&[]), None);
    }

    #[test]
    fn every_kind_of_value_is_read() {
        let entry = [
            12, 0, 1, 2, 3, 5, 6, 7, 8, 9, 14,
            17, // the kinds: null, 1 byte, 2, 3, 6, 8, real, 0, 1, blob of 1, text of 2
            0xff, 0x80, 0x00, 0x01, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0x7f, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xbf, 0xf8, 0, 0, 0, 0, 0, 0, 0xab, b'h', b'i',
        ];
        let mut values = Vec::new();
        decode(&entry, &mut values).unwrap();
        assert_eq!(
            values,
            [
                Raw::Null,
                Raw::Integer(-1),
                Raw::Integer(-32_768),
                Raw::Integer(65_536),
                Raw::Integer(-2),
                Raw::Integer(i64::MAX),
                Raw::Real(-1.5),
                Raw::Integer(0),
                Raw::Integer(1),
                Raw::Blob(Cow::Borrowed(&[0xab])),
                raw("hi"),
            ]
        );
        for damaged in [
            &entry[..entry.len() - 1],
            &entry[..5],
            &[],
            &[2, 10],
            &[2],
            &[200, 200, 200, 1],
        ] {
            assert_eq!(decode(damaged, &mut Vec::new()), None, "{damaged:?}");
        }
        assert_eq!(decode(&[1], &mut values), Some(()));
        assert!(values.is_empty());
    }

    /// The answers are those of SQLite 3.54 (`INSERT`, then `typeof` and `quote`).
    #[test]
    fn a_value_gets_the_type_of_its_column() {
        use Affinity::*;
        let changed = |value| Stored::Changed(value);
        let lossy = |value| Stored::Lossy(value);
        for (value, affinity, wanted) in [
            (Raw::Integer(5), Text, changed(raw("5"))),
            (
                Raw::Integer(i64::MIN),
                Text,
                changed(raw("-9223372036854775808")),
            ),
            (Raw::Real(2.5), Text, changed(raw("2.5"))),
            (Raw::Real(5.0), Text, changed(raw("5.0"))),
            (Raw::Real(1e20), Text, changed(raw("1.0e+20"))),
            (Raw::Real(0.1), Text, changed(raw("0.1"))),
            (
                Raw::Real(0.1 + 0.2),
                Text,
                changed(raw("0.30000000000000004")),
            ),
            (raw("5"), Integer, changed(Raw::Integer(5))),
            (raw("-12"), Numeric, changed(Raw::Integer(-12))),
            (raw("2.5"), Numeric, changed(Raw::Real(2.5))),
            (raw("2.50"), Numeric, lossy(Raw::Real(2.5))),
            (raw("007"), Numeric, lossy(Raw::Integer(7))),
            (raw(" 7"), Integer, lossy(Raw::Integer(7))),
            (raw("1e3"), Integer, lossy(Raw::Integer(1000))),
            (raw("5.0"), Integer, lossy(Raw::Integer(5))),
            (raw("5"), Real, lossy(Raw::Real(5.0))),
            (raw("2.5"), Real, changed(Raw::Real(2.5))),
            (
                raw("0.30000000000000004"),
                Real,
                changed(Raw::Real(0.1 + 0.2)),
            ),
            (raw("5.0"), Real, changed(Raw::Real(5.0))),
            (
                raw("9223372036854775808"),
                Integer,
                lossy(Raw::Real(9.223_372_036_854_776e18)),
            ),
            (
                Raw::Integer(9_007_199_254_740_993),
                Real,
                lossy(Raw::Real(9_007_199_254_740_992.0)),
            ),
        ] {
            assert_eq!(stored(&value, affinity), wanted, "{value:?} {affinity:?}");
        }
        for (value, affinity) in [
            (raw("5"), Text),
            (raw("5"), Blob),
            (raw("5a"), Integer),
            (raw(""), Integer),
            (raw("-"), Numeric),
            (raw("2026-12-26"), Numeric),
            (raw("0x10"), Integer),
            (Raw::Integer(5), Real),
            (Raw::Integer(5), Blob),
            (Raw::Real(5.0), Integer),
            (Raw::Null, Text),
            (Raw::Blob(Cow::Borrowed(b"5")), Integer),
            (Raw::Blob(Cow::Borrowed(b"5")), Text),
        ] {
            assert_eq!(
                stored(&value, affinity),
                Stored::AsItIs,
                "{value:?} {affinity:?}"
            );
        }
    }

    #[test]
    fn values_have_the_order_of_sqlite() {
        let blob = Raw::Blob(Cow::Borrowed(b""));
        let ascending = [
            Raw::Null,
            Raw::Real(f64::NEG_INFINITY),
            Raw::Integer(i64::MIN),
            Raw::Real(-1.5),
            Raw::Integer(-1),
            Raw::Integer(9_007_199_254_740_992),
            Raw::Integer(9_007_199_254_740_993),
            Raw::Real(9_007_199_254_740_994.0),
            Raw::Integer(i64::MAX),
            Raw::Real(9.3e18),
            raw(""),
            raw("A"),
            raw("a"),
            blob,
        ];
        for (i, a) in ascending.iter().enumerate() {
            for (j, b) in ascending.iter().enumerate() {
                assert_eq!(a.compare(b, Collation::Binary), i.cmp(&j), "{a:?} {b:?}");
            }
        }
        assert_eq!(
            raw("Abc").compare(&raw("aBC"), Collation::NoCase),
            Ordering::Equal
        );
        assert_eq!(
            raw("Ä").compare(&raw("ä"), Collation::NoCase),
            Ordering::Less
        );
        assert_eq!(
            raw("a\0c").compare(&raw("A\0b"), Collation::NoCase),
            Ordering::Equal
        );
        assert_eq!(
            raw("a\0c").compare(&raw("a\0bb"), Collation::NoCase),
            Ordering::Less
        );
        assert_eq!(
            raw("a  ").compare(&raw("a"), Collation::RTrim),
            Ordering::Equal
        );
        assert_eq!(
            Raw::Integer(1).compare(&Raw::Real(1.0), Collation::Binary),
            Ordering::Equal
        );
        let hash = |value: &Raw, collation| {
            let mut state = std::hash::DefaultHasher::new();
            value.hash_as_key(collation, &mut state);
            state.finish()
        };
        assert_eq!(
            hash(&Raw::Integer(1), Collation::Binary),
            hash(&Raw::Real(1.0), Collation::Binary)
        );
        assert_eq!(
            hash(&raw("Abc"), Collation::NoCase),
            hash(&raw("aBC"), Collation::NoCase)
        );
        assert_ne!(
            hash(&raw("Abc"), Collation::Binary),
            hash(&raw("aBC"), Collation::Binary)
        );
        assert_eq!(
            hash(&raw("a  "), Collation::RTrim),
            hash(&raw("a"), Collation::RTrim)
        );
    }
}
