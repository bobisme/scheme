//! Type-specialized bytecode for loops. This pass works on instructions and
//! entry values. It never sees source names, workload identities, or inputs
//! from the benchmark harness.

mod execute;
mod optimize;

use std::collections::VecDeque;

use execute::{Trace, VectorBuffer, execute};

use super::{
    Engine, Frame, Function, Index, Object, Op, Operand, PACKED_END, PACKED_PAIR, Value, read_cell,
};
use crate::{Result, primitives::Primitive};

const LANES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Unknown,
    Void,
    Int,
    Bool,
    List,
    Vector,
    Host,
    This,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Word(Kind, i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Code {
    Move,
    Add,
    Sub,
    Mul,
    Mod,
    Rem,
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
    Zero,
    Null,
    Pair,
    Car,
    Cdr,
    VectorRef,
    VectorSet,
    Host2,
    Jump,
    JumpFalse,
    JumpTrue,
    Tail,
    Return,
    TailZero,
    TailOne,
    TailTwo,
    TailThree,
    CompareBranch,
    MultiplyAdd,
    FastMod,
    FastRem,
    VectorUpdate,
    HostCombine,
    ArithmeticPair,
    ScaledReduce,
}

#[derive(Clone, Copy)]
struct Inst {
    code: Code,
    out: u8,
    a: u8,
    b: u8,
    extra: u32,
}

impl Inst {
    fn new(code: Code, out: u8, a: u8, b: u8) -> Self {
        Self {
            code,
            out,
            a,
            b,
            extra: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Input {
    Constant(Word),
    Global(Index),
}

pub(crate) struct Candidate {
    code: Vec<Inst>,
    inputs: Vec<Input>,
    slots: usize,
    arity: u8,
    locals: Vec<u8>,
    plan: Option<Plan>,
    rejected: Box<[Kind]>,
}

struct Plan {
    entry: Vec<Kind>,
    returns: Vec<Kind>,
    code: Vec<Inst>,
    divisors: Vec<u8>,
    effects: bool,
    trace: Option<Trace>,
    vector: Option<u8>,
    vector_writes: bool,
    pairs: Vec<[Inst; 2]>,
}

impl Candidate {
    pub(crate) fn lower(function: &Function) -> Option<Self> {
        if function.rest
            || function.slots as usize >= LANES
            || !function.code.iter().any(|op| matches!(op, Op::Tail(..)))
        {
            return None;
        }
        let mut candidate = Self {
            code: Vec::with_capacity(function.code.len()),
            inputs: Vec::new(),
            slots: function.slots as usize,
            arity: u8::try_from(function.arity).ok()?,
            locals: function
                .locals
                .iter()
                .filter(|&&r| r >= function.arity)
                .map(|&r| r as u8)
                .collect(),
            plan: None,
            rejected: Box::new([]),
        };
        for &op in &function.code {
            let instruction = match op {
                Op::Constant(out, value) => {
                    let word = match value {
                        Value::Integer(n) => Word(Kind::Int, n),
                        Value::Boolean(b) => Word(Kind::Bool, i64::from(b)),
                        Value::Nil => Word(Kind::List, -1),
                        Value::Unspecified => Word(Kind::Void, 0),
                        _ => return None,
                    };
                    let source = candidate.input(Input::Constant(word))?;
                    Inst::new(Code::Move, out as u8, source, 0)
                }
                Op::Global(out, global) => {
                    let source = candidate.input(Input::Global(global))?;
                    Inst::new(Code::Move, out as u8, source, 0)
                }
                Op::Copy(out, source) | Op::Move(out, source) => {
                    Inst::new(Code::Move, out as u8, source as u8, 0)
                }
                Op::Numeric(out, op, a, b) => {
                    let code = match op {
                        Primitive::Add => Code::Add,
                        Primitive::Sub => Code::Sub,
                        Primitive::Mul => Code::Mul,
                        Primitive::Mod | Primitive::FloorRem => Code::Mod,
                        Primitive::Rem | Primitive::TruncRem => Code::Rem,
                        Primitive::NumEq => Code::Eq,
                        Primitive::Lt => Code::Lt,
                        Primitive::Le => Code::Le,
                        Primitive::Gt => Code::Gt,
                        Primitive::Ge => Code::Ge,
                        _ => return None,
                    };
                    Inst::new(
                        code,
                        out as u8,
                        candidate.operand(a)?,
                        candidate.operand(b)?,
                    )
                }
                Op::Unary(out, op, input) => {
                    let code = match op {
                        Primitive::Zero => Code::Zero,
                        Primitive::Null => Code::Null,
                        Primitive::Pair => Code::Pair,
                        Primitive::Car => Code::Car,
                        Primitive::Cdr => Code::Cdr,
                        _ => return None,
                    };
                    Inst::new(code, out as u8, candidate.operand(input)?, 0)
                }
                Op::Binary(out, Primitive::VectorRef, vector, index) => Inst::new(
                    Code::VectorRef,
                    out as u8,
                    candidate.operand(vector)?,
                    candidate.operand(index)?,
                ),
                Op::VectorSet(out, vector, index, value) => Inst {
                    extra: u32::from(candidate.operand(value)?),
                    ..Inst::new(
                        Code::VectorSet,
                        out as u8,
                        candidate.operand(vector)?,
                        candidate.operand(index)?,
                    )
                },
                Op::Call(out, callee, first, 2) => Inst {
                    extra: u32::from(first) + 1,
                    ..Inst::new(Code::Host2, out as u8, callee as u8, first as u8)
                },
                Op::Jump(target) => Inst {
                    extra: target.try_into().ok()?,
                    ..Inst::new(Code::Jump, 0, 0, 0)
                },
                Op::JumpFalse(test, target) | Op::JumpTrue(test, target) => Inst {
                    extra: target.try_into().ok()?,
                    ..Inst::new(
                        if matches!(op, Op::JumpFalse(..)) {
                            Code::JumpFalse
                        } else {
                            Code::JumpTrue
                        },
                        0,
                        test as u8,
                        0,
                    )
                },
                Op::Tail(callee, first, count) if count == function.arity => {
                    Inst::new(Code::Tail, 0, callee as u8, first as u8)
                }
                Op::Return(value) => Inst::new(Code::Return, 0, value as u8, 0),
                _ => return None,
            };
            candidate.code.push(instruction);
        }
        Some(candidate)
    }

    fn operand(&mut self, operand: Operand) -> Option<u8> {
        match operand {
            Operand::Register(slot) | Operand::Binding(slot) => Some(slot as u8),
            Operand::Integer(n) => self.input(Input::Constant(Word(Kind::Int, i64::from(n)))),
        }
    }

    fn input(&mut self, input: Input) -> Option<u8> {
        if let Some(index) = self.inputs.iter().position(|&prior| prior == input) {
            return u8::try_from(self.slots + index).ok();
        }
        let slot = u8::try_from(self.slots + self.inputs.len()).ok()?;
        self.inputs.push(input);
        Some(slot)
    }

    fn infer(&self, entry: [Kind; LANES]) -> Option<Plan> {
        let mut incoming = vec![None; self.code.len()];
        let mut pending = VecDeque::from([0usize]);
        let mut returns = vec![Kind::Unknown; self.code.len()];
        incoming[0] = Some(entry);
        while let Some(pc) = pending.pop_front() {
            let mut slots = incoming[pc]?;
            let Inst {
                code,
                out,
                a,
                b,
                extra,
                ..
            } = self.code[pc];
            let (a, b) = (usize::from(a), usize::from(b));
            let mut follow = Some(pc + 1);
            let mut branch = None;
            let out_kind = match code {
                Code::Move => Some(slots[a]),
                Code::Add | Code::Sub | Code::Mul | Code::Mod | Code::Rem
                    if slots[a] == Kind::Int && slots[b] == Kind::Int =>
                {
                    Some(Kind::Int)
                }
                Code::Eq | Code::Lt | Code::Le | Code::Gt | Code::Ge
                    if slots[a] == Kind::Int && slots[b] == Kind::Int =>
                {
                    Some(Kind::Bool)
                }
                Code::Zero if slots[a] == Kind::Int => Some(Kind::Bool),
                Code::Pair | Code::Null if slots[a] == Kind::List => Some(Kind::Bool),
                Code::Car if slots[a] == Kind::List => Some(Kind::Int),
                Code::Cdr if slots[a] == Kind::List => Some(Kind::List),
                Code::VectorRef if slots[a] == Kind::Vector && slots[b] == Kind::Int => {
                    Some(Kind::Int)
                }
                Code::VectorSet
                    if slots[a] == Kind::Vector
                        && slots[b] == Kind::Int
                        && slots[extra as usize] == Kind::Int =>
                {
                    Some(Kind::Void)
                }
                Code::Host2
                    if slots[a] == Kind::Host
                        && slots[b] == Kind::Int
                        && slots[extra as usize] == Kind::Int =>
                {
                    Some(Kind::Int)
                }
                Code::Jump => {
                    follow = Some(extra as usize);
                    None
                }
                Code::JumpFalse | Code::JumpTrue if slots[a] == Kind::Bool => {
                    branch = Some(extra as usize);
                    None
                }
                Code::Tail if slots[a] == Kind::This => {
                    slots.copy_within(b..b + usize::from(self.arity), 0);
                    for &slot in &self.locals {
                        slots[usize::from(slot)] = Kind::Void;
                    }
                    follow = Some(0);
                    None
                }
                Code::Return
                    if matches!(
                        slots[a],
                        Kind::Int | Kind::Bool | Kind::Void | Kind::List | Kind::Vector
                    ) =>
                {
                    returns[pc] = slots[a];
                    follow = None;
                    None
                }
                _ => return None,
            };
            if let Some(kind) = out_kind {
                slots[usize::from(out)] = kind;
            }
            for dest in follow.into_iter().chain(branch) {
                let entry = incoming.get_mut(dest)?;
                if let Some(prior) = entry {
                    let mut changed = false;
                    for (left, right) in prior.iter_mut().zip(slots) {
                        if *left != right && *left != Kind::Unknown {
                            *left = Kind::Unknown;
                            changed = true;
                        }
                    }
                    if changed {
                        pending.push_back(dest);
                    }
                } else {
                    *entry = Some(slots);
                    pending.push_back(dest);
                }
            }
        }
        Some(self.optimize(entry[..self.slots + self.inputs.len()].to_vec(), returns))
    }
}

fn classify(vm: &Engine, value: Value, frame: Frame) -> Word {
    match value {
        Value::Integer(n) => Word(Kind::Int, n),
        Value::Boolean(b) => Word(Kind::Bool, i64::from(b)),
        Value::Unspecified => Word(Kind::Void, 0),
        Value::Nil => Word(Kind::List, -1),
        Value::Object(reference) if frame.closure == Some(reference) => Word(Kind::This, 0),
        Value::Object(reference) if reference.index & PACKED_PAIR != 0 => {
            if vm.packed_overrides.is_empty()
                && let Some(offset) = vm.packed_offset(value)
                && vm
                    .packed
                    .get(offset as usize)
                    .is_some_and(|&item| item != PACKED_END)
            {
                Word(Kind::List, i64::from(offset))
            } else {
                Word(Kind::Unknown, 0)
            }
        }
        _ => match vm.object(value) {
            Ok(Object::HostI32(_)) => Word(Kind::Host, i64::from(vm.object_index(value).unwrap())),
            Ok(Object::Vector(items, _))
                if items.iter().all(|x| matches!(x, Value::Integer(_))) =>
            {
                Word(Kind::Vector, i64::from(vm.object_index(value).unwrap()))
            }
            _ => Word(Kind::Unknown, 0),
        },
    }
}

pub(super) fn try_run(vm: &mut Engine, frame: Frame) -> Option<Result<Value>> {
    if frame.ip != 0 || vm.instruction_limit.is_some() || frame.closure.is_none() {
        return None;
    }
    let id = frame.function as usize;
    let candidate = vm.functions[id].typed.as_ref()?;
    let used = candidate.slots + candidate.inputs.len();
    let mut registers = [0i64; LANES];
    let mut kinds = [Kind::Void; LANES];
    for (slot, &value) in vm.registers[frame.base..frame.base + candidate.slots]
        .iter()
        .enumerate()
    {
        let Word(kind, value) = classify(
            vm,
            read_cell(vm.owner, &vm.objects, &vm.generations, value),
            frame,
        );
        registers[slot] = value;
        kinds[slot] = kind;
    }
    for (i, input) in candidate.inputs.iter().enumerate() {
        let Word(kind, value) = match *input {
            Input::Constant(word) => word,
            Input::Global(global) => classify(vm, vm.global(global).ok()?, frame),
        };
        registers[candidate.slots + i] = value;
        kinds[candidate.slots + i] = kind;
    }

    if !kinds[..used].contains(&Kind::This) {
        return None;
    }
    let candidate = vm.functions[id].typed.as_mut()?;
    if candidate.plan.is_none() && candidate.rejected.as_ref() != &kinds[..used] {
        candidate.plan = candidate.infer(kinds);
        if candidate.plan.is_none() {
            candidate.rejected = kinds[..used].into();
        }
    }
    let plan = candidate.plan.as_ref()?;
    if plan.entry != kinds[..used] {
        return None;
    }
    if let Some(lane) = plan.vector
        && let Some(Object::Vector(values, mutable)) =
            vm.objects.get_mut(registers[usize::from(lane)] as usize)
        && values.len() <= LANES
    {
        let mut native = [0i64; LANES];
        for (dest, value) in native.iter_mut().zip(values.iter()) {
            let Value::Integer(value) = *value else {
                unreachable!()
            };
            *dest = value;
        }
        let vector = VectorBuffer {
            values: &mut native[..values.len()],
            writable: *mutable,
        };
        let result = execute::<true, true>(
            candidate,
            plan,
            &mut registers,
            &mut [],
            &vm.packed,
            vm.owner,
            vm.packed_generation,
            &vm.generations,
            Some(VectorBuffer {
                values: &mut *vector.values,
                writable: vector.writable,
            }),
        );
        if plan.vector_writes {
            for (dest, &value) in values.iter_mut().zip(vector.values.iter()) {
                *dest = Value::Integer(value);
            }
        }
        return Some(result);
    }
    let result = if plan.effects {
        execute::<true, false>(
            candidate,
            plan,
            &mut registers,
            &mut vm.objects,
            &vm.packed,
            vm.owner,
            vm.packed_generation,
            &vm.generations,
            None,
        )
    } else {
        execute::<false, false>(
            candidate,
            plan,
            &mut registers,
            &mut vm.objects,
            &vm.packed,
            vm.owner,
            vm.packed_generation,
            &vm.generations,
            None,
        )
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::{execute::Divisor, *};
    use crate::primitives;

    #[test]
    fn independent_tail_arguments_write_directly_to_parameter_lanes() {
        let mut vm = Engine::new();
        vm.eval(
            "(define (run n x y)
               (if (zero? n)
                   (+ x y)
                   (let* ((next-x (+ x 7))
                          (next-y (- y 3)))
                     (run (- n 1) next-x next-y))))",
        )
        .unwrap();
        let run = vm.procedure("run").unwrap();
        let args = [Value::Integer(12), Value::Integer(1), Value::Integer(2)];
        assert_eq!(vm.call(run, &args).unwrap(), Value::Integer(51));
        let plan = vm
            .functions
            .iter()
            .find_map(|function| function.typed.as_ref()?.plan.as_ref())
            .unwrap();
        assert!(plan.trace.is_some());
        assert!(plan.code.iter().any(|op| op.code == Code::TailZero));
    }

    #[test]
    fn tail_arguments_keep_old_parameters_until_their_last_use() {
        for args in ["(+ y 3) (+ x 7)", "(if (< n 3) y x) (+ x y)", "y x"] {
            let source = format!(
                "(define (run n x y)
                   (if (zero? n)
                       (+ (* x 1000) y)
                       (run (- n 1) {args})))"
            );
            let mut vm = Engine::new();
            vm.eval(&source).unwrap();
            let run = vm.procedure("run").unwrap();
            for n in [0, 1, 2, 7, 21] {
                let inputs = [Value::Integer(n), Value::Integer(3), Value::Integer(-2)];
                vm.set_instruction_limit(None);
                let optimized = vm.call(run, &inputs).unwrap();
                assert!(vm.functions.iter().any(|function| {
                    function
                        .typed
                        .as_ref()
                        .is_some_and(|candidate| candidate.plan.is_some())
                }));
                vm.set_instruction_limit(Some(10_000));
                assert_eq!(optimized, vm.call(run, &inputs).unwrap(), "{args}, n={n}");
            }
        }
    }

    #[test]
    fn loop_trace_can_follow_either_branch_edge() {
        for body in [
            "(if (zero? i) total (go (- i 1) (+ total i)))",
            "(if (> i 0) (go (- i 1) (+ total i)) total)",
        ] {
            let mut vm = Engine::new();
            let source = format!("(define (run count) (let go ((i count) (total 0)) {body}))");
            vm.eval(&source).unwrap();
            let run = vm.procedure("run").unwrap();
            for (count, expected) in [(0, 0), (1, 1), (10, 55)] {
                assert_eq!(
                    vm.call(run, &[Value::Integer(count)]).unwrap(),
                    Value::Integer(expected)
                );
            }
            assert!(vm.functions.iter().any(|function| {
                function
                    .typed
                    .as_ref()
                    .and_then(|candidate| candidate.plan.as_ref())
                    .is_some_and(|plan| plan.trace.is_some())
            }));
        }
    }

    #[test]
    fn checked_loop_plan_and_fuelled_interpreter_agree() {
        let mut vm = Engine::new();
        vm.eval(
            "(define (run n ignored)
                   (let walk ((step 0) (total 5))
                     (if (< step n)
                         (walk (+ step 1) (modulo (+ (* total 19) step) 251))
                         total)))",
        )
        .unwrap();
        let run = vm.procedure("run").unwrap();
        let specialized = vm.call_i32_list(run, 1000, &[]).unwrap();
        let plan = vm
            .functions
            .iter()
            .find_map(|function| function.typed.as_ref()?.plan.as_ref())
            .unwrap();
        assert!(plan.code.iter().any(|op| op.code == Code::ScaledReduce));
        vm.set_instruction_limit(Some(100_000));
        assert_eq!(vm.call_i32_list(run, 1000, &[]).unwrap(), specialized);
    }

    #[test]
    fn modulo_reciprocals_agree_with_checked_scheme_remainders() {
        let values = [
            i64::MIN,
            -1_000_000_000,
            -131,
            -1,
            0,
            1,
            41,
            999,
            8_192,
            i64::from(u32::MAX),
            i64::from(u32::MAX) + 1,
            i64::MAX,
        ];
        for divisor in [
            -257,
            -2,
            -1,
            0,
            1,
            2,
            3,
            17,
            251,
            65536,
            663413,
            i64::from(u32::MAX),
            i64::MAX,
        ] {
            for number in values {
                let prepared = Divisor::new(divisor);
                assert_eq!(
                    prepared.remainder(number, true),
                    primitives::floor_rem(number, divisor)
                );
                assert_eq!(
                    prepared.remainder(number, false),
                    primitives::trunc_rem(number, divisor)
                );
            }
        }
    }

    #[test]
    fn an_exact_plan_falls_back_when_a_later_call_uses_flonums() {
        let mut vm = Engine::new();
        vm.eval(
            "(define (accumulate amount)
                   (let step ((i 0) (total amount))
                     (if (< i 50) (step (+ i 1) (+ total amount)) total)))",
        )
        .unwrap();
        let proc = vm.procedure("accumulate").unwrap();
        assert_eq!(
            vm.call(proc, &[Value::Integer(2)]).unwrap(),
            Value::Integer(102)
        );
        assert!(
            vm.functions
                .iter()
                .any(|f| f.typed.as_ref().is_some_and(|c| c.plan.is_some()))
        );
        assert_eq!(
            vm.call(proc, &[Value::Float(0.5)]).unwrap(),
            Value::Float(25.5)
        );
    }

    #[test]
    fn overflow_in_a_typed_host_loop_does_not_replay_the_callback() {
        use std::cell::Cell;
        thread_local! { static CALLS: Cell<usize> = const { Cell::new(0) }; }
        fn step(_: i32, _: i32) -> i32 {
            CALLS.with(|calls| calls.set(calls.get() + 1));
            2
        }
        let mut vm = Engine::new();
        vm.register_i32("emit", step);
        vm.eval(
            "(define (run count ignored)
                   (let next ((i 0) (total 9223372036854775806))
                     (if (< i count) (next (+ i 1) (+ total (emit i i))) total)))",
        )
        .unwrap();
        let run = vm.procedure("run").unwrap();
        assert!(
            vm.call_i32_list(run, 10, &[])
                .unwrap_err()
                .to_string()
                .contains("overflow")
        );
        assert!(
            vm.functions
                .iter()
                .any(|f| f.typed.as_ref().is_some_and(|c| c.plan.is_some()))
        );
        assert_eq!(CALLS.with(Cell::get), 1);
    }

    #[test]
    fn vector_buffer_commits_prior_updates_even_when_a_later_index_fails() {
        let mut vm = Engine::new();
        vm.eval(
            "(define vec (make-vector 3 10))
                  (define (run ignored items)
                    (let ((v vec))
                      (let go ((rest items))
                        (if (null? rest) 0
                            (let* ((idx (car rest)) (old (vector-ref v idx)))
                              (vector-set! v idx (+ 7 old))
                              (go (cdr rest)))))))",
        )
        .unwrap();
        let run = vm.procedure("run").unwrap();
        assert!(vm.call_i32_list(run, 0, &[1, 1, 9]).is_err());
        assert!(vm.functions.iter().any(|f| {
            f.typed
                .as_ref()
                .and_then(|c| c.plan.as_ref())
                .is_some_and(|p| p.vector.is_some())
        }));
        assert_eq!(vm.eval("(vector-ref vec 1)").unwrap(), Value::Integer(24));
        let negative = vm.call_i32_list(run, 0, &[1, -1]).unwrap_err();
        assert!(
            negative
                .to_string()
                .contains("expected a nonnegative index")
        );
        assert_eq!(vm.eval("(vector-ref vec 1)").unwrap(), Value::Integer(31));
    }
}
