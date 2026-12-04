use std::{collections::HashMap, fmt::Write};

use crate::{Error, Result};

use super::{Engine, Object, ObjectRef, Value, ports};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Write,
    Shared,
    Simple,
    Display,
}

enum Visit {
    Enter(Value),
    Leave(ObjectRef),
}

fn find_labels(vm: &Engine, datum: Value, mode: Mode) -> Result<HashMap<ObjectRef, Option<usize>>> {
    let mut seen = HashMap::new();
    let mut labels = HashMap::new();
    if !matches!(datum, Value::Object(_)) {
        return Ok(labels);
    }
    let mut pending = vec![Visit::Enter(datum)];
    while let Some(visit) = pending.pop() {
        let datum = match visit {
            Visit::Enter(datum) => datum,
            Visit::Leave(reference) => {
                seen.insert(reference, false);
                continue;
            }
        };
        let Value::Object(reference) = datum else {
            continue;
        };
        if let Some(&active) = seen.get(&reference) {
            if active && mode == Mode::Simple {
                return Err(Error::new("cannot write a cyclic datum with write-simple"));
            }
            if active || mode == Mode::Shared {
                labels.insert(reference, None);
            }
        } else if let Ok((car, cdr)) = vm.pair(datum) {
            seen.insert(reference, true);
            pending.extend([
                Visit::Leave(reference),
                Visit::Enter(cdr),
                Visit::Enter(car),
            ]);
        } else if let Ok(Object::Vector(elements, _)) = vm.object(datum) {
            seen.insert(reference, true);
            pending.push(Visit::Leave(reference));
            pending.extend(elements.iter().rev().copied().map(Visit::Enter));
        }
    }
    Ok(labels)
}

struct Writer<'a> {
    engine: &'a Engine,
    output: String,
    mode: Mode,
    labels: HashMap<ObjectRef, Option<usize>>,
    next_label: usize,
}

impl Engine {
    /// Format a Scheme value using readable datum syntax where available.
    pub fn write(&self, value: Value) -> Result<String> {
        self.format_datum(value, Mode::Write)
    }

    pub(super) fn format_datum(&self, value: Value, mode: Mode) -> Result<String> {
        let mut writer = Writer {
            engine: self,
            output: String::new(),
            mode,
            labels: find_labels(self, value, mode)?,
            next_label: 0,
        };
        writer.datum(value, 0)?;
        Ok(writer.output)
    }
}

impl Writer<'_> {
    fn pair(&mut self, mut car: Value, mut cdr: Value, depth: usize) -> Result<()> {
        self.output.push('(');
        loop {
            self.datum(car, depth + 1)?;
            if cdr == Value::Nil {
                break;
            }
            if let Value::Object(reference) = cdr
                && !self.labels.contains_key(&reference)
                && let Ok(pair) = self.engine.pair(cdr)
            {
                self.output.push(' ');
                (car, cdr) = pair;
                continue;
            }
            self.output.push_str(" . ");
            self.datum(cdr, depth + 1)?;
            break;
        }
        self.output.push(')');
        Ok(())
    }

    fn datum(&mut self, value: Value, depth: usize) -> Result<()> {
        if let Value::Object(reference) = value
            && let Some(label) = self.labels.get_mut(&reference)
        {
            if let Some(number) = label {
                write!(self.output, "#{number}#").unwrap();
                return Ok(());
            }
            write!(self.output, "#{}=", self.next_label).unwrap();
            *label = Some(self.next_label);
            self.next_label += 1;
        }
        if depth >= 192 {
            return Err(Error::new("datum nesting limit exceeded"));
        }
        let display = self.mode == Mode::Display;
        let out = &mut self.output;
        match value {
            Value::Integer(n) => write!(out, "{n}").unwrap(),
            Value::Float(n) if n.is_nan() => out.push_str("+nan.0"),
            Value::Float(n) if n == f64::INFINITY => out.push_str("+inf.0"),
            Value::Float(n) if n == f64::NEG_INFINITY => out.push_str("-inf.0"),
            Value::Float(n) => write!(out, "{n:?}").unwrap(),
            Value::Boolean(b) => out.push_str(if b { "#t" } else { "#f" }),
            Value::Character(c) if display => out.push(c),
            Value::Character(c) => match c {
                ' ' => out.push_str("#\\space"),
                '\n' => out.push_str("#\\newline"),
                c if c.is_control() => write!(out, "#\\x{:x}", u32::from(c)).unwrap(),
                _ => write!(out, "#\\{c}").unwrap(),
            },
            Value::Nil => out.push_str("()"),
            Value::Unspecified => out.push_str("#<unspecified>"),
            Value::Eof => out.push_str("#<eof>"),
            Value::Primitive(_) => out.push_str("#<procedure>"),
            Value::Object(_) => {
                if let Ok((car, cdr)) = self.engine.pair(value) {
                    return self.pair(car, cdr, depth);
                }
                match self.engine.object(value)? {
                    Object::Vector(values, _) => {
                        out.push_str("#(");
                        for (i, &value) in values.iter().enumerate() {
                            if i != 0 {
                                self.output.push(' ');
                            }
                            self.datum(value, depth + 1)?;
                        }
                        self.output.push(')');
                    }
                    Object::Text(s, _) if display => out.push_str(s),
                    Object::Text(s, _) => ports::write_escaped(out, s, '"'),
                    Object::Bytevector(bytes, _) => {
                        out.push_str("#u8(");
                        for (i, byte) in bytes.iter().enumerate() {
                            if i != 0 {
                                out.push(' ');
                            }
                            write!(out, "{byte}").unwrap();
                        }
                        out.push(')');
                    }
                    Object::Symbol(s) if display => out.push_str(s),
                    Object::Symbol(s) => ports::write_symbol(out, s),
                    Object::Values(_) => out.push_str("#<multiple values>"),
                    Object::Condition(..) => out.push_str("#<error-object>"),
                    Object::RecordType => out.push_str("#<record-type>"),
                    Object::Record(..) => out.push_str("#<record>"),
                    Object::Port(_) => out.push_str("#<port>"),
                    _ => out.push_str("#<procedure>"),
                }
            }
        }
        Ok(())
    }
}
