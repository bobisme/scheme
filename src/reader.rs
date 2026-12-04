use std::{collections::HashMap, sync::Arc};

use crate::{
    Error, Result, casefold,
    macros::identifier_key,
    numbers::{self, Number},
};

pub(crate) const UNEXPECTED_CLOSE_PAREN: &str = "unexpected ')'";
pub(crate) const UNCLOSED_LIST: &str = "unterminated list (expected ')')";
pub(crate) const UNCLOSED_VECTOR: &str = "unterminated vector (expected ')')";
pub(crate) const UNCLOSED_BYTEVECTOR: &str = "unterminated bytevector (expected ')')";
pub(crate) const UNCLOSED_TEXT: &str = "unterminated string or identifier";
pub(crate) const UNCLOSED_BLOCK_COMMENT: &str = "unterminated block comment (expected '|#')";
pub(crate) const INVALID_ESCAPE: &str = "invalid escape";
pub(crate) const UNCLOSED_HEX_ESCAPE: &str = "unterminated hex escape";
pub(crate) const INVALID_HEX_ESCAPE: &str = "invalid hex escape";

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
    Label(Label),
}

#[derive(Clone, Debug)]
pub(crate) struct Label {
    pub(crate) slot: usize,
    // Targets in a label table use local slots. Only datums outside the table
    // hold an Arc, so circular Scheme data cannot create an Arc cycle.
    pub(crate) table: Option<Arc<LabelTable>>,
}

impl PartialEq for Label {
    fn eq(&self, other: &Self) -> bool {
        self.slot == other.slot
            && match (&self.table, &other.table) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }
}

#[derive(Debug)]
pub(crate) struct LabelTable {
    targets: Vec<Datum>,
    canonical: Vec<usize>,
}

impl LabelTable {
    fn new(targets: Vec<Option<Datum>>) -> Result<Self> {
        let targets: Vec<Datum> = targets
            .into_iter()
            .map(|target| target.ok_or_else(|| Error::new("missing datum label target")))
            .collect::<Result<_>>()?;
        let mut canonical = vec![None; targets.len()];
        let mut chain = Vec::new();
        for start in 0..targets.len() {
            let mut slot = start;
            while canonical[slot].is_none() {
                canonical[slot] = Some(usize::MAX);
                chain.push(slot);
                if let Datum::Label(label) = &targets[slot] {
                    slot = label.slot;
                } else {
                    canonical[slot] = Some(slot);
                    break;
                }
            }
            let target = canonical[slot].unwrap();
            if target == usize::MAX {
                return Err(Error::new("datum labels form a cycle without a datum"));
            }
            for slot in chain.drain(..) {
                canonical[slot] = Some(target);
            }
        }
        Ok(Self {
            targets,
            canonical: canonical.into_iter().map(Option::unwrap).collect(),
        })
    }

    pub(crate) fn target(&self, slot: usize) -> (usize, &Datum) {
        let target = self.canonical[slot];
        (target, &self.targets[target])
    }
}

#[derive(Default)]
struct PendingLabels {
    definitions: HashMap<String, usize>,
    targets: Vec<Option<Datum>>,
}

impl PendingLabels {
    fn finish(self, mut datum: Datum) -> Result<Datum> {
        if !self.targets.is_empty() {
            attach_label_table(&mut datum, &Arc::new(LabelTable::new(self.targets)?));
        }
        Ok(datum)
    }
}

pub(crate) fn attach_label_table(datum: &mut Datum, table: &Arc<LabelTable>) {
    match datum {
        Datum::List(items, tail) => {
            for item in items {
                attach_label_table(item, table);
            }
            if let Some(tail) = tail {
                attach_label_table(tail, table);
            }
        }
        Datum::Vector(items) => {
            for item in items {
                attach_label_table(item, table);
            }
        }
        Datum::Label(label) if label.table.is_none() => label.table = Some(Arc::clone(table)),
        _ => {}
    }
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
            _ => Err(Error::new_kind(
                crate::ErrorKind::Syntax,
                "expected a proper list",
            )),
        }
    }
}

pub(crate) fn read(source: &str) -> Result<Vec<Datum>> {
    read_source(source, false)
}

pub(crate) fn read_source(source: &str, fold_case: bool) -> Result<Vec<Datum>> {
    let mut reader = Reader {
        source,
        rest: source,
        fold_case,
        labels: PendingLabels::default(),
    };
    let mut datums = Vec::new();
    while let Some(datum) = reader
        .read_top()
        .map_err(|e| reader.locate(e, reader.rest))?
    {
        datums.push(datum);
    }
    Ok(datums)
}

pub(crate) fn read_next(
    source: &str,
    position: usize,
    fold_case: bool,
) -> Result<(Option<Datum>, usize, bool)> {
    let mut reader = Reader {
        source,
        rest: &source[position..],
        fold_case,
        labels: PendingLabels::default(),
    };
    let datum = reader
        .read_top()
        .map_err(|e| reader.locate(e, reader.rest))?;
    Ok((
        datum,
        source.len() - reader.rest.len() - position,
        reader.fold_case,
    ))
}

struct Reader<'a> {
    source: &'a str,
    rest: &'a str,
    fold_case: bool,
    labels: PendingLabels,
}

fn delimiter(c: char) -> bool {
    c.is_whitespace() || "()\";'\x60,|".contains(c)
}

impl Reader<'_> {
    #[cold]
    fn locate(&self, error: Error, at: &str) -> Error {
        error
            .with_default_kind(crate::ErrorKind::Read)
            .at(self.source, self.source.len() - at.len())
    }

    #[cold]
    fn error_at(&self, at: &str, message: &str) -> Error {
        self.locate(Error::new(message), at)
    }

    fn read_top(&mut self) -> Result<Option<Datum>> {
        if !self.skip(0)? {
            return Ok(None);
        }
        let datum = self.datum(0)?;
        std::mem::take(&mut self.labels).finish(datum).map(Some)
    }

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
            let start = self.rest;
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
                        return Err(self.error_at(start, UNCLOSED_BLOCK_COMMENT));
                    }
                }
            } else if self.eat("#;") {
                let enclosing = std::mem::take(&mut self.labels);
                let discarded = self.datum(depth + 1)?;
                std::mem::replace(&mut self.labels, enclosing).finish(discarded)?;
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
        let start = self.rest;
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
            return self.list(start, depth, false);
        }
        if self.eat("#(") {
            return self.list(start, depth, true);
        }
        if self.eat("#u8(") || self.eat("#U8(") {
            return self.bytevector(start, depth);
        }
        if let Some(datum) = self.label(depth)? {
            return Ok(datum);
        }
        if self.eat("\"") {
            return Ok(Datum::Text(self.escaped(start, '"')?));
        }
        if self.eat("|") {
            let name = self.escaped(start, '|')?;
            let name = match identifier_key(&name) {
                std::borrow::Cow::Owned(escaped) => escaped,
                std::borrow::Cow::Borrowed(_) => name,
            };
            return Ok(Datum::Name(name));
        }
        if self.eat("#\\") {
            return self
                .character()
                .map(Datum::Char)
                .map_err(|e| self.locate(e, start));
        }
        let fold_case = self.fold_case;
        let token = self.token();
        if token.contains('\0') {
            return Err(self.error_at(start, "NUL in identifier"));
        }
        match token {
            "" if start.starts_with(')') => Err(self.error_at(start, UNEXPECTED_CLOSE_PAREN)),
            "" | "." => Err(self.error_at(start, "expected a datum")),
            _ if token.eq_ignore_ascii_case("#t") || token.eq_ignore_ascii_case("#true") => {
                Ok(Datum::Bool(true))
            }
            _ if token.eq_ignore_ascii_case("#f") || token.eq_ignore_ascii_case("#false") => {
                Ok(Datum::Bool(false))
            }
            _ if numbers::looks_numeric(token) => match numbers::parse(token, 10) {
                Some(Number::Integer(n)) => Ok(Datum::Int(n)),
                Some(Number::Real(n)) => Ok(Datum::Float(n)),
                None => Err(self.error_at(start, "unsupported number or reader syntax")),
            },
            _ => Ok(Datum::Name(if fold_case {
                casefold::fold(token)
            } else {
                token.into()
            })),
        }
    }

    fn character(&mut self) -> Result<char> {
        let source = self.rest;
        let first = self.next().ok_or_else(|| Error::new("missing character"))?;
        if delimiter(first) {
            return Ok(first);
        }
        let fold_case = self.fold_case;
        let tail = self.token();
        if tail.is_empty() {
            return Ok(first);
        }
        if matches!(first, 'x' | 'X') {
            return hex_character(tail);
        }
        let name = &source[..first.len_utf8() + tail.len()];
        let folded;
        let name = if fold_case {
            folded = casefold::fold(name);
            &folded
        } else {
            name
        };
        match name {
            "alarm" => Ok('\x07'),
            "backspace" => Ok('\x08'),
            "delete" => Ok('\x7f'),
            "escape" => Ok('\x1b'),
            "newline" => Ok('\n'),
            "null" => Ok('\0'),
            "return" => Ok('\r'),
            "space" => Ok(' '),
            "tab" => Ok('\t'),
            _ => Err(Error::new("unknown character name")),
        }
    }

    fn label(&mut self, depth: usize) -> Result<Option<Datum>> {
        let Some(rest) = self.rest.strip_prefix('#') else {
            return Ok(None);
        };
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return Ok(None);
        }
        let (number, marker) = rest.split_at(digits);
        let number = number.trim_start_matches('0');
        let slot = if let Some(value) = marker.strip_prefix('=') {
            let slot = self.labels.targets.len();
            if self.labels.definitions.contains_key(number) {
                return Err(Error::new("duplicate datum label"));
            }
            self.labels.definitions.insert(number.to_owned(), slot);
            self.labels.targets.push(None);
            self.rest = value;
            let target = self.datum(depth + 1)?;
            self.labels.targets[slot] = Some(target);
            slot
        } else if let Some(tail) = marker.strip_prefix('#') {
            self.rest = tail;
            *self
                .labels
                .definitions
                .get(number)
                .ok_or_else(|| Error::new("datum label is undefined"))?
        } else {
            return Ok(None);
        };
        Ok(Some(Datum::Label(Label { slot, table: None })))
    }

    fn list(&mut self, start: &str, depth: usize, vector: bool) -> Result<Datum> {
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
                    if self.rest.is_empty() {
                        return Err(self.error_at(start, UNCLOSED_LIST));
                    }
                    return Err(Error::new("expected ')' after dotted tail"));
                }
                return Ok(Datum::List(items, Some(Box::new(tail))));
            }
            items.push(self.datum(depth + 1)?);
        }
        let message = if vector {
            UNCLOSED_VECTOR
        } else {
            UNCLOSED_LIST
        };
        Err(self.error_at(start, message))
    }

    fn bytevector(&mut self, start: &str, depth: usize) -> Result<Datum> {
        let mut bytes = Vec::new();
        while self.skip(depth)? {
            if self.eat(")") {
                return Ok(Datum::Bytevector(bytes.into_boxed_slice()));
            }
            let element = self.rest;
            let Datum::Int(value) = self.datum(depth + 1)? else {
                return Err(self.error_at(element, "bytevector literal expects exact bytes"));
            };
            bytes.push(
                u8::try_from(value).map_err(|_| self.error_at(element, "byte out of range"))?,
            );
        }
        Err(self.error_at(start, UNCLOSED_BYTEVECTOR))
    }

    fn token(&mut self) -> &str {
        let end = self.rest.find(delimiter).unwrap_or(self.rest.len());
        let (token, rest) = self.rest.split_at(end);
        self.rest = rest;
        token
    }

    fn escaped(&mut self, start: &str, terminator: char) -> Result<String> {
        let mut text = String::new();
        while let Some(c) = self.next() {
            if c == terminator {
                return Ok(text);
            }
            if c != '\\' {
                text.push(c);
                continue;
            }
            let escape = self.rest;
            let escaped = match self.next() {
                Some('a') => '\x07',
                Some('b') => '\x08',
                Some('t') => '\t',
                Some('n') => '\n',
                Some('r') => '\r',
                Some(c @ ('\\' | '|' | '"')) => c,
                Some(c @ (' ' | '\t' | '\r' | '\n')) if terminator == '"' => {
                    self.continue_string(c)?;
                    continue;
                }
                Some('x') => {
                    let (hex, rest) = self
                        .rest
                        .split_once(';')
                        .ok_or_else(|| self.error_at(escape, UNCLOSED_HEX_ESCAPE))?;
                    self.rest = rest;
                    hex_character(hex).map_err(|error| self.locate(error, escape))?
                }
                _ => return Err(self.error_at(escape, INVALID_ESCAPE)),
            };
            text.push(escaped);
        }
        Err(self.error_at(start, UNCLOSED_TEXT))
    }

    fn continue_string(&mut self, first: char) -> Result<()> {
        let line_break = if matches!(first, ' ' | '\t') {
            self.rest = self.rest.trim_start_matches([' ', '\t']);
            self.next()
        } else {
            Some(first)
        };
        match line_break {
            Some('\r') => {
                self.eat("\n");
            }
            Some('\n') => {}
            _ => return Err(Error::new("expected a line ending in string continuation")),
        }
        self.rest = self.rest.trim_start_matches([' ', '\t']);
        Ok(())
    }
}

fn hex_character(hex: &str) -> Result<char> {
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::new(INVALID_HEX_ESCAPE));
    }
    u32::from_str_radix(hex, 16)
        .ok()
        .and_then(char::from_u32)
        .ok_or_else(|| Error::new("invalid Unicode scalar value"))
}
