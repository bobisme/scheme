use std::collections::HashMap;

use crate::{
    Error, Result,
    libraries::{Binding, Entry, Namespace, TOP_LEVEL, implicit},
    macros::{Mark, Transformer, origin, spelling},
    primitives::Primitive,
    reader::Datum,
    vm::{
        Engine, Function, Index, Object, Op, Operand, Reg, Value,
        dynamic::{Builtin, Instruction},
    },
};

pub(crate) fn compile(vm: &mut Engine, source: &[Datum], namespace: Namespace) -> Result<Index> {
    let macro_count = vm.libraries.macros.len();
    let mut compiler = Compiler {
        vm,
        namespace,
        scopes: Vec::new(),
        functions: Vec::new(),
        current: 0,
        macro_changes: Vec::new(),
        expansion_depth: 0,
    };
    compiler.reserve_function();
    let compiled = compiler.globals(source).and_then(|()| {
        let out = compiler.slots(1)?;
        compiler.sequence(source, out, true, true)?;
        Ok(out)
    });
    let out = match compiled {
        Ok(out) => out,
        Err(error) => {
            let environment = compiler.vm.libraries.environment_mut(namespace);
            for (name, previous) in compiler.macro_changes.into_iter().rev() {
                if let Some(previous) = previous {
                    environment.insert(name, previous);
                } else {
                    environment.remove(&name);
                }
            }
            compiler.vm.libraries.macros.truncate(macro_count);
            return Err(error);
        }
    };
    compiler.emit(Op::Return(out));
    compiler.optimize_registers();
    let entry = compiler.vm.functions.len() as Index;
    compiler.vm.functions.extend(compiler.functions);
    Ok(entry)
}

struct Compiler<'a> {
    vm: &'a mut Engine,
    namespace: Namespace,
    scopes: Vec<HashMap<String, (usize, Reg)>>,
    functions: Vec<Function>,
    current: usize,
    macro_changes: Vec<(String, Option<Entry>)>,
    expansion_depth: usize,
}

fn syntax(message: &str) -> Error {
    Error::new(message)
}

fn identifier(datum: &Datum) -> Result<&str> {
    datum.name().ok_or_else(|| syntax("expected an identifier"))
}

fn definition(form: &[Datum]) -> Result<(&str, &[Datum], Option<Datum>)> {
    match form {
        [name @ Datum::Name(_), value] => {
            Ok((identifier(name)?, std::slice::from_ref(value), None))
        }
        [Datum::List(header, tail), body @ ..] if !header.is_empty() && !body.is_empty() => Ok((
            identifier(&header[0])?,
            body,
            Some(Datum::List(header[1..].to_vec(), tail.clone())),
        )),
        _ => Err(syntax("malformed definition")),
    }
}

fn formals(datum: &Datum) -> Result<(&[Datum], Option<&Datum>)> {
    match datum {
        Datum::List(names, rest) => Ok((names, rest.as_deref())),
        Datum::Name(_) => Ok((&[], Some(datum))),
        _ => Err(syntax("invalid formals")),
    }
}

impl Compiler<'_> {
    fn reserve_function(&mut self) -> usize {
        let id = self.functions.len();
        self.functions.push(Function {
            code: Vec::new(),
            slots: 0,
            arity: 0,
            rest: false,
            captures: Vec::new(),
            locals: Vec::new(),
            continuation_cells: Vec::new(),
            typed: None,
            scalar: false,
        });
        id
    }

    fn optimize_registers(&mut self) {
        let first_function = self.vm.functions.len();
        // A capture needs a cell only if this function or a descendant writes
        // to its location. Propagate writes to their original bindings first.
        let mut written: Vec<Vec<bool>> = self
            .functions
            .iter()
            .map(|function| {
                let mut slots = vec![false; usize::from(function.slots)];
                for &op in &function.code {
                    if let Op::Assign(slot, _) = op {
                        slots[usize::from(slot)] = true;
                    }
                }
                slots
            })
            .collect();
        for index in (0..self.functions.len()).rev() {
            for &op in &self.functions[index].code {
                if let Op::Closure(_, child) = op {
                    let child = child as usize - first_function;
                    for &(local, source, _) in &self.functions[child].captures {
                        if written[child][usize::from(local)] {
                            written[index][usize::from(source)] = true;
                        }
                    }
                }
            }
        }

        // Captures inherit the defining binding's storage, including when an
        // intermediate procedure only forwards an outer binding.
        for index in 0..self.functions.len() {
            let (prior, children) = self.functions.split_at_mut(index + 1);
            let function = &mut prior[index];
            let boxed = &mut written[index];
            for &(local, _, cell) in &function.captures {
                boxed[usize::from(local)] = cell;
            }
            for &op in &function.code {
                if let Op::Closure(_, child) = op {
                    let child = child as usize - first_function;
                    for (_, source, cell) in &mut children[child - index - 1].captures {
                        *cell = boxed[usize::from(*source)];
                    }
                }
            }
            function.continuation_cells.extend(
                function
                    .locals
                    .iter()
                    .copied()
                    .filter(|&slot| boxed[usize::from(slot)]),
            );
            let specialize = |operand: &mut Operand| {
                if let Operand::Binding(reg) = *operand
                    && !boxed[usize::from(reg)]
                {
                    *operand = Operand::Register(reg);
                }
            };
            for op in &mut function.code {
                match op {
                    Op::Copy(out, input) if !boxed[usize::from(*input)] => {
                        *op = Op::Move(*out, *input)
                    }
                    Op::Unary(_, _, operand) => specialize(operand),
                    Op::Binary(_, _, left, right) | Op::Numeric(_, _, left, right) => {
                        specialize(left);
                        specialize(right);
                    }
                    Op::VectorSet(_, vector, index, value) => {
                        specialize(vector);
                        specialize(index);
                        specialize(value);
                    }
                    _ => {}
                }
            }
            function.typed = crate::vm::typed::Candidate::lower(function);
            function.scalar = function.slots <= 16
                && !function.rest
                && function.captures.is_empty()
                && function.code.iter().all(|op| {
                    matches!(
                        op,
                        Op::Constant(..)
                            | Op::Move(..)
                            | Op::Global(..)
                            | Op::Numeric(..)
                            | Op::Jump(..)
                            | Op::JumpFalse(..)
                            | Op::JumpTrue(..)
                            | Op::Return(..)
                    )
                });
        }
    }

    fn code(&mut self) -> &mut Vec<Op> {
        &mut self.functions[self.current].code
    }

    fn emit(&mut self, op: Op) -> usize {
        let code = self.code();
        let ip = code.len();
        code.push(op);
        ip
    }

    fn patch(&mut self, ip: usize) {
        let code = self.code();
        let target = code.len();
        match &mut code[ip] {
            Op::Jump(to) | Op::JumpTrue(_, to) | Op::JumpFalse(_, to) => *to = target,
            _ => unreachable!(),
        }
    }

    fn slots(&mut self, count: usize) -> Result<Reg> {
        let function = &mut self.functions[self.current];
        let start = function.slots;
        let count = Reg::try_from(count).map_err(|_| syntax("too many arguments or bindings"))?;
        function.slots = start
            .checked_add(count)
            .ok_or_else(|| syntax("procedure has too many registers"))?;
        Ok(start)
    }

    fn set_constant(&mut self, out: Reg, value: Value) {
        self.emit(Op::Constant(out, value));
    }

    fn globals(&mut self, forms: &[Datum]) -> Result<()> {
        for datum in forms {
            let Ok(form) = datum.list() else { continue };
            match form
                .split_first()
                .and_then(|(head, rest)| self.syntax_of(head).map(|name| (name, rest)))
            {
                Some(("define", rest)) => {
                    self.define_global(self.namespace, definition(rest)?.0)?;
                }
                Some(("define-values", [names, _])) => {
                    let (names, rest) = formals(names)?;
                    for name in names.iter().chain(rest) {
                        self.define_global(self.namespace, identifier(name)?)?;
                    }
                }
                Some(("begin", rest)) => self.globals(rest)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn binding(&self, name: &str) -> Option<(usize, Reg)> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }

    fn local(&mut self, name: &str) -> Result<Option<Reg>> {
        let Some((owner, slot)) = self.binding(name) else {
            return Ok(None);
        };
        if owner == self.current {
            return Ok(Some(slot));
        }
        // Scopes for intermediate procedures carry the parent function ID.
        // Propagate the capture from the binding's owner to the innermost frame.
        let mut source = slot;
        let active = self
            .scopes
            .iter()
            .filter_map(|scope| scope.get("\0").map(|entry| entry.0))
            .collect::<Vec<_>>();
        for function in active.into_iter().skip_while(|&function| function <= owner) {
            let definition = &mut self.functions[function];
            source = if let Some(&(local, _, _)) = definition
                .captures
                .iter()
                .find(|&&(_, parent, _)| parent == source)
            {
                local
            } else {
                let local = definition.slots;
                definition.slots = local
                    .checked_add(1)
                    .ok_or_else(|| syntax("too many captures"))?;
                definition.captures.push((local, source, false));
                local
            };
        }
        Ok(Some(source))
    }

    fn bind(&mut self, name: &str, slot: Reg) -> Result<()> {
        let scope = self.scopes.last_mut().unwrap();
        if scope
            .insert(name.to_owned(), (self.current, slot))
            .is_some()
        {
            return Err(syntax("duplicate binding"));
        }
        self.functions[self.current].locals.push(slot);
        Ok(())
    }

    fn sequence(&mut self, forms: &[Datum], out: Reg, tail: bool, global: bool) -> Result<()> {
        if let Some((last, prefix)) = forms.split_last() {
            for form in prefix {
                self.expr(form, out, false, global)?;
            }
            self.expr(last, out, tail, global)
        } else {
            self.set_constant(out, Value::Unspecified);
            Ok(())
        }
    }

    fn body(&mut self, forms: &[Datum], out: Reg, tail: bool) -> Result<()> {
        if forms.is_empty() {
            return Err(syntax("missing procedure or binding body"));
        }
        self.scopes.push(HashMap::new());
        for form in forms {
            let Ok([head, rest @ ..]) = form.list() else {
                break;
            };
            match self.syntax_of(head) {
                Some("define") => {
                    let slot = self.slots(1)?;
                    self.bind(definition(rest)?.0, slot)?;
                }
                Some("define-values") => {
                    let [names, _] = rest else {
                        return Err(syntax("define-values needs formals and initializer"));
                    };
                    let (names, rest) = formals(names)?;
                    for name in names.iter().chain(rest) {
                        let slot = self.slots(1)?;
                        self.bind(identifier(name)?, slot)?;
                    }
                }
                _ => break,
            }
        }
        self.sequence(forms, out, tail, false)?;
        self.scopes.pop();
        Ok(())
    }

    fn literal(&mut self, datum: &Datum) -> Value {
        match datum {
            Datum::Int(n) => Value::Integer(*n),
            Datum::Float(n) => Value::Float(*n),
            Datum::Bool(b) => Value::Boolean(*b),
            Datum::Char(c) => Value::Character(*c),
            Datum::Text(s) => self.vm.allocate(Object::Text(s.clone())),
            Datum::Name(name) => self.vm.symbol(spelling(name)),
            Datum::List(values, tail) => {
                let mut result = tail.as_ref().map_or(Value::Nil, |tail| self.literal(tail));
                for value in values.iter().rev() {
                    let value = self.literal(value);
                    result = self.vm.allocate(Object::Pair(value, result, false));
                }
                result
            }
            Datum::Vector(values) => {
                let values = values.iter().map(|value| self.literal(value)).collect();
                self.vm.allocate(Object::Vector(values, false))
            }
        }
    }

    fn variable(&mut self, name: &str, out: Reg) -> Result<()> {
        if let Some(slot) = self.local(name)? {
            self.emit(Op::Copy(out, slot));
        } else {
            match self
                .resolve(self.namespace, name)
                .map(|entry| entry.binding)
            {
                Some(Binding::Variable(slot)) => {
                    self.emit(Op::Global(out, slot));
                }
                Some(Binding::Primitive(primitive)) => {
                    self.set_constant(out, Value::Primitive(primitive))
                }
                Some(_) => return Err(syntax("expected a variable or procedure")),
                None => {
                    let namespace = origin(name).unwrap_or(self.namespace);
                    if namespace != TOP_LEVEL {
                        return Err(Error::new(format!(
                            "unbound library identifier: {}",
                            spelling(name)
                        )));
                    }
                    let slot = self.define_global(namespace, spelling(name))?;
                    self.emit(Op::Global(out, slot));
                }
            }
        }
        Ok(())
    }

    fn keyword(&self, name: &str) -> Option<&'static str> {
        match self.nonlocal(name) {
            Some(Binding::Syntax(syntax)) => Some(syntax),
            _ => None,
        }
    }

    fn syntax_of(&self, datum: &Datum) -> Option<&'static str> {
        datum.name().and_then(|name| self.keyword(name))
    }

    fn nonlocal(&self, name: &str) -> Option<Binding> {
        if self.binding(name).is_some() {
            return None;
        }
        self.resolve(self.namespace, name)
            .map(|entry| entry.binding)
    }

    fn resolve(&self, context: Namespace, name: &str) -> Option<Entry> {
        let libraries = &self.vm.libraries;
        let here = libraries.environment(context);
        if let Some(&exact) = here.get(name) {
            return Some(exact);
        }
        let namespace = origin(name).unwrap_or(context);
        let source = spelling(name);
        if source != name
            && let Some(&entry) = libraries
                .environment(namespace)
                .get(name)
                .or_else(|| libraries.environment(namespace).get(source))
        {
            return Some(entry);
        }
        if namespace == TOP_LEVEL {
            implicit(source).map(Entry::owned)
        } else {
            None
        }
    }

    fn define_global(&mut self, namespace: Namespace, name: &str) -> Result<Index> {
        if let Some(entry) = self.vm.libraries.environment(namespace).get(name) {
            if entry.imported {
                return Err(Error::new(format!(
                    "cannot redefine imported binding: {name}"
                )));
            }
            if let Binding::Variable(slot) = entry.binding {
                return Ok(slot);
            }
        }
        let initial = if namespace == TOP_LEVEL {
            Primitive::find(name).map(Value::Primitive)
        } else {
            None
        };
        let slot = self.vm.allocate_global(initial);
        self.vm
            .libraries
            .environment_mut(namespace)
            .insert(name.to_owned(), Entry::owned(Binding::Variable(slot)));
        Ok(slot)
    }

    fn define_macro(&mut self, name: &str, transformer: &Datum) -> Result<()> {
        if self
            .vm
            .libraries
            .environment(self.namespace)
            .get(name)
            .is_some_and(|entry| entry.imported)
        {
            return Err(Error::new(format!(
                "cannot redefine imported binding: {name}"
            )));
        }
        let [head, ..] = transformer.list()? else {
            return Err(syntax("empty syntax transformer"));
        };
        if self.syntax_of(head) != Some("syntax-rules") {
            return Err(syntax("expected syntax-rules transformer"));
        }
        let transformer = Transformer::parse(transformer)?;
        let index = self.vm.libraries.macros.len();
        self.vm.libraries.macros.push((self.namespace, transformer));
        let previous = self
            .vm
            .libraries
            .environment_mut(self.namespace)
            .insert(name.to_owned(), Entry::owned(Binding::Macro(index)));
        self.macro_changes.push((name.to_owned(), previous));
        Ok(())
    }

    fn same_literal(&self, namespace: Namespace, literal: &str, input: &str) -> bool {
        if self.binding(input).is_some() {
            return false;
        }
        match (
            self.resolve(namespace, literal),
            self.resolve(self.namespace, input),
        ) {
            (Some(definition), Some(use_site)) => definition.binding == use_site.binding,
            (None, None) => spelling(literal) == spelling(input),
            _ => false,
        }
    }

    fn lambda(&mut self, params: &Datum, body: &[Datum], out: Reg) -> Result<()> {
        let parent = self.current;
        let function = self.reserve_function();
        self.current = function;
        self.scopes
            .push(HashMap::from([("\0".into(), (function, 0))]));
        let (params, rest) = formals(params)?;
        for param in params.iter().chain(rest) {
            let slot = self.slots(1)?;
            self.bind(identifier(param)?, slot)?;
        }
        self.functions[function].arity = params.len() as Reg;
        self.functions[function].rest = rest.is_some();
        let result = self.slots(1)?;
        self.body(body, result, true)?;
        self.emit(Op::Return(result));
        self.scopes.pop();
        self.current = parent;
        self.emit(Op::Closure(
            out,
            (self.vm.functions.len() + function) as Index,
        ));
        Ok(())
    }

    fn expr(&mut self, datum: &Datum, out: Reg, tail: bool, global: bool) -> Result<()> {
        let form = match datum {
            Datum::List(forms, None) if !forms.is_empty() => forms,
            Datum::List(..) => return Err(syntax("expected a nonempty proper expression")),
            Datum::Name(name) => return self.variable(name, out),
            datum => {
                let value = self.literal(datum);
                self.set_constant(out, value);
                return Ok(());
            }
        };
        let operator = &form[0];
        let args = &form[1..];
        let binding = operator.name().and_then(|name| self.nonlocal(name));
        if let Some(Binding::Macro(index)) = binding {
            if self.expansion_depth >= 96 {
                return Err(syntax("recursive macro expansion limit exceeded"));
            }
            self.vm.syntax_mark += 1;
            let (namespace, transformer) = &self.vm.libraries.macros[index];
            let expansion = transformer.expand(
                args,
                Mark {
                    namespace: *namespace,
                    serial: self.vm.syntax_mark,
                },
                |literal, input| self.same_literal(*namespace, literal, input),
            )?;
            self.expansion_depth += 1;
            let result = self.expr(&expansion, out, tail, global);
            self.expansion_depth -= 1;
            return result;
        }
        let keyword = match binding {
            Some(Binding::Syntax(keyword)) => Some(keyword),
            _ => None,
        };
        match keyword {
            Some("quote") => {
                let [value] = args else {
                    return Err(syntax("quote expects one datum"));
                };
                let value = self.literal(value);
                self.set_constant(out, value);
            }
            Some("quasiquote") => {
                let [value] = args else {
                    return Err(syntax("quasiquote expects one datum"));
                };
                self.quasiquote(value, out, 1)?;
            }
            Some("unquote" | "unquote-splicing") => {
                return Err(syntax("unquote outside quasiquote"));
            }
            Some("if") => {
                let [test, yes, rest @ ..] = args else {
                    return Err(syntax("if expects a test and consequent"));
                };
                if rest.len() > 1 {
                    return Err(syntax("if accepts at most one alternate"));
                }
                self.expr(test, out, false, false)?;
                let no = self.emit(Op::JumpFalse(out, 0));
                self.expr(yes, out, tail, false)?;
                let end = self.emit(Op::Jump(0));
                self.patch(no);
                self.sequence(rest, out, tail, false)?;
                self.patch(end);
            }
            Some("begin") => self.sequence(args, out, tail, global)?,
            Some("lambda") => {
                let [params, body @ ..] = args else {
                    return Err(syntax("missing lambda formals"));
                };
                self.lambda(params, body, out)?;
            }
            Some("let" | "let*" | "letrec" | "letrec*") => {
                self.let_form(keyword.unwrap(), args, out, tail)?;
            }
            Some("let-values" | "let*-values") => {
                self.let_values(args, out, tail, keyword == Some("let*-values"))?;
            }
            Some("parameterize") => self.parameterize(args, out, tail)?,
            Some("and" | "or") => {
                let mut exits = Vec::new();
                if let Some((last, prefix)) = args.split_last() {
                    for operand in prefix {
                        self.expr(operand, out, false, false)?;
                        exits.push(self.emit(if keyword == Some("and") {
                            Op::JumpFalse(out, 0)
                        } else {
                            Op::JumpTrue(out, 0)
                        }));
                    }
                    self.expr(last, out, tail, false)?;
                } else {
                    self.set_constant(out, Value::Boolean(keyword == Some("and")));
                }
                for exit in exits {
                    self.patch(exit);
                }
            }
            Some("when" | "unless") => {
                let [test, body @ ..] = args else {
                    return Err(syntax("missing conditional test"));
                };
                self.expr(test, out, false, false)?;
                let skip = self.emit(if keyword == Some("when") {
                    Op::JumpFalse(out, 0)
                } else {
                    Op::JumpTrue(out, 0)
                });
                self.sequence(body, out, tail, false)?;
                self.patch(skip);
                self.set_constant(out, Value::Unspecified);
            }
            Some("cond") => self.conditional(args, out, tail)?,
            Some("case") => self.case(args, out, tail)?,
            Some("define-syntax") if global => {
                let [name, transformer] = args else {
                    return Err(syntax("define-syntax needs an identifier and transformer"));
                };
                self.define_macro(identifier(name)?, transformer)?;
                self.set_constant(out, Value::Unspecified);
            }
            Some("define-values") => {
                let [params, initializer] = args else {
                    return Err(syntax("define-values needs formals and initializer"));
                };
                let (names, rest) = formals(params)?;
                let slots = self.slots(names.len() + usize::from(rest.is_some()))?;
                self.expr(initializer, out, false, false)?;
                self.emit(Op::Unpack(out, slots, names.len() as Reg, rest.is_some()));
                for (i, name) in names.iter().chain(rest).enumerate() {
                    let name = identifier(name)?;
                    let input = slots + i as Reg;
                    if global {
                        let global = self.define_global(self.namespace, name)?;
                        self.emit(Op::SetGlobal(global, input));
                    } else {
                        let slot = self.local(name)?.ok_or_else(|| {
                            syntax("define-values must be at the start of the body")
                        })?;
                        self.emit(Op::Assign(slot, input));
                    }
                }
                self.set_constant(out, Value::Unspecified);
            }
            Some("define") => {
                let (name, body, params) = definition(args)?;
                let binding = if global { None } else { self.local(name)? };
                if !global && binding.is_none() {
                    return Err(syntax("definitions must occur at the start of the body"));
                }
                if let Some(params) = params {
                    self.lambda(&params, body, out)?;
                } else {
                    self.expr(&body[0], out, false, false)?;
                }
                if let Some(slot) = binding {
                    self.emit(Op::Assign(slot, out));
                } else {
                    let slot = self.define_global(self.namespace, name)?;
                    self.emit(Op::SetGlobal(slot, out));
                }
                self.set_constant(out, Value::Unspecified);
            }
            Some("set!") => {
                let [name, value] = args else {
                    return Err(syntax("set! expects an identifier and value"));
                };
                let name = identifier(name)?;
                self.expr(value, out, false, false)?;
                if let Some(slot) = self.local(name)? {
                    self.emit(Op::Assign(slot, out));
                } else {
                    let Some(Entry {
                        binding: Binding::Variable(slot),
                        imported: false,
                    }) = self.resolve(self.namespace, name)
                    else {
                        return Err(syntax("assignment to unbound or imported variable"));
                    };
                    self.emit(Op::SetGlobal(slot, out));
                }
                self.set_constant(out, Value::Unspecified);
            }
            _ => self.application(operator, args, out, tail, binding)?,
        }
        Ok(())
    }

    fn parameterize(&mut self, args: &[Datum], out: Reg, tail: bool) -> Result<()> {
        let [bindings, body @ ..] = args else {
            return Err(syntax("parameterize expects bindings and a body"));
        };
        let bindings = bindings.list()?;
        if bindings.is_empty() {
            return self.body(body, out, tail);
        }
        let count = bindings.len() * 2;
        let first = self.slots(count)?;
        for (index, binding) in bindings.iter().enumerate() {
            let [parameter, value] = binding.list()? else {
                return Err(syntax("parameterize expects parameter and value pairs"));
            };
            let slot = first + (index * 2) as Reg;
            self.expr(parameter, slot, false, false)?;
            self.expr(value, slot + 1, false, false)?;
        }
        let converter = self.slots(1)?;
        for index in 0..bindings.len() {
            let slot = first + (index * 2) as Reg;
            self.emit(Op::Dynamic(Instruction::Converter(converter, slot)));
            let identity = self.emit(Op::JumpFalse(converter, 0));
            self.emit(Op::Call(slot + 1, converter, slot + 1, 1));
            self.patch(identity);
        }
        let args = self.slots(2)?;
        self.lambda(&Datum::List(Vec::new(), None), body, args)?;
        self.emit(Op::Dynamic(Instruction::PackParameters(
            args + 1,
            first,
            count as Reg,
        )));
        let procedure = self.slots(1)?;
        self.set_constant(procedure, Value::Primitive(Primitive::ParameterBody));
        self.emit(if tail {
            Op::Tail(procedure, args, 2)
        } else {
            Op::Call(out, procedure, args, 2)
        });
        Ok(())
    }

    fn let_values(&mut self, args: &[Datum], out: Reg, tail: bool, sequential: bool) -> Result<()> {
        let [bindings, body @ ..] = args else {
            return Err(syntax("missing let-values bindings"));
        };
        let depth = self.scopes.len();
        self.scopes.push(HashMap::new());
        let mut parallel = Vec::new();
        for binding in bindings.list()? {
            let [params, initializer] = binding.list()? else {
                return Err(syntax("malformed let-values binding"));
            };
            let (names, rest) = formals(params)?;
            let slots = self.slots(names.len() + usize::from(rest.is_some()))?;
            self.expr(initializer, out, false, false)?;
            self.emit(Op::Unpack(out, slots, names.len() as Reg, rest.is_some()));
            if sequential {
                self.scopes.push(HashMap::new());
            }
            for (i, name) in names.iter().chain(rest).enumerate() {
                let name = identifier(name)?;
                let slot = slots + i as Reg;
                if sequential {
                    self.bind(name, slot)?;
                } else {
                    parallel.push((name, slot));
                }
            }
        }
        for (name, slot) in parallel {
            self.bind(name, slot)?;
        }
        self.body(body, out, tail)?;
        self.scopes.truncate(depth);
        Ok(())
    }

    fn quasiquote(&mut self, datum: &Datum, out: Reg, depth: usize) -> Result<()> {
        match datum {
            Datum::List(items, tail) => {
                let nesting = match items.as_slice() {
                    [name, inner] if tail.is_none() => match (self.syntax_of(name), depth) {
                        (Some("unquote"), 1) => return self.expr(inner, out, false, false),
                        (Some("unquote-splicing"), 1) => {
                            return Err(syntax(
                                "unquote-splicing requires a list or vector element",
                            ));
                        }
                        (Some("quasiquote"), _) => 1,
                        (Some("unquote" | "unquote-splicing"), _) => -1,
                        _ => 0,
                    },
                    _ => 0,
                };
                let depth = depth.checked_add_signed(nesting).unwrap();
                self.quasiquote_list(items, tail.as_deref(), out, depth)?;
            }
            Datum::Vector(items) => {
                self.quasiquote_list(items, None, out, depth)?;
                self.emit(Op::Unary(
                    out,
                    Primitive::ListToVector,
                    Operand::Register(out),
                ));
            }
            datum => {
                let value = self.literal(datum);
                self.set_constant(out, value);
            }
        }
        Ok(())
    }

    fn quasiquote_list(
        &mut self,
        items: &[Datum],
        tail: Option<&Datum>,
        out: Reg,
        depth: usize,
    ) -> Result<()> {
        let mut elements = Vec::with_capacity(items.len());
        for item in items {
            let slot = self.slots(1)?;
            let splice = if depth == 1
                && let Ok([name, value]) = item.list()
                && self.syntax_of(name) == Some("unquote-splicing")
            {
                self.expr(value, slot, false, false)?;
                true
            } else {
                self.quasiquote(item, slot, depth)?;
                false
            };
            elements.push((slot, splice));
        }
        if let Some(tail) = tail {
            self.quasiquote(tail, out, depth)?;
        } else {
            self.set_constant(out, Value::Nil);
        }
        for (slot, splice) in elements.into_iter().rev() {
            let op = if splice {
                Primitive::Append
            } else {
                Primitive::Cons
            };
            self.emit(Op::Binary(
                out,
                op,
                Operand::Register(slot),
                Operand::Register(out),
            ));
        }
        Ok(())
    }

    fn case(&mut self, forms: &[Datum], out: Reg, tail: bool) -> Result<()> {
        let [key, clauses @ ..] = forms else {
            return Err(syntax("case expects a key"));
        };
        let key_slot = self.slots(1)?;
        self.expr(key, key_slot, false, false)?;
        let mut exits = Vec::new();
        let mut otherwise = false;
        for (i, clause) in clauses.iter().enumerate() {
            let [choices, body @ ..] = clause.list()? else {
                return Err(syntax("empty case clause"));
            };
            if body.is_empty() {
                return Err(syntax("case clause needs a body"));
            }
            let next = if choices.name().and_then(|name| self.keyword(name)) == Some("else") {
                if i + 1 != clauses.len() {
                    return Err(syntax("case else clause must come last"));
                }
                otherwise = true;
                None
            } else {
                let mut matches = Vec::new();
                for datum in choices.list()? {
                    let value = self.literal(datum);
                    self.set_constant(out, value);
                    self.emit(Op::Binary(
                        out,
                        Primitive::Eqv,
                        Operand::Register(key_slot),
                        Operand::Register(out),
                    ));
                    matches.push(self.emit(Op::JumpTrue(out, 0)));
                }
                let next = self.emit(Op::Jump(0));
                for branch in matches {
                    self.patch(branch);
                }
                Some(next)
            };
            if let [arrow, receiver] = body
                && arrow.name().and_then(|name| self.keyword(name)) == Some("=>")
            {
                let procedure = self.slots(1)?;
                self.expr(receiver, procedure, false, false)?;
                self.emit(if tail {
                    Op::Tail(procedure, key_slot, 1)
                } else {
                    Op::Call(out, procedure, key_slot, 1)
                });
            } else {
                self.sequence(body, out, tail, false)?;
            }
            exits.push(self.emit(Op::Jump(0)));
            if let Some(next) = next {
                self.patch(next);
            }
        }
        if !otherwise {
            self.set_constant(out, Value::Unspecified);
        }
        for exit in exits {
            self.patch(exit);
        }
        Ok(())
    }

    fn conditional(&mut self, clauses: &[Datum], out: Reg, tail: bool) -> Result<()> {
        let mut exits = Vec::new();
        let mut otherwise = false;
        for (i, clause) in clauses.iter().enumerate() {
            let [test, body @ ..] = clause.list()? else {
                return Err(syntax("empty cond clause"));
            };
            if test.name().and_then(|name| self.keyword(name)) == Some("else") {
                if i + 1 != clauses.len() || body.is_empty() {
                    return Err(syntax("cond else clause must have a body and come last"));
                }
                self.sequence(body, out, tail, false)?;
                otherwise = true;
                break;
            }
            self.expr(test, out, false, false)?;
            let next = self.emit(Op::JumpFalse(out, 0));
            if let [arrow, receiver] = body
                && arrow.name().and_then(|name| self.keyword(name)) == Some("=>")
            {
                let function = self.slots(1)?;
                self.expr(receiver, function, false, false)?;
                self.emit(if tail {
                    Op::Tail(function, out, 1)
                } else {
                    Op::Call(out, function, out, 1)
                });
            } else if !body.is_empty() {
                self.sequence(body, out, tail, false)?;
            }
            exits.push(self.emit(Op::Jump(0)));
            self.patch(next);
        }
        if !otherwise {
            self.set_constant(out, Value::Unspecified);
        }
        for exit in exits {
            self.patch(exit);
        }
        Ok(())
    }

    fn let_form(&mut self, kind: &str, args: &[Datum], out: Reg, tail: bool) -> Result<()> {
        let (name, bindings, body) = match args {
            [Datum::Name(name), bindings, body @ ..] if kind == "let" => {
                (Some(name.as_str()), bindings, body)
            }
            [bindings, body @ ..] => (None, bindings, body),
            _ => return Err(syntax("missing binding list")),
        };
        let bindings = bindings.list()?;
        if let Some(name) = name {
            let mut params = Vec::new();
            let inputs = self.slots(bindings.len())?;
            for (i, binding) in bindings.iter().enumerate() {
                let [param, initializer] = binding.list()? else {
                    return Err(syntax("malformed binding"));
                };
                params.push(param.clone());
                self.expr(initializer, inputs + i as Reg, false, false)?;
            }
            self.scopes.push(HashMap::new());
            let loop_slot = self.slots(1)?;
            self.bind(name, loop_slot)?;
            let lambda = self.slots(1)?;
            self.lambda(&Datum::List(params, None), body, lambda)?;
            self.emit(Op::Assign(loop_slot, lambda));
            self.emit(if tail {
                Op::Tail(lambda, inputs, bindings.len() as Reg)
            } else {
                Op::Call(out, lambda, inputs, bindings.len() as Reg)
            });
            self.scopes.pop();
            return Ok(());
        }
        let scope_count = self.scopes.len();
        self.scopes.push(HashMap::new());
        let recursive = matches!(kind, "letrec" | "letrec*");
        let mut definitions = Vec::new();
        for binding in bindings {
            let [name, initializer] = binding.list()? else {
                return Err(syntax("malformed binding"));
            };
            let slot = self.slots(1)?;
            definitions.push((identifier(name)?, initializer, slot));
            if recursive {
                self.bind(identifier(name)?, slot)?;
            }
        }
        for &(name, initializer, slot) in &definitions {
            if recursive {
                let temp = self.slots(1)?;
                self.expr(initializer, temp, false, false)?;
                self.emit(Op::Assign(slot, temp));
            } else {
                self.expr(initializer, slot, false, false)?;
            }
            if kind == "let*" {
                self.scopes.push(HashMap::new());
                self.bind(name, slot)?;
            }
        }
        if kind == "let" {
            for &(name, _, slot) in &definitions {
                self.bind(name, slot)?;
            }
        }
        self.body(body, out, tail)?;
        self.scopes.truncate(scope_count);
        Ok(())
    }

    fn application(
        &mut self,
        operator: &Datum,
        args: &[Datum],
        out: Reg,
        tail: bool,
        binding: Option<Binding>,
    ) -> Result<()> {
        if let Some(Binding::Primitive(p)) = binding
            && !matches!(
                p,
                Primitive::Apply
                    | Primitive::CallCc
                    | Primitive::CallWithValues
                    | Primitive::Values
            )
            && Builtin::find(p).is_none()
        {
            let op = match args {
                [a] => Op::Unary(out, p, self.operand(a, true)?),
                [a, b] => {
                    let left = self.operand(a, self.trivial(b))?;
                    let right = self.operand(b, true)?;
                    if matches!(
                        p,
                        Primitive::Add
                            | Primitive::Sub
                            | Primitive::Mul
                            | Primitive::NumEq
                            | Primitive::Lt
                            | Primitive::Le
                            | Primitive::Gt
                            | Primitive::Ge
                            | Primitive::Mod
                            | Primitive::Rem
                            | Primitive::FloorRem
                            | Primitive::TruncRem
                    ) {
                        Op::Numeric(out, p, left, right)
                    } else {
                        Op::Binary(out, p, left, right)
                    }
                }
                [vector, index, value] if p == Primitive::VectorSet => {
                    let vector =
                        self.operand(vector, self.trivial(index) && self.trivial(value))?;
                    let index = self.operand(index, self.trivial(value))?;
                    let value = self.operand(value, true)?;
                    Op::VectorSet(out, vector, index, value)
                }
                _ => {
                    let inputs = self.arguments(args)?;
                    Op::Prim(out, p, inputs, args.len() as Reg)
                }
            };
            self.emit(op);
            return Ok(());
        }
        let function = self.slots(1)?;
        self.expr(operator, function, false, false)?;
        let inputs = self.arguments(args)?;
        let count = args.len() as Reg;
        self.emit(if tail {
            Op::Tail(function, inputs, count)
        } else {
            Op::Call(out, function, inputs, count)
        });
        Ok(())
    }

    fn trivial(&self, datum: &Datum) -> bool {
        matches!(
            datum,
            Datum::Int(_) | Datum::Bool(_) | Datum::Char(_) | Datum::Float(_)
        ) || datum
            .name()
            .is_some_and(|name| self.binding(name).is_some())
    }

    fn operand(&mut self, datum: &Datum, late: bool) -> Result<Operand> {
        if let Datum::Int(value) = datum
            && let Ok(value) = i32::try_from(*value)
        {
            return Ok(Operand::Integer(value));
        }
        if late
            && let Some(name) = datum.name()
            && let Some(slot) = self.local(name)?
        {
            return Ok(Operand::Binding(slot));
        }
        let slot = self.slots(1)?;
        self.expr(datum, slot, false, false)?;
        Ok(Operand::Register(slot))
    }

    fn arguments(&mut self, args: &[Datum]) -> Result<Reg> {
        let inputs = self.slots(args.len())?;
        for (i, arg) in args.iter().enumerate() {
            self.expr(arg, inputs + i as Reg, false, false)?;
        }
        Ok(inputs)
    }
}
