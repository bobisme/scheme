use std::fmt::Write;

use crate::{
    Error, Result,
    macros::spelling,
    primitives::{Primitive, arity, index, text},
    reader::{self, Datum},
};

use super::{Engine, Object, Value, bytevectors, dynamic::Parameter};

// The primitive table keeps this group together. CallWithPort has its
// own VM frame to keep the user's callback in the normal call machinery.
pub(crate) fn is_port_operation(p: Primitive) -> bool {
    (Primitive::CurrentInputPort as usize..=Primitive::FlushOutputPort as usize)
        .contains(&(p as usize))
}

#[derive(Clone, Copy)]
enum Current {
    Input,
    Output,
    Error,
}

impl Current {
    fn from_primitive(p: Primitive) -> Option<Self> {
        match p {
            Primitive::CurrentInputPort => Some(Self::Input),
            Primitive::CurrentOutputPort => Some(Self::Output),
            Primitive::CurrentErrorPort => Some(Self::Error),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Input<T> {
    data: T,
    position: usize,
    fold_case: bool,
}

enum Buffer {
    TextInput(Input<String>),
    TextOutput(String),
    BinaryInput(Input<Box<[u8]>>),
    BinaryOutput(Vec<u8>),
}

pub(crate) struct Port {
    buffer: Buffer,
    closed: bool,
}

impl Port {
    fn input(&self) -> bool {
        matches!(self.buffer, Buffer::TextInput(_) | Buffer::BinaryInput(_))
    }

    fn textual(&self) -> bool {
        matches!(self.buffer, Buffer::TextInput(_) | Buffer::TextOutput(_))
    }
}

struct PortError(Error, bool);

impl From<Error> for PortError {
    fn from(error: Error) -> Self {
        Self(error, false)
    }
}

type PortResult<T> = std::result::Result<T, PortError>;

impl Engine {
    pub(crate) fn datum(&mut self, datum: &Datum, mutable: bool) -> Value {
        match datum {
            Datum::Int(n) => Value::Integer(*n),
            Datum::Float(n) => Value::Float(*n),
            Datum::Bool(b) => Value::Boolean(*b),
            Datum::Char(c) => Value::Character(*c),
            Datum::Text(s) => self.allocate(Object::Text(s.clone())),
            Datum::Name(name) => self.symbol(spelling(name)),
            Datum::List(values, tail) => {
                let mut result = tail
                    .as_ref()
                    .map_or(Value::Nil, |tail| self.datum(tail, mutable));
                for value in values.iter().rev() {
                    let value = self.datum(value, mutable);
                    result = self.allocate(Object::Pair(value, result, mutable));
                }
                result
            }
            Datum::Vector(values) => {
                let values = values
                    .iter()
                    .map(|value| self.datum(value, mutable))
                    .collect();
                self.allocate(Object::Vector(values, mutable))
            }
            Datum::Bytevector(values) => self.allocate(Object::Bytevector(values.clone(), mutable)),
        }
    }

    pub(crate) fn primitive_value(&mut self, primitive: Primitive) -> Value {
        if let Some(current) = Current::from_primitive(primitive) {
            self.port_parameter(current)
        } else {
            Value::Primitive(primitive)
        }
    }

    fn new_port(&mut self, buffer: Buffer) -> Value {
        self.allocate(Object::Port(Box::new(Port {
            buffer,
            closed: false,
        })))
    }

    fn port_parameter(&mut self, current: Current) -> Value {
        if let Some(parameter) = self.port_parameters[current as usize] {
            return parameter;
        }
        let buffer = match current {
            Current::Input => Buffer::TextInput(Input::default()),
            _ => Buffer::TextOutput(String::new()),
        };
        let initial = self.new_port(buffer);
        let parameter = self.allocate(Object::Parameter(Parameter {
            initial,
            converter: Value::Boolean(false),
        }));
        self.port_parameters[current as usize] = Some(parameter);
        self.heap_escaped = true;
        parameter
    }

    fn current_port(&mut self, current: Current) -> Result<Value> {
        let parameter = self.port_parameter(current);
        self.read_parameter(self.object_index(parameter)?, &[])
    }

    fn select_port(&mut self, port: Option<&Value>, default: Current) -> Result<Value> {
        match port {
            Some(&value) => Ok(value),
            None => self.current_port(default),
        }
    }

    pub(super) fn port(&self, value: Value) -> Result<&Port> {
        if let Object::Port(port) = self.object(value)? {
            Ok(port)
        } else {
            Err(port_required())
        }
    }

    fn port_mut(&mut self, value: Value) -> Result<&mut Port> {
        let index = self.object_index(value)? as usize;
        match self.objects.get_mut(index) {
            Some(Object::Port(port)) => Ok(port),
            _ => Err(port_required()),
        }
    }

    fn open_buffer(&mut self, value: Value) -> Result<&mut Buffer> {
        let port = self.port_mut(value)?;
        if port.closed {
            Err(Error::new("port is closed"))
        } else {
            Ok(&mut port.buffer)
        }
    }

    fn read_text(
        &mut self,
        p: Primitive,
        which: Option<&Value>,
        count: usize,
    ) -> PortResult<Value> {
        use Primitive::*;
        let port = self.select_port(which, Current::Input)?;
        let Buffer::TextInput(input) = self.open_buffer(port)? else {
            return Err(Error::new("expected a textual input port").into());
        };
        let remainder = &input.data[input.position..];
        match p {
            CharReady => Ok(Value::Boolean(true)),
            PeekChar | ReadChar => match remainder.chars().next() {
                Some(ch) => {
                    if p == ReadChar {
                        input.position += ch.len_utf8();
                    }
                    Ok(Value::Character(ch))
                }
                None => Ok(Value::Eof),
            },
            Read => {
                let (datum, consumed, fold_case) = reader::read_next(remainder, input.fold_case)
                    .map_err(|e| PortError(e, true))?;
                input.position += consumed;
                input.fold_case = fold_case;
                Ok(datum
                    .as_ref()
                    .map_or(Value::Eof, |datum| self.datum(datum, true)))
            }
            ReadString | ReadLine => {
                if remainder.is_empty() && (p == ReadLine || count != 0) {
                    return Ok(Value::Eof);
                }
                let (length, ending) = if p == ReadLine {
                    let end = remainder.find(['\r', '\n']).unwrap_or(remainder.len());
                    let ending = &remainder[end..];
                    (
                        end,
                        if ending.starts_with("\r\n") {
                            2
                        } else {
                            usize::from(!ending.is_empty())
                        },
                    )
                } else {
                    (
                        remainder
                            .char_indices()
                            .nth(count)
                            .map_or(remainder.len(), |(offset, _)| offset),
                        0,
                    )
                };
                let value = remainder[..length].to_owned();
                input.position += length + ending;
                Ok(self.allocate(Object::Text(value)))
            }
            _ => unreachable!(),
        }
    }

    fn read_binary(&mut self, p: Primitive, which: Option<&Value>, count: usize) -> Result<Value> {
        use Primitive::*;
        let port = self.select_port(which, Current::Input)?;
        let Buffer::BinaryInput(input) = self.open_buffer(port)? else {
            return Err(Error::new("expected a binary input port"));
        };
        let remainder = &input.data[input.position..];
        if p == U8Ready {
            return Ok(Value::Boolean(true));
        }
        if remainder.is_empty() && (p != ReadBytevector || count != 0) {
            return Ok(Value::Eof);
        }
        match p {
            ReadU8 | PeekU8 => {
                let value = remainder[0];
                if p == ReadU8 {
                    input.position += 1;
                }
                Ok(Value::Integer(i64::from(value)))
            }
            ReadBytevector => {
                let count = count.min(remainder.len());
                let bytes = remainder[..count].into();
                input.position += count;
                Ok(self.allocate(Object::Bytevector(bytes, true)))
            }
            _ => unreachable!(),
        }
    }

    fn read_binary_into(&mut self, dest: Value, optional: &[Value]) -> Result<Value> {
        let port = self.select_port(optional.first(), Current::Input)?;
        let port = self.object_index(port)? as usize;
        let dest = self.object_index(dest)? as usize;
        let [dest, port] = self
            .objects
            .get_disjoint_mut([dest, port])
            .map_err(|_| Error::new("expected a mutable bytevector and an input port"))?;
        let dest = bytevectors::mutable_bytes(dest)?;
        let span = bytevectors::byte_range(dest.len(), optional.get(1..).unwrap_or_default())?;
        let Object::Port(port) = port else {
            return Err(port_required());
        };
        if port.closed {
            return Err(Error::new("port is closed"));
        }
        let Buffer::BinaryInput(input) = &mut port.buffer else {
            return Err(Error::new("expected a binary input port"));
        };
        let remainder = &input.data[input.position..];
        if remainder.is_empty() && !span.is_empty() {
            return Ok(Value::Eof);
        }
        let count = span.len().min(remainder.len());
        dest[span.start..span.start + count].copy_from_slice(&remainder[..count]);
        input.position += count;
        Ok(Value::Integer(count as i64))
    }

    fn write_text(&mut self, port: Value, text: &str) -> Result<Value> {
        let Buffer::TextOutput(output) = self.open_buffer(port)? else {
            return Err(Error::new("expected a textual output port"));
        };
        output.push_str(text);
        Ok(Value::Unspecified)
    }

    fn write_binary(&mut self, port: Value, bytes: &[u8]) -> Result<Value> {
        let Buffer::BinaryOutput(output) = self.open_buffer(port)? else {
            return Err(Error::new("expected a binary output port"));
        };
        output.extend_from_slice(bytes);
        Ok(Value::Unspecified)
    }

    fn write_slice(
        &mut self,
        primitive: Primitive,
        source: Value,
        optional: &[Value],
    ) -> Result<Value> {
        let port = self.select_port(optional.first(), Current::Output)?;
        let port = self.object_index(port)? as usize;
        let source = self.object_index(source)? as usize;
        let [source, port] = self
            .objects
            .get_disjoint_mut([source, port])
            .map_err(|_| Error::new("expected a sequence and an output port"))?;
        let Object::Port(port) = port else {
            return Err(port_required());
        };
        if port.closed {
            return Err(Error::new("port is closed"));
        }
        let range = optional.get(1..).unwrap_or_default();
        match (primitive, source, &mut port.buffer) {
            (Primitive::WriteString, Object::Text(source), Buffer::TextOutput(output)) => {
                output.push_str(bytevectors::string_slice(source, range)?);
            }
            (
                Primitive::WriteBytevector,
                Object::Bytevector(source, _),
                Buffer::BinaryOutput(output),
            ) => {
                output.extend_from_slice(&source[bytevectors::byte_range(source.len(), range)?]);
            }
            _ => return Err(Error::new("sequence and output port types do not match")),
        }
        Ok(Value::Unspecified)
    }

    pub(super) fn port_call(
        &mut self,
        p: Primitive,
        args: &[Value],
    ) -> std::result::Result<Value, (Error, bool)> {
        self.port_operation(p, args)
            .map_err(|PortError(error, read)| (error, read))
    }

    fn port_operation(&mut self, p: Primitive, args: &[Value]) -> PortResult<Value> {
        use Primitive::*;
        let value = match (p, args) {
            (CurrentInputPort | CurrentOutputPort | CurrentErrorPort, []) => {
                self.current_port(Current::from_primitive(p).unwrap())?
            }
            (
                PortP | InputPortP | OutputPortP | TextualPortP | BinaryPortP | InputOpenP
                | OutputOpenP,
                [value],
            ) => Value::Boolean(self.port(*value).is_ok_and(|port| match p {
                PortP => true,
                InputPortP => port.input(),
                OutputPortP => !port.input(),
                TextualPortP => port.textual(),
                BinaryPortP => !port.textual(),
                InputOpenP => port.input() && !port.closed,
                OutputOpenP => !port.input() && !port.closed,
                _ => unreachable!(),
            })),
            (ClosePort | CloseInputPort | CloseOutputPort, [value]) => {
                let port = self.port_mut(*value)?;
                if (p == CloseInputPort && !port.input()) || (p == CloseOutputPort && port.input())
                {
                    return Err(Error::new("port direction does not match close procedure").into());
                }
                port.closed = true;
                Value::Unspecified
            }
            (OpenInputString, [source]) => {
                let data = text(self, *source)?.to_owned();
                self.new_port(Buffer::TextInput(Input {
                    data,
                    ..Input::default()
                }))
            }
            (OpenInputBytevector, [source]) => {
                let data = bytevectors::bytes(self, *source)?.into();
                self.new_port(Buffer::BinaryInput(Input {
                    data,
                    ..Input::default()
                }))
            }
            (OpenOutputString, []) => self.new_port(Buffer::TextOutput(String::new())),
            (OpenOutputBytevector, []) => self.new_port(Buffer::BinaryOutput(Vec::new())),
            (GetOutputString, [port]) => {
                let Buffer::TextOutput(data) = &self.port(*port)?.buffer else {
                    return Err(Error::new("expected a string output port").into());
                };
                self.allocate(Object::Text(data.clone()))
            }
            (GetOutputBytevector, [port]) => {
                let Buffer::BinaryOutput(data) = &self.port(*port)?.buffer else {
                    return Err(Error::new("expected a bytevector output port").into());
                };
                self.allocate(Object::Bytevector(data.as_slice().into(), true))
            }
            (Eof, []) => Value::Eof,
            (EofP, [value]) => Value::Boolean(*value == Value::Eof),
            (ReadErrorP, [value]) => Value::Boolean(matches!(
                self.object(*value),
                Ok(Object::Condition(_, _, true))
            )),
            (Read | CharReady | ReadChar | PeekChar | ReadLine, optional)
                if optional.len() <= 1 =>
            {
                return self.read_text(p, optional.first(), 0);
            }
            (ReadString, [count, optional @ ..]) if optional.len() <= 1 => {
                return self.read_text(p, optional.first(), index(*count)?);
            }
            (ReadU8 | PeekU8 | U8Ready, optional) if optional.len() <= 1 => {
                self.read_binary(p, optional.first(), 0)?
            }
            (ReadBytevector, [count, optional @ ..]) if optional.len() <= 1 => {
                self.read_binary(p, optional.first(), index(*count)?)?
            }
            (ReadBytevectorInto, [dest, optional @ ..]) if optional.len() <= 3 => {
                self.read_binary_into(*dest, optional)?
            }
            (Write | Display | WriteSimple, [value, optional @ ..]) if optional.len() <= 1 => {
                let port = self.select_port(optional.first(), Current::Output)?;
                let text = self.format_datum(*value, p == Display)?;
                self.write_text(port, &text)?
            }
            (WriteChar, [Value::Character(ch), optional @ ..]) if optional.len() <= 1 => {
                let port = self.select_port(optional.first(), Current::Output)?;
                self.write_text(port, ch.encode_utf8(&mut [0; 4]))?
            }
            (WriteString | WriteBytevector, [value, optional @ ..]) if optional.len() <= 3 => {
                self.write_slice(p, *value, optional)?
            }
            (Newline, optional) if optional.len() <= 1 => {
                let port = self.select_port(optional.first(), Current::Output)?;
                self.write_text(port, "\n")?
            }
            (WriteU8, [value, optional @ ..]) if optional.len() <= 1 => {
                let port = self.select_port(optional.first(), Current::Output)?;
                self.write_binary(port, &[bytevectors::byte(*value)?])?
            }
            (FlushOutputPort, optional) if optional.len() <= 1 => {
                let port = self.select_port(optional.first(), Current::Output)?;
                match self.open_buffer(port)? {
                    Buffer::TextOutput(_) | Buffer::BinaryOutput(_) => Value::Unspecified,
                    _ => return Err(Error::new("expected an output port").into()),
                }
            }
            _ => return Err(arity().into()),
        };
        Ok(value)
    }
}

fn port_required() -> Error {
    Error::new("expected a port")
}

pub(super) fn write_escaped(out: &mut String, value: &str, delimiter: char) {
    out.push(delimiter);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch == delimiter => {
                out.push('\\');
                out.push(ch);
            }
            ch if ch.is_control() => write!(out, "\\x{:x};", u32::from(ch)).unwrap(),
            ch => out.push(ch),
        }
    }
    out.push(delimiter);
}

pub(super) fn write_symbol(out: &mut String, value: &str) {
    if value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"!$%&*/:<=>?^_~+-.@".contains(&b))
        && matches!(reader::read_next(value, false), Ok((Some(Datum::Name(ref name)), _, _)) if name == value)
    {
        out.push_str(value);
    } else {
        write_escaped(out, value, '|');
    }
}
