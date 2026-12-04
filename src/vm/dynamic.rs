use super::{Engine, Frame, Function, Index, Object, ObjectRef, Op, Reg, Value};
use crate::{Error, Result, primitives::Primitive};

use super::sequences::{self, SequenceKind};

pub(super) type Cursor = Option<ObjectRef>;

#[derive(Default)]
pub(super) struct State {
    pub(super) current: Cursor,
    entries: [Option<Index>; Builtin::Transfer as usize + 1],
}

pub(crate) struct Scope {
    parent: Cursor,
    depth: usize,
    kind: ScopeKind,
}

enum ScopeKind {
    Wind { before: Value, after: Value },
    Parameters(Value),
    Handler(Value),
    HandlerOverride(Cursor),
}

impl Scope {
    pub(super) fn trace(&self, pending: &mut Vec<Value>) {
        pending.extend(self.parent.map(Value::Object));
        match self.kind {
            ScopeKind::Wind { before, after } => pending.extend([before, after]),
            ScopeKind::Parameters(values) | ScopeKind::Handler(values) => pending.push(values),
            ScopeKind::HandlerOverride(handler) => pending.extend(handler.map(Value::Object)),
        }
    }
}

pub(crate) struct Parameter {
    pub(super) initial: Value,
    pub(super) converter: Value,
}

impl Parameter {
    pub(super) fn trace(&self, pending: &mut Vec<Value>) {
        pending.extend([self.initial, self.converter]);
    }
}

enum Step {
    Exit(ObjectRef),
    Enter(ObjectRef),
}

pub(crate) struct Transfer {
    target: Option<ObjectRef>,
    value: Value,
    steps: Box<[Step]>,
}

impl Transfer {
    pub(super) fn trace(&self, pending: &mut Vec<Value>) {
        pending.push(self.value);
        pending.extend(self.target.map(Value::Object));
        pending.extend(self.steps.iter().map(|step| match *step {
            Step::Exit(scope) | Step::Enter(scope) => Value::Object(scope),
        }));
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Instruction {
    PushWind(Reg, Reg),
    PushHandler(Reg),
    Pop,
    SelectHandler(Reg, Reg),
    MakeParameter(Reg, Reg),
    Converter(Reg, Reg),
    PackParameters(Reg, Reg, Reg),
    PushParameters(Reg),
    Transfer,
    FinishStep,
    AdvanceList(Reg, Reg),
    SequenceNext(SequenceKind, Reg, Reg, Reg, Reg),
    SequenceResult(SequenceKind, Reg, Reg),
}

#[derive(Clone, Copy)]
pub(crate) enum Builtin {
    Wind,
    WithHandler,
    Raise,
    RaiseContinuable,
    Error,
    MakeParameter,
    ParameterBody,
    CallWithPort,
    Member,
    Memq,
    Memv,
    Assoc,
    Assq,
    Assv,
    ListMap,
    ListForEach,
    StringMap,
    StringForEach,
    VectorMap,
    VectorForEach,
    Transfer,
}

impl Builtin {
    pub(crate) fn find(primitive: Primitive) -> Option<Self> {
        Some(match primitive {
            Primitive::DynamicWind => Self::Wind,
            Primitive::WithExceptionHandler => Self::WithHandler,
            Primitive::Raise => Self::Raise,
            Primitive::RaiseContinuable => Self::RaiseContinuable,
            Primitive::RaiseError => Self::Error,
            Primitive::MakeParameter => Self::MakeParameter,
            Primitive::ParameterBody => Self::ParameterBody,
            Primitive::CallWithPort => Self::CallWithPort,
            Primitive::Member => Self::Member,
            Primitive::Memq => Self::Memq,
            Primitive::Memv => Self::Memv,
            Primitive::Assoc => Self::Assoc,
            Primitive::Assq => Self::Assq,
            Primitive::Assv => Self::Assv,
            Primitive::Map => Self::ListMap,
            Primitive::ForEach => Self::ListForEach,
            Primitive::StringMap => Self::StringMap,
            Primitive::StringForEach => Self::StringForEach,
            Primitive::VectorMap => Self::VectorMap,
            Primitive::VectorForEach => Self::VectorForEach,
            _ => return None,
        })
    }

    fn sequence(self) -> Option<(SequenceKind, bool)> {
        Some(match self {
            Self::ListMap => (SequenceKind::List, true),
            Self::ListForEach => (SequenceKind::List, false),
            Self::StringMap => (SequenceKind::String, true),
            Self::StringForEach => (SequenceKind::String, false),
            Self::VectorMap => (SequenceKind::Vector, true),
            Self::VectorForEach => (SequenceKind::Vector, false),
            _ => return None,
        })
    }

    fn arity(self) -> Reg {
        match self {
            Self::Wind => 3,
            Self::WithHandler
            | Self::MakeParameter
            | Self::ParameterBody
            | Self::CallWithPort
            | Self::Transfer => 2,
            Self::Raise | Self::RaiseContinuable => 1,
            _ => unreachable!("handled by its own function"),
        }
    }

    fn function(self) -> Function {
        use Instruction::*;
        let (slots, code) = match self {
            Self::Wind => (
                5,
                vec![
                    Op::Call(3, 0, 0, 0),
                    Op::Dynamic(PushWind(0, 2)),
                    Op::Call(3, 1, 0, 0),
                    Op::Dynamic(Pop),
                    Op::Call(4, 2, 0, 0),
                    Op::Return(3),
                ],
            ),
            Self::WithHandler => (
                3,
                vec![
                    Op::Dynamic(PushHandler(0)),
                    Op::Call(2, 1, 0, 0),
                    Op::Dynamic(Pop),
                    Op::Return(2),
                ],
            ),
            Self::Raise => (
                3,
                vec![
                    Op::Dynamic(SelectHandler(0, 1)),
                    Op::Call(2, 1, 0, 1),
                    // A returning handler raises a secondary exception in
                    // the handler's environment, with the same condition.
                    Op::Jump(0),
                ],
            ),
            Self::RaiseContinuable => (
                3,
                vec![
                    Op::Dynamic(SelectHandler(0, 1)),
                    Op::Call(2, 1, 0, 1),
                    Op::Dynamic(Pop),
                    Op::Return(2),
                ],
            ),
            Self::MakeParameter => (
                2,
                vec![
                    Op::JumpFalse(1, 2),
                    Op::Call(0, 1, 0, 1),
                    Op::Dynamic(MakeParameter(0, 1)),
                    Op::Return(0),
                ],
            ),
            Self::ParameterBody => (
                3,
                vec![
                    Op::Dynamic(PushParameters(1)),
                    Op::Call(2, 0, 0, 0),
                    Op::Dynamic(Pop),
                    Op::Return(2),
                ],
            ),
            Self::Transfer => (
                5,
                vec![
                    Op::Dynamic(Transfer),
                    Op::Call(4, 2, 0, 0),
                    Op::Dynamic(FinishStep),
                    Op::Jump(0),
                ],
            ),
            Self::CallWithPort => (
                5,
                vec![
                    Op::Call(2, 1, 0, 1),
                    Op::Constant(3, Value::Primitive(Primitive::ClosePort)),
                    Op::Call(4, 3, 0, 1),
                    Op::Return(2),
                ],
            ),
            Self::Member => return super::lists::search_function(false),
            Self::Assoc => return super::lists::search_function(true),
            Self::Memq | Self::Memv | Self::Assq | Self::Assv => {
                unreachable!("rewritten to member or assoc")
            }
            Self::Error => unreachable!("error is rewritten to raise"),
            sequence => {
                let (kind, collect) = sequence.sequence().expect("sequence builtin");
                return sequences::iterator_function(kind, collect);
            }
        };
        Function {
            name: None,
            code,
            slots,
            arity: self.arity(),
            rest: false,
            captures: Vec::new(),
            locals: Vec::new(),
            continuation_cells: Vec::new(),
            typed: None,
            scalar: false,
        }
    }
}

pub(super) enum Effect {
    Continue,
    Uncaught(Value),
    Restore(ObjectRef, Value),
}

impl Engine {
    fn dynamic_entry(&mut self, builtin: Builtin) -> Index {
        *self.dynamic.entries[builtin as usize].get_or_insert_with(|| {
            let id = self.functions.len() as Index;
            self.functions.push(builtin.function());
            id
        })
    }

    pub(super) fn prepare_builtin(
        &mut self,
        mut builtin: Builtin,
        args: &mut Vec<Value>,
    ) -> Result<Index> {
        if let Some((kind, _)) = builtin.sequence() {
            self.prepare_sequence(kind, args)?;
            return Ok(self.dynamic_entry(builtin));
        }
        match builtin {
            Builtin::Wind if args.len() == 3 => {
                for &thunk in args.iter() {
                    self.check_callable(thunk)?;
                }
            }
            Builtin::WithHandler if args.len() == 2 => {
                self.check_callable(args[0])?;
                self.check_callable(args[1])?;
            }
            Builtin::CallWithPort if args.len() == 2 => {
                self.port(args[0])?;
                self.check_callable(args[1])?;
            }
            Builtin::Member
            | Builtin::Memq
            | Builtin::Memv
            | Builtin::Assoc
            | Builtin::Assq
            | Builtin::Assv => {
                let default = match builtin {
                    Builtin::Memq | Builtin::Assq => Primitive::Eq,
                    Builtin::Memv | Builtin::Assv => Primitive::Eqv,
                    _ => Primitive::Equal,
                };
                match args.as_slice() {
                    [_, _] => args.push(Value::Primitive(default)),
                    [_, _, compare] if default == Primitive::Equal => {
                        self.check_callable(*compare)?;
                    }
                    _ => return Err(crate::primitives::arity()),
                }
                args.push(args[1]);
                builtin = match builtin {
                    Builtin::Assoc | Builtin::Assq | Builtin::Assv => Builtin::Assoc,
                    _ => Builtin::Member,
                };
            }
            Builtin::MakeParameter => match args.as_slice() {
                [_] => args.push(Value::Boolean(false)),
                [_, converter] => {
                    self.check_callable(*converter)?;
                }
                _ => return Err(Error::new("make-parameter expects one or two arguments")),
            },
            Builtin::Error => {
                let Some((&message, irritants)) = args.split_first() else {
                    return Err(Error::new("error expects a message"));
                };
                if !matches!(self.object(message), Ok(Object::Text(..))) {
                    return Err(Error::new("expected an error message string"));
                }
                let irritants = self.list(irritants.iter().copied());
                let condition = self.allocate(Object::Condition(message, irritants, None));
                args.clear();
                args.push(condition);
                builtin = Builtin::Raise;
            }
            _ => {}
        }
        Ok(self.dynamic_entry(builtin))
    }

    fn scope(&self, reference: ObjectRef) -> &Scope {
        let Object::Scope(scope) = &self.objects[reference.index as usize] else {
            unreachable!("dynamic links point to scope objects")
        };
        scope
    }

    fn push_scope(&mut self, kind: ScopeKind) {
        let parent = self.dynamic.current;
        let depth = self.scope_depth(parent) + 1;
        let Value::Object(reference) = self.allocate(Object::Scope(Scope {
            parent,
            depth,
            kind,
        })) else {
            unreachable!()
        };
        self.dynamic.current = Some(reference);
    }

    fn scope_depth(&self, cursor: Cursor) -> usize {
        cursor.map_or(0, |reference| self.scope(reference).depth)
    }

    fn handler(&self, mut cursor: Cursor) -> Cursor {
        while let Some(reference) = cursor {
            let scope = self.scope(reference);
            match scope.kind {
                ScopeKind::Handler(_) => return Some(reference),
                ScopeKind::HandlerOverride(handler) => return handler,
                _ => cursor = scope.parent,
            }
        }
        None
    }

    pub(super) fn read_parameter(&self, parameter: Index, args: &[Value]) -> Result<Value> {
        if !args.is_empty() {
            return Err(Error::new("a parameter expects no arguments"));
        }
        let Object::Parameter(object) = &self.objects[parameter as usize] else {
            unreachable!()
        };
        let key = Value::Object(self.closure_reference(parameter));
        let mut cursor = self.dynamic.current;
        while let Some(reference) = cursor {
            let scope = self.scope(reference);
            if let ScopeKind::Parameters(values) = scope.kind {
                let Object::Values(values) = self.object(values)? else {
                    unreachable!()
                };
                for &[parameter, value] in values.as_chunks::<2>().0.iter().rev() {
                    if parameter == key {
                        return Ok(value);
                    }
                }
            }
            cursor = scope.parent;
        }
        Ok(object.initial)
    }

    pub(super) fn same_context(&self, target: ObjectRef) -> bool {
        self.dynamic.current == self.continuation_scope(target)
    }

    fn continuation_scope(&self, target: ObjectRef) -> Cursor {
        let Object::Continuation(continuation) = &self.objects[target.index as usize] else {
            unreachable!()
        };
        continuation.scope
    }

    pub(super) fn start_transfer(
        &mut self,
        target: Option<ObjectRef>,
        value: Value,
    ) -> Result<(Frame, usize)> {
        let mut current = self.dynamic.current;
        let mut destination = target.and_then(|target| self.continuation_scope(target));
        let mut exits = Vec::new();
        let mut entries = Vec::new();
        while current != destination {
            if self.scope_depth(current) >= self.scope_depth(destination) {
                let next = current.unwrap();
                exits.push(Step::Exit(next));
                current = self.scope(next).parent;
            } else {
                let next = destination.unwrap();
                entries.push(Step::Enter(next));
                destination = self.scope(next).parent;
            }
        }
        exits.extend(entries.into_iter().rev());
        let plan = self.allocate(Object::Transfer(Transfer {
            target,
            value,
            steps: exits.into_boxed_slice(),
        }));
        let function = self.dynamic_entry(Builtin::Transfer);
        self.replace_with_entry(function, &[plan, Value::Integer(0)])
    }

    pub(super) fn error_condition(&mut self, error: Error) -> Value {
        let message = self.allocate(Object::Text(error.message().to_owned(), false));
        self.allocate(Object::Condition(message, Value::Nil, Some(error)))
    }

    pub(super) fn raise_runtime_error(&mut self, error: Error) -> Result<(Frame, usize)> {
        let condition = self.error_condition(error);
        let function = self.dynamic_entry(Builtin::Raise);
        self.replace_with_entry(function, &[condition])
    }

    fn replace_with_entry(&mut self, function: Index, args: &[Value]) -> Result<(Frame, usize)> {
        self.frames.clear();
        let slots = self.initialize(function, args, 0)?;
        Ok((
            Frame {
                function,
                closure: None,
                ip: 0,
                base: 0,
                return_to: 0,
            },
            slots,
        ))
    }

    fn transfer_step(&mut self, base: usize) -> Result<Effect> {
        let mut index = self.registers[base + 1].as_integer()? as usize;
        let plan = self.object_index(self.registers[base])?;
        let Object::Transfer(plan) = &self.objects[plan as usize] else {
            unreachable!()
        };
        loop {
            let Some(step) = plan.steps.get(index) else {
                return if let Some(target) = plan.target {
                    Ok(Effect::Restore(target, plan.value))
                } else {
                    Err(self.raised_error(plan.value)?)
                };
            };
            index += 1;
            match *step {
                Step::Exit(reference) => {
                    let scope = self.scope(reference);
                    let parent = scope.parent;
                    let hook = match scope.kind {
                        ScopeKind::Wind { after, .. } => Some(after),
                        _ => None,
                    };
                    self.dynamic.current = parent;
                    if let Some(hook) = hook {
                        self.registers[base + 2] = hook;
                        self.registers[base + 3] = Value::Nil;
                        break;
                    }
                }
                Step::Enter(reference) => match self.scope(reference).kind {
                    ScopeKind::Wind { before, .. } => {
                        self.registers[base + 2] = before;
                        self.registers[base + 3] = Value::Object(reference);
                        break;
                    }
                    _ => self.dynamic.current = Some(reference),
                },
            }
        }
        self.registers[base + 1] = Value::Integer(index as i64);
        Ok(Effect::Continue)
    }

    fn raised_error(&self, condition: Value) -> Result<Error> {
        if let Ok(Object::Condition(message, irritants, diagnostic)) = self.object(condition) {
            if let Some(error) = diagnostic {
                return Ok(error.clone());
            }
            let Object::Text(message, _) = self.object(*message)? else {
                unreachable!()
            };
            if *irritants == Value::Nil {
                return Ok(Error::new(message));
            }
            return Ok(Error::new(format!(
                "{} {}",
                message,
                self.write(*irritants)?
            )));
        }
        Ok(Error::new(format!(
            "uncaught exception: {}",
            self.write(condition)?
        )))
    }

    pub(super) fn dynamic_instruction(&mut self, op: Instruction, base: usize) -> Result<Effect> {
        let at = |reg: Reg| base + usize::from(reg);
        match op {
            Instruction::PushWind(before, after) => self.push_scope(ScopeKind::Wind {
                before: self.registers[at(before)],
                after: self.registers[at(after)],
            }),
            Instruction::PushHandler(handler) => {
                self.push_scope(ScopeKind::Handler(self.registers[at(handler)]))
            }
            Instruction::Pop => {
                self.dynamic.current = self.scope(self.dynamic.current.unwrap()).parent
            }
            Instruction::SelectHandler(condition, out) => {
                let Some(handler) = self.handler(self.dynamic.current) else {
                    return Ok(Effect::Uncaught(self.registers[at(condition)]));
                };
                let Scope {
                    parent,
                    kind: ScopeKind::Handler(procedure),
                    ..
                } = *self.scope(handler)
                else {
                    unreachable!()
                };
                let previous = self.handler(parent);
                self.push_scope(ScopeKind::HandlerOverride(previous));
                self.registers[at(out)] = procedure;
            }
            Instruction::MakeParameter(init, converter) => {
                self.registers[at(init)] = self.allocate(Object::Parameter(Parameter {
                    initial: self.registers[at(init)],
                    converter: self.registers[at(converter)],
                }));
            }
            Instruction::Converter(out, parameter) => {
                let Ok(Object::Parameter(parameter)) = self.object(self.registers[at(parameter)])
                else {
                    return Err(Error::new("expected a parameter object"));
                };
                self.registers[at(out)] = parameter.converter;
            }
            Instruction::PackParameters(out, first, count) => {
                let start = at(first);
                let values = self.registers[start..start + usize::from(count)].into();
                self.registers[at(out)] = self.allocate(Object::Values(values));
            }
            Instruction::PushParameters(bindings) => {
                self.push_scope(ScopeKind::Parameters(self.registers[at(bindings)]))
            }
            Instruction::Transfer => return self.transfer_step(base),
            Instruction::FinishStep => {
                if let Value::Object(reference) = self.registers[base + 3] {
                    self.dynamic.current = Some(reference);
                }
            }
            Instruction::AdvanceList(cursor, fast) => {
                let cursor = at(cursor);
                let fast = at(fast);
                let (_, next) = self.pair(self.registers[cursor])?;
                self.registers[fast] = self.list_fast_cursor(next, self.registers[fast])?;
                self.registers[cursor] = next;
            }
            Instruction::SequenceNext(kind, inputs, limit, position, arguments) => {
                let index = self.registers[at(position)].as_integer()?;
                if index == self.registers[at(limit)].as_integer()? {
                    self.registers[at(arguments)] = Value::Boolean(false);
                } else {
                    let (next, args) =
                        self.sequence_arguments(kind, self.registers[at(inputs)], index as usize)?;
                    self.registers[at(inputs)] = next;
                    self.registers[at(arguments)] = args;
                    self.registers[at(position)] = Value::Integer(index + 1);
                }
            }
            Instruction::SequenceResult(kind, output, reversed) => {
                self.registers[at(output)] =
                    self.sequence_result(kind, self.registers[at(reversed)])?;
            }
        }
        Ok(Effect::Continue)
    }
}
