mod records;

use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    sync::{Arc, OnceLock},
};

use crate::{
    Error, ErrorKind, Result,
    libraries::{Binding, Entry, Namespace, TOP_LEVEL, implicit},
    macros::{Mark, Transformer, identifier_key, spelling},
    primitives::Primitive,
    reader::{self, Datum, Label},
    vm::{
        Engine, Function, Index, Op, Operand, Reg, Value,
        datums::LiteralCache,
        dynamic::{Builtin, Instruction},
    },
};

// Identifiers introduced by built-in syntax bypass user import sets and rebindings.
const CORE: Namespace = Namespace::MAX;

// The two continuations implement R7RS §4.2.7. Exiting through guard-k
// restores the guard's dynamic context before testing any clause. On a miss,
// handler-k restores the original raise site before the condition is raised again.
const GUARD: &str = r#"
(syntax-rules ()
  ((_ (var clause ...) body body* ...)
   ((call/cc
      (lambda (guard-k)
        (with-exception-handler
          (lambda (condition)
            ((call/cc
               (lambda (handler-k)
                 (guard-k
                   (lambda ()
                     (let ((var condition))
                       (guard-clauses
                         (handler-k (lambda () (raise-continuable condition)))
                         clause ...))))))))
          (lambda ()
            (call-with-values
              (lambda () body body* ...)
              (lambda results
                (guard-k (lambda () (apply values results))))))))))))
"#;

pub(crate) fn compile(vm: &mut Engine, source: &[Datum], namespace: Namespace) -> Result<Index> {
    let macro_count = vm.libraries.macros.len();
    let mut compiler = Compiler {
        vm,
        namespace,
        scopes: Vec::new(),
        scope: None,
        local_macros: Vec::new(),
        expansion_scopes: HashMap::new(),
        frames: vec![0],
        functions: Vec::new(),
        current: 0,
        macro_changes: Vec::new(),
        expansion_depth: 0,
        literals: LiteralCache::default(),
        active_labels: Vec::new(),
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
            return Err(error.with_default_kind(ErrorKind::Syntax));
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
    scopes: Vec<Scope>,
    scope: Option<usize>,
    local_macros: Vec<Option<LocalMacro>>,
    expansion_scopes: HashMap<u64, usize>,
    frames: Vec<usize>,
    functions: Vec<Function>,
    current: usize,
    macro_changes: Vec<(String, Option<Entry>)>,
    expansion_depth: usize,
    literals: LiteralCache,
    active_labels: Vec<(usize, usize)>,
}

struct Scope {
    parent: Option<usize>,
    bindings: HashMap<String, Lexical>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lexical {
    Variable(usize, Reg),
    Macro(usize),
}

struct LocalMacro {
    scope: Option<usize>,
    transformer: Transformer,
}

#[derive(Clone, Copy)]
enum Resolved {
    Lexical(Lexical),
    Global(Entry),
}

impl Resolved {
    fn global(self) -> Option<Binding> {
        match self {
            Self::Global(entry) => Some(entry.binding),
            Self::Lexical(_) => None,
        }
    }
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
            name: None,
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
            if let Datum::Label(label) = datum {
                self.expand_labeled_syntax(label, |compiler, source| {
                    compiler.globals(std::slice::from_ref(source))
                })?;
                continue;
            }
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
                Some(("define-record-type", args)) => self.declare_record(args, true)?,
                Some(("begin", rest)) => self.globals(rest)?,
                Some((form @ ("include" | "include-ci" | "cond-expand"), args)) => {
                    let forms = self.source_forms(form, args, 0)?;
                    self.expansion_depth += 1;
                    let result = self.globals(&forms);
                    self.expansion_depth -= 1;
                    result?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn push_scope(&mut self) {
        let parent = self.scope;
        self.scope = Some(self.scopes.len());
        self.scopes.push(Scope {
            parent,
            bindings: HashMap::new(),
        });
    }

    fn pop_scope(&mut self) {
        self.scope = self.scopes[self.scope.unwrap()].parent;
    }

    fn local(&mut self, name: &str) -> Result<Option<Reg>> {
        let Some(Resolved::Lexical(Lexical::Variable(owner, slot))) =
            self.resolve(self.namespace, self.scope, name).0
        else {
            return Ok(None);
        };
        self.capture(owner, slot).map(Some)
    }

    fn capture(&mut self, owner: usize, slot: Reg) -> Result<Reg> {
        if owner == self.current {
            return Ok(slot);
        }
        // Propagate the capture from the binding's owner to the innermost frame.
        let mut source = slot;
        for function in self.frames.iter().copied().filter(|&id| id > owner) {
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
        Ok(source)
    }

    fn bind_lexical(&mut self, name: &str, binding: Lexical) -> Result<()> {
        if self.scopes[self.scope.unwrap()]
            .bindings
            .insert(name.to_owned(), binding)
            .is_some()
        {
            return Err(syntax("duplicate binding"));
        }
        Ok(())
    }

    fn bind(&mut self, name: &str, slot: Reg) -> Result<()> {
        self.bind_lexical(name, Lexical::Variable(self.current, slot))?;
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
        self.push_scope();
        let mut source = forms.iter();
        let mut pending = VecDeque::new();
        let mut definitions = Vec::new();
        let first = loop {
            let Some((form, depth)) = pending
                .pop_front()
                .or_else(|| source.next().map(|form| (Cow::Borrowed(form), 0)))
            else {
                return Err(syntax("missing expression after internal definitions"));
            };
            let Ok([head, args @ ..]) = form.list() else {
                break (form, depth);
            };
            let binding = self.operator_binding(head);
            if let Some(expansion) = self.expand(binding, args, depth)? {
                pending.push_front((Cow::Owned(expansion), depth + 1));
                continue;
            }
            let keyword = match binding.and_then(Resolved::global) {
                Some(Binding::Syntax(keyword)) => Some(keyword),
                _ => None,
            };
            match keyword {
                Some("begin") if !args.is_empty() => {
                    for form in args.iter().rev() {
                        pending.push_front((Cow::Owned(form.clone()), depth));
                    }
                }
                Some("define-syntax") => {
                    let [name, transformer] = args else {
                        return Err(syntax("define-syntax needs an identifier and transformer"));
                    };
                    let local = self.reserve_macro(identifier(name)?)?;
                    self.set_local_macro(local, transformer, self.scope)?;
                }
                Some("define") => {
                    let slot = self.slots(1)?;
                    self.bind(definition(args)?.0, slot)?;
                    definitions.push(("define", form));
                }
                Some("define-values") => {
                    let [names, _] = args else {
                        return Err(syntax("define-values needs formals and initializer"));
                    };
                    let (names, rest) = formals(names)?;
                    for name in names.iter().chain(rest) {
                        let slot = self.slots(1)?;
                        self.bind(identifier(name)?, slot)?;
                    }
                    definitions.push(("define-values", form));
                }
                Some("define-record-type") => {
                    self.declare_record(args, false)?;
                    definitions.push(("define-record-type", form));
                }
                _ => break (form, depth),
            }
        };
        for (kind, form) in definitions {
            self.compile_definition(kind, &form.list()?[1..], out, false)?;
        }
        let mut expressions = std::iter::once(first)
            .chain(pending)
            .chain(source.map(|form| (Cow::Borrowed(form), 0)))
            .peekable();
        while let Some((form, depth)) = expressions.next() {
            // Prefix expansion can expose several expressions through a begin.
            let previous = self.expansion_depth;
            self.expansion_depth += depth;
            self.expr(&form, out, tail && expressions.peek().is_none(), false)?;
            self.expansion_depth = previous;
        }
        self.pop_scope();
        Ok(())
    }

    fn literal(&mut self, datum: &Datum) -> Result<Value> {
        self.literals.build(self.vm, datum, false)
    }

    fn expand_labeled_syntax<T>(
        &mut self,
        label: &Label,
        expand: impl FnOnce(&mut Self, &Datum) -> Result<T>,
    ) -> Result<T> {
        let table = label
            .table
            .as_ref()
            .ok_or_else(|| syntax("missing datum label table"))?;
        let (slot, target) = table.target(label.slot);
        let identity = (Arc::as_ptr(table) as usize, slot);
        if self.active_labels.contains(&identity) {
            return Err(syntax("circular datum label outside a literal"));
        }
        if self.active_labels.len() >= 192 {
            return Err(syntax("datum nesting limit exceeded"));
        }
        let mut target = target.clone();
        reader::attach_label_table(&mut target, table);
        self.active_labels.push(identity);
        let result = expand(self, &target);
        self.active_labels.pop();
        result
    }

    fn variable(&mut self, name: &str, out: Reg) -> Result<()> {
        let (binding, namespace) = self.resolve(self.namespace, self.scope, name);
        match binding {
            Some(Resolved::Lexical(Lexical::Variable(owner, slot))) => {
                let slot = self.capture(owner, slot)?;
                self.emit(Op::Copy(out, slot));
            }
            Some(Resolved::Global(Entry {
                binding: Binding::Variable(slot),
                ..
            })) => {
                self.emit(Op::Global(out, slot));
            }
            Some(Resolved::Global(Entry {
                binding: Binding::Primitive(primitive),
                ..
            })) => {
                let value = self.vm.primitive_value(primitive);
                self.set_constant(out, value);
            }
            Some(_) => return Err(syntax("expected a variable or procedure")),
            None => {
                if namespace != TOP_LEVEL {
                    return Err(Error::new(format!(
                        "unbound library identifier: {}",
                        spelling(name)
                    )));
                }
                let slot = self.define_global(namespace, &identifier_key(spelling(name)))?;
                self.emit(Op::Global(out, slot));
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
        self.resolve(self.namespace, self.scope, name)
            .0
            .and_then(Resolved::global)
    }

    fn resolve(
        &self,
        mut namespace: Namespace,
        mut scope: Option<usize>,
        mut name: &str,
    ) -> (Option<Resolved>, Namespace) {
        loop {
            while let Some(index) = scope {
                let lexical = &self.scopes[index];
                if let Some(&binding) = lexical.bindings.get(name) {
                    return (Some(Resolved::Lexical(binding)), namespace);
                }
                scope = lexical.parent;
            }
            if namespace != CORE
                && let Some(&entry) = self.vm.libraries.environment(namespace).get(name)
            {
                return (Some(Resolved::Global(entry)), namespace);
            }
            let Some((mark, original)) = Mark::split(name) else {
                let entry = match (namespace, name) {
                    (CORE, "guard-clauses") => Some(Binding::Syntax("guard-clauses")),
                    (CORE | TOP_LEVEL, _) => implicit(name),
                    _ => None,
                }
                .map(Entry::owned);
                return (entry.map(Resolved::Global), namespace);
            };
            scope = self.expansion_scopes.get(&mark.serial).copied();
            namespace = mark.namespace;
            name = original;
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
            Primitive::find(name).map(|primitive| self.vm.primitive_value(primitive))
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
        let transformer = self.parse_transformer(transformer)?;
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

    fn parse_transformer(&self, spec: &Datum) -> Result<Transformer> {
        let [head, ..] = spec.list()? else {
            return Err(syntax("empty syntax transformer"));
        };
        if self.syntax_of(head) != Some("syntax-rules") {
            return Err(syntax("expected syntax-rules transformer"));
        }
        Transformer::parse(spec)
    }

    fn reserve_macro(&mut self, name: &str) -> Result<usize> {
        let index = self.local_macros.len();
        self.bind_lexical(name, Lexical::Macro(index))?;
        self.local_macros.push(None);
        Ok(index)
    }

    fn set_local_macro(&mut self, index: usize, spec: &Datum, scope: Option<usize>) -> Result<()> {
        self.local_macros[index] = Some(LocalMacro {
            scope,
            transformer: self.parse_transformer(spec)?,
        });
        Ok(())
    }

    fn let_syntax(&mut self, args: &[Datum], out: Reg, tail: bool, recursive: bool) -> Result<()> {
        let [bindings, body @ ..] = args else {
            return Err(syntax("missing syntax bindings"));
        };
        let bindings = bindings.list()?;
        let mut forms = Vec::with_capacity(bindings.len());
        if recursive {
            self.push_scope();
        }
        let definition_scope = self.scope;
        for binding in bindings {
            let [name, spec] = binding.list()? else {
                return Err(syntax("expected an identifier and transformer"));
            };
            let name = identifier(name)?;
            let index = if recursive {
                self.reserve_macro(name)?
            } else {
                self.local_macros.push(None);
                self.local_macros.len() - 1
            };
            forms.push((name, index, spec));
        }
        for &(_, index, spec) in &forms {
            self.set_local_macro(index, spec, definition_scope)?;
        }
        if !recursive {
            self.push_scope();
            for (name, index, _) in forms {
                self.bind_lexical(name, Lexical::Macro(index))?;
            }
        }
        self.body(body, out, tail)?;
        self.pop_scope();
        Ok(())
    }

    fn same_literal(
        &self,
        namespace: Namespace,
        scope: Option<usize>,
        literal: &str,
        input: &str,
    ) -> bool {
        match (
            self.resolve(namespace, scope, literal).0,
            self.resolve(self.namespace, self.scope, input).0,
        ) {
            (Some(Resolved::Lexical(definition)), Some(Resolved::Lexical(use_site))) => {
                definition == use_site
            }
            (Some(Resolved::Global(definition)), Some(Resolved::Global(use_site))) => {
                definition.binding == use_site.binding
            }
            (None, None) => spelling(literal) == spelling(input),
            _ => false,
        }
    }

    fn lambda(
        &mut self,
        params: &Datum,
        body: &[Datum],
        out: Reg,
        name: Option<&str>,
    ) -> Result<()> {
        let parent = self.current;
        let function = self.reserve_function();
        self.current = function;
        self.frames.push(function);
        self.push_scope();
        let (params, rest) = formals(params)?;
        for param in params.iter().chain(rest) {
            let slot = self.slots(1)?;
            self.bind(identifier(param)?, slot)?;
        }
        self.functions[function].name = name.map(|name| spelling(name).into());
        self.functions[function].arity = params.len() as Reg;
        self.functions[function].rest = rest.is_some();
        let result = self.slots(1)?;
        self.body(body, result, true)?;
        self.emit(Op::Return(result));
        self.pop_scope();
        self.frames.pop();
        self.current = parent;
        self.emit(Op::Closure(
            out,
            (self.vm.functions.len() + function) as Index,
        ));
        Ok(())
    }

    fn operator_binding(&self, head: &Datum) -> Option<Resolved> {
        head.name()
            .and_then(|name| self.resolve(self.namespace, self.scope, name).0)
    }

    fn expand(
        &mut self,
        binding: Option<Resolved>,
        args: &[Datum],
        depth: usize,
    ) -> Result<Option<Datum>> {
        if let Some(Binding::Syntax(form @ ("include" | "include-ci" | "cond-expand"))) =
            binding.and_then(Resolved::global)
        {
            let body = self.source_forms(form, args, depth)?;
            let begin = Mark {
                namespace: CORE,
                serial: 0,
            }
            .name("begin");
            return Ok(Some(Datum::List(
                std::iter::once(begin).chain(body).collect(),
                None,
            )));
        }
        let (scope, namespace, transformer) = match binding {
            Some(Resolved::Lexical(Lexical::Macro(index))) => {
                let local = self.local_macros[index]
                    .as_ref()
                    .ok_or_else(|| syntax("transformer used before its definition"))?;
                (local.scope, self.namespace, &local.transformer)
            }
            Some(Resolved::Global(Entry {
                binding: Binding::Macro(index),
                ..
            })) => {
                let (namespace, transformer) = &self.vm.libraries.macros[index];
                (None, *namespace, transformer)
            }
            _ => return Ok(None),
        };
        if self.expansion_depth + depth >= 96 {
            return Err(syntax("recursive macro expansion limit exceeded"));
        }
        self.vm.syntax_mark += 1;
        let serial = self.vm.syntax_mark;
        if let Some(scope) = scope {
            self.expansion_scopes.insert(serial, scope);
        }
        transformer
            .expand(args, Mark { namespace, serial }, |literal, input| {
                self.same_literal(namespace, scope, literal, input)
            })
            .map(Some)
    }

    fn source_forms(&mut self, form: &str, args: &[Datum], depth: usize) -> Result<Vec<Datum>> {
        if self.expansion_depth + depth >= 96 {
            return Err(syntax("source expansion limit exceeded"));
        }
        if form == "cond-expand" {
            Ok(self.vm.select_feature_clause(args)?.to_vec())
        } else {
            self.vm
                .include_body(self.namespace, args, form == "include-ci")
        }
    }

    fn expr(&mut self, datum: &Datum, out: Reg, tail: bool, global: bool) -> Result<()> {
        let form = match datum {
            Datum::List(forms, None) if !forms.is_empty() => forms,
            Datum::List(..) => return Err(syntax("expected a nonempty proper expression")),
            Datum::Name(name) => return self.variable(name, out),
            Datum::Label(label)
                if label.table.as_ref().is_some_and(|table| {
                    matches!(table.target(label.slot).1, Datum::Name(_) | Datum::List(..))
                }) =>
            {
                return self.expand_labeled_syntax(label, |compiler, source| {
                    compiler.expr(source, out, tail, global)
                });
            }
            datum => {
                let value = self.literal(datum)?;
                self.set_constant(out, value);
                return Ok(());
            }
        };
        let operator = &form[0];
        let args = &form[1..];
        let binding = self.operator_binding(operator);
        if let Some(expansion) = self.expand(binding, args, 0)? {
            if global {
                self.globals(std::slice::from_ref(&expansion))?;
            }
            self.expansion_depth += 1;
            let result = self.expr(&expansion, out, tail, global);
            self.expansion_depth -= 1;
            return result;
        }
        let binding = binding.and_then(Resolved::global);
        let keyword = match binding {
            Some(Binding::Syntax(keyword)) => Some(keyword),
            _ => None,
        };
        match keyword {
            Some("quote") => {
                let [value] = args else {
                    return Err(syntax("quote expects one datum"));
                };
                let value = self.literal(value)?;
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
                self.lambda(params, body, out, None)?;
            }
            Some("case-lambda") => self.case_lambda(args, out)?,
            Some("let" | "let*" | "letrec" | "letrec*") => {
                self.let_form(keyword.unwrap(), args, out, tail)?;
            }
            Some("let-values" | "let*-values") => {
                self.let_values(args, out, tail, keyword == Some("let*-values"))?;
            }
            Some("let-syntax" | "letrec-syntax") => {
                self.let_syntax(args, out, tail, keyword == Some("letrec-syntax"))?;
            }
            Some("parameterize") => self.parameterize(args, out, tail)?,
            Some("do") => self.do_loop(args, out, tail)?,
            Some("syntax-error") => return Err(self.syntax_error(args)),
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
            Some("cond") => self.conditional(args, None, out, tail)?,
            Some("guard-clauses") => {
                let (fallback, clauses) = args.split_first().unwrap();
                self.conditional(clauses, Some(fallback), out, tail)?;
            }
            Some("guard") => self.guard(args, out, tail)?,
            Some("case") => self.case(args, out, tail)?,
            Some("define-syntax") if global => {
                let [name, transformer] = args else {
                    return Err(syntax("define-syntax needs an identifier and transformer"));
                };
                self.define_macro(identifier(name)?, transformer)?;
                self.set_constant(out, Value::Unspecified);
            }
            Some(kind @ ("define" | "define-values" | "define-record-type")) if global => {
                self.compile_definition(kind, args, out, true)?;
            }
            Some("define" | "define-values" | "define-syntax" | "define-record-type") => {
                return Err(syntax("definitions must occur at the start of the body"));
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
                    let Some(Resolved::Global(Entry {
                        binding: Binding::Variable(slot),
                        imported: false,
                    })) = self.resolve(self.namespace, self.scope, name).0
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

    fn compile_definition(
        &mut self,
        kind: &str,
        args: &[Datum],
        out: Reg,
        global: bool,
    ) -> Result<()> {
        match kind {
            "define-record-type" => self.compile_record(args, out, global)?,
            "define-values" => {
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
            _ => {
                let (name, body, params) = definition(args)?;
                let binding = if global { None } else { self.local(name)? };
                if !global && binding.is_none() {
                    return Err(syntax("definitions must occur at the start of the body"));
                }
                if let Some(params) = params {
                    self.lambda(&params, body, out, Some(name))?;
                } else if let Datum::List(form, None) = &body[0]
                    && let [operator, params, body @ ..] = form.as_slice()
                    && self.syntax_of(operator) == Some("lambda")
                {
                    self.lambda(params, body, out, Some(name))?;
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
        }
        Ok(())
    }

    fn case_lambda(&mut self, clauses: &[Datum], out: Reg) -> Result<()> {
        let first = self.slots(clauses.len())?;
        for (i, clause) in clauses.iter().enumerate() {
            let [params, body @ ..] = clause.list()? else {
                return Err(syntax("missing case-lambda formals"));
            };
            self.lambda(params, body, first + i as Reg, None)?;
        }
        self.emit(Op::CaseProcedure(out, first, clauses.len() as Reg));
        Ok(())
    }

    fn do_loop(&mut self, args: &[Datum], out: Reg, tail: bool) -> Result<()> {
        let [bindings, exit, commands @ ..] = args else {
            return Err(syntax("do expects bindings and an exit clause"));
        };
        let [test, results @ ..] = exit.list()? else {
            return Err(syntax("do needs an exit test"));
        };
        self.vm.syntax_mark += 1;
        let mark = Mark {
            namespace: CORE,
            serial: self.vm.syntax_mark,
        };
        let loop_name = mark.name("do-loop");
        let list = |items| Datum::List(items, None);
        let mut initializers = Vec::new();
        let mut recur = vec![loop_name.clone()];
        for binding in bindings.list()? {
            let (variable, initializer, step) = match binding.list()? {
                [variable, initializer] => (variable, initializer, variable),
                [variable, initializer, step] => (variable, initializer, step),
                _ => {
                    return Err(syntax(
                        "do binding expects a variable, initializer, and optional step",
                    ));
                }
            };
            identifier(variable)?;
            initializers.push(list(vec![variable.clone(), initializer.clone()]));
            recur.push(step.clone());
        }
        let mut on_exit = vec![mark.name("begin")];
        on_exit.extend_from_slice(results);
        let mut on_continue = vec![mark.name("begin")];
        on_continue.extend_from_slice(commands);
        on_continue.push(list(recur));
        let body = list(vec![
            mark.name("if"),
            test.clone(),
            list(on_exit),
            list(on_continue),
        ]);
        self.let_form("let", &[loop_name, list(initializers), body], out, tail)
    }

    fn syntax_error(&mut self, args: &[Datum]) -> Error {
        let [Datum::Text(message), irritants @ ..] = args else {
            return syntax("syntax-error expects a literal message string");
        };
        let mut diagnostic = format!("syntax-error: {message}");
        for datum in irritants {
            if let Ok(irritant) = self.literal(datum).and_then(|value| self.vm.write(value)) {
                diagnostic.push(' ');
                diagnostic.push_str(&irritant);
            }
        }
        Error::new(diagnostic)
    }

    fn guard(&mut self, args: &[Datum], out: Reg, tail: bool) -> Result<()> {
        let Some((spec, _)) = args.split_first() else {
            return Err(syntax("guard expects a condition binding and body"));
        };
        let Some((name, _)) = spec.list()?.split_first() else {
            return Err(syntax("guard needs a condition identifier"));
        };
        identifier(name)?;
        static TRANSFORMER: OnceLock<Transformer> = OnceLock::new();
        let transformer = TRANSFORMER
            .get_or_init(|| Transformer::parse(&reader::read(GUARD).unwrap()[0]).unwrap());
        self.vm.syntax_mark += 1;
        let expansion = transformer.expand(
            args,
            Mark {
                namespace: CORE,
                serial: self.vm.syntax_mark,
            },
            |_, _| false,
        )?;
        self.expr(&expansion, out, tail, false)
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
        self.lambda(&Datum::List(Vec::new(), None), body, args, None)?;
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
        let scope = self.scope;
        self.push_scope();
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
                self.push_scope();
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
        self.scope = scope;
        Ok(())
    }

    fn quasiquote(&mut self, datum: &Datum, out: Reg, depth: usize) -> Result<()> {
        match datum {
            Datum::Label(label) => {
                self.expand_labeled_syntax(label, |compiler, source| {
                    compiler.quasiquote(source, out, depth)
                })?;
            }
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
                let value = self.literal(datum)?;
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
                    let value = self.literal(datum)?;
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

    fn conditional(
        &mut self,
        clauses: &[Datum],
        fallback: Option<&Datum>,
        out: Reg,
        tail: bool,
    ) -> Result<()> {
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
            if let Some(fallback) = fallback {
                self.expr(fallback, out, tail, false)?;
            } else {
                self.set_constant(out, Value::Unspecified);
            }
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
            self.push_scope();
            let loop_slot = self.slots(1)?;
            self.bind(name, loop_slot)?;
            let lambda = self.slots(1)?;
            self.lambda(&Datum::List(params, None), body, lambda, Some(name))?;
            self.emit(Op::Assign(loop_slot, lambda));
            self.emit(if tail {
                Op::Tail(lambda, inputs, bindings.len() as Reg)
            } else {
                Op::Call(out, lambda, inputs, bindings.len() as Reg)
            });
            self.pop_scope();
            return Ok(());
        }
        let scope = self.scope;
        self.push_scope();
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
                self.push_scope();
                self.bind(name, slot)?;
            }
        }
        if kind == "let" {
            for &(name, _, slot) in &definitions {
                self.bind(name, slot)?;
            }
        }
        self.body(body, out, tail)?;
        self.scope = scope;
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
            && !crate::vm::ports::is_port_operation(p)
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
        ) || datum.name().is_some_and(|name| {
            matches!(
                self.resolve(self.namespace, self.scope, name).0,
                Some(Resolved::Lexical(Lexical::Variable(..)))
            )
        })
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
