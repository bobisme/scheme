pub(crate) mod bytevectors;
pub(crate) mod dynamic;
mod lists;
pub(crate) mod ports;
pub(crate) mod records;
pub(crate) mod typed;

use crate::libraries::{Binding, Entry, Libraries, TOP_LEVEL};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
};

use crate::{
    Error, Result, compiler,
    primitives::{self, Primitive},
    reader,
};
use dynamic::{Builtin, Cursor, Effect};

pub(crate) type Reg = u16;
pub(crate) type Index = u32;
type Host = dyn Fn(&[Value]) -> Result<Value> + Send + Sync;
const PACKED_PAIR: Index = 1 << 31;
pub(crate) const PACKED_END: i64 = i64::MIN;

/// A Scheme value. Heap references are opaque and belong to the originating engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    Integer(i64),
    Float(f64),
    Boolean(bool),
    Character(char),
    Nil,
    Unspecified,
    Object(ObjectRef),
    #[doc(hidden)]
    Primitive(Primitive),
    Eof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObjectRef {
    owner: u32,
    index: Index,
    generation: u32,
}

impl Value {
    pub fn as_integer(self) -> Result<i64> {
        match self {
            Self::Integer(n) => Ok(n),
            _ => Err(Error::new("expected an exact integer")),
        }
    }

    pub(crate) fn truthy(self) -> bool {
        self != Self::Boolean(false)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Procedure(Value, Option<Index>);

#[derive(Clone, Copy)]
pub(crate) enum Operand {
    Register(Reg),
    Binding(Reg),
    Integer(i32),
}

#[derive(Clone, Copy)]
pub(crate) enum Op {
    Constant(Reg, Value),
    Copy(Reg, Reg),
    Move(Reg, Reg),
    Assign(Reg, Reg),
    Global(Reg, Index),
    SetGlobal(Index, Reg),
    Closure(Reg, Index),
    Jump(usize),
    JumpFalse(Reg, usize),
    JumpTrue(Reg, usize),
    Prim(Reg, Primitive, Reg, Reg),
    Unpack(Reg, Reg, Reg, bool),
    Unary(Reg, Primitive, Operand),
    Binary(Reg, Primitive, Operand, Operand),
    Numeric(Reg, Primitive, Operand, Operand),
    VectorSet(Reg, Operand, Operand, Operand),
    Call(Reg, Reg, Reg, Reg),
    Tail(Reg, Reg, Reg),
    TailValues(Reg, Reg),
    Return(Reg),
    Dynamic(dynamic::Instruction),
    CaseProcedure(Reg, Reg, Reg),
    RecordType(Reg),
    Record(Reg, Reg, records::RecordAction),
}

pub(crate) struct Function {
    pub(crate) code: Vec<Op>,
    pub(crate) slots: Reg,
    pub(crate) arity: Reg,
    pub(crate) rest: bool,
    pub(crate) captures: Vec<(Reg, Reg, bool)>,
    pub(crate) locals: Vec<Reg>,
    pub(crate) continuation_cells: Vec<Reg>,
    pub(crate) typed: Option<typed::Candidate>,
    pub(crate) scalar: bool,
}

impl Function {
    fn accepts(&self, count: usize) -> bool {
        let arity = usize::from(self.arity);
        count >= arity && (self.rest || count == arity)
    }
}

pub(crate) enum Object {
    Vacant,
    Pair(Value, Value, bool),
    Vector(Vec<Value>, bool),
    Text(String),
    Symbol(String),
    Closure(Index, Box<[Value]>),
    Host(Box<Host>),
    HostI32(fn(i32, i32) -> i32),
    Cell(Value),
    // A continuation's frame snapshot should not widen every heap slot.
    Continuation(Box<Continuation>),
    Values(Box<[Value]>),
    Scope(dynamic::Scope),
    Parameter(dynamic::Parameter),
    Transfer(dynamic::Transfer),
    Condition(Value, Value, bool),
    CaseProcedure(Box<[Value]>),
    RecordType,
    Record(ObjectRef, Box<[Value]>),
    Bytevector(Box<[u8]>, bool),
    Port(Box<ports::Port>),
}

#[derive(Clone, Copy)]
struct Frame {
    function: Index,
    closure: Option<ObjectRef>,
    ip: usize,
    base: usize,
    return_to: Reg,
}

pub(crate) struct Continuation {
    frames: Vec<Frame>,
    registers: Vec<Value>,
    current: Frame,
    destination: Option<Reg>,
    scope: Cursor,
}

static NEXT_OWNER: AtomicU32 = AtomicU32::new(1);

/// An independent Scheme runtime with a persistent top-level environment.
pub struct Engine {
    owner: u32,
    pub(crate) functions: Vec<Function>,
    pub(crate) libraries: Libraries,
    pub(crate) syntax_mark: u64,
    global_values: Vec<Option<Value>>,
    symbols: HashMap<String, Value>,
    objects: Vec<Object>,
    generations: Vec<u32>,
    free_objects: Vec<Index>,
    packed: Vec<i64>,
    packed_generation: u32,
    packed_overrides: HashMap<Index, (Value, Value)>,
    registers: Vec<Value>,
    frames: Vec<Frame>,
    instruction_limit: Option<u64>,
    temporary: Option<(usize, usize)>,
    heap_escaped: bool,
    call_cc_entry: Option<Index>,
    call_values_entry: Option<Index>,
    dynamic: dynamic::State,
    port_parameters: [Option<Value>; 3],
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        Self {
            owner: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            functions: Vec::new(),
            libraries: Libraries::default(),
            syntax_mark: 0,
            global_values: Vec::new(),
            symbols: HashMap::new(),
            objects: Vec::new(),
            generations: Vec::new(),
            free_objects: Vec::new(),
            packed: Vec::new(),
            packed_generation: 0,
            packed_overrides: HashMap::new(),
            registers: Vec::new(),
            frames: Vec::new(),
            instruction_limit: None,
            temporary: None,
            heap_escaped: false,
            call_cc_entry: None,
            call_values_entry: None,
            dynamic: dynamic::State::default(),
            port_parameters: [None; 3],
        }
    }

    /// Cap instructions executed by each subsequent evaluation or call.
    pub fn set_instruction_limit(&mut self, limit: Option<u64>) {
        self.instruction_limit = limit;
    }

    /// Reclaim unreachable heap objects. Include any values and procedures retained
    /// by the host that should survive this call. Globals and compiled literals are
    /// retained automatically.
    pub fn collect(&mut self, values: &[Value], procedures: &[Procedure]) {
        let mut marked = vec![false; self.objects.len()];
        let mut packed_marked = std::collections::HashSet::new();
        let mut pending = Vec::from(values);
        pending.extend(procedures.iter().map(|procedure| procedure.0));
        pending.extend(self.global_values.iter().flatten().copied());
        pending.extend(self.dynamic.current.map(Value::Object));
        pending.extend(self.port_parameters.iter().flatten().copied());
        pending.extend(self.symbols.values().copied());
        pending.extend(
            self.functions
                .iter()
                .flat_map(|function| &function.code)
                .filter_map(|op| match op {
                    Op::Constant(_, value) => Some(*value),
                    _ => None,
                }),
        );
        while let Some(value) = pending.pop() {
            let Ok(index) = self.object_index(value) else {
                continue;
            };
            if index & PACKED_PAIR != 0 {
                if packed_marked.insert(index & !PACKED_PAIR)
                    && let Ok((car, cdr)) = self.pair(value)
                {
                    pending.extend([car, cdr]);
                }
                continue;
            }
            if std::mem::replace(&mut marked[index as usize], true) {
                continue;
            }
            match &self.objects[index as usize] {
                Object::Pair(a, d, _) => pending.extend([*a, *d]),
                Object::Vector(values, _) => pending.extend(values),
                Object::Closure(_, captures) => pending.extend(captures),
                Object::Cell(value) => pending.push(*value),
                Object::Continuation(continuation) => {
                    pending.extend(&continuation.registers);
                    pending.extend(continuation.scope.map(Value::Object));
                    pending.extend(continuation.current.closure.map(Value::Object));
                    pending.extend(
                        continuation
                            .frames
                            .iter()
                            .filter_map(|frame| frame.closure)
                            .map(Value::Object),
                    );
                }
                Object::Values(values) | Object::CaseProcedure(values) => pending.extend(values),
                Object::Scope(scope) => scope.trace(&mut pending),
                Object::Parameter(parameter) => parameter.trace(&mut pending),
                Object::Transfer(transfer) => transfer.trace(&mut pending),
                Object::Condition(message, irritants, _) => pending.extend([*message, *irritants]),
                Object::Record(kind, fields) => {
                    pending.push(Value::Object(*kind));
                    pending.extend(fields);
                }
                _ => {}
            }
        }
        for (index, (object, marked)) in self.objects.iter_mut().zip(marked).enumerate() {
            if !marked && !matches!(object, Object::Vacant) {
                *object = Object::Vacant;
                if let Some(generation) = self.generations[index].checked_add(1) {
                    self.generations[index] = generation;
                    self.free_objects.push(index as Index);
                }
            }
        }
        self.packed_overrides
            .retain(|index, _| packed_marked.contains(index));
        if packed_marked.is_empty()
            && !self.packed.is_empty()
            && let Some(generation) = self.packed_generation.checked_add(1)
        {
            self.packed.clear();
            self.packed_generation = generation;
        }
    }

    /// Read, compile, and evaluate source in the top-level environment.
    pub fn eval(&mut self, source: &str) -> Result<Value> {
        let datums = reader::read(source)?;
        let mut fuel = self.instruction_limit.unwrap_or(u64::MAX);
        let body = if let Some(reader::Datum::List(form, None)) = datums.first()
            && matches!(
                form.first().and_then(reader::Datum::name),
                Some("import" | "define-library")
            ) {
            self.prepare_program(&datums, &mut fuel)?
        } else {
            &datums
        };
        let function = compiler::compile(self, body, TOP_LEVEL)?;
        self.eval_compiled(function, &mut fuel)
    }

    pub(crate) fn eval_compiled(&mut self, function: Index, fuel: &mut u64) -> Result<Value> {
        let slots = self.initialize(function, &[], 0)?;
        self.run_with_fuel(function, slots, None, fuel)
    }

    /// Install a host function accepting Scheme values.
    pub fn register(
        &mut self,
        name: &str,
        host: impl Fn(&[Value]) -> Result<Value> + Send + Sync + 'static,
    ) {
        let value = self.allocate(Object::Host(Box::new(host)));
        let index = self.host_slot(name);
        self.global_values[index as usize] = Some(value);
    }

    /// Install a fixed-arity host function taking and returning 32-bit integers.
    pub fn register_i32(&mut self, name: &str, host: fn(i32, i32) -> i32) {
        let value = self.allocate(Object::HostI32(host));
        let index = self.host_slot(name);
        self.global_values[index as usize] = Some(value);
    }

    /// Resolve a callable binding once for subsequent calls.
    pub fn procedure(&self, name: &str) -> Result<Procedure> {
        let value = match self
            .libraries
            .environment(TOP_LEVEL)
            .get(name)
            .map(|entry| entry.binding)
        {
            Some(Binding::Variable(index)) => self.global(index)?,
            Some(Binding::Primitive(primitive)) => Value::Primitive(primitive),
            Some(_) => return Err(Error::new("expected a procedure")),
            None => Primitive::find(name)
                .map(Value::Primitive)
                .ok_or_else(|| Error::new(format!("unbound procedure: {name}")))?,
        };
        match value {
            Value::Primitive(_) => Ok(Procedure(value, None)),
            Value::Object(_) => match self.object(value)? {
                Object::Closure(function, _) => Ok(Procedure(
                    value,
                    self.functions[*function as usize]
                        .scalar
                        .then_some(*function),
                )),
                Object::Host(_)
                | Object::HostI32(_)
                | Object::Continuation(_)
                | Object::Parameter(_)
                | Object::CaseProcedure(_) => Ok(Procedure(value, None)),
                _ => Err(Error::new("expected a procedure")),
            },
            _ => Err(Error::new("expected a procedure")),
        }
    }

    pub fn call(&mut self, procedure: Procedure, args: &[Value]) -> Result<Value> {
        if self.instruction_limit.is_none()
            && let Some(function) = procedure.1
        {
            self.object_index(procedure.0)?;
            return self.call_scalar(function, args);
        }
        let mut applied = Vec::new();
        let mut callee = self.callee(procedure.0, args.len())?;
        let mut inputs = args;
        while matches!(callee, Callee::Primitive(Primitive::Apply)) {
            let (target, expanded) = self.expand_apply(inputs)?;
            callee = self.callee(target, expanded.len())?;
            applied = expanded;
            inputs = &applied;
        }
        let result = match callee {
            Callee::Scheme(function, object) => {
                let start = self.initialize(function, inputs, 0)?;
                self.copy_captures(function, object, 0);
                self.run(function, start, Some(object))
            }
            Callee::Primitive(Primitive::CallCc) => {
                let [target] = inputs else {
                    return Err(Error::new("call/cc expects one procedure"));
                };
                let function = *self.call_cc_entry.get_or_insert_with(|| {
                    let id = self.functions.len() as Index;
                    self.functions.push(Function {
                        code: vec![Op::Tail(0, 1, 1)],
                        slots: 2,
                        arity: 2,
                        rest: false,
                        captures: Vec::new(),
                        locals: Vec::new(),
                        continuation_cells: Vec::new(),
                        typed: None,
                        scalar: false,
                    });
                    id
                });
                let args = [Value::Primitive(Primitive::CallCc), *target];
                let slots = self.initialize(function, &args, 0)?;
                self.run(function, slots, None)
            }
            Callee::Primitive(Primitive::CallWithValues) => {
                let function = self.call_values_function();
                let slots = self.initialize(function, inputs, 0)?;
                self.run(function, slots, None)
            }
            Callee::Primitive(p) => primitives::apply(self, p, inputs),
            Callee::Port(p) => self.port_call(p, inputs).map_err(|(error, _)| error),
            Callee::Builtin(builtin) => {
                let mut args = inputs.to_vec();
                let function = self.prepare_builtin(builtin, &mut args)?;
                let slots = self.initialize(function, &args, 0)?;
                self.run(function, slots, None)
            }
            Callee::Continuation(object) => {
                let value = self.pack_values(inputs);
                if self.same_context(object) {
                    match self.restore_value(object, value) {
                        Some(frame) => self.resume(frame),
                        None => Ok(value),
                    }
                } else {
                    let (frame, slots) = self.start_transfer(Some(object), value)?;
                    let mut fuel = self.instruction_limit.unwrap_or(u64::MAX);
                    self.execute_frame(frame, slots, &mut fuel)
                }
            }
            Callee::Parameter(parameter) => self.read_parameter(parameter, inputs),
            Callee::Host(index) => {
                self.heap_escaped = true;
                let Object::Host(host) = &self.objects[index as usize] else {
                    unreachable!()
                };
                host(inputs)
            }
            Callee::HostI32(host) => invoke_i32(host, inputs),
        };
        drop(applied);
        result
    }

    pub(crate) fn pack_values(&mut self, values: &[Value]) -> Value {
        match values {
            [value] => *value,
            _ => self.allocate(Object::Values(values.into())),
        }
    }

    fn call_values_function(&mut self) -> Index {
        *self.call_values_entry.get_or_insert_with(|| {
            let id = self.functions.len() as Index;
            self.functions.push(Function {
                code: vec![Op::Call(2, 0, 0, 0), Op::TailValues(1, 2)],
                slots: 3,
                arity: 2,
                rest: false,
                captures: Vec::new(),
                locals: Vec::new(),
                continuation_cells: Vec::new(),
                typed: None,
                scalar: false,
            });
            id
        })
    }

    /// Build transient inputs and call a procedure returning an exact integer.
    pub fn call_i32_list(&mut self, procedure: Procedure, n: i32, items: &[i32]) -> Result<i64> {
        if items.is_empty() && procedure.1.is_some() && self.instruction_limit.is_none() {
            return self
                .call(procedure, &[Value::Integer(i64::from(n)), Value::Nil])?
                .as_integer();
        }
        self.call_with_temporary_heap(|vm| {
            let list = vm.packed_list(items);
            vm.call(procedure, &[Value::Integer(i64::from(n)), list])?
                .as_integer()
        })
    }

    /// Build transient inputs as lists and return an exact integer.
    pub fn call_i32_events<const N: usize>(
        &mut self,
        procedure: Procedure,
        n: i32,
        events: &[[i32; N]],
    ) -> Result<i64> {
        self.call_with_temporary_heap(|vm| {
            let list = events.iter().rev().fold(Value::Nil, |tail, event| {
                let event = vm.list(event.iter().map(|&n| Value::Integer(i64::from(n))));
                vm.cons(event, tail)
            });
            vm.call(procedure, &[Value::Integer(i64::from(n)), list])?
                .as_integer()
        })
    }

    fn call_with_temporary_heap(
        &mut self,
        call: impl FnOnce(&mut Self) -> Result<i64>,
    ) -> Result<i64> {
        let start = (self.objects.len(), self.packed.len());
        self.temporary = Some(start);
        self.heap_escaped = false;
        let result = call(self);
        self.temporary = None;
        if !self.heap_escaped {
            self.objects.truncate(start.0);
            self.packed.truncate(start.1);
            self.packed_overrides
                .retain(|&index, _| (index as usize) < start.1);
        }
        result
    }

    pub fn cons(&mut self, car: Value, cdr: Value) -> Value {
        self.allocate(Object::Pair(car, cdr, true))
    }

    pub fn list(&mut self, items: impl DoubleEndedIterator<Item = Value>) -> Value {
        items.rfold(Value::Nil, |tail, value| self.cons(value, tail))
    }

    fn packed_list(&mut self, items: &[i32]) -> Value {
        if items.is_empty() {
            return Value::Nil;
        }
        let start = self.packed.len();
        assert!(
            start + items.len() < PACKED_PAIR as usize,
            "pair index overflow"
        );
        self.packed.reserve(items.len() + 1);
        self.packed.extend(items.iter().map(|&n| i64::from(n)));
        self.packed.push(PACKED_END);
        self.packed_reference(start as Index)
    }

    fn packed_reference(&self, index: Index) -> Value {
        Value::Object(ObjectRef {
            owner: self.owner,
            index: PACKED_PAIR | index,
            generation: self.packed_generation,
        })
    }

    pub(crate) fn packed_offset(&self, value: Value) -> Option<Index> {
        let index = self.object_index(value).ok()?;
        (index & PACKED_PAIR != 0).then_some(index & !PACKED_PAIR)
    }

    pub(crate) fn pair(&self, value: Value) -> Result<(Value, Value)> {
        if let Value::Object(reference) = value
            && reference.index & PACKED_PAIR != 0
        {
            return packed_pair(
                self.owner,
                self.packed_generation,
                &self.packed,
                &self.packed_overrides,
                reference,
            )
            .ok_or_else(|| Error::new("invalid pair"));
        }
        match self.object(value)? {
            Object::Pair(a, d, _) => Ok((*a, *d)),
            _ => Err(Error::new("expected a pair")),
        }
    }

    pub(crate) fn set_pair(&mut self, pair: Value, value: Value, car: bool) -> Result<Value> {
        if let Some(index) = self.packed_offset(pair) {
            let (a, d) = self.pair(pair)?;
            if self
                .temporary
                .is_some_and(|(_, start)| (index as usize) < start)
            {
                self.heap_escaped = true;
            }
            self.packed_overrides
                .insert(index, if car { (value, d) } else { (a, value) });
        } else {
            match self.object_mut(pair)? {
                Object::Pair(a, d, true) => {
                    if car {
                        *a = value
                    } else {
                        *d = value
                    }
                }
                _ => return Err(Error::new("expected a mutable pair")),
            }
        }
        Ok(Value::Unspecified)
    }

    /// Format a Scheme value using readable datum syntax where available.
    pub fn write(&self, value: Value) -> Result<String> {
        self.format_datum(value, false)
    }

    fn format_datum(&self, value: Value, display: bool) -> Result<String> {
        let mut output = String::new();
        self.write_into(value, &mut output, 0, display)?;
        Ok(output)
    }

    fn write_into(
        &self,
        value: Value,
        out: &mut String,
        depth: usize,
        display: bool,
    ) -> Result<()> {
        use std::fmt::Write;
        if depth >= 192 {
            return Err(Error::new("datum nesting limit or cycle"));
        }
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
                if let Ok((car, cdr)) = self.pair(value) {
                    out.push('(');
                    self.write_into(car, out, depth + 1, display)?;
                    let mut rest = cdr;
                    let mut seen = std::collections::HashSet::new();
                    while rest != Value::Nil {
                        if let Ok((car, cdr)) = self.pair(rest) {
                            if let Value::Object(reference) = rest
                                && !seen.insert(reference.index)
                            {
                                return Err(Error::new("cannot write a cyclic list"));
                            }
                            out.push(' ');
                            self.write_into(car, out, depth + 1, display)?;
                            rest = cdr;
                            continue;
                        }
                        out.push_str(" . ");
                        self.write_into(rest, out, depth + 1, display)?;
                        break;
                    }
                    out.push(')');
                    return Ok(());
                }
                match self.object(value)? {
                    Object::Vector(values, _) => {
                        out.push_str("#(");
                        for (i, value) in values.iter().enumerate() {
                            if i != 0 {
                                out.push(' ');
                            }
                            self.write_into(*value, out, depth + 1, display)?;
                        }
                        out.push(')');
                    }
                    Object::Text(s) if display => out.push_str(s),
                    Object::Text(s) => ports::write_escaped(out, s, '"'),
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

    pub(crate) fn allocate_global(&mut self, value: Option<Value>) -> Index {
        let slot = self.global_values.len() as Index;
        self.global_values.push(value);
        slot
    }

    fn host_slot(&mut self, name: &str) -> Index {
        if let Some(Entry {
            binding: Binding::Variable(slot),
            imported: false,
        }) = self.libraries.environment(TOP_LEVEL).get(name)
        {
            return *slot;
        }
        let slot = self.allocate_global(None);
        self.libraries
            .environment_mut(TOP_LEVEL)
            .insert(name.to_owned(), Entry::owned(Binding::Variable(slot)));
        slot
    }

    fn global(&self, index: Index) -> Result<Value> {
        self.global_values[index as usize].ok_or_else(|| Error::new("unbound global variable"))
    }

    pub(crate) fn allocate(&mut self, object: Object) -> Value {
        if self.temporary.is_none()
            && let Some(index) = self.free_objects.pop()
        {
            self.objects[index as usize] = object;
            return Value::Object(ObjectRef {
                owner: self.owner,
                index,
                generation: self.generations[index as usize],
            });
        }
        let index = self
            .objects
            .len()
            .try_into()
            .expect("object index overflow");
        assert!(index < PACKED_PAIR, "object index overflow");
        self.objects.push(object);
        let generation = match self.generations.get(index as usize) {
            Some(&generation) => generation,
            None => {
                self.generations.push(0);
                0
            }
        };
        Value::Object(ObjectRef {
            owner: self.owner,
            index,
            generation,
        })
    }

    pub(crate) fn symbol(&mut self, name: &str) -> Value {
        if let Some(&value) = self.symbols.get(name) {
            return value;
        }
        let value = self.allocate(Object::Symbol(name.to_owned()));
        self.heap_escaped = true;
        self.symbols.insert(name.to_owned(), value);
        value
    }

    fn object_index(&self, value: Value) -> Result<Index> {
        match value {
            Value::Object(reference) if reference.owner == self.owner => {
                let index = reference.index as usize;
                if reference.index & PACKED_PAIR != 0 {
                    if reference.generation == self.packed_generation
                        && (index & !(PACKED_PAIR as usize)) < self.packed.len()
                    {
                        return Ok(reference.index);
                    }
                } else if self.generations.get(index) == Some(&reference.generation)
                    && self
                        .objects
                        .get(index)
                        .is_some_and(|object| !matches!(object, Object::Vacant))
                {
                    return Ok(reference.index);
                }
                Err(Error::new("expired object"))
            }
            _ => Err(Error::new("expected an object belonging to this engine")),
        }
    }

    pub(crate) fn object(&self, value: Value) -> Result<&Object> {
        let index = self.object_index(value)?;
        self.objects
            .get(index as usize)
            .ok_or_else(|| Error::new("expired object"))
    }

    pub(crate) fn object_mut(&mut self, value: Value) -> Result<&mut Object> {
        let index = self.object_index(value)?;
        if self
            .temporary
            .is_some_and(|(start, _)| (index as usize) < start)
        {
            self.heap_escaped = true;
        }
        self.objects
            .get_mut(index as usize)
            .ok_or_else(|| Error::new("expired object"))
    }

    pub(crate) fn is_callable(&self, value: Value) -> bool {
        matches!(value, Value::Primitive(_))
            || matches!(
                self.object(value),
                Ok(Object::Closure(..)
                    | Object::CaseProcedure(_)
                    | Object::Host(_)
                    | Object::HostI32(_)
                    | Object::Continuation(_)
                    | Object::Parameter(_))
            )
    }

    fn check_callable(&self, value: Value) -> Result<()> {
        if self.is_callable(value) {
            Ok(())
        } else {
            Err(Error::new("expected a procedure"))
        }
    }

    fn callee(&self, value: Value, arity: usize) -> Result<Callee> {
        if let Value::Primitive(p) = value {
            if ports::is_port_operation(p) {
                return Ok(Callee::Port(p));
            }
            return Ok(Builtin::find(p).map_or(Callee::Primitive(p), Callee::Builtin));
        }
        let index = self
            .object_index(value)
            .map_err(|_| Error::new("expected a procedure"))?;
        match self
            .objects
            .get(index as usize)
            .ok_or_else(|| Error::new("expected a procedure"))?
        {
            Object::Closure(function, _) => Ok(Callee::Scheme(*function, index)),
            Object::Host(_) => Ok(Callee::Host(index)),
            Object::HostI32(host) => Ok(Callee::HostI32(*host)),
            Object::Continuation(_) => Ok(Callee::Continuation(self.closure_reference(index))),
            Object::Parameter(_) => Ok(Callee::Parameter(index)),
            Object::CaseProcedure(clauses) => self.select_clause(clauses, arity),
            _ => Err(Error::new("expected a procedure")),
        }
    }

    #[inline(never)]
    fn select_clause(&self, clauses: &[Value], arity: usize) -> Result<Callee> {
        for &clause in clauses {
            let index = self.object_index(clause)?;
            let Object::Closure(function, _) = self.objects[index as usize] else {
                unreachable!("case-lambda clauses are compiled as closures");
            };
            if self.functions[function as usize].accepts(arity) {
                return Ok(Callee::Scheme(function, index));
            }
        }
        Err(Error::new("case-lambda: wrong number of arguments"))
    }

    fn deref(&self, value: Value) -> Value {
        read_cell(self.owner, &self.objects, &self.generations, value)
    }

    fn expand_apply(&self, args: &[Value]) -> Result<(Value, Vec<Value>)> {
        let Some((&target, args)) = args.split_first() else {
            return Err(Error::new("apply expects a procedure and a list"));
        };
        let Some((&list, direct)) = args.split_last() else {
            return Err(Error::new("apply expects a final list argument"));
        };
        let mut inputs = direct.to_vec();
        inputs.extend(primitives::list_parts(self, list)?);
        Ok((target, inputs))
    }

    fn capture(&mut self, index: usize) -> Value {
        let value = self.registers[index];
        if matches!(value, Value::Object(_)) && matches!(self.object(value), Ok(Object::Cell(_))) {
            return value;
        }
        let cell = self.allocate(Object::Cell(value));
        self.registers[index] = cell;
        cell
    }

    fn continuation(&mut self, frame: Frame, destination: Option<Reg>) -> Value {
        for index in 0..=self.frames.len() {
            let active = self.frames.get(index).copied().unwrap_or(frame);
            let function = active.function as usize;
            for index in 0..self.functions[function].continuation_cells.len() {
                let local = self.functions[function].continuation_cells[index];
                self.capture(active.base + usize::from(local));
            }
        }
        self.allocate(Object::Continuation(Box::new(Continuation {
            frames: self.frames.clone(),
            registers: self.registers.clone(),
            current: frame,
            destination,
            scope: self.dynamic.current,
        })))
    }

    fn restore_value(&mut self, reference: ObjectRef, value: Value) -> Option<Frame> {
        let Object::Continuation(continuation) = &self.objects[reference.index as usize] else {
            unreachable!()
        };
        self.frames.clone_from(&continuation.frames);
        self.registers.clone_from(&continuation.registers);
        debug_assert_eq!(self.dynamic.current, continuation.scope);
        let frame = continuation.current;
        match continuation.destination {
            Some(dest) => {
                self.registers[frame.base + usize::from(dest)] = value;
                Some(frame)
            }
            None => self.unwind(frame, value),
        }
    }

    fn resume(&mut self, frame: Frame) -> Result<Value> {
        let slots = usize::from(self.functions[frame.function as usize].slots);
        let mut fuel = self.instruction_limit.unwrap_or(u64::MAX);
        self.execute_frame(frame, slots, &mut fuel)
    }

    fn unwind(&mut self, frame: Frame, value: Value) -> Option<Frame> {
        self.registers.truncate(frame.base);
        let caller = self.frames.pop()?;
        self.registers[caller.base + usize::from(frame.return_to)] = value;
        Some(caller)
    }

    fn initialize(&mut self, function: Index, args: &[Value], base: usize) -> Result<usize> {
        let definition = &self.functions[function as usize];
        let arity = definition.arity as usize;
        let slots = definition.slots as usize;
        let rest = definition.rest;
        if !definition.accepts(args.len()) {
            return Err(Error::new("wrong number of arguments"));
        }
        self.registers.resize(base + slots, Value::Unspecified);
        self.registers[base..base + arity].copy_from_slice(&args[..arity]);
        if rest {
            let list = self.list(args[arity..].iter().copied());
            self.registers[base + arity] = list;
        }
        Ok(slots)
    }

    fn copy_captures(&mut self, function: Index, object: Index, base: usize) {
        let Object::Closure(_, captures) = &self.objects[object as usize] else {
            unreachable!()
        };
        for (&(target, _, _), value) in self.functions[function as usize]
            .captures
            .iter()
            .zip(captures)
        {
            self.registers[base + target as usize] = *value;
        }
    }

    fn call_scalar(&self, function: Index, args: &[Value]) -> Result<Value> {
        let definition = &self.functions[function as usize];
        if args.len() != usize::from(definition.arity) {
            return Err(Error::new("wrong number of arguments"));
        }
        let mut registers = [Value::Unspecified; 16];
        registers[..args.len()].copy_from_slice(args);
        let mut pc = 0;
        loop {
            let read = |operand| match operand {
                Operand::Register(reg) => registers[usize::from(reg)],
                Operand::Integer(n) => Value::Integer(i64::from(n)),
                Operand::Binding(_) => unreachable!(),
            };
            match definition.code[pc] {
                Op::Constant(out, value) => registers[usize::from(out)] = value,
                Op::Move(out, input) => registers[usize::from(out)] = registers[usize::from(input)],
                Op::Global(out, slot) => registers[usize::from(out)] = self.global(slot)?,
                Op::Numeric(out, p, a, b) => {
                    registers[usize::from(out)] = primitives::arithmetic(p, read(a), read(b))?;
                }
                Op::Jump(target) => {
                    pc = target;
                    continue;
                }
                Op::JumpFalse(reg, target) if !registers[usize::from(reg)].truthy() => {
                    pc = target;
                    continue;
                }
                Op::JumpTrue(reg, target) if registers[usize::from(reg)].truthy() => {
                    pc = target;
                    continue;
                }
                Op::JumpFalse(..) | Op::JumpTrue(..) => {}
                Op::Return(reg) => return Ok(registers[usize::from(reg)]),
                _ => unreachable!("non-scalar instruction in scalar procedure"),
            }
            pc += 1;
        }
    }

    fn closure_reference(&self, index: Index) -> ObjectRef {
        ObjectRef {
            owner: self.owner,
            index,
            generation: self.generations[index as usize],
        }
    }

    #[inline]
    fn operand(&self, base: usize, operand: Operand) -> Value {
        match operand {
            Operand::Register(reg) => self.registers[base + usize::from(reg)],
            Operand::Binding(reg) => self.deref(self.registers[base + usize::from(reg)]),
            Operand::Integer(value) => Value::Integer(i64::from(value)),
        }
    }

    fn run(&mut self, function: Index, slots: usize, closure: Option<Index>) -> Result<Value> {
        let mut fuel = self.instruction_limit.unwrap_or(u64::MAX);
        self.run_with_fuel(function, slots, closure, &mut fuel)
    }

    fn run_with_fuel(
        &mut self,
        function: Index,
        slots: usize,
        closure: Option<Index>,
        fuel: &mut u64,
    ) -> Result<Value> {
        self.frames.clear();
        let frame = Frame {
            function,
            closure: closure.map(|index| self.closure_reference(index)),
            ip: 0,
            base: 0,
            return_to: 0,
        };
        self.execute_frame(frame, slots, fuel)
    }

    fn execute_frame(
        &mut self,
        mut frame: Frame,
        mut slots: usize,
        fuel: &mut u64,
    ) -> Result<Value> {
        let result = loop {
            match self.dispatch(frame, slots, fuel) {
                Err(error) if self.dynamic.current.is_some() && *fuel != 0 => {
                    match self.raise_runtime_error(&error) {
                        Ok(entry) => (frame, slots) = entry,
                        Err(error) => break Err(error),
                    }
                }
                result => break result,
            }
        };
        // Registers can contain cells, so a new call always starts with clean slots.
        self.registers.clear();
        self.frames.clear();
        self.dynamic.current = None;
        result
    }

    fn run_registers(&mut self, frame: &mut Frame, remaining: &mut u64) -> Option<Value> {
        let function = &self.functions[frame.function as usize];
        let registers = &mut self.registers[frame.base..frame.base + usize::from(function.slots)];
        let mut ip = frame.ip;
        let mut fuel = *remaining;
        while fuel != 0 {
            let read = |operand| match operand {
                Operand::Register(reg) => registers[usize::from(reg)],
                Operand::Binding(reg) => read_cell(
                    self.owner,
                    &self.objects,
                    &self.generations,
                    registers[usize::from(reg)],
                ),
                Operand::Integer(value) => Value::Integer(i64::from(value)),
            };
            let mut next = ip + 1;
            match &function.code[ip] {
                &Op::Constant(out, value) => registers[usize::from(out)] = value,
                &Op::Move(out, input) => {
                    registers[usize::from(out)] = registers[usize::from(input)]
                }
                &Op::Copy(out, input) => {
                    registers[usize::from(out)] = read(Operand::Binding(input))
                }
                &Op::Global(out, global) => {
                    let Some(value) = self.global_values[global as usize] else {
                        break;
                    };
                    registers[usize::from(out)] = value;
                }
                &Op::Jump(target) => next = target,
                &Op::JumpFalse(test, target) if !registers[usize::from(test)].truthy() => {
                    next = target
                }
                &Op::JumpTrue(test, target) if registers[usize::from(test)].truthy() => {
                    next = target
                }
                Op::JumpFalse(..) | Op::JumpTrue(..) => {}
                &Op::Numeric(out, op, a, b) => {
                    let (Value::Integer(a), Value::Integer(b)) = (read(a), read(b)) else {
                        break;
                    };
                    let Some(value) = primitives::exact_binary(op, a, b) else {
                        break;
                    };
                    registers[usize::from(out)] = value;
                }
                &Op::Tail(callee, first, count)
                    if let Value::Object(reference) = registers[usize::from(callee)]
                        && frame.closure == Some(reference)
                        && !function.rest
                        && function.arity == count =>
                {
                    let first = usize::from(first);
                    registers.copy_within(first..first + usize::from(count), 0);
                    // Captures belong to the closure. Bindings created by this invocation do not.
                    for &slot in &function.locals {
                        if slot >= count {
                            registers[usize::from(slot)] = Value::Unspecified;
                        }
                    }
                    next = 0;
                }
                &Op::Unary(out, Primitive::Null, input) => {
                    registers[usize::from(out)] = Value::Boolean(read(input) == Value::Nil);
                }
                &Op::Unary(out, Primitive::Zero, input) => {
                    let Value::Integer(n) = read(input) else {
                        break;
                    };
                    registers[usize::from(out)] = Value::Boolean(n == 0);
                }
                &Op::Unary(
                    out,
                    op @ (Primitive::Car | Primitive::Cdr | Primitive::Pair),
                    input,
                ) => {
                    let pair =
                        match read(input) {
                            Value::Object(reference) if reference.index & PACKED_PAIR != 0 => {
                                packed_pair(
                                    self.owner,
                                    self.packed_generation,
                                    &self.packed,
                                    &self.packed_overrides,
                                    reference,
                                )
                            }
                            value => live_object(self.owner, &self.generations, value).and_then(
                                |index| match self.objects.get(index)? {
                                    Object::Pair(a, d, _) => Some((*a, *d)),
                                    _ => None,
                                },
                            ),
                        };
                    registers[usize::from(out)] = if op == Primitive::Pair {
                        Value::Boolean(pair.is_some())
                    } else {
                        let Some((first, rest)) = pair else { break };
                        if op == Primitive::Car { first } else { rest }
                    };
                }
                &Op::Binary(out, Primitive::VectorRef, vector, index) => {
                    let (Some(object), Value::Integer(index)) = (
                        live_object(self.owner, &self.generations, read(vector)),
                        read(index),
                    ) else {
                        break;
                    };
                    let Some(Object::Vector(values, _)) = self.objects.get(object) else {
                        break;
                    };
                    let Ok(index) = usize::try_from(index) else {
                        break;
                    };
                    let Some(&value) = values.get(index) else {
                        break;
                    };
                    registers[usize::from(out)] = value;
                }
                &Op::VectorSet(out, vector, index, value) => {
                    let (Some(object), Value::Integer(index), value) = (
                        live_object(self.owner, &self.generations, read(vector)),
                        read(index),
                        read(value),
                    ) else {
                        break;
                    };
                    let Some(Object::Vector(values, true)) = self.objects.get_mut(object) else {
                        break;
                    };
                    let Ok(index) = usize::try_from(index) else {
                        break;
                    };
                    let Some(slot) = values.get_mut(index) else {
                        break;
                    };
                    if self.temporary.is_some_and(|(start, _)| object < start) {
                        self.heap_escaped = true;
                    }
                    *slot = value;
                    registers[usize::from(out)] = Value::Unspecified;
                }
                &Op::Call(out, callee, first, 2) => {
                    let Some(object) = live_object(
                        self.owner,
                        &self.generations,
                        registers[usize::from(callee)],
                    ) else {
                        break;
                    };
                    let Some(Object::HostI32(host)) = self.objects.get(object) else {
                        break;
                    };
                    let first = usize::from(first);
                    let (Value::Integer(a), Value::Integer(b)) =
                        (registers[first], registers[first + 1])
                    else {
                        break;
                    };
                    let (Ok(a), Ok(b)) = (i32::try_from(a), i32::try_from(b)) else {
                        break;
                    };
                    registers[usize::from(out)] = Value::Integer(i64::from(host(a, b)));
                }
                &Op::Return(reg) => {
                    *remaining = fuel - 1;
                    return Some(registers[usize::from(reg)]);
                }
                _ => break,
            }
            fuel -= 1;
            ip = next;
        }
        frame.ip = ip;
        *remaining = fuel;
        None
    }

    fn dispatch(
        &mut self,
        mut frame: Frame,
        mut slots: usize,
        remaining: &mut u64,
    ) -> Result<Value> {
        let mut args = Vec::new();
        loop {
            if let Some(value) = typed::try_run(self, frame) {
                let value = value?;
                let Some(caller) = self.unwind(frame, value) else {
                    return Ok(value);
                };
                frame = caller;
                slots = self.functions[frame.function as usize].slots as usize;
                continue;
            }
            if let Some(value) = self.run_registers(&mut frame, remaining) {
                let Some(caller) = self.unwind(frame, value) else {
                    return Ok(value);
                };
                frame = caller;
                slots = self.functions[frame.function as usize].slots as usize;
                continue;
            }
            if *remaining == 0 {
                return Err(Error::new("instruction limit exceeded"));
            }
            *remaining -= 1;
            let op = self.functions[frame.function as usize].code[frame.ip];
            frame.ip += 1;
            let base = frame.base;
            let at = |reg: Reg| base + reg as usize;
            match op {
                Op::Call(..) | Op::TailValues(..) => {}
                Op::Constant(..)
                | Op::Move(..)
                | Op::Copy(..)
                | Op::Jump(..)
                | Op::JumpFalse(..)
                | Op::JumpTrue(..)
                | Op::Return(..) => {
                    unreachable!("handled by the register loop")
                }
                Op::Assign(out, input) => {
                    let value = self.registers[at(input)];
                    let previous = self.registers[at(out)];
                    if matches!(previous, Value::Object(_))
                        && let Ok(Object::Cell(inner)) = self.object_mut(previous)
                    {
                        *inner = value;
                    } else {
                        self.registers[at(out)] = value;
                    }
                }
                Op::Global(out, global) => self.registers[at(out)] = self.global(global)?,
                Op::SetGlobal(global, input) => {
                    self.heap_escaped = true;
                    self.global_values[global as usize] = Some(self.registers[at(input)]);
                }
                Op::Closure(out, function) => {
                    let count = self.functions[function as usize].captures.len();
                    let mut captures = Vec::with_capacity(count);
                    for index in 0..count {
                        let (_, source, cell) = self.functions[function as usize].captures[index];
                        captures.push(if cell {
                            self.capture(at(source))
                        } else {
                            self.registers[at(source)]
                        });
                    }
                    self.registers[at(out)] =
                        self.allocate(Object::Closure(function, captures.into_boxed_slice()));
                }
                Op::CaseProcedure(out, first, count) => {
                    let first = at(first);
                    let clauses = self.registers[first..first + usize::from(count)].into();
                    self.registers[at(out)] = self.allocate(Object::CaseProcedure(clauses));
                }
                Op::RecordType(out) => self.registers[at(out)] = self.allocate(Object::RecordType),
                Op::Record(out, kind, action) => {
                    let Value::Object(kind) = self.registers[at(kind)] else {
                        unreachable!("record procedures capture their type token");
                    };
                    self.registers[at(out)] = self.record_action(base, kind, action)?;
                }
                Op::Tail(..) => {}
                Op::Prim(out, p, first, count) => {
                    args.clear();
                    args.extend_from_slice(&self.registers[at(first)..at(first) + count as usize]);
                    self.registers[at(out)] = primitives::apply(self, p, &args)?;
                }
                Op::Unpack(input, first, count, rest) => {
                    let value = self.registers[at(input)];
                    let first = at(first);
                    let count = usize::from(count);
                    args.clear();
                    if matches!(value, Value::Object(_))
                        && let Ok(Object::Values(values)) = self.object(value)
                    {
                        args.extend_from_slice(values);
                    } else {
                        args.push(value);
                    }
                    if args.len() < count || (!rest && args.len() != count) {
                        return Err(Error::new("wrong number of values"));
                    }
                    self.registers[first..first + count].copy_from_slice(&args[..count]);
                    if rest {
                        self.registers[first + count] = self.list(args[count..].iter().copied());
                    }
                }
                Op::Unary(out, p, input) => {
                    self.registers[at(out)] =
                        primitives::unary(self, p, self.operand(base, input))?;
                }
                Op::Binary(out, p, left, right) => {
                    self.registers[at(out)] = primitives::binary(
                        self,
                        p,
                        self.operand(base, left),
                        self.operand(base, right),
                    )?;
                }
                Op::Numeric(out, p, left, right) => {
                    self.registers[at(out)] = primitives::arithmetic(
                        p,
                        self.operand(base, left),
                        self.operand(base, right),
                    )?;
                }
                Op::VectorSet(out, vector, index, value) => {
                    self.registers[at(out)] = primitives::vector_set(
                        self,
                        self.operand(base, vector),
                        self.operand(base, index),
                        self.operand(base, value),
                    )?;
                }
                Op::Dynamic(instruction) => {
                    match self.dynamic_instruction(instruction, base)? {
                        Effect::Continue => {}
                        Effect::Uncaught(value) => {
                            (frame, slots) = self.start_transfer(None, value)?;
                        }
                        Effect::Restore(target, value) => {
                            let Some(restored) = self.restore_value(target, value) else {
                                return Ok(value);
                            };
                            frame = restored;
                            slots = usize::from(self.functions[frame.function as usize].slots);
                        }
                    }
                    continue;
                }
            }
            let result = match op {
                Op::Call(..) | Op::Tail(..) | Op::TailValues(..) => {
                    let single;
                    let spread;
                    let (dest, callee, mut inputs) = match op {
                        Op::Call(out, callee, first, count) => (
                            Some(out),
                            callee,
                            &self.registers[at(first)..at(first) + count as usize],
                        ),
                        Op::Tail(callee, first, count) => (
                            None,
                            callee,
                            &self.registers[at(first)..at(first) + count as usize],
                        ),
                        Op::TailValues(callee, input) => {
                            let value = self.registers[at(input)];
                            let inputs: &[Value] = if let Value::Object(_) = value
                                && let Ok(Object::Values(values)) = self.object(value)
                            {
                                spread = values.to_vec();
                                &spread
                            } else {
                                single = [value];
                                &single
                            };
                            (None, callee, inputs)
                        }
                        _ => unreachable!(),
                    };
                    let mut callee = self.callee(self.registers[at(callee)], inputs.len())?;
                    let mut applied = Vec::new();
                    let port_value = loop {
                        match callee {
                            Callee::Primitive(Primitive::Apply) => {
                                let (target, expanded) = self.expand_apply(inputs)?;
                                callee = self.callee(target, expanded.len())?;
                                applied = expanded;
                            }
                            Callee::Primitive(Primitive::CallCc) => {
                                let [target] = inputs else {
                                    return Err(Error::new("call/cc expects one procedure"));
                                };
                                callee = self.callee(*target, 1)?;
                                applied = vec![self.continuation(frame, dest)];
                            }
                            Callee::Port(p) => {
                                args.clear();
                                args.extend_from_slice(inputs);
                                inputs = &[];
                                match self.port_call(p, &args) {
                                    Ok(value) => break Some(value),
                                    Err((error, read)) => {
                                        let message =
                                            self.allocate(Object::Text(error.to_string()));
                                        let condition = self.allocate(Object::Condition(
                                            message,
                                            Value::Nil,
                                            read,
                                        ));
                                        applied = vec![condition];
                                        callee = Callee::Builtin(Builtin::Raise);
                                    }
                                }
                            }
                            _ => break None,
                        }
                        inputs = &applied;
                    };
                    let value = if let Some(value) = port_value {
                        value
                    } else {
                        match callee {
                            Callee::Scheme(function, _)
                                if self.instruction_limit.is_none()
                                    && self.functions[function as usize].scalar =>
                            {
                                self.call_scalar(function, inputs)?
                            }
                            Callee::Scheme(..)
                            | Callee::Primitive(Primitive::CallWithValues)
                            | Callee::Builtin(_) => {
                                args.clear();
                                args.extend_from_slice(inputs);
                                let (function, object) = match callee {
                                    Callee::Scheme(function, object) => (function, Some(object)),
                                    Callee::Builtin(builtin) => {
                                        (self.prepare_builtin(builtin, &mut args)?, None)
                                    }
                                    _ => (self.call_values_function(), None),
                                };
                                let (base, return_to) = if let Some(out) = dest {
                                    self.frames.push(frame);
                                    (base + slots, out)
                                } else {
                                    self.registers.truncate(base);
                                    (base, frame.return_to)
                                };
                                slots = self.initialize(function, &args, base)?;
                                if let Some(object) = object {
                                    self.copy_captures(function, object, base);
                                }
                                frame = Frame {
                                    function,
                                    closure: object.map(|index| self.closure_reference(index)),
                                    ip: 0,
                                    base,
                                    return_to,
                                };
                                continue;
                            }
                            Callee::Host(index) => {
                                args.clear();
                                args.extend_from_slice(inputs);
                                self.heap_escaped = true;
                                let Object::Host(host) = &self.objects[index as usize] else {
                                    unreachable!()
                                };
                                host(&args)?
                            }
                            Callee::HostI32(host) => invoke_i32(host, inputs)?,
                            Callee::Primitive(p) => {
                                args.clear();
                                args.extend_from_slice(inputs);
                                primitives::apply(self, p, &args)?
                            }
                            Callee::Continuation(object) => {
                                args.clear();
                                args.extend_from_slice(inputs);
                                let value = self.pack_values(&args);
                                if self.same_context(object) {
                                    let Some(restored) = self.restore_value(object, value) else {
                                        return Ok(value);
                                    };
                                    frame = restored;
                                    slots =
                                        usize::from(self.functions[frame.function as usize].slots);
                                } else {
                                    (frame, slots) = self.start_transfer(Some(object), value)?;
                                }
                                continue;
                            }
                            Callee::Parameter(parameter) => {
                                self.read_parameter(parameter, inputs)?
                            }
                            Callee::Port(_) => unreachable!(),
                        }
                    };
                    drop(applied);
                    if let Some(out) = dest {
                        self.registers[at(out)] = value;
                        continue;
                    }
                    Some(value)
                }
                _ => continue,
            };
            if let Some(value) = result {
                let Some(caller) = self.unwind(frame, value) else {
                    return Ok(value);
                };
                frame = caller;
                slots = self.functions[frame.function as usize].slots as usize;
            }
        }
    }
}

enum Callee {
    Scheme(Index, Index),
    Host(Index),
    HostI32(fn(i32, i32) -> i32),
    Primitive(Primitive),
    Port(Primitive),
    Builtin(Builtin),
    Continuation(ObjectRef),
    Parameter(Index),
}

fn invoke_i32(host: fn(i32, i32) -> i32, args: &[Value]) -> Result<Value> {
    let [left, right] = args else {
        return Err(Error::new("wrong number of arguments"));
    };
    let narrow = |value: Value| {
        i32::try_from(value.as_integer()?)
            .map_err(|_| Error::new("expected a 32-bit exact integer"))
    };
    Ok(Value::Integer(i64::from(host(
        narrow(*left)?,
        narrow(*right)?,
    ))))
}

#[inline]
fn read_cell(owner: u32, objects: &[Object], generations: &[u32], value: Value) -> Value {
    if let Value::Object(reference) = value
        && reference.owner == owner
        && let Some(Object::Cell(inner)) = objects.get(reference.index as usize)
        && generations.get(reference.index as usize) == Some(&reference.generation)
    {
        *inner
    } else {
        value
    }
}

#[inline]
fn live_object(owner: u32, generations: &[u32], value: Value) -> Option<usize> {
    let Value::Object(reference) = value else {
        return None;
    };
    let index = reference.index as usize;
    (reference.owner == owner && generations.get(index) == Some(&reference.generation))
        .then_some(index)
}

#[inline]
fn packed_pair(
    owner: u32,
    generation: u32,
    packed: &[i64],
    overrides: &HashMap<Index, (Value, Value)>,
    reference: ObjectRef,
) -> Option<(Value, Value)> {
    if reference.owner != owner || reference.generation != generation {
        return None;
    }
    let index = reference.index & !PACKED_PAIR;
    if let Some(&pair) = overrides.get(&index) {
        return Some(pair);
    }
    let item = *packed.get(index as usize)?;
    if item == PACKED_END {
        return None;
    }
    let tail = if *packed.get(index as usize + 1)? == PACKED_END {
        Value::Nil
    } else {
        Value::Object(ObjectRef {
            index: reference.index + 1,
            ..reference
        })
    };
    Some((Value::Integer(item), tail))
}
