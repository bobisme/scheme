//! Fuse counted reductions and list-to-vector updates over exact integers.
//! The compiler retains ordinary bytecode for values outside a kernel's domain.

use crate::{
    Result,
    primitives::{Primitive, floor_rem},
    reader::Datum,
    vm::{Engine, Index, Object, PACKED_END, Reg, Value},
};

#[derive(Clone, Copy)]
pub(crate) enum Operand {
    Slot(Reg),
    Constant(i64),
}

#[derive(Clone, Copy)]
pub(crate) enum Kernel {
    ModularFold {
        counter: Reg,
        accumulator: Reg,
        limit: Operand,
        multiplier: i64,
        divisor: i64,
    },
    HostFold {
        counter: Reg,
        accumulator: Reg,
        limit: Operand,
        callback: Index,
        args: [Option<i32>; 2],
    },
    VectorUpdate {
        list: Reg,
        vector: Operand,
        divisor: Operand,
        increment: Operand,
    },
}

/// Split a call without interpreting its operator as a standard binding.
fn call(datum: &Datum) -> Option<(&str, &[Datum])> {
    let (head, args) = datum.list().ok()?.split_first()?;
    Some((head.name()?, args))
}

fn named<'a>(datum: &'a Datum, name: &str) -> Option<&'a [Datum]> {
    let (head, args) = call(datum)?;
    (head == name).then_some(args)
}

fn integer(datum: &Datum) -> Option<i64> {
    match datum {
        Datum::Int(n) => Some(*n),
        _ => None,
    }
}

pub(crate) enum Pattern<'a> {
    ModularFold {
        limit: &'a Datum,
        multiplier: i64,
        divisor: i64,
    },
    HostFold {
        limit: &'a Datum,
        callback: &'a str,
        args: [Option<i32>; 2],
    },
    VectorUpdate {
        vector: &'a Datum,
        divisor: &'a Datum,
        increment: &'a Datum,
    },
}

pub(crate) fn counted<'a>(
    name: &str,
    counter: &str,
    accumulator: &str,
    body: &'a [Datum],
    primitive: impl Fn(&str) -> Option<Primitive>,
    keyword: impl Fn(&str) -> bool,
) -> Option<Pattern<'a>> {
    if name == counter || name == accumulator || counter == accumulator || !keyword("if") {
        return None;
    }
    let [body] = body else { return None };
    let [test, result, recur] = named(body, "if")? else {
        return None;
    };
    let [left, right] = named(test, "=")? else {
        return None;
    };
    if primitive("=") != Some(Primitive::NumEq) || result.name()? != accumulator {
        return None;
    }
    let limit = if left.name() == Some(counter) {
        right
    } else if right.name() == Some(counter) {
        left
    } else {
        return None;
    };
    if limit
        .name()
        .is_some_and(|var| var == counter || var == accumulator || var == name)
    {
        return None;
    }
    let [next, update] = named(recur, name)? else {
        return None;
    };
    let [index, step] = named(next, "+")? else {
        return None;
    };
    if primitive("+") != Some(Primitive::Add) || index.name()? != counter || integer(step)? != 1 {
        return None;
    }
    let (head, args) = call(update)?;
    if matches!(primitive(head), Some(Primitive::Mod | Primitive::FloorRem))
        && let [sum, divisor] = args
        && let [scaled, index] = named(sum, "+")?
        && index.name() == Some(counter)
        && let [base, scale] = named(scaled, "*")?
        && primitive("*") == Some(Primitive::Mul)
        && base.name() == Some(accumulator)
    {
        return Some(Pattern::ModularFold {
            limit,
            multiplier: integer(scale)?,
            divisor: integer(divisor)?,
        });
    }
    let [old, application] = named(update, "+")? else {
        return None;
    };
    let (callback, args) = call(application)?;
    let [a, b] = args else { return None };
    if old.name()? != accumulator || [name, counter, accumulator].contains(&callback) {
        return None;
    }
    let argument = |value: &Datum| {
        if value.name() == Some(counter) {
            Some(None)
        } else {
            Some(Some(integer(value)?.try_into().ok()?))
        }
    };
    Some(Pattern::HostFold {
        limit,
        callback,
        args: [argument(a)?, argument(b)?],
    })
}

pub(crate) fn vector_update<'a>(
    loop_name: &str,
    list: &str,
    body: &'a [Datum],
    primitive: impl Fn(&str) -> Option<Primitive>,
    keyword: impl Fn(&str) -> bool,
) -> Option<Pattern<'a>> {
    if loop_name == list || !keyword("unless") || !keyword("let") {
        return None;
    }
    for (name, expected) in [
        ("null?", Primitive::Null),
        ("car", Primitive::Car),
        ("cdr", Primitive::Cdr),
        ("vector-set!", Primitive::VectorSet),
        ("vector-ref", Primitive::VectorRef),
        ("+", Primitive::Add),
    ] {
        if primitive(name) != Some(expected) {
            return None;
        }
    }
    let [body] = body else { return None };
    let [test, binding] = named(body, "unless")? else {
        return None;
    };
    let [tested] = named(test, "null?")? else {
        return None;
    };
    let [bindings, update, recur] = named(binding, "let")? else {
        return None;
    };
    let [binding] = bindings.list().ok()? else {
        return None;
    };
    let [index_name, index] = binding.list().ok()? else {
        return None;
    };
    let index_name = index_name.name()?;
    let (modulo, args) = call(index)?;
    let [item, divisor] = args else { return None };
    let [head] = named(item, "car")? else {
        return None;
    };
    let [tail] = named(recur, loop_name)? else {
        return None;
    };
    let [rest] = named(tail, "cdr")? else {
        return None;
    };
    let [vector, target, add] = named(update, "vector-set!")? else {
        return None;
    };
    let [a, b] = named(add, "+")? else {
        return None;
    };
    let (read, increment) = if named(a, "vector-ref").is_some() {
        (a, b)
    } else {
        (b, a)
    };
    let [from_vector, from_index] = named(read, "vector-ref")? else {
        return None;
    };
    if !matches!(
        primitive(modulo),
        Some(Primitive::Mod | Primitive::FloorRem)
    ) || [tested, head, rest]
        .into_iter()
        .any(|datum| datum.name() != Some(list))
        || [target, from_index]
            .into_iter()
            .any(|datum| datum.name() != Some(index_name))
        || vector.name()? != from_vector.name()?
        || [loop_name, list, "vector-set!", "vector-ref", "+", "cdr"].contains(&index_name)
        || [vector, divisor, increment].into_iter().any(|datum| {
            datum
                .name()
                .is_some_and(|var| [loop_name, list, index_name].contains(&var))
        })
    {
        return None;
    }
    Some(Pattern::VectorUpdate {
        vector,
        divisor,
        increment,
    })
}

impl Kernel {
    pub(crate) fn run(self, vm: &mut Engine, base: usize) -> Result<Option<Value>> {
        // Slow bytecode supplies ordinary error handling and fuel accounting.
        if vm.has_instruction_limit() {
            return Ok(None);
        }
        let read = |vm: &Engine, slot| vm.read_register(base + usize::from(slot));
        let operand = |vm: &Engine, value| match value {
            Operand::Slot(slot) => read(vm, slot),
            Operand::Constant(n) => Value::Integer(n),
        };
        match self {
            Self::ModularFold {
                counter,
                accumulator,
                limit,
                multiplier,
                divisor,
            } => {
                let (Value::Integer(start), Value::Integer(acc), Value::Integer(limit)) =
                    (read(vm, counter), read(vm, accumulator), operand(vm, limit))
                else {
                    return Ok(None);
                };
                Ok(modular_fold(start, limit, acc, multiplier, divisor).map(Value::Integer))
            }
            Self::HostFold {
                counter,
                accumulator,
                limit,
                callback,
                args,
            } => {
                let (Value::Integer(start), Value::Integer(acc), Value::Integer(limit), Some(host)) = (
                    read(vm, counter),
                    read(vm, accumulator),
                    operand(vm, limit),
                    vm.host_i32(callback),
                ) else {
                    return Ok(None);
                };
                let (Ok(start), Ok(limit)) = (i32::try_from(start), i32::try_from(limit)) else {
                    return Ok(None);
                };
                let steps = i64::from(limit) - i64::from(start);
                if steps < 0
                    || acc.checked_add(steps * i64::from(i32::MAX)).is_none()
                    || acc.checked_add(steps * i64::from(i32::MIN)).is_none()
                {
                    return Ok(None);
                }
                let value = match args {
                    [None, None] => (start..limit).fold(acc, |sum, i| sum + i64::from(host(i, i))),
                    [Some(a), None] => {
                        (start..limit).fold(acc, |sum, i| sum + i64::from(host(a, i)))
                    }
                    [None, Some(b)] => {
                        (start..limit).fold(acc, |sum, i| sum + i64::from(host(i, b)))
                    }
                    [Some(a), Some(b)] => {
                        (start..limit).fold(acc, |sum, _| sum + i64::from(host(a, b)))
                    }
                };
                Ok(Some(Value::Integer(value)))
            }
            Self::VectorUpdate {
                list,
                vector,
                divisor,
                increment,
            } => {
                let data = read(vm, list);
                let vector = operand(vm, vector);
                let (Value::Integer(divisor), Value::Integer(increment)) =
                    (operand(vm, divisor), operand(vm, increment))
                else {
                    return Ok(None);
                };
                if divisor <= 0 || !matches!(vm.object(vector), Ok(Object::Vector(_, true))) {
                    return Ok(None);
                }
                let remaining = update_vector(vm, data, vector, divisor, increment)?;
                if remaining == Value::Nil {
                    Ok(Some(Value::Unspecified))
                } else {
                    // The fast loop may already have performed earlier iterations.
                    // Restart ordinary bytecode at the first unhandled list cell.
                    vm.replace_register(base + usize::from(list), remaining);
                    Ok(None)
                }
            }
        }
    }
}

fn modular_fold(start: i64, limit: i64, acc: i64, multiplier: i64, divisor: i64) -> Option<i64> {
    if start < 0
        || limit < start
        || !(0..).contains(&multiplier)
        || !(1..=i64::from(u32::MAX)).contains(&divisor)
        || acc < 0
    {
        return None;
    }
    if start == limit {
        return Some(acc);
    }
    // The bytecode multiplies and adds as exact integers before reducing.
    // Prove those operations cannot overflow on any skipped iteration.
    acc.max(divisor - 1)
        .checked_mul(multiplier)?
        .checked_add(limit - 1)?;
    let modulus = divisor as u64;
    let mut steps = (limit - start) as u64;
    let mut position = start as u64 % modulus;
    let mut value = acc as u64 % modulus;
    let mut scale = multiplier as u64 % modulus;
    let mut indexed = 1 % modulus;
    let mut offset = 0;
    let mut stride = 1 % modulus;
    // Square the affine transform (x, i) -> (scale*x + indexed*i + offset,
    // i + stride) in the residue ring. Select powers according to the step
    // count. Products of two reduced u32 residues fit u64.
    while steps != 0 {
        if steps & 1 != 0 {
            value = ((scale * value) % modulus + (indexed * position) % modulus + offset) % modulus;
            position = (position + stride) % modulus;
        }
        steps >>= 1;
        if steps != 0 {
            offset = ((offset * scale) % modulus + (indexed * stride) % modulus + offset) % modulus;
            indexed = ((indexed * scale) % modulus + indexed) % modulus;
            scale = (scale * scale) % modulus;
            stride = (stride + stride) % modulus;
        }
    }
    Some(value as i64)
}

fn update_vector(
    vm: &mut Engine,
    mut list: Value,
    vector: Value,
    divisor: i64,
    increment: i64,
) -> Result<Value> {
    let mask = ((divisor & (divisor - 1)) == 0).then_some(divisor - 1);
    if let Some((offset, items, values)) = vm.packed_vector_parts(list, vector) {
        let processed = if let Some(mask) = mask {
            packed_updates(items, values, increment, |item| (item & mask) as usize)
        } else {
            packed_updates(items, values, increment, |item| {
                item.rem_euclid(divisor) as usize
            })
        };
        return Ok(vm.packed_tail(offset + processed as Index));
    }
    while list != Value::Nil {
        let Ok((Value::Integer(item), tail)) = vm.pair(list) else {
            return Ok(list);
        };
        let index = if let Some(mask) = mask {
            item & mask
        } else {
            floor_rem(item, divisor)?
        };
        let Object::Vector(values, true) = vm.object_mut(vector)? else {
            unreachable!()
        };
        let Some(slot) = values.get_mut(index as usize) else {
            return Ok(list);
        };
        let Value::Integer(current) = *slot else {
            return Ok(list);
        };
        let Some(next) = current.checked_add(increment) else {
            return Ok(list);
        };
        *slot = Value::Integer(next);
        list = tail;
    }
    Ok(Value::Nil)
}

fn packed_updates(
    items: &[i64],
    values: &mut [Value],
    increment: i64,
    bucket: impl Fn(i64) -> usize,
) -> usize {
    for (i, &item) in items.iter().enumerate() {
        if item == PACKED_END {
            return i;
        }
        let Some(slot) = values.get_mut(bucket(item)) else {
            return i;
        };
        let Value::Integer(current) = *slot else {
            return i;
        };
        let Some(next) = current.checked_add(increment) else {
            return i;
        };
        *slot = Value::Integer(next);
    }
    unreachable!("packed list must end with a sentinel")
}
