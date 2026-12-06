//! A reader for PHP `serialize()` output, the subset Drupal config uses.
//!
//! Drupal stores each config object in `config.data` as `serialize($array)`
//! (`core/lib/Drupal/Core/Config/DatabaseStorage.php`, `encode()`). Config
//! never holds anything but nested arrays of strings, integers, floats,
//! booleans and null, so that is all this reads. An object (`O:`), a custom
//! serialized object (`C:`), a reference (`r:`, `R:`) or any other tag is
//! refused with an error that names the config key, because a config object
//! that holds one is not one this migrator understands and guessing would
//! write wrong structure.
//!
//! Strings carry a byte length, not a character count, so a multibyte string
//! is read by bytes and then checked as UTF-8.

use std::fmt;

/// Nesting deeper than this is refused, so a hostile blob cannot overflow the
/// stack. Real config nests a handful of levels.
const MAX_DEPTH: usize = 64;

/// A key of a PHP array: an integer or a string.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum PhpKey {
    /// An integer key (a list index).
    Int(i64),
    /// A string key.
    Str(String),
}

impl PhpKey {
    /// The key as text, whichever kind it is.
    pub fn as_text(&self) -> String {
        match self {
            PhpKey::Int(i) => i.to_string(),
            PhpKey::Str(s) => s.clone(),
        }
    }
}

/// A value of the config subset of PHP.
#[derive(Debug, Clone, PartialEq)]
pub enum PhpValue {
    /// `N;`
    Null,
    /// `b:0;` or `b:1;`
    Bool(bool),
    /// `i:<n>;`
    Int(i64),
    /// `d:<n>;`
    Float(f64),
    /// `s:<bytes>:"...";`
    Str(String),
    /// `a:<n>:{...}`, in the order written.
    Array(Vec<(PhpKey, PhpValue)>),
}

impl PhpValue {
    /// The value under a string key, when this is an array that has one.
    pub fn get(&self, key: &str) -> Option<&PhpValue> {
        match self {
            PhpValue::Array(items) => items.iter().find_map(|(k, v)| match k {
                PhpKey::Str(s) if s == key => Some(v),
                _ => None,
            }),
            _ => None,
        }
    }

    /// The string, when this is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            PhpValue::Str(s) => Some(s),
            _ => None,
        }
    }

    /// The integer; a whole float, a bool or a numeric string also count,
    /// because PHP config is loose about which it stored.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            PhpValue::Int(i) => Some(*i),
            PhpValue::Bool(b) => Some(i64::from(*b)),
            PhpValue::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Some(*f as i64),
            PhpValue::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    /// The boolean; `0`, `1` and their strings also count.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            PhpValue::Bool(b) => Some(*b),
            PhpValue::Int(i) => Some(*i != 0),
            PhpValue::Str(s) => match s.as_str() {
                "1" | "true" => Some(true),
                "0" | "false" | "" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    /// The items of an array, in order, when this is one.
    pub fn items(&self) -> &[(PhpKey, PhpValue)] {
        match self {
            PhpValue::Array(items) => items,
            _ => &[],
        }
    }

    /// The values of an array, ignoring its keys.
    pub fn values(&self) -> impl Iterator<Item = &PhpValue> {
        self.items().iter().map(|(_, v)| v)
    }

    /// The string values of an array, in order, skipping any other kind.
    pub fn string_values(&self) -> Vec<String> {
        self.values()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    }

    /// The string keys of an array, in order.
    pub fn keys(&self) -> Vec<String> {
        self.items().iter().map(|(k, _)| k.as_text()).collect()
    }
}

/// Why a blob did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhpError {
    /// Byte offset in the blob where reading stopped.
    pub offset: usize,
    /// What was wrong.
    pub message: String,
}

impl fmt::Display for PhpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}", self.message, self.offset)
    }
}

impl std::error::Error for PhpError {}

/// Parse the whole of `data`, which must hold exactly one value.
pub fn unserialize(data: &[u8]) -> Result<PhpValue, PhpError> {
    let mut parser = Parser { data, pos: 0 };
    let value = parser.value(0)?;
    if parser.pos != data.len() {
        return Err(parser.error("trailing bytes after the value"));
    }
    Ok(value)
}

/// Parse the blob of config object `key`; an error names the key.
pub fn unserialize_config(key: &str, data: &[u8]) -> Result<PhpValue, String> {
    unserialize(data).map_err(|e| format!("config '{key}' is not readable PHP data: {e}"))
}

struct Parser<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn error(&self, message: &str) -> PhpError {
        PhpError {
            offset: self.pos,
            message: message.to_string(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<(), PhpError> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.error(&format!("expected '{}'", byte as char)))
        }
    }

    /// The bytes up to (not including) `end`, consuming `end`.
    fn until(&mut self, end: u8) -> Result<&[u8], PhpError> {
        let start = self.pos;
        let len = self.data[start..]
            .iter()
            .position(|b| *b == end)
            .ok_or_else(|| self.error(&format!("missing '{}'", end as char)))?;
        self.pos = start + len + 1;
        Ok(&self.data[start..start + len])
    }

    fn integer(&mut self, end: u8) -> Result<i64, PhpError> {
        let at = self.pos;
        let raw = self.until(end)?;
        std::str::from_utf8(raw)
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or(PhpError {
                offset: at,
                message: "not an integer".to_string(),
            })
    }

    fn length(&mut self, end: u8) -> Result<usize, PhpError> {
        let at = self.pos;
        let n = self.integer(end)?;
        usize::try_from(n).map_err(|_| PhpError {
            offset: at,
            message: "negative length".to_string(),
        })
    }

    fn string_body(&mut self) -> Result<String, PhpError> {
        let len = self.length(b':')?;
        self.expect(b'"')?;
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.data.len())
            .ok_or_else(|| self.error("string is longer than the data"))?;
        let bytes = &self.data[self.pos..end];
        let text = std::str::from_utf8(bytes)
            .map_err(|_| self.error("string is not valid UTF-8"))?
            .to_string();
        self.pos = end;
        self.expect(b'"')?;
        Ok(text)
    }

    fn value(&mut self, depth: usize) -> Result<PhpValue, PhpError> {
        if depth > MAX_DEPTH {
            return Err(self.error("nested too deeply"));
        }
        let tag = self
            .peek()
            .ok_or_else(|| self.error("unexpected end of data"))?;
        match tag {
            b'N' => {
                self.pos += 1;
                self.expect(b';')?;
                Ok(PhpValue::Null)
            }
            b'b' => {
                self.pos += 1;
                self.expect(b':')?;
                match self.integer(b';')? {
                    0 => Ok(PhpValue::Bool(false)),
                    1 => Ok(PhpValue::Bool(true)),
                    _ => Err(self.error("boolean is neither 0 nor 1")),
                }
            }
            b'i' => {
                self.pos += 1;
                self.expect(b':')?;
                Ok(PhpValue::Int(self.integer(b';')?))
            }
            b'd' => {
                self.pos += 1;
                self.expect(b':')?;
                let at = self.pos;
                let raw = self.until(b';')?;
                let text = std::str::from_utf8(raw).unwrap_or("");
                let f = match text {
                    "INF" => f64::INFINITY,
                    "-INF" => f64::NEG_INFINITY,
                    "NAN" => f64::NAN,
                    other => other.parse::<f64>().map_err(|_| PhpError {
                        offset: at,
                        message: "not a float".to_string(),
                    })?,
                };
                Ok(PhpValue::Float(f))
            }
            b's' => {
                self.pos += 1;
                self.expect(b':')?;
                let s = self.string_body()?;
                self.expect(b';')?;
                Ok(PhpValue::Str(s))
            }
            b'a' => {
                self.pos += 1;
                self.expect(b':')?;
                let count = self.length(b':')?;
                self.expect(b'{')?;
                let mut items = Vec::new();
                for _ in 0..count {
                    let key = match self.peek() {
                        Some(b'i') => {
                            self.pos += 1;
                            self.expect(b':')?;
                            PhpKey::Int(self.integer(b';')?)
                        }
                        Some(b's') => {
                            self.pos += 1;
                            self.expect(b':')?;
                            let s = self.string_body()?;
                            self.expect(b';')?;
                            PhpKey::Str(s)
                        }
                        _ => return Err(self.error("array key is not an integer or string")),
                    };
                    let value = self.value(depth + 1)?;
                    items.push((key, value));
                }
                self.expect(b'}')?;
                Ok(PhpValue::Array(items))
            }
            b'O' | b'C' => Err(self.error(
                "holds a PHP object, which the migrator refuses (config holds only plain data)",
            )),
            other => Err(self.error(&format!(
                "unsupported PHP type tag '{}'",
                (other as char).escape_default()
            ))),
        }
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn s(v: &str) -> PhpValue {
        PhpValue::Str(v.to_string())
    }

    #[test]
    fn scalars() {
        assert_eq!(unserialize(b"N;").unwrap(), PhpValue::Null);
        assert_eq!(unserialize(b"b:1;").unwrap(), PhpValue::Bool(true));
        assert_eq!(unserialize(b"b:0;").unwrap(), PhpValue::Bool(false));
        assert_eq!(unserialize(b"i:-42;").unwrap(), PhpValue::Int(-42));
        assert_eq!(unserialize(b"d:0.5;").unwrap(), PhpValue::Float(0.5));
        assert_eq!(unserialize(b"d:1.0E+25;").unwrap(), PhpValue::Float(1.0e25));
        assert_eq!(
            unserialize(b"d:-INF;").unwrap(),
            PhpValue::Float(f64::NEG_INFINITY)
        );
        assert_eq!(unserialize(b"s:3:\"abc\";").unwrap(), s("abc"));
        assert_eq!(unserialize(b"s:0:\"\";").unwrap(), s(""));
    }

    #[test]
    fn multibyte_string_length_is_bytes() {
        // "café" is 5 bytes, 4 characters; the emoji is 4 bytes.
        assert_eq!(unserialize("s:5:\"café\";".as_bytes()).unwrap(), s("café"));
        assert_eq!(unserialize("s:4:\"😀\";".as_bytes()).unwrap(), s("😀"));
        // A character count where PHP wrote a byte count is a short read.
        assert!(unserialize("s:4:\"café\";".as_bytes()).is_err());
    }

    #[test]
    fn string_may_contain_the_delimiters() {
        assert_eq!(unserialize(b"s:5:\"a\";b\"c\";").unwrap(), s("a\";b\"c"));
    }

    #[test]
    fn nested_arrays_keep_order_and_keys() {
        let blob = b"a:3:{s:4:\"name\";s:7:\"Article\";i:0;a:2:{i:0;s:1:\"x\";i:1;N;}s:5:\"flags\";a:1:{s:3:\"yes\";b:1;}}";
        let v = unserialize(blob).unwrap();
        assert_eq!(v.get("name").unwrap().as_str(), Some("Article"));
        assert_eq!(
            v.get("flags").unwrap().get("yes").unwrap().as_bool(),
            Some(true)
        );
        assert_eq!(v.items()[1].0, PhpKey::Int(0));
        assert_eq!(v.items()[1].1.items()[1].1, PhpValue::Null);
        assert_eq!(v.keys(), vec!["name", "0", "flags"]);
    }

    #[test]
    fn empty_array() {
        assert_eq!(unserialize(b"a:0:{}").unwrap(), PhpValue::Array(vec![]));
    }

    #[test]
    fn objects_are_refused_naming_the_key() {
        let err = unserialize_config("node.type.x", b"O:8:\"stdClass\":0:{}").unwrap_err();
        assert!(err.contains("node.type.x"), "{err}");
        assert!(err.contains("object"), "{err}");
        let err = unserialize_config("k", b"a:1:{s:1:\"a\";O:8:\"stdClass\":0:{}}").unwrap_err();
        assert!(err.contains("object"), "{err}");
    }

    #[test]
    fn malformed_input_is_an_error_not_a_panic() {
        for blob in [
            &b""[..],
            b"a:1:{",
            b"a:2:{i:0;N;}",
            b"s:9:\"abc\";",
            b"s:3:\"abc\"",
            b"i:x;",
            b"b:2;",
            b"a:1:{N;N;}",
            b"N;extra",
            b"s:-1:\"\";",
            b"Z:1;",
        ] {
            assert!(
                unserialize(blob).is_err(),
                "{:?}",
                String::from_utf8_lossy(blob)
            );
        }
    }

    #[test]
    fn depth_is_bounded() {
        let mut blob = Vec::new();
        for _ in 0..200 {
            blob.extend_from_slice(b"a:1:{i:0;");
        }
        blob.extend_from_slice(b"N;");
        for _ in 0..200 {
            blob.push(b'}');
        }
        assert!(unserialize(&blob).unwrap_err().message.contains("deeply"));
    }

    #[test]
    fn loose_accessors() {
        assert_eq!(s("12").as_i64(), Some(12));
        assert_eq!(PhpValue::Float(3.0).as_i64(), Some(3));
        assert_eq!(PhpValue::Int(1).as_bool(), Some(true));
        assert_eq!(s("0").as_bool(), Some(false));
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod fixture_tests {
    use super::*;

    /// Every blob the Drupal 10 fixture holds parses, and none is empty.
    #[test]
    fn every_fixture_blob_parses() {
        let sql = include_str!("../../tests/fixtures/drupal10/config.sql");
        let mut seen = 0;
        for line in sql.lines().filter(|l| l.starts_with("('', '")) {
            let rest = &line["('', '".len()..];
            let (name, rest) = rest.split_once("', '").unwrap();
            let blob = rest.rsplit_once("'::bytea)").unwrap().0;
            let value = unserialize_config(name, blob.as_bytes()).unwrap();
            assert!(matches!(value, PhpValue::Array(_)), "{name}");
            seen += 1;
        }
        assert!(seen > 80, "{seen}");
    }

    #[test]
    fn fixture_multibyte_blob_reads_by_bytes() {
        let sql = include_str!("../../tests/fixtures/drupal10/config.sql");
        let line = sql.lines().find(|l| l.contains("node.type.event")).unwrap();
        let blob = line
            .split("', '")
            .nth(1)
            .unwrap()
            .rsplit_once("'::bytea")
            .unwrap()
            .0;
        let v = unserialize(blob.as_bytes()).unwrap();
        assert_eq!(v.get("name").unwrap().as_str(), Some("Évènement 📅"));
    }
}
