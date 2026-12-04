use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Datum {
    Name(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Char(char),
    Text(String),
    List(Vec<Datum>, Option<Box<Datum>>),
    Vector(Vec<Datum>),
    Bytevector(Box<[u8]>),
}

impl Datum {
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Name(name) => Some(name),
            _ => None,
        }
    }

    pub fn list(&self) -> Result<&[Self]> {
        match self {
            Self::List(items, None) => Ok(items),
            _ => Err(Error::new("expected a proper list")),
        }
    }
}

pub(crate) fn read(source: &str) -> Result<Vec<Datum>> {
    let mut reader = Reader {
        rest: source,
        fold_case: false,
    };
    let mut datums = Vec::new();
    while reader.skip(0)? {
        datums.push(reader.datum(0)?);
    }
    Ok(datums)
}

pub(crate) fn read_next(source: &str, fold_case: bool) -> Result<(Option<Datum>, usize, bool)> {
    let mut reader = Reader {
        rest: source,
        fold_case,
    };
    let datum = if reader.skip(0)? {
        Some(reader.datum(0)?)
    } else {
        None
    };
    Ok((datum, source.len() - reader.rest.len(), reader.fold_case))
}

struct Reader<'a> {
    rest: &'a str,
    fold_case: bool,
}

fn delimiter(c: char) -> bool {
    c.is_whitespace() || "()\";'\x60,|".contains(c)
}

impl Reader<'_> {
    fn next(&mut self) -> Option<char> {
        let c = self.rest.chars().next()?;
        self.rest = &self.rest[c.len_utf8()..];
        Some(c)
    }

    fn eat(&mut self, prefix: &str) -> bool {
        if let Some(rest) = self.rest.strip_prefix(prefix) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn skip(&mut self, depth: usize) -> Result<bool> {
        loop {
            self.rest = self.rest.trim_start_matches(char::is_whitespace);
            if self.eat(";") {
                self.rest = self.rest.trim_start_matches(|c| c != '\r' && c != '\n');
            } else if self.eat("#|") {
                let mut level = 1usize;
                while level != 0 {
                    if self.eat("#|") {
                        level += 1;
                    } else if self.eat("|#") {
                        level -= 1;
                    } else if self.next().is_none() {
                        return Err(Error::new("unterminated block comment"));
                    }
                }
            } else if self.eat("#;") {
                self.datum(depth + 1)?;
            } else if self.directive("#!fold-case") {
                self.fold_case = true;
            } else if self.directive("#!no-fold-case") {
                self.fold_case = false;
            } else {
                return Ok(!self.rest.is_empty());
            }
        }
    }

    fn directive(&mut self, name: &str) -> bool {
        self.rest
            .strip_prefix(name)
            .is_some_and(|rest| rest.chars().next().is_none_or(delimiter))
            && self.eat(name)
    }

    fn datum(&mut self, depth: usize) -> Result<Datum> {
        if depth >= 192 {
            return Err(Error::new("reader nesting limit exceeded"));
        }
        self.skip(depth)?;
        let abbreviation = match self.rest.chars().next() {
            Some('\'') => Some(("quote", 1)),
            Some('`') => Some(("quasiquote", 1)),
            Some(',') if self.rest.starts_with(",@") => Some(("unquote-splicing", 2)),
            Some(',') => Some(("unquote", 1)),
            _ => None,
        };
        if let Some((name, len)) = abbreviation {
            self.rest = &self.rest[len..];
            return Ok(Datum::List(
                vec![Datum::Name(name.into()), self.datum(depth + 1)?],
                None,
            ));
        }
        if self.eat("(") {
            return self.list(depth, false);
        }
        if self.eat("#(") {
            return self.list(depth, true);
        }
        if self.eat("#u8(") {
            return self.bytevector(depth);
        }
        if self.eat("\"") {
            return Ok(Datum::Text(self.escaped('"')?));
        }
        if self.eat("|") {
            let name = self.escaped('|')?;
            if name.contains('\0') {
                return Err(Error::new("NUL in identifier"));
            }
            return Ok(Datum::Name(name));
        }
        if self.eat("#\\") {
            let first = self.next().ok_or_else(|| Error::new("missing character"))?;
            if delimiter(first) {
                return Ok(Datum::Char(first));
            }
            let tail = self.token();
            return match (first, tail) {
                (c, "") => Ok(Datum::Char(c)),
                ('s', "pace") => Ok(Datum::Char(' ')),
                ('n', "ewline") => Ok(Datum::Char('\n')),
                ('t', "ab") => Ok(Datum::Char('\t')),
                ('r', "eturn") => Ok(Datum::Char('\r')),
                ('n', "ull") => Ok(Datum::Char('\0')),
                ('x', hex) => Ok(Datum::Char(hex_character(hex)?)),
                _ => Err(Error::new("unknown character name")),
            };
        }
        let fold_case = self.fold_case;
        let token = self.token();
        if token.contains('\0') {
            return Err(Error::new("NUL in identifier"));
        }
        match token {
            "" | "." => Err(Error::new("expected a datum")),
            "#t" | "#true" | "#T" => Ok(Datum::Bool(true)),
            "#f" | "#false" | "#F" => Ok(Datum::Bool(false)),
            "+inf.0" => Ok(Datum::Float(f64::INFINITY)),
            "-inf.0" => Ok(Datum::Float(f64::NEG_INFINITY)),
            "+nan.0" | "-nan.0" => Ok(Datum::Float(f64::NAN)),
            _ => {
                if let Ok(value) = token.parse() {
                    return Ok(Datum::Int(value));
                }
                if let Some(prefix) = token.get(..2) {
                    let radix = match prefix {
                        "#b" | "#B" => Some(2),
                        "#o" | "#O" => Some(8),
                        "#d" | "#D" => Some(10),
                        "#x" | "#X" => Some(16),
                        _ => None,
                    };
                    if let Some(radix) = radix {
                        return i64::from_str_radix(&token[2..], radix)
                            .map(Datum::Int)
                            .map_err(|_| Error::new("invalid or out-of-range exact integer"));
                    }
                }
                let unsigned = token.strip_prefix(['+', '-']).unwrap_or(token);
                if unsigned.starts_with(|c: char| c.is_ascii_digit())
                    || unsigned
                        .strip_prefix('.')
                        .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
                {
                    if token
                        .bytes()
                        .all(|b| b.is_ascii_digit() || b == b'+' || b == b'-')
                    {
                        return Err(Error::new("out-of-range exact integer"));
                    }
                    return token
                        .parse()
                        .map(Datum::Float)
                        .map_err(|_| Error::new("unsupported number"));
                }
                if token.starts_with('#') {
                    return Err(Error::new("unsupported reader syntax"));
                }
                Ok(Datum::Name(if fold_case {
                    token.to_lowercase()
                } else {
                    token.into()
                }))
            }
        }
    }

    fn list(&mut self, depth: usize, vector: bool) -> Result<Datum> {
        let mut items = Vec::new();
        while self.skip(depth)? {
            if self.eat(")") {
                return Ok(if vector {
                    Datum::Vector(items)
                } else {
                    Datum::List(items, None)
                });
            }
            if self
                .rest
                .strip_prefix('.')
                .is_some_and(|s| s.chars().next().is_some_and(delimiter))
            {
                if vector || items.is_empty() {
                    return Err(Error::new("unexpected dotted tail"));
                }
                self.eat(".");
                let tail = self.datum(depth + 1)?;
                self.skip(depth)?;
                if !self.eat(")") {
                    return Err(Error::new("expected ')' after dotted tail"));
                }
                return Ok(Datum::List(items, Some(Box::new(tail))));
            }
            items.push(self.datum(depth + 1)?);
        }
        Err(Error::new("unterminated list"))
    }

    fn bytevector(&mut self, depth: usize) -> Result<Datum> {
        let mut bytes = Vec::new();
        while self.skip(depth)? {
            if self.eat(")") {
                return Ok(Datum::Bytevector(bytes.into_boxed_slice()));
            }
            let Datum::Int(value) = self.datum(depth + 1)? else {
                return Err(Error::new("bytevector literal expects exact bytes"));
            };
            bytes.push(u8::try_from(value).map_err(|_| Error::new("byte out of range"))?);
        }
        Err(Error::new("unterminated bytevector"))
    }

    fn token(&mut self) -> &str {
        let end = self.rest.find(delimiter).unwrap_or(self.rest.len());
        let (token, rest) = self.rest.split_at(end);
        self.rest = rest;
        token
    }

    fn escaped(&mut self, terminator: char) -> Result<String> {
        let mut text = String::new();
        while let Some(c) = self.next() {
            if c == terminator {
                return Ok(text);
            }
            if c != '\\' {
                text.push(c);
                continue;
            }
            let escaped = match self.next() {
                Some('a') => '\x07',
                Some('b') => '\x08',
                Some('t') => '\t',
                Some('n') => '\n',
                Some('r') => '\r',
                Some(c @ ('\\' | '|' | '"')) => c,
                Some('x') => {
                    let (hex, rest) = self
                        .rest
                        .split_once(';')
                        .ok_or_else(|| Error::new("unterminated hex escape"))?;
                    self.rest = rest;
                    hex_character(hex)?
                }
                _ => return Err(Error::new("invalid escape")),
            };
            text.push(escaped);
        }
        Err(Error::new("unterminated string or identifier"))
    }
}

fn hex_character(hex: &str) -> Result<char> {
    u32::from_str_radix(hex, 16)
        .ok()
        .and_then(char::from_u32)
        .ok_or_else(|| Error::new("invalid Unicode scalar value"))
}
