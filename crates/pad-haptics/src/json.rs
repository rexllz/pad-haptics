//! A reader for JSON, as much of it as the answers of other programs need.

/// One JSON value.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Json>),
    /// Names and values in the order they were written.
    Map(Vec<(String, Json)>),
}

/// How deep lists and maps may be nested. Deeper input is refused instead of followed, so
/// that no answer can use up the stack.
const DEEPEST: usize = 64;

impl Json {
    /// Read one document. `None` when it is not well-formed.
    pub fn parse(text: &str) -> Option<Json> {
        let bytes = text.as_bytes();
        let (value, at) = value(bytes, skip(bytes, 0), 0)?;
        (skip(bytes, at) == bytes.len()).then_some(value)
    }

    /// The value under `name`, when this is a map that has it.
    pub fn get(&self, name: &str) -> Option<&Json> {
        match self {
            Json::Map(entries) => entries.iter().find(|(key, _)| key == name).map(|(_, value)| value),
            _ => None,
        }
    }

    /// Follow one name after the other.
    pub fn at(&self, names: &[&str]) -> Option<&Json> {
        names.iter().try_fold(self, |value, name| value.get(name))
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Json::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn number(&self) -> Option<f64> {
        match self {
            Json::Number(number) => Some(*number),
            _ => None,
        }
    }

    /// A whole number that is not negative, whether it was written as a number or as text.
    /// Programs differ in how they write the same id.
    pub fn count(&self) -> Option<u64> {
        match self {
            Json::Number(number) if *number >= 0.0 && number.fract() == 0.0 && *number < 9.0e15 => {
                Some(*number as u64)
            }
            Json::Text(text) => text.parse().ok(),
            _ => None,
        }
    }

    pub fn truth(&self) -> Option<bool> {
        match self {
            Json::Bool(truth) => Some(*truth),
            _ => None,
        }
    }

    /// The members of a list. Anything else has none.
    pub fn list(&self) -> &[Json] {
        match self {
            Json::List(members) => members,
            _ => &[],
        }
    }
}

fn skip(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r')) {
        at += 1;
    }
    at
}

fn value(bytes: &[u8], at: usize, depth: usize) -> Option<(Json, usize)> {
    match *bytes.get(at)? {
        b'{' => {
            if depth >= DEEPEST {
                return None;
            }
            let mut entries = Vec::new();
            let mut at = skip(bytes, at + 1);
            if bytes.get(at) == Some(&b'}') {
                return Some((Json::Map(entries), at + 1));
            }
            loop {
                let (name, after) = string(bytes, at)?;
                let colon = skip(bytes, after);
                if bytes.get(colon) != Some(&b':') {
                    return None;
                }
                let (member, after) = value(bytes, skip(bytes, colon + 1), depth + 1)?;
                entries.push((name, member));
                at = skip(bytes, after);
                match bytes.get(at)? {
                    b',' => at = skip(bytes, at + 1),
                    b'}' => return Some((Json::Map(entries), at + 1)),
                    _ => return None,
                }
            }
        }
        b'[' => {
            if depth >= DEEPEST {
                return None;
            }
            let mut members = Vec::new();
            let mut at = skip(bytes, at + 1);
            if bytes.get(at) == Some(&b']') {
                return Some((Json::List(members), at + 1));
            }
            loop {
                let (member, after) = value(bytes, at, depth + 1)?;
                members.push(member);
                at = skip(bytes, after);
                match bytes.get(at)? {
                    b',' => at = skip(bytes, at + 1),
                    b']' => return Some((Json::List(members), at + 1)),
                    _ => return None,
                }
            }
        }
        b'"' => string(bytes, at).map(|(text, at)| (Json::Text(text), at)),
        b't' => word(bytes, at, b"true", Json::Bool(true)),
        b'f' => word(bytes, at, b"false", Json::Bool(false)),
        b'n' => word(bytes, at, b"null", Json::Null),
        _ => number(bytes, at),
    }
}

fn word(bytes: &[u8], at: usize, word: &[u8], value: Json) -> Option<(Json, usize)> {
    bytes.get(at..at + word.len()).filter(|found| *found == word).map(|_| (value, at + word.len()))
}

fn number(bytes: &[u8], at: usize) -> Option<(Json, usize)> {
    let mut end = at;
    let digits = |end: &mut usize| {
        let start = *end;
        while bytes.get(*end).is_some_and(u8::is_ascii_digit) {
            *end += 1;
        }
        *end > start
    };
    if bytes.get(end) == Some(&b'-') {
        end += 1;
    }
    let whole = end;
    if !digits(&mut end) || (bytes[whole] == b'0' && end > whole + 1) {
        return None;
    }
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        if !digits(&mut end) {
            return None;
        }
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        end += 1;
        if matches!(bytes.get(end), Some(b'+' | b'-')) {
            end += 1;
        }
        if !digits(&mut end) {
            return None;
        }
    }
    let number: f64 = std::str::from_utf8(&bytes[at..end]).ok()?.parse().ok()?;
    Some((Json::Number(number), end))
}

fn four_hex(bytes: &[u8], at: usize) -> Option<u32> {
    let digits = std::str::from_utf8(bytes.get(at..at + 4)?).ok()?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

fn string(bytes: &[u8], at: usize) -> Option<(String, usize)> {
    if bytes.get(at) != Some(&b'"') {
        return None;
    }
    let mut out: Vec<u8> = Vec::new();
    let mut at = at + 1;
    loop {
        match *bytes.get(at)? {
            b'"' => return Some((String::from_utf8(out).ok()?, at + 1)),
            b'\\' => {
                let escaped = *bytes.get(at + 1)?;
                at += 2;
                let plain = match escaped {
                    b'"' => b'"',
                    b'\\' => b'\\',
                    b'/' => b'/',
                    b'b' => 0x08,
                    b'f' => 0x0c,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'u' => {
                        let mut code = four_hex(bytes, at)?;
                        at += 4;
                        if (0xd800..0xdc00).contains(&code) {
                            // The first half of a pair: the second half has to follow.
                            if bytes.get(at..at + 2) != Some(b"\\u") {
                                return None;
                            }
                            let low = four_hex(bytes, at + 2)?;
                            if !(0xdc00..0xe000).contains(&low) {
                                return None;
                            }
                            at += 6;
                            code = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                        }
                        let mut buffer = [0u8; 4];
                        out.extend(char::from_u32(code)?.encode_utf8(&mut buffer).as_bytes());
                        continue;
                    }
                    _ => return None,
                };
                out.push(plain);
            }
            control if control < 0x20 => return None,
            other => {
                out.push(other);
                at += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_kind_of_value() {
        let json = Json::parse(
            " {\"a\": [1, -2.5, 3e2, {\"b\": null}], \"c\": \"x\\\"y\\n\", \"d\": true, \"e\": false, \"f\": {}, \"g\": []} ",
        )
        .unwrap();
        assert_eq!(json.get("a").unwrap().list().len(), 4);
        assert_eq!(json.get("a").unwrap().list()[0].number(), Some(1.0));
        assert_eq!(json.get("a").unwrap().list()[1].number(), Some(-2.5));
        assert_eq!(json.get("a").unwrap().list()[2].number(), Some(300.0));
        assert_eq!(json.get("a").unwrap().list()[3].get("b"), Some(&Json::Null));
        assert_eq!(json.get("c").unwrap().text(), Some("x\"y\n"));
        assert_eq!(json.get("d").unwrap().truth(), Some(true));
        assert_eq!(json.get("e").unwrap().truth(), Some(false));
        assert_eq!(json.get("f"), Some(&Json::Map(Vec::new())));
        assert_eq!(json.get("g").unwrap().list().len(), 0);
        assert_eq!(json.get("h"), None);
        assert_eq!(json.at(&["f", "x"]), None);
        assert_eq!(Json::parse("7"), Some(Json::Number(7.0)));
        assert_eq!(Json::parse("\"\""), Some(Json::Text(String::new())));
    }

    #[test]
    fn follows_names_and_reads_ids_however_they_are_written() {
        let json =
            Json::parse("{\"info\": {\"props\": {\"object.serial\": \"2766\", \"device.id\": 57}}}").unwrap();
        assert_eq!(json.at(&["info", "props", "object.serial"]).and_then(Json::count), Some(2766));
        assert_eq!(json.at(&["info", "props", "device.id"]).and_then(Json::count), Some(57));
        assert_eq!(json.at(&["info", "nothing", "device.id"]), None);
        assert_eq!(Json::Number(-1.0).count(), None);
        assert_eq!(Json::Number(1.5).count(), None);
        assert_eq!(Json::Text("x".into()).count(), None);
        assert_eq!(Json::Null.list().len(), 0);
    }

    #[test]
    fn reads_text_in_any_language_and_escaped_characters() {
        assert_eq!(Json::parse("\"手柄 ü\"").unwrap().text(), Some("手柄 ü"));
        assert_eq!(Json::parse("\"\\u00fc\\u624b\"").unwrap().text(), Some("ü手"));
        assert_eq!(Json::parse("\"\\ud83c\\udfae\"").unwrap().text(), Some("🎮"));
        assert_eq!(Json::parse("\"a\\/b\\t\"").unwrap().text(), Some("a/b\t"));
        // Half of a pair, or a pair in the wrong order, is not a character.
        assert_eq!(Json::parse("\"\\ud83c\""), None);
        assert_eq!(Json::parse("\"\\ud83c\\u0041\""), None);
        assert_eq!(Json::parse("\"\\udfae\""), None);
        assert_eq!(Json::parse("\"\\u12\""), None);
        assert_eq!(Json::parse("\"\\u+123\""), None);
    }

    #[test]
    fn refuses_what_is_not_json() {
        for broken in [
            "",
            "{",
            "{\"a\":1,}",
            "{\"a\" 1}",
            "{a:1}",
            "[1,2",
            "[1 2]",
            "\"line\nbreak\"",
            "{} x",
            "01",
            "1.",
            "-",
            "1e",
            "tru",
            "nul",
            "\"open",
            "\"bad \\x escape\"",
            "[\"a\":1]",
        ] {
            assert_eq!(Json::parse(broken), None, "{broken:?}");
        }
    }

    #[test]
    fn refuses_nesting_without_end() {
        let fine = format!("{}1{}", "[".repeat(DEEPEST), "]".repeat(DEEPEST));
        assert!(Json::parse(&fine).is_some());
        let deep = format!("{}1{}", "[".repeat(DEEPEST + 1), "]".repeat(DEEPEST + 1));
        assert_eq!(Json::parse(&deep), None);
        let endless = "[".repeat(200_000);
        assert_eq!(Json::parse(&endless), None);
    }
}
