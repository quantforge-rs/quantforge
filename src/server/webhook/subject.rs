//! A certificate's subject as its edge forwards it: the string form of a
//! distinguished name (RFC 4514, and RFC 2253 before it), read strictly.
//! What is read decides who a delivery came from, so nothing is guessed:
//! a name that is not written by the rules is no name, and a value is
//! compared only once every escape in it is undone.

/// The attribute types an edge writes by name, each with its object
/// identifier: a name is written by either, and read as the same type.
const NAMED: [(&str, &str); 6] = [
    ("cn", "2.5.4.3"),
    ("c", "2.5.4.6"),
    ("l", "2.5.4.7"),
    ("st", "2.5.4.8"),
    ("o", "2.5.4.10"),
    ("ou", "2.5.4.11"),
];

/// The most bytes of a subject that are read.
const MAX_BYTES: usize = 2048;

/// One attribute of a name: its type, and its value where the value is
/// text. A value written as the hex of its encoding (`#0c03…`) is kept as
/// unread, and equals nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Attribute {
    kind: String,
    value: Option<String>,
}

/// A certificate's subject: every attribute of every part of the name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Subject(Vec<Attribute>);

impl Subject {
    /// Reads `text` as a distinguished name, or `None` where it is not one:
    /// empty, too long, a part with no type or no `=`, a space or a
    /// character that has to be escaped and is not, an escape that is none,
    /// a quoted value of the formats before RFC 2253, or a value that is
    /// not UTF-8 once its escapes are undone.
    pub(super) fn read(text: &str) -> Option<Self> {
        if text.is_empty() || text.len() > MAX_BYTES {
            return None;
        }
        let mut attributes = Vec::new();
        for part in split(text, b',')? {
            for attribute in split(part, b'+')? {
                let (kind, value) = attribute.split_once('=')?;
                attributes.push(Attribute {
                    kind: kind_of(kind)?,
                    value: match value.strip_prefix('#') {
                        Some(hex) => hex_string(hex)?,
                        None => Some(unescaped(value)?),
                    },
                });
            }
        }
        Some(Self(attributes))
    }

    /// Whether the name holds the attribute `kind` exactly once, with the
    /// text `value`, byte for byte. Twice is no answer: which of the two
    /// an issuer verified is not the reader's to pick.
    pub(super) fn holds(&self, kind: &str, value: &str) -> bool {
        let mut found = self.0.iter().filter(|attribute| attribute.kind == kind);
        match (found.next(), found.next()) {
            (Some(only), None) => only.value.as_deref() == Some(value),
            _ => false,
        }
    }
}

/// An attribute type as every spelling of it is compared: the object
/// identifier of a type this module names, and otherwise the type in
/// lowercase. `None` for what is neither a name nor an identifier.
pub(super) fn kind_of(written: &str) -> Option<String> {
    let lower = written.to_ascii_lowercase();
    let lower = lower.strip_prefix("oid.").unwrap_or(&lower);
    let mut bytes = lower.bytes();
    let first = bytes.next()?;
    let named = first.is_ascii_lowercase()
        && bytes
            .clone()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    let numbered = !lower.starts_with('.')
        && !lower.ends_with('.')
        && !lower.contains("..")
        && lower
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.');
    if !named && !numbered {
        return None;
    }
    let known = NAMED
        .iter()
        .find(|(name, oid)| *name == lower || *oid == lower);
    Some(known.map_or_else(|| lower.to_string(), |(_, oid)| (*oid).to_string()))
}

/// `text` cut at each `separator` that no backslash escapes, or `None`
/// where a piece is empty.
fn split(text: &str, separator: u8) -> Option<Vec<&str>> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (at, byte) in text.bytes().enumerate() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == separator {
            pieces.push(&text[start..at]);
            start = at + 1;
        }
    }
    pieces.push(&text[start..]);
    pieces
        .iter()
        .all(|piece| !piece.is_empty())
        .then_some(pieces)
}

/// A value written as the hex of its encoding: unread where the hex is
/// whole, and no value where it is not.
fn hex_string(hex: &str) -> Option<Option<String>> {
    let whole = !hex.is_empty()
        && hex.len().is_multiple_of(2)
        && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
    whole.then_some(None)
}

/// A value with its escapes undone: a backslash before one of the
/// characters that need one, or before the two hex digits of a byte. A
/// space that begins or ends a value is written escaped.
fn unescaped(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut text = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => {
                let next = *bytes.get(at + 1)?;
                if b" \"#+,;<=>\\".contains(&next) {
                    text.push(next);
                    at += 2;
                } else {
                    let pair = value.get(at + 1..at + 3)?;
                    if !pair.bytes().all(|digit| digit.is_ascii_hexdigit()) {
                        return None;
                    }
                    let byte = u8::from_str_radix(pair, 16).ok()?;
                    if byte == 0 {
                        return None;
                    }
                    text.push(byte);
                    at += 3;
                }
            }
            b'"' | b'+' | b',' | b';' | b'<' | b'>' | 0 => return None,
            b' ' if at == 0 || at + 1 == bytes.len() => return None,
            byte => {
                text.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const O: &str = "2.5.4.10";
    const CN: &str = "2.5.4.3";

    fn subject(text: &str) -> Subject {
        Subject::read(text).unwrap_or_else(|| panic!("{text:?} is a name"))
    }

    #[test]
    fn a_name_is_read_as_each_edge_writes_it() {
        // OpenSSL's RFC 2253 form, which HAProxy and nginx forward.
        let openssl =
            subject("CN=TradingView Webhooks,O=TradingView\\, Inc.,L=Westerville,ST=Ohio,C=US");
        assert!(openssl.holds(O, "TradingView, Inc."));
        assert!(openssl.holds(CN, "TradingView Webhooks"));
        assert!(openssl.holds("2.5.4.6", "US"));
        // The other order, lowercase types, identifiers and hex escapes.
        let other = subject("c=US,2.5.4.10=TradingView\\2C Inc.,OID.2.5.4.3=TradingView Webhooks");
        assert!(other.holds(O, "TradingView, Inc."));
        assert!(other.holds(CN, "TradingView Webhooks"));
        // An attribute of a type this module does not name, by its name
        // and by its identifier, and a value written as hex.
        let more = subject(
            "organizationIdentifier=NTRUS\\+OH-1,1.2.840.113549.1.9.1=#1603612e62,O=TradingView\\, Inc.",
        );
        assert!(more.holds(O, "TradingView, Inc."));
        assert!(more.holds("organizationidentifier", "NTRUS+OH-1"));
        assert!(!more.holds("1.2.840.113549.1.9.1", "a.b"));
    }

    #[test]
    fn a_value_is_compared_whole_once_its_escapes_are_undone() {
        let name = subject("O=TradingView\\, Inc.");
        for other in [
            "TradingView, Inc",
            "tradingview, inc.",
            "TradingView, Inc. ",
            "TradingView\\, Inc.",
            "",
        ] {
            assert!(!name.holds(O, other), "{other:?}");
        }
        assert!(subject("O=A\\=B=C\\\\D\\ ").holds(O, "A=B=C\\D "));
        assert!(subject("O=\\ A").holds(O, " A"));
        assert!(subject("O=\\#A").holds(O, "#A"));
        assert!(subject("O=\\C5\\A0").holds(O, "Š"));
        assert!(subject("O=\\\"A\\\"\\<\\>\\;").holds(O, "\"A\"<>;"));
    }

    #[test]
    fn a_name_that_holds_the_organization_in_another_attribute_does_not_hold_it() {
        for text in [
            // The value of another type, with and without its escape.
            "CN=O\\=TradingView\\, Inc.,O=Someone Else",
            "OU=TradingView\\, Inc.,O=Someone Else",
            "CN=x\\,O\\=TradingView\\, Inc.",
            // Twice, in two parts and in one.
            "O=TradingView\\, Inc.,O=Someone Else",
            "O=Someone Else+O=TradingView\\, Inc.",
            "O=TradingView\\, Inc.,2.5.4.10=TradingView\\, Inc.",
            // Its encoding, which is not read.
            "O=#0c1154726164696e67566965772c20496e632e",
        ] {
            assert!(!subject(text).holds(O, "TradingView, Inc."), "{text}");
        }
    }

    #[test]
    fn what_is_not_written_by_the_rules_is_no_name() {
        let long = format!("O={}", "a".repeat(MAX_BYTES));
        for text in [
            "",
            "O",
            "=TradingView",
            "O=TradingView, Inc.",
            "O=TradingView\\, Inc.,",
            ",O=TradingView\\, Inc.",
            "O=A,,C=US",
            "O=A+",
            "O=\"TradingView, Inc.\"",
            "/C=US/O=TradingView, Inc./CN=TradingView Webhooks",
            "O=A;C=US",
            "O=A<B",
            "O= A",
            "O=A ",
            "O=A\\",
            "O=A\\G1",
            "O=A\\0",
            "O=A\\00",
            "O=\\FF",
            "O=#",
            "O=#0c1",
            "O=#zz",
            "O O=A",
            "1..2=A",
            ".1=A",
            "9x=A",
            long.as_str(),
        ] {
            assert_eq!(Subject::read(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_type_is_one_kind_however_it_is_spelled() {
        for spelled in ["O", "o", "2.5.4.10", "OID.2.5.4.10", "oid.2.5.4.10"] {
            assert_eq!(kind_of(spelled).as_deref(), Some(O), "{spelled}");
        }
        assert_eq!(kind_of("emailAddress").as_deref(), Some("emailaddress"));
        assert_eq!(kind_of("1.2.3").as_deref(), Some("1.2.3"));
        for not_a_type in ["", "-o", "o_u", "2.5.", "o u"] {
            assert_eq!(kind_of(not_a_type), None, "{not_a_type:?}");
        }
    }
}
