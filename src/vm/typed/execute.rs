use super::super::{Index, Object, PACKED_END, PACKED_PAIR, Value};
use super::{Candidate, Code, Inst, Kind, LANES, Plan};
use crate::{Error, Result, primitives};

#[inline]
fn combine_integers(op: u32, a: i64, b: i64, reversed: bool) -> Result<i64> {
    match op {
        0 => a.checked_add(b),
        1 if reversed => b.checked_sub(a),
        1 => a.checked_sub(b),
        _ => a.checked_mul(b),
    }
    .ok_or_else(overflow)
}

pub(super) struct Divisor {
    value: i64,
    reciprocal: u64,
}

impl Divisor {
    pub(super) fn new(value: i64) -> Self {
        let reciprocal = if (2..=i64::from(u32::MAX)).contains(&value) {
            u64::MAX / value as u64 + 1
        } else {
            0
        };
        Self { value, reciprocal }
    }

    #[inline]
    pub(super) fn remainder(&self, number: i64, floor: bool) -> Result<i64> {
        if self.value > 0 && (number >= 0 || floor) && self.value & (self.value - 1) == 0 {
            return Ok(number & (self.value - 1));
        }
        if self.reciprocal != 0 && (0..=i64::from(u32::MAX)).contains(&number) {
            // Direct remainder for a u32 dividend using a u64 reciprocal.
            let low = self.reciprocal.wrapping_mul(number as u64);
            return Ok(((u128::from(low) * self.value as u128) >> 64) as i64);
        }
        if floor {
            primitives::floor_rem(number, self.value)
        } else {
            primitives::trunc_rem(number, self.value)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute<'a, const EFFECTS: bool, const VECTOR: bool>(
    program: &Candidate,
    plan: &Plan,
    registers: &mut [i64; LANES],
    objects: &'a mut [Object],
    packed: &'a [i64],
    owner: u32,
    packed_generation: u32,
    generations: &[u32],
    vector: Option<VectorBuffer<'a>>,
) -> Result<Value> {
    let divisors: Vec<_> = plan
        .divisors
        .iter()
        .map(|&reg| Divisor::new(registers[usize::from(reg)]))
        .collect();
    let mut heap = Heap {
        objects,
        packed,
        divisors: &divisors,
        vector,
        pairs: &plan.pairs,
    };
    let mut pc = if let Some(trace) = &plan.trace {
        trace.run::<EFFECTS, VECTOR>(registers, &mut heap)?
    } else {
        0
    };
    loop {
        let instruction = plan.code[pc];
        match instruction.code {
            Code::CompareBranch => {
                if let Some(target) = branch(instruction, registers) {
                    pc = target;
                    continue;
                }
            }
            Code::Jump => {
                pc = instruction.extra as usize;
                continue;
            }
            Code::JumpTrue | Code::JumpFalse => {
                if (registers[usize::from(instruction.a)] != 0)
                    == (instruction.code == Code::JumpTrue)
                {
                    pc = instruction.extra as usize;
                    continue;
                }
            }
            Code::Tail | Code::TailZero | Code::TailOne | Code::TailTwo | Code::TailThree => {
                backedge(instruction, program.arity, registers);
                pc = 0;
                continue;
            }
            Code::Return => {
                let left = registers[usize::from(instruction.a)];
                return Ok(match plan.returns[pc] {
                    Kind::Int => Value::Integer(left),
                    Kind::Bool => Value::Boolean(left != 0),
                    Kind::Void => Value::Unspecified,
                    Kind::List if left < 0 => Value::Nil,
                    Kind::List => Value::Object(super::super::ObjectRef {
                        owner,
                        index: PACKED_PAIR | left as Index,
                        generation: packed_generation,
                    }),
                    Kind::Vector => Value::Object(super::super::ObjectRef {
                        owner,
                        index: left as Index,
                        generation: generations[left as usize],
                    }),
                    _ => unreachable!(),
                });
            }
            _ => step::<EFFECTS, VECTOR>(instruction, registers, &mut heap)?,
        }
        pc += 1;
    }
}

pub(super) struct VectorBuffer<'a> {
    pub(super) values: &'a mut [i64],
    pub(super) writable: bool,
}

struct Heap<'a> {
    objects: &'a mut [Object],
    packed: &'a [i64],
    divisors: &'a [Divisor],
    vector: Option<VectorBuffer<'a>>,
    pairs: &'a [[Inst; 2]],
}

#[inline]
fn branch(inst: Inst, regs: &mut [i64; LANES]) -> Option<usize> {
    let a = regs[usize::from(inst.a)];
    let b = regs[usize::from(inst.b)];
    let result = match (inst.extra >> 1) & 7 {
        0 => a == b,
        1 => a < b,
        2 => a <= b,
        3 => a > b,
        4 => a >= b,
        5 => a == 0,
        6 => a < 0,
        _ => a >= 0,
    };
    regs[usize::from(inst.out)] = i64::from(result);
    (result == (inst.extra & 1 != 0)).then_some((inst.extra >> 4) as usize)
}

#[inline]
fn backedge(inst: Inst, arity: u8, regs: &mut [i64; LANES]) {
    let a = usize::from(inst.a);
    let b = usize::from(inst.b);
    match inst.code {
        Code::TailZero => {}
        Code::TailOne => regs[0] = regs[a],
        Code::TailTwo => [regs[0], regs[1]] = [regs[a], regs[b]],
        Code::TailThree => {
            [regs[0], regs[1], regs[2]] = [regs[a], regs[b], regs[inst.extra as usize]]
        }
        _ => regs.copy_within(b..b + usize::from(arity), 0),
    }
}

/// A single-entry loop with a conditional exit and a straight-line body.
/// Unrolling interpreter dispatch keeps the decoded body out of the PC chain.
pub(super) struct Trace {
    test: Inst,
    body: Box<[Inst]>,
    recur: Inst,
}

impl Trace {
    pub(super) fn detect(code: &[Inst]) -> Option<Self> {
        let (&test, rest) = code.split_first()?;
        if test.code != Code::CompareBranch {
            return None;
        }
        let tail = rest
            .iter()
            .position(|op| !op.writes_output() || op.code == Code::CompareBranch)?;
        if !(1..=6).contains(&tail) || test.extra as usize >> 4 <= tail + 1 {
            return None;
        }
        let recur = rest[tail];
        if !matches!(
            recur.code,
            Code::TailZero | Code::TailOne | Code::TailTwo | Code::TailThree
        ) {
            return None;
        }
        Some(Self {
            test,
            body: rest[..tail].into(),
            recur,
        })
    }

    fn run<const EFFECTS: bool, const VECTOR: bool>(
        &self,
        regs: &mut [i64; LANES],
        heap: &mut Heap<'_>,
    ) -> Result<usize> {
        match self.body.as_ref() {
            [a] => self.block::<EFFECTS, VECTOR, 1>([*a], regs, heap),
            [a, b] => self.block::<EFFECTS, VECTOR, 2>([*a, *b], regs, heap),
            [a, b, c] => self.block::<EFFECTS, VECTOR, 3>([*a, *b, *c], regs, heap),
            [a, b, c, d] => self.block::<EFFECTS, VECTOR, 4>([*a, *b, *c, *d], regs, heap),
            [a, b, c, d, e] => self.block::<EFFECTS, VECTOR, 5>([*a, *b, *c, *d, *e], regs, heap),
            [a, b, c, d, e, f] => {
                self.block::<EFFECTS, VECTOR, 6>([*a, *b, *c, *d, *e, *f], regs, heap)
            }
            _ => unreachable!(),
        }
    }

    fn block<const EFFECTS: bool, const VECTOR: bool, const N: usize>(
        &self,
        block: [Inst; N],
        regs: &mut [i64; LANES],
        heap: &mut Heap<'_>,
    ) -> Result<usize> {
        loop {
            if let Some(exit) = branch(self.test, regs) {
                return Ok(exit);
            }
            for inst in block {
                step::<EFFECTS, VECTOR>(inst, regs, heap)?;
            }
            backedge(self.recur, 0, regs);
        }
    }
}

#[inline]
fn step<const EFFECTS: bool, const VECTOR: bool>(
    inst: Inst,
    registers: &mut [i64; LANES],
    heap: &mut Heap<'_>,
) -> Result<()> {
    let Inst {
        code,
        out,
        a,
        b,
        extra,
    } = inst;
    let left = registers[usize::from(a)];
    let right = registers[usize::from(b)];
    let Heap {
        objects,
        packed,
        divisors,
        vector,
        pairs,
        ..
    } = heap;
    let value = match code {
        Code::Move => left,
        Code::Add
        | Code::Sub
        | Code::Mul
        | Code::Mod
        | Code::Rem
        | Code::FastMod
        | Code::FastRem
        | Code::MultiplyAdd => arithmetic(inst, left, right, registers, divisors)?,
        Code::ScaledReduce => {
            let mixed = left
                .checked_mul(right)
                .and_then(|product| product.checked_add(registers[(extra & 255) as usize]))
                .ok_or_else(overflow)?;
            divisors[((extra >> 8) & 255) as usize].remainder(mixed, extra & (1 << 16) != 0)?
        }
        Code::ArithmeticPair => {
            let [first, second] = pairs[extra as usize];
            let first_result = arithmetic(
                first,
                registers[usize::from(first.a)],
                registers[usize::from(first.b)],
                registers,
                divisors,
            )?;
            let load = |reg| {
                if reg == first.out {
                    first_result
                } else {
                    registers[usize::from(reg)]
                }
            };
            arithmetic(second, load(second.a), load(second.b), registers, divisors)?
        }
        Code::Eq => i64::from(left == right),
        Code::Lt => i64::from(left < right),
        Code::Le => i64::from(left <= right),
        Code::Gt => i64::from(left > right),
        Code::Ge => i64::from(left >= right),
        Code::Zero => i64::from(left == 0),
        Code::Null => i64::from(left < 0),
        Code::Pair => i64::from(left >= 0),
        Code::Car if EFFECTS && left >= 0 => packed[left as usize],
        Code::Cdr if EFFECTS && left >= 0 => {
            let next = left + 1;
            if packed[next as usize] == PACKED_END {
                -1
            } else {
                next
            }
        }
        Code::Car | Code::Cdr => return Err(Error::new("expected a pair")),
        Code::VectorRef | Code::VectorSet | Code::VectorUpdate if VECTOR => {
            let index =
                usize::try_from(right).map_err(|_| Error::new("expected a nonnegative index"))?;
            let vector = vector.as_mut().unwrap();
            if code == Code::VectorSet && !vector.writable {
                return Err(Error::new("expected a mutable vector"));
            }
            let Some(slot) = vector.values.get_mut(index) else {
                return Err(Error::new("vector index out of range"));
            };
            match code {
                Code::VectorRef => *slot,
                Code::VectorSet => {
                    *slot = registers[extra as usize];
                    0
                }
                _ => {
                    let operand = registers[(extra & 255) as usize];
                    let result =
                        combine_integers((extra >> 8) & 3, *slot, operand, extra & (1 << 10) != 0)?;
                    if !vector.writable {
                        return Err(Error::new("expected a mutable vector"));
                    }
                    *slot = result;
                    0
                }
            }
        }
        Code::VectorRef => {
            if !EFFECTS {
                unreachable!()
            }
            let index =
                usize::try_from(right).map_err(|_| Error::new("expected a nonnegative index"))?;
            let Object::Vector(values, _) = &objects[left as usize] else {
                unreachable!()
            };
            values
                .get(index)
                .ok_or_else(|| Error::new("vector index out of range"))?
                .as_integer()?
        }
        Code::VectorSet => {
            if !EFFECTS {
                unreachable!()
            }
            let index =
                usize::try_from(right).map_err(|_| Error::new("expected a nonnegative index"))?;
            let Object::Vector(values, true) = &mut objects[left as usize] else {
                return Err(Error::new("expected a mutable vector"));
            };
            *values
                .get_mut(index)
                .ok_or_else(|| Error::new("vector index out of range"))? =
                Value::Integer(registers[extra as usize]);
            0
        }
        Code::VectorUpdate => {
            if !EFFECTS {
                unreachable!()
            }
            let index =
                usize::try_from(right).map_err(|_| Error::new("expected a nonnegative index"))?;
            let operand = registers[(extra & 255) as usize];
            let Object::Vector(values, mutable) = &mut objects[left as usize] else {
                unreachable!()
            };
            let Some(slot) = values.get_mut(index) else {
                return Err(Error::new("vector index out of range"));
            };
            let result = combine_integers(
                (extra >> 8) & 3,
                slot.as_integer()?,
                operand,
                extra & (1 << 10) != 0,
            )?;
            if !*mutable {
                return Err(Error::new("expected a mutable vector"));
            }
            *slot = Value::Integer(result);
            0
        }
        Code::Host2 | Code::HostCombine => {
            if !EFFECTS {
                unreachable!()
            }
            let Object::HostI32(host) = objects[left as usize] else {
                unreachable!()
            };
            let a = i32::try_from(right).map_err(|_| host_argument())?;
            let b =
                i32::try_from(registers[(extra & 255) as usize]).map_err(|_| host_argument())?;
            let result = i64::from(host(a, b));
            if code == Code::Host2 {
                result
            } else {
                combine_integers(
                    (extra >> 16) & 3,
                    result,
                    registers[((extra >> 8) & 255) as usize],
                    extra & (1 << 18) != 0,
                )?
            }
        }
        _ => unreachable!("control flow cannot be evaluated as a scalar instruction"),
    };
    registers[usize::from(out)] = value;
    Ok(())
}

#[inline(always)]
fn arithmetic(
    inst: Inst,
    left: i64,
    right: i64,
    registers: &[i64; LANES],
    divisors: &[Divisor],
) -> Result<i64> {
    Ok(match inst.code {
        Code::Add => left.checked_add(right).ok_or_else(overflow)?,
        Code::Sub => left.checked_sub(right).ok_or_else(overflow)?,
        Code::Mul => left.checked_mul(right).ok_or_else(overflow)?,
        Code::Mod => primitives::floor_rem(left, right)?,
        Code::Rem => primitives::trunc_rem(left, right)?,
        Code::FastMod | Code::FastRem => {
            divisors[inst.extra as usize].remainder(left, inst.code == Code::FastMod)?
        }
        Code::MultiplyAdd => left
            .checked_mul(right)
            .and_then(|n| n.checked_add(registers[inst.extra as usize]))
            .ok_or_else(overflow)?,
        _ => unreachable!(),
    })
}

#[cold]
fn overflow() -> Error {
    Error::new("integer overflow or division by zero")
}

#[cold]
fn host_argument() -> Error {
    Error::new("expected a 32-bit exact integer")
}
