use std::ops::Range;

use crate::{
    Error, Result,
    primitives::{Primitive, arity, index, list_parts, text, vector},
};

use super::{
    Engine, Function, Object, Op, Operand, Reg, Value,
    bytevectors::{offsets, string_range, string_slice},
    dynamic::Instruction,
};

#[derive(Clone, Copy)]
pub(crate) enum SequenceKind {
    List,
    String,
    Vector,
}

pub(super) fn iterator_function(kind: SequenceKind, collect: bool) -> Function {
    const INPUTS: Reg = 0;
    const LIMIT: Reg = 1;
    const POSITION: Reg = 2;
    const PROCEDURE: Reg = 3;
    const ARGUMENTS: Reg = 4;
    const APPLY: Reg = 5;
    const RESULT: Reg = 6;
    const REVERSED: Reg = 7;
    let mut code = vec![
        Op::Constant(APPLY, Value::Primitive(Primitive::Apply)),
        Op::Constant(REVERSED, Value::Nil),
        Op::Dynamic(Instruction::SequenceNext(
            kind, INPUTS, LIMIT, POSITION, ARGUMENTS,
        )),
        Op::JumpFalse(ARGUMENTS, 0),
        Op::Call(RESULT, APPLY, PROCEDURE, 2),
    ];
    if collect {
        code.push(Op::Binary(
            REVERSED,
            Primitive::Cons,
            Operand::Register(RESULT),
            Operand::Register(REVERSED),
        ));
    }
    code.push(Op::Jump(2));
    code[3] = Op::JumpFalse(ARGUMENTS, code.len());
    if collect {
        code.push(Op::Dynamic(Instruction::SequenceResult(
            kind, RESULT, REVERSED,
        )));
    } else {
        code.push(Op::Constant(RESULT, Value::Unspecified));
    }
    code.push(Op::Return(RESULT));
    Function {
        name: None,
        code,
        slots: 8,
        arity: 4,
        rest: false,
        captures: Vec::new(),
        locals: Vec::new(),
        continuation_cells: Vec::new(),
        typed: None,
        scalar: false,
    }
}

impl Engine {
    fn finite_list_len(&self, mut cursor: Value) -> Result<Option<usize>> {
        let mut fast = cursor;
        let mut length = 0;
        while cursor != Value::Nil {
            cursor = self.pair(cursor)?.1;
            length += 1;
            let Ok(next_fast) = self.list_fast_cursor(cursor, fast) else {
                return Ok(None);
            };
            fast = next_fast;
        }
        Ok(Some(length))
    }

    pub(super) fn prepare_sequence(
        &mut self,
        kind: SequenceKind,
        args: &mut Vec<Value>,
    ) -> Result<()> {
        let [procedure, inputs @ ..] = args.as_slice() else {
            return Err(arity());
        };
        if inputs.is_empty() {
            return Err(arity());
        }
        let procedure = *procedure;
        self.check_callable(procedure)?;
        let mut limit = None;
        let mut cursors = Vec::with_capacity(inputs.len());
        for &input in inputs {
            let (cursor, count) = match kind {
                SequenceKind::List => (input, self.finite_list_len(input)?),
                SequenceKind::Vector => (input, Some(vector(self, input)?.len())),
                SequenceKind::String => {
                    let values: Vec<_> = text(self, input)?.chars().map(Value::Character).collect();
                    let count = values.len();
                    (self.allocate(Object::Vector(values, false)), Some(count))
                }
            };
            if let Some(count) = count {
                limit = Some(limit.map_or(count, |old: usize| old.min(count)));
            }
            cursors.push(cursor);
        }
        let limit = limit.ok_or_else(|| Error::new("sequence iteration needs a finite input"))?;
        let inputs = self.allocate(Object::Vector(cursors, false));
        args.clear();
        args.extend([
            inputs,
            Value::Integer(limit as i64),
            Value::Integer(0),
            procedure,
        ]);
        Ok(())
    }

    pub(super) fn sequence_arguments(
        &mut self,
        kind: SequenceKind,
        inputs: Value,
        position: usize,
    ) -> Result<(Value, Value)> {
        let cursors = vector(self, inputs)?;
        let mut values = Vec::with_capacity(cursors.len());
        let inputs = match kind {
            SequenceKind::List => {
                let mut next = Vec::with_capacity(cursors.len());
                for &cursor in cursors {
                    let (value, rest) = self.pair(cursor)?;
                    values.push(value);
                    next.push(rest);
                }
                // The previous cursors remain available to continuations
                // captured by the user's procedure.
                self.allocate(Object::Vector(next, false))
            }
            SequenceKind::String | SequenceKind::Vector => {
                for &cursor in cursors {
                    values.push(vector(self, cursor)?[position]);
                }
                inputs
            }
        };
        Ok((inputs, self.list(values.into_iter())))
    }

    pub(super) fn sequence_result(&mut self, kind: SequenceKind, reversed: Value) -> Result<Value> {
        let mut elements = list_parts(self, reversed)?;
        if elements
            .iter()
            .any(|&value| matches!(self.object(value), Ok(Object::Values(_))))
        {
            return Err(Error::new("map procedure must return one value"));
        }
        elements.reverse();
        Ok(match kind {
            SequenceKind::List => self.list(elements.into_iter()),
            SequenceKind::String => self.allocate(Object::Text(string_from(elements)?, true)),
            SequenceKind::Vector => self.allocate(Object::Vector(elements, true)),
        })
    }
}

pub(crate) fn is_operation(primitive: Primitive) -> bool {
    (Primitive::MakeString as usize..=Primitive::VectorAppend as usize)
        .contains(&(primitive as usize))
        || primitive == Primitive::VectorToList
}

fn character(value: Value) -> Result<char> {
    match value {
        Value::Character(character) => Ok(character),
        _ => Err(Error::new("expected a character")),
    }
}

fn filled_string(count: usize, fill: char) -> Result<String> {
    let mut value = String::new();
    let bytes = count
        .checked_mul(fill.len_utf8())
        .ok_or_else(|| Error::new("string too large"))?;
    value
        .try_reserve_exact(bytes)
        .map_err(|_| Error::new("string too large"))?;
    value.extend(std::iter::repeat_n(fill, count));
    Ok(value)
}

fn string_from(values: impl IntoIterator<Item = Value>) -> Result<String> {
    values.into_iter().map(character).collect()
}

fn vector_range(len: usize, range: &[Value]) -> Result<Range<usize>> {
    let (first, last) = offsets(range)?;
    let last = last.unwrap_or(len);
    if first <= last && last <= len {
        Ok(first..last)
    } else {
        Err(Error::new("vector range out of bounds"))
    }
}

fn write_string(vm: &mut Engine, to: Value, range: &[Value], value: &str) -> Result<Value> {
    let Object::Text(destination, true) = vm.object_mut(to)? else {
        return Err(Error::new("expected a mutable string"));
    };
    let span = string_range(destination, range)?;
    destination.replace_range(span, value);
    Ok(Value::Unspecified)
}

fn range_end(at: i64, len: usize) -> Result<Value> {
    i64::try_from(len)
        .ok()
        .and_then(|len| at.checked_add(len))
        .map(Value::Integer)
        .ok_or_else(|| Error::new("sequence range out of bounds"))
}

fn vector_copy_into(
    vm: &mut Engine,
    to: Value,
    at: usize,
    from: Value,
    range: &[Value],
) -> Result<Value> {
    let span = vector_range(vector(vm, from)?.len(), range)?;
    let length = vector(vm, to)?.len();
    let end = at
        .checked_add(span.len())
        .filter(|&end| end <= length)
        .ok_or_else(|| Error::new("vector copy destination out of bounds"))?;
    let from_index = vm.object_index(from)? as usize;
    let to_index = vm.object_index(to)? as usize;
    let Object::Vector(destination, true) = vm.object_mut(to)? else {
        return Err(Error::new("expected a mutable vector"));
    };
    if from_index == to_index {
        destination.copy_within(span, at);
    } else {
        let [destination, source] = vm.objects.get_disjoint_mut([to_index, from_index]).unwrap();
        let (Object::Vector(destination, _), Object::Vector(source, _)) = (destination, source)
        else {
            unreachable!("both vectors were validated")
        };
        destination[at..end].copy_from_slice(&source[span]);
    }
    Ok(Value::Unspecified)
}

pub(crate) fn apply(vm: &mut Engine, primitive: Primitive, args: &[Value]) -> Result<Value> {
    use Primitive::*;
    let string = match (primitive, args) {
        (MakeString, [size, fill @ ..]) if fill.len() <= 1 => {
            let fill = fill
                .first()
                .copied()
                .map(character)
                .transpose()?
                .unwrap_or('\0');
            filled_string(index(*size)?, fill)?
        }
        (StringSet, [to, at, value]) => {
            let end = range_end(at.as_integer()?, 1)?;
            let mut utf8 = [0; 4];
            return write_string(
                vm,
                *to,
                &[*at, end],
                character(*value)?.encode_utf8(&mut utf8),
            );
        }
        (Substring, [value, range @ ..]) if range.len() == 2 => {
            string_slice(text(vm, *value)?, range)?.to_owned()
        }
        (StringCopy, [value, range @ ..]) if range.len() <= 2 => {
            string_slice(text(vm, *value)?, range)?.to_owned()
        }
        (StringCopyInto, [to, at, from, range @ ..]) if range.len() <= 2 => {
            let copied = string_slice(text(vm, *from)?, range)?.to_owned();
            let end = range_end(at.as_integer()?, copied.chars().count())?;
            return write_string(vm, *to, &[*at, end], &copied);
        }
        (StringFill, [to, value, range @ ..]) if range.len() <= 2 => {
            let size = string_slice(text(vm, *to)?, range)?.chars().count();
            let copied = filled_string(size, character(*value)?)?;
            return write_string(vm, *to, range, &copied);
        }
        (ListToString, [value]) => string_from(list_parts(vm, *value)?)?,
        (StringToList | StringToVector, [value, range @ ..]) if range.len() <= 2 => {
            let values: Vec<_> = string_slice(text(vm, *value)?, range)?
                .chars()
                .map(Value::Character)
                .collect();
            return Ok(if primitive == StringToList {
                vm.list(values.into_iter())
            } else {
                vm.allocate(Object::Vector(values, true))
            });
        }
        (VectorToString, [value, range @ ..]) if range.len() <= 2 => {
            let values = vector(vm, *value)?;
            string_from(values[vector_range(values.len(), range)?].iter().copied())?
        }
        (VectorToList | VectorCopy, [value, range @ ..]) if range.len() <= 2 => {
            let values = vector(vm, *value)?;
            let values = values[vector_range(values.len(), range)?].to_vec();
            return Ok(if primitive == VectorToList {
                vm.list(values.into_iter())
            } else {
                vm.allocate(Object::Vector(values, true))
            });
        }
        (VectorCopyInto, [to, at, from, range @ ..]) if range.len() <= 2 => {
            return vector_copy_into(vm, *to, index(*at)?, *from, range);
        }
        (VectorFill, [vector, value, range @ ..]) if range.len() <= 2 => {
            let Object::Vector(values, true) = vm.object_mut(*vector)? else {
                return Err(Error::new("expected a mutable vector"));
            };
            let span = vector_range(values.len(), range)?;
            values[span].fill(*value);
            return Ok(Value::Unspecified);
        }
        (VectorAppend, _) => {
            let mut joined = Vec::new();
            for &value in args {
                let values = vector(vm, value)?;
                joined
                    .try_reserve(values.len())
                    .map_err(|_| Error::new("vector too large"))?;
                joined.extend_from_slice(values);
            }
            return Ok(vm.allocate(Object::Vector(joined, true)));
        }
        _ => return Err(arity()),
    };
    Ok(vm.allocate(Object::Text(string, true)))
}
