// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Decode the complete message before acting on any of its fields.

use std::{
    collections::BTreeMap,
    fmt::Write,
    io::{self, ErrorKind::InvalidData},
};

pub fn invalid() -> io::Error {
    io::Error::new(InvalidData, "invalid node message")
}

pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(map) => map.get(key),
            _ => None,
        }
    }
    pub fn field(&self, key: &str) -> io::Result<&Self> {
        self.get(key).ok_or_else(invalid)
    }
    pub fn text(&self) -> io::Result<&str> {
        match self {
            Self::String(s) => Ok(s),
            _ => Err(invalid()),
        }
    }
}

pub fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0'..='\x1f' => write!(out, "\\u{:04x}", c as u32).unwrap(),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn parse(input: &str) -> io::Result<Value> {
    let mut p = Parser(input);
    let value = p.value(0)?;
    p.space();
    if !p.0.is_empty() {
        return Err(invalid());
    }
    Ok(value)
}

struct Parser<'a>(&'a str);

impl Parser<'_> {
    fn eat(&mut self, token: &str) -> bool {
        if let Some(rest) = self.0.strip_prefix(token) {
            self.0 = rest;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, token: &str) -> io::Result<()> {
        self.eat(token).then_some(()).ok_or_else(invalid)
    }
    fn space(&mut self) {
        self.0 = self.0.trim_start_matches([' ', '\t', '\r', '\n']);
    }

    fn value(&mut self, depth: usize) -> io::Result<Value> {
        if depth > 64 {
            return Err(invalid());
        }
        self.space();
        if self.eat("{") {
            let mut fields = BTreeMap::new();
            self.space();
            if !self.eat("}") {
                loop {
                    self.space();
                    let key = self.string()?;
                    self.space();
                    self.expect(":")?;
                    if fields.insert(key, self.value(depth + 1)?).is_some() {
                        return Err(invalid());
                    }
                    self.space();
                    if self.eat("}") {
                        break;
                    }
                    self.expect(",")?;
                }
            }
            Ok(Value::Object(fields))
        } else if self.eat("[") {
            let mut items = Vec::new();
            self.space();
            if !self.eat("]") {
                loop {
                    items.push(self.value(depth + 1)?);
                    self.space();
                    if self.eat("]") {
                        break;
                    }
                    self.expect(",")?;
                }
            }
            Ok(Value::Array(items))
        } else if self.eat("null") {
            Ok(Value::Null)
        } else if self.eat("false") {
            Ok(Value::Bool(false))
        } else if self.eat("true") {
            Ok(Value::Bool(true))
        } else if self.0.starts_with('"') {
            self.string().map(Value::String)
        } else {
            let start = self.0;
            self.eat("-");
            if !self.eat("0") {
                self.digits()?;
            }
            if self.eat(".") {
                self.digits()?;
            }
            if self.eat("e") || self.eat("E") {
                if !self.eat("+") {
                    self.eat("-");
                }
                self.digits()?;
            }
            start[..start.len() - self.0.len()]
                .parse()
                .map(Value::Number)
                .map_err(|_| invalid())
        }
    }

    fn digits(&mut self) -> io::Result<()> {
        let len = self.0.len();
        self.0 = self.0.trim_start_matches(|c: char| c.is_ascii_digit());
        (self.0.len() < len).then_some(()).ok_or_else(invalid)
    }

    fn hex(&mut self) -> io::Result<u16> {
        let (digits, tail) = self.0.split_at_checked(4).ok_or_else(invalid)?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        self.0 = tail;
        u16::from_str_radix(digits, 16).map_err(|_| invalid())
    }

    fn string(&mut self) -> io::Result<String> {
        self.expect("\"")?;
        let mut s = String::new();
        loop {
            let mut chars = self.0.chars();
            let mut c = chars.next().ok_or_else(invalid)?;
            if c < ' ' {
                return Err(invalid());
            }
            self.0 = chars.as_str();
            if c == '"' {
                return Ok(s);
            }
            if c == '\\' {
                let esc = chars.next().ok_or_else(invalid)?;
                self.0 = chars.as_str();
                c = match esc {
                    '\\' | '"' | '/' => esc,
                    'b' => '\x08',
                    'f' => '\x0c',
                    't' => '\t',
                    'r' => '\r',
                    'n' => '\n',
                    'u' => {
                        let first = self.hex()?;
                        if (0xd800..=0xdbff).contains(&first) {
                            self.expect("\\u")?;
                            char::decode_utf16([first, self.hex()?])
                                .next()
                                .unwrap()
                                .map_err(|_| invalid())?
                        } else {
                            char::from_u32(first.into()).ok_or_else(invalid)?
                        }
                    }
                    _ => return Err(invalid()),
                };
            }
            s.push(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_complete_unambiguous_messages() {
        for bad in [
            r#"{"code":0,"code":1}"#,
            "[1,]",
            "01",
            "null x",
            r#""\udc00""#,
        ] {
            assert!(parse(bad).is_err());
        }
        let s = "문장\n\0\\\"🍎";
        assert_eq!(parse(&quote(s)).unwrap().text().unwrap(), s);
        assert_eq!(parse(r#""\ud83c\udf4e""#).unwrap().text().unwrap(), "🍎");
    }
}
