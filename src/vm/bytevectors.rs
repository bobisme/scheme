use std::ops::Range;

use super::{Engine, Object, Value};
use crate::{
    Error, Result,
    primitives::{Primitive, arity, index, text},
};

pub(super) fn byte(value: Value) -> Result<u8> {
    u8::try_from(value.as_integer()?).map_err(|_| Error::new("byte out of range"))
}

pub(super) fn bytes(vm: &Engine, value: Value) -> Result<&[u8]> {
    match vm.object(value)? {
        Object::Bytevector(bytes, _) => Ok(bytes),
        _ => Err(Error::new("expected a bytevector")),
    }
}

pub(super) fn offsets(args: &[Value]) -> Result<(usize, Option<usize>)> {
    Ok((
        args.first().copied().map(index).transpose()?.unwrap_or(0),
        args.get(1).copied().map(index).transpose()?,
    ))
}

pub(super) fn byte_range(len: usize, args: &[Value]) -> Result<Range<usize>> {
    let (start, end) = offsets(args)?;
    let end = end.unwrap_or(len);
    if start <= end && end <= len {
        Ok(start..end)
    } else {
        Err(Error::new("bytevector range out of bounds"))
    }
}

fn char_boundary(string: &str, index: usize) -> Result<usize> {
    string
        .char_indices()
        .map(|(offset, _)| offset)
        .chain(std::iter::once(string.len()))
        .nth(index)
        .ok_or_else(|| Error::new("string index out of range"))
}

pub(super) fn mutable_bytes(object: &mut Object) -> Result<&mut [u8]> {
    match object {
        Object::Bytevector(bytes, true) => Ok(bytes),
        _ => Err(Error::new("expected a mutable bytevector")),
    }
}

fn copy_into(vm: &mut Engine, to: Value, at: usize, from: Value, range: &[Value]) -> Result<Value> {
    let span = byte_range(bytes(vm, from)?.len(), range)?;
    let end = at
        .checked_add(span.len())
        .ok_or_else(destination_out_of_bounds)?;
    let to = vm.object_index(to)? as usize;
    let from = vm.object_index(from)? as usize;
    // Byte stores cannot make temporary heap objects escape.
    if to == from {
        let data = mutable_bytes(&mut vm.objects[to])?;
        if end > data.len() {
            return Err(destination_out_of_bounds());
        }
        data.copy_within(span, at);
    } else {
        let [destination, source] = vm
            .objects
            .get_disjoint_mut([to, from])
            .map_err(|_| Error::new("expected bytevectors"))?;
        let destination = mutable_bytes(destination)?;
        let Object::Bytevector(source, _) = source else {
            unreachable!("source bytevector was validated");
        };
        destination
            .get_mut(at..end)
            .ok_or_else(destination_out_of_bounds)?
            .copy_from_slice(&source[span]);
    }
    Ok(Value::Unspecified)
}

fn destination_out_of_bounds() -> Error {
    Error::new("bytevector copy destination out of bounds")
}

fn too_large() -> Error {
    Error::new("bytevector too large")
}

pub(crate) fn apply(vm: &mut Engine, p: Primitive, args: &[Value]) -> Result<Value> {
    use Primitive::*;
    let data = match (p, args) {
        (IsBytevector, [value]) => {
            return Ok(Value::Boolean(matches!(
                vm.object(*value),
                Ok(Object::Bytevector(..))
            )));
        }
        (BytevectorLength, [value]) => {
            return Ok(Value::Integer(bytes(vm, *value)?.len() as i64));
        }
        (BytevectorRef, [value, at]) => {
            let value = bytes(vm, *value)?
                .get(index(*at)?)
                .ok_or_else(|| Error::new("bytevector index out of range"))?;
            return Ok(Value::Integer(i64::from(*value)));
        }
        (BytevectorSet, [target, at, value]) => {
            let at = index(*at)?;
            let value = byte(*value)?;
            let target = vm.object_index(*target)? as usize;
            let target = vm
                .objects
                .get_mut(target)
                .ok_or_else(|| Error::new("expected a mutable bytevector"))?;
            *mutable_bytes(target)?
                .get_mut(at)
                .ok_or_else(|| Error::new("bytevector index out of range"))? = value;
            return Ok(Value::Unspecified);
        }
        (BytevectorCopyInto, [to, at, from, range @ ..]) if range.len() <= 2 => {
            return copy_into(vm, *to, index(*at)?, *from, range);
        }
        (MakeBytevector, [size, fill @ ..]) if fill.len() <= 1 => {
            let size = index(*size)?;
            let fill = fill.first().copied().map(byte).transpose()?.unwrap_or(0);
            let mut data = Vec::new();
            data.try_reserve_exact(size).map_err(|_| too_large())?;
            data.resize(size, fill);
            data.into_boxed_slice()
        }
        (Bytevector, values) => values.iter().copied().map(byte).collect::<Result<_>>()?,
        (BytevectorCopy, [value, range @ ..]) if range.len() <= 2 => {
            let data = bytes(vm, *value)?;
            data[byte_range(data.len(), range)?].into()
        }
        (BytevectorAppend, values) => {
            let mut data = Vec::new();
            for &value in values {
                let chunk = bytes(vm, value)?;
                data.try_reserve(chunk.len()).map_err(|_| too_large())?;
                data.extend_from_slice(chunk);
            }
            data.into_boxed_slice()
        }
        (Utf8ToString, [value, range @ ..]) if range.len() <= 2 => {
            let data = bytes(vm, *value)?;
            let string = str::from_utf8(&data[byte_range(data.len(), range)?])
                .map_err(|_| Error::new("invalid UTF-8"))?;
            return Ok(vm.allocate(Object::Text(string.to_owned(), true)));
        }
        (StringToUtf8, [value, range @ ..]) if range.len() <= 2 => {
            string_slice(text(vm, *value)?, range)?.as_bytes().into()
        }
        _ => return Err(arity()),
    };
    Ok(vm.allocate(Object::Bytevector(data, true)))
}

pub(super) fn string_slice<'a>(string: &'a str, range: &[Value]) -> Result<&'a str> {
    Ok(&string[string_range(string, range)?])
}

pub(super) fn string_range(string: &str, range: &[Value]) -> Result<Range<usize>> {
    let (start, end) = offsets(range)?;
    let first = if start == 0 {
        0
    } else {
        char_boundary(string, start)?
    };
    let tail = &string[first..];
    let last = if let Some(end) = end {
        let count = end
            .checked_sub(start)
            .ok_or_else(|| Error::new("reversed string range"))?;
        char_boundary(tail, count)?
    } else {
        tail.len()
    };
    Ok(first..first + last)
}
