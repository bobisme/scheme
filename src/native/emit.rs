use std::{collections::HashMap, fmt::Write};

use crate::{
    Error, Result,
    reader::{self, Datum},
};

type Names = HashMap<String, usize>;

struct Function<'a> {
    name: &'a str,
    params: &'a [Datum],
    body: &'a [Datum],
}

struct Loop {
    label: usize,
    slots: Vec<usize>,
}

#[derive(Clone, Default)]
struct Scope {
    variables: Names,
    loops: HashMap<String, usize>,
}

struct Emitter<'a> {
    functions: HashMap<&'a str, (usize, usize)>,
    hosts: HashMap<&'a str, usize>,
    loops: Vec<Loop>,
    calls: Vec<Vec<usize>>,
    current: usize,
    next: usize,
}

fn name(datum: &Datum) -> Result<&str> {
    datum
        .name()
        .ok_or_else(|| Error::new("expected identifier"))
}

fn unsupported(what: &str) -> Error {
    Error::new(format!("native compiler cannot lower {what}"))
}

/// Emit Rust for a first-order source file with an explicitly named entry
/// procedure and ordered imports of two-argument integer callbacks.
///
/// The generated `run` function accepts Scheme values and the host callbacks.
/// Source data is never copied verbatim into the generated Rust.
pub fn emit_rust(source: &str, entry: &str, hosts: &[&str]) -> Result<String> {
    let source = reader::read(source)?;
    let mut functions = Vec::new();
    for datum in &source {
        match datum.list()? {
            [head, declaration, body @ ..] if head.name() == Some("define") && !body.is_empty() => {
                let [id, params @ ..] = declaration.list()? else {
                    return Err(unsupported("empty formals"));
                };
                functions.push(Function {
                    name: name(id)?,
                    params,
                    body,
                });
            }
            [head, library]
                if head.name() == Some("import")
                    && matches!(library.list()?, [scheme, base]
                    if scheme.name() == Some("scheme") && base.name() == Some("base")) => {}
            _ => return Err(unsupported("top-level form")),
        }
    }
    let signatures: HashMap<_, _> = functions
        .iter()
        .enumerate()
        .map(|(index, f)| (f.name, (index, f.params.len())))
        .collect();
    if signatures.len() != functions.len() {
        return Err(Error::new("duplicate native procedure name"));
    }
    let Some(&(entry, arity)) = signatures.get(entry) else {
        return Err(Error::new("missing entry procedure"));
    };
    let imports: HashMap<_, _> = hosts
        .iter()
        .enumerate()
        .map(|(index, &host)| (host, index))
        .collect();
    if imports.len() != hosts.len() || imports.keys().any(|name| signatures.contains_key(name)) {
        return Err(Error::new("duplicate native import"));
    }
    let mut emitter = Emitter {
        functions: signatures,
        hosts: imports,
        loops: Vec::new(),
        calls: vec![Vec::new(); functions.len()],
        current: 0,
        next: 0,
    };
    let mut rust =
        String::from("use ::scheme::{Error, Result, native::{self, Context, Host, Value}};\n");
    for (index, function) in functions.iter().enumerate() {
        emitter.current = index;
        let scope = Scope::default();
        let (mut scope, slots) = emitter.bind(&scope, function.params)?;
        let loop_id = emitter.new_loop(slots.clone());
        scope.loops.insert(function.name.into(), loop_id);
        let body = emitter.body(function.body, &scope, Some(loop_id))?;
        writeln!(rust, "#[allow(unused_mut, unused_variables, unused_labels, unused_braces, unreachable_code)]\nfn f{index}<'a>(ctx: &mut Context<'a>, hosts: &[Host], {} ) -> Result<Value<'a>> {{ 'l{loop_id}: loop {{ return Ok({body}); }} }}",
            slots.iter().map(|slot| format!("mut v{slot}: Value<'a>")).collect::<Vec<_>>().join(", ")).unwrap();
    }
    emitter.check_call_graph()?;
    let args = (0..arity)
        .map(|index| format!("args[{index}]"))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(rust, "pub fn run<'a>(args: &[Value<'a>], hosts: &[Host]) -> Result<Value<'a>> {{
        if args.len() != {arity} || hosts.len() != {} {{ return Err(Error::new(\"wrong native argument or import count\")); }}
        if args.iter().any(|value| matches!(value, Value::Vector(_))) {{
            return Err(Error::new(\"native vectors are local to a call\"));
        }}
        let result = f{entry}(&mut Context::default(), hosts, {args})?;
        if matches!(result, Value::Vector(_)) {{
            return Err(Error::new(\"native vectors are local to a call\"));
        }}
        Ok(result)
    }}", hosts.len()).unwrap();
    Ok(rust)
}

impl Emitter<'_> {
    fn check_call_graph(&self) -> Result<()> {
        // Recurrences within a procedure become Rust loops. Calls between
        // procedures use the Rust stack, so reject cycles between them.
        for (start, outgoing) in self.calls.iter().enumerate() {
            let mut pending = outgoing.clone();
            let mut visited = vec![false; self.calls.len()];
            while let Some(callee) = pending.pop() {
                if start == callee {
                    return Err(unsupported("mutually recursive procedures"));
                }
                if !std::mem::replace(&mut visited[callee], true) {
                    pending.extend(&self.calls[callee]);
                }
            }
        }
        Ok(())
    }

    fn new_slot(&mut self) -> usize {
        let slot = self.next;
        self.next += 1;
        slot
    }

    fn bind(&mut self, outer: &Scope, params: &[Datum]) -> Result<(Scope, Vec<usize>)> {
        let mut scope = outer.clone();
        let mut bound = Names::new();
        let mut slots = Vec::new();
        for param in params {
            let binding = name(param)?;
            let slot = self.new_slot();
            if bound.insert(binding.into(), slot).is_some() {
                return Err(Error::new("duplicate native binding"));
            }
            scope.variables.insert(binding.into(), slot);
            scope.loops.remove(binding);
            slots.push(slot);
        }
        Ok((scope, slots))
    }

    fn new_loop(&mut self, slots: Vec<usize>) -> usize {
        let label = self.loops.len();
        self.loops.push(Loop { label, slots });
        label
    }

    fn body(&mut self, forms: &[Datum], scope: &Scope, tail: Option<usize>) -> Result<String> {
        let mut code = String::from("{ ");
        if let Some((last, prefix)) = forms.split_last() {
            for form in prefix {
                write!(code, "let _ = {}; ", self.expr(form, scope, None)?).unwrap();
            }
            code.push_str(&self.expr(last, scope, tail)?);
        } else {
            code.push_str("Value::Unspecified");
        }
        code.push_str(" }");
        Ok(code)
    }

    fn expr(&mut self, datum: &Datum, scope: &Scope, tail: Option<usize>) -> Result<String> {
        match datum {
            Datum::Int(n) => return Ok(format!("Value::Integer({n}i64)")),
            Datum::Bool(b) => return Ok(format!("Value::Boolean({b})")),
            Datum::Name(name) => {
                return scope
                    .variables
                    .get(name)
                    .map(|slot| format!("v{slot}"))
                    .ok_or_else(|| unsupported("unbound variable or first-class procedure"));
            }
            _ => {}
        }
        let [head, args @ ..] = datum.list()? else {
            return Err(unsupported("empty application"));
        };
        let op = name(head)?;
        if scope.variables.contains_key(op) {
            return Err(unsupported("indirect application"));
        }
        if let Some(&loop_id) = scope.loops.get(op) {
            if tail == Some(loop_id) {
                let inputs = self.inputs(args, scope)?;
                let target = &self.loops[loop_id];
                if inputs.len() != target.slots.len() {
                    return Err(Error::new("wrong number of arguments to native loop"));
                }
                let mut code = String::from("{ ");
                let mut temporaries = Vec::new();
                for value in inputs {
                    let slot = self.new_slot();
                    write!(code, "let v{slot} = {value}; ").unwrap();
                    temporaries.push(slot);
                }
                let target = &self.loops[loop_id];
                for (&slot, tmp) in target.slots.iter().zip(temporaries) {
                    write!(code, "v{slot} = v{tmp}; ").unwrap();
                }
                write!(code, "continue 'l{}; }}", target.label).unwrap();
                return Ok(code);
            }
            return Err(unsupported("a loop call outside its tail position"));
        }
        if let Some(&(function, arity)) = self.functions.get(op) {
            if args.len() != arity {
                return Err(Error::new("wrong number of arguments to native procedure"));
            }
            self.calls[self.current].push(function);
            let inputs = self.inputs(args, scope)?;
            return Ok(self.invoke_frame(&format!("f{function}"), &inputs));
        }
        if let Some(&host) = self.hosts.get(op) {
            let [a, b] = args else {
                return Err(Error::new(
                    "wrong number of arguments to native host callback",
                ));
            };
            let a = self.expr(a, scope, None)?;
            let b = self.expr(b, scope, None)?;
            return Ok(format!(
                "{{ let a = native::host_argument({a})?; let b = native::host_argument({b})?; Value::Integer(i64::from(hosts[{host}](a, b))) }}"
            ));
        }

        match (op, args) {
            ("begin", forms) => self.body(forms, scope, tail),
            ("if", [test, yes, alternate @ ..]) if alternate.len() <= 1 => {
                let test = self.expr(test, scope, None)?;
                let yes = self.expr(yes, scope, tail)?;
                let no = self.body(alternate, scope, tail)?;
                Ok(format!("if ({test}).truthy() {{ {yes} }} else {{ {no} }}"))
            }
            ("when" | "unless", [test, body @ ..]) => {
                let test = self.expr(test, scope, None)?;
                let condition = if op == "when" { "" } else { "!" };
                let body = self.body(body, scope, tail)?;
                Ok(format!(
                    "{{ if {condition}({test}).truthy() {{ let _ = {body}; }} Value::Unspecified }}"
                ))
            }
            ("cond", clauses) => self.conditional(clauses, scope, tail),
            ("let", [Datum::Name(name), bindings, forms @ ..]) => {
                self.let_form(Some(name), bindings, forms, scope, tail, false)
            }
            ("let" | "let*", [bindings, forms @ ..]) => {
                self.let_form(None, bindings, forms, scope, tail, op == "let*")
            }
            _ => self.primitive(op, args, scope),
        }
    }

    fn conditional(
        &mut self,
        clauses: &[Datum],
        scope: &Scope,
        tail: Option<usize>,
    ) -> Result<String> {
        let mut otherwise = String::from("Value::Unspecified");
        for (index, clause) in clauses.iter().enumerate().rev() {
            let [test, forms @ ..] = clause.list()? else {
                return Err(unsupported("empty cond clause"));
            };
            if forms.is_empty() || forms.first().and_then(Datum::name) == Some("=>") {
                return Err(unsupported("cond test-only or receiver clause"));
            }
            let yes = self.body(forms, scope, tail)?;
            if test.name() == Some("else") && !scope.variables.contains_key("else") {
                if index != clauses.len() - 1 {
                    return Err(unsupported("nonfinal cond else"));
                }
                otherwise = yes;
            } else {
                let condition = self.expr(test, scope, None)?;
                otherwise = format!("if ({condition}).truthy() {{ {yes} }} else {{ {otherwise} }}");
            }
        }
        Ok(otherwise)
    }

    fn let_form(
        &mut self,
        loop_name: Option<&str>,
        bindings: &Datum,
        forms: &[Datum],
        outer: &Scope,
        tail: Option<usize>,
        sequential: bool,
    ) -> Result<String> {
        let bindings = bindings.list()?;
        let mut code = String::from("{ ");
        let mut scope = outer.clone();
        let mut all_names = Vec::new();
        let mut pending = Vec::new();
        for binding in bindings {
            let [key, value] = binding.list()? else {
                return Err(unsupported("malformed binding"));
            };
            let initializer = self.expr(value, &scope, None)?;
            let slot = self.new_slot();
            let key = name(key)?;
            write!(
                code,
                "let {}v{slot} = {initializer}; ",
                if loop_name.is_some() { "mut " } else { "" }
            )
            .unwrap();
            if sequential {
                scope.variables.insert(key.into(), slot);
                scope.loops.remove(key);
            } else {
                if pending.iter().any(|&(prior, _)| prior == key) {
                    return Err(Error::new("duplicate native binding"));
                }
                pending.push((key, slot));
            }
            all_names.push(slot);
        }
        let shadows_loop = pending.iter().any(|&(key, _)| loop_name == Some(key));
        for (key, slot) in pending {
            scope.variables.insert(key.into(), slot);
            scope.loops.remove(key);
        }
        if let Some(name) = loop_name {
            let label = self.new_loop(all_names);
            if !shadows_loop {
                scope.variables.remove(name);
                scope.loops.insert(name.into(), label);
            }
            let body = self.body(forms, &scope, Some(label))?;
            write!(
                code,
                "#[allow(unused_labels)] 'l{label}: loop {{ let result = {body}; break 'l{label} result; }}"
            )
            .unwrap();
        } else {
            code.push_str(&self.body(forms, &scope, tail)?);
        }
        code.push_str(" }");
        Ok(code)
    }

    fn inputs(&mut self, args: &[Datum], scope: &Scope) -> Result<Vec<String>> {
        args.iter().map(|arg| self.expr(arg, scope, None)).collect()
    }

    fn invoke_frame(&self, function: &str, args: &[String]) -> String {
        let mut code = String::from("{ ");
        for (i, arg) in args.iter().enumerate() {
            write!(code, "let a{i} = {arg}; ").unwrap();
        }
        let args = (0..args.len())
            .map(|i| format!("a{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        write!(code, "{function}(ctx, hosts, {args})? }}").unwrap();
        code
    }

    fn primitive(&mut self, op: &str, args: &[Datum], scope: &Scope) -> Result<String> {
        let args = self.inputs(args, scope)?;
        let mut code = String::from("{ ");
        for (index, arg) in args.iter().enumerate() {
            write!(code, "let a{index} = {arg}; ").unwrap();
        }
        let result = match (op, args.len()) {
            ("+" | "-" | "*", 2) => {
                let checked = match op {
                    "+" => "checked_add",
                    "-" => "checked_sub",
                    _ => "checked_mul",
                };
                format!(
                    "Value::Integer(a0.integer()?.{checked}(a1.integer()?).ok_or_else(native::overflow)?)"
                )
            }
            ("=" | "<" | "<=" | ">" | ">=", 2) => {
                let symbol = if op == "=" { "==" } else { op };
                format!("Value::Boolean(a0.integer()? {symbol} a1.integer()?)")
            }
            ("modulo" | "floor-remainder", 2) => {
                "Value::Integer(native::modulo(a0.integer()?, a1.integer()?)?)".into()
            }
            ("remainder" | "truncate-remainder", 2) => {
                "Value::Integer(native::remainder(a0.integer()?, a1.integer()?)?)".into()
            }
            ("zero?", 1) => "Value::Boolean(a0.integer()? == 0)".into(),
            ("not", 1) => "Value::Boolean(!a0.truthy())".into(),
            ("null?", 1) => "Value::Boolean(matches!(a0, Value::List([])))".into(),
            ("pair?", 1) => "Value::Boolean(matches!(a0, Value::List([_, ..])))".into(),
            ("car", 1) => "a0.car()?".into(),
            ("cdr", 1) => "a0.cdr()?".into(),
            ("make-vector", 2) => "ctx.make_vector(a0, a1)?".into(),
            ("vector-ref", 2) => "ctx.vector_ref(a0, a1)?".into(),
            ("vector-set!", 3) => "ctx.vector_set(a0, a1, a2)?".into(),
            _ => return Err(unsupported(op)),
        };
        write!(code, "{result} }}").unwrap();
        Ok(code)
    }
}
