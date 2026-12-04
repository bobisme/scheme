use std::{collections::HashMap, sync::Arc};

use crate::{
    Error, Result,
    macros::Transformer,
    primitives::Primitive,
    reader::Datum,
    vm::{Engine, Index},
};

pub(crate) type Namespace = usize;
pub(crate) const TOP_LEVEL: Namespace = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Binding {
    Variable(Index),
    Syntax(&'static str),
    Primitive(Primitive),
    Macro(usize),
}

#[derive(Clone, Copy)]
pub(crate) struct Entry {
    pub(crate) binding: Binding,
    pub(crate) imported: bool,
}

impl Entry {
    pub(crate) fn owned(binding: Binding) -> Self {
        Self {
            binding,
            imported: false,
        }
    }
}

pub(crate) type Environment = HashMap<String, Entry>;
type Exports = HashMap<String, Binding>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum NamePart {
    Identifier(String),
    Integer(i64),
}

type Name = Vec<NamePart>;

struct Declaration {
    imports: Vec<Import>,
    exports: Vec<(String, String)>,
    body: Vec<Datum>,
}

enum Library {
    Declared(Arc<Declaration>),
    Loading,
    Loaded(Arc<Exports>),
    Failed(Error),
}

enum Import {
    Library(Name),
    Only(Box<Import>, Vec<String>),
    Except(Box<Import>, Vec<String>),
    Prefix(Box<Import>, String),
    Rename(Box<Import>, Vec<(String, String)>),
}

#[derive(Default)]
pub(crate) struct Libraries {
    root: Environment,
    namespaces: Vec<Environment>,
    definitions: HashMap<Name, Library>,
    pub(crate) macros: Vec<(Namespace, Transformer)>,
}

macro_rules! base_syntax {
    ($($name:literal),+ $(,)?) => {
        const BASE_SYNTAX: &[&str] = &[$($name),+];

        fn syntax_binding(name: &str) -> Option<Binding> {
            match name {
                $($name => Some(Binding::Syntax($name)),)+
                _ => None,
            }
        }
    };
}

base_syntax! {
    "=>",
    "and",
    "begin",
    "case",
    "cond",
    "define",
    "define-record-type",
    "define-syntax",
    "define-values",
    "do",
    "else",
    "guard",
    "if",
    "lambda",
    "let",
    "let*",
    "let-values",
    "let-syntax",
    "letrec-syntax",
    "let*-values",
    "letrec",
    "letrec*",
    "or",
    "parameterize",
    "quasiquote",
    "quote",
    "set!",
    "syntax-error",
    "syntax-rules",
    "unless",
    "unquote",
    "unquote-splicing",
    "when",
}

fn base_primitive(name: &str) -> bool {
    !matches!(
        name,
        "caddr" | "cadddr" | "read" | "write" | "write-shared" | "write-simple" | "display"
    )
}

pub(crate) fn implicit(name: &str) -> Option<Binding> {
    Primitive::find(name)
        .map(Binding::Primitive)
        .or_else(|| syntax_binding(name))
}

impl Libraries {
    pub(crate) fn environment(&self, namespace: Namespace) -> &Environment {
        if namespace == TOP_LEVEL {
            &self.root
        } else {
            &self.namespaces[namespace - 1]
        }
    }

    pub(crate) fn environment_mut(&mut self, namespace: Namespace) -> &mut Environment {
        if namespace == TOP_LEVEL {
            &mut self.root
        } else {
            &mut self.namespaces[namespace - 1]
        }
    }

    fn add_namespace(&mut self, imports: Exports) -> Namespace {
        self.namespaces.push(
            imports
                .into_iter()
                .map(|(name, binding)| {
                    (
                        name,
                        Entry {
                            binding,
                            imported: true,
                        },
                    )
                })
                .collect(),
        );
        self.namespaces.len()
    }
}

fn identifier(datum: &Datum) -> Result<String> {
    datum
        .name()
        .map(str::to_owned)
        .ok_or_else(|| Error::new("expected an identifier in library declaration"))
}

fn name(parts: &[Datum]) -> Result<Name> {
    if parts.is_empty() {
        return Err(Error::new("empty library name"));
    }
    parts
        .iter()
        .map(|part| match part {
            Datum::Name(part) => Ok(NamePart::Identifier(part.clone())),
            Datum::Int(part) if *part >= 0 => Ok(NamePart::Integer(*part)),
            _ => Err(Error::new("invalid library name component")),
        })
        .collect()
}

fn standard(name: &Name) -> Option<&str> {
    match name.as_slice() {
        [NamePart::Identifier(prefix), NamePart::Identifier(name)] if prefix == "scheme" => {
            Some(name)
        }
        _ => None,
    }
}

fn describe(name: &Name) -> String {
    let parts: Vec<_> = name
        .iter()
        .map(|part| match part {
            NamePart::Identifier(part) => part.clone(),
            NamePart::Integer(part) => part.to_string(),
        })
        .collect();
    format!("({})", parts.join(" "))
}

fn rename(datum: &Datum) -> Result<(String, String)> {
    let [from, to] = datum.list()? else {
        return Err(Error::new("expected two names in library rename"));
    };
    Ok((identifier(from)?, identifier(to)?))
}

impl Import {
    fn parse(datum: &Datum) -> Result<Self> {
        let parts = datum.list()?;
        match parts.first().and_then(Datum::name) {
            Some(operator @ ("only" | "except" | "prefix" | "rename")) => {
                let [_, import, modifiers @ ..] = parts else {
                    return Err(Error::new("missing nested library import set"));
                };
                let source = Box::new(Self::parse(import)?);
                match operator {
                    "prefix" => {
                        let [prefix] = modifiers else {
                            return Err(Error::new("prefix expects one identifier"));
                        };
                        Ok(Self::Prefix(source, identifier(prefix)?))
                    }
                    "rename" => Ok(Self::Rename(
                        source,
                        modifiers.iter().map(rename).collect::<Result<_>>()?,
                    )),
                    _ => {
                        let names = modifiers.iter().map(identifier).collect::<Result<_>>()?;
                        Ok(if operator == "only" {
                            Self::Only(source, names)
                        } else {
                            Self::Except(source, names)
                        })
                    }
                }
            }
            _ => Ok(Self::Library(name(parts)?)),
        }
    }
}

impl Declaration {
    fn parse(clauses: &[Datum]) -> Result<Self> {
        let mut declaration = Self {
            imports: Vec::new(),
            exports: Vec::new(),
            body: Vec::new(),
        };
        for clause in clauses {
            let [head, items @ ..] = clause.list()? else {
                return Err(Error::new("empty library declaration"));
            };
            match head.name() {
                Some("import") => {
                    for item in items {
                        declaration.imports.push(Import::parse(item)?);
                    }
                }
                Some("export") => {
                    for item in items {
                        let export = if let Some(name) = item.name() {
                            (name.to_owned(), name.to_owned())
                        } else {
                            let [keyword, from, to] = item.list()? else {
                                return Err(Error::new("invalid library export"));
                            };
                            if keyword.name() != Some("rename") {
                                return Err(Error::new("invalid library export"));
                            }
                            (identifier(from)?, identifier(to)?)
                        };
                        declaration.exports.push(export);
                    }
                }
                Some("begin") => declaration.body.extend_from_slice(items),
                _ => return Err(Error::new("unsupported library declaration")),
            }
        }
        Ok(declaration)
    }
}

fn insert(exports: &mut Exports, name: String, binding: Binding) -> Result<()> {
    if exports.get(&name).is_some_and(|&old| old != binding) {
        return Err(Error::new(format!("conflicting library binding: {name}")));
    }
    exports.insert(name, binding);
    Ok(())
}

fn exported(exports: &Exports, name: &str) -> Result<Binding> {
    exports
        .get(name)
        .copied()
        .ok_or_else(|| Error::new(format!("library does not export: {name}")))
}

impl Engine {
    pub(crate) fn prepare_program<'a>(
        &mut self,
        mut datums: &'a [Datum],
        fuel: &mut u64,
    ) -> Result<&'a [Datum]> {
        let mut imports = Vec::new();
        let mut declarations = HashMap::new();
        while let Some((datum, rest)) = datums.split_first() {
            let Datum::List(parts, None) = datum else {
                break;
            };
            let Some((head, args)) = parts.split_first() else {
                break;
            };
            match head.name() {
                Some("define-library") => {
                    let [library, clauses @ ..] = args else {
                        return Err(Error::new("define-library needs a name"));
                    };
                    let name = name(library.list()?)?;
                    if matches!(name.first(), Some(NamePart::Identifier(prefix)) if prefix == "scheme")
                        || self.libraries.definitions.contains_key(&name)
                        || declarations.contains_key(&name)
                    {
                        return Err(Error::new(format!(
                            "library already defined or reserved: {}",
                            describe(&name)
                        )));
                    }
                    declarations.insert(
                        name,
                        Library::Declared(Arc::new(Declaration::parse(clauses)?)),
                    );
                }
                Some("import") => {
                    for import in args {
                        imports.push(Import::parse(import)?);
                    }
                }
                _ => break,
            }
            datums = rest;
        }
        self.libraries.definitions.extend(declarations);
        if !imports.is_empty() {
            let bindings = self.resolve_imports(&imports, fuel, 0)?;
            let root = self.libraries.environment_mut(TOP_LEVEL);
            for (name, binding) in &bindings {
                if root
                    .get(name)
                    .is_some_and(|entry| entry.binding != *binding)
                {
                    return Err(Error::new(format!("conflicting library binding: {name}")));
                }
            }
            root.extend(bindings.into_iter().map(|(name, binding)| {
                (
                    name,
                    Entry {
                        binding,
                        imported: true,
                    },
                )
            }));
        }
        Ok(datums)
    }

    fn resolve_imports(
        &mut self,
        imports: &[Import],
        fuel: &mut u64,
        depth: usize,
    ) -> Result<Exports> {
        let mut bindings = Exports::new();
        for import in imports {
            for (name, binding) in self.resolve_import(import, fuel, depth)? {
                insert(&mut bindings, name, binding)?;
            }
        }
        Ok(bindings)
    }

    fn resolve_import(&mut self, import: &Import, fuel: &mut u64, depth: usize) -> Result<Exports> {
        match import {
            Import::Library(name) => Ok((*self.load_library(name, fuel, depth)?).clone()),
            Import::Only(source, names) => {
                let bindings = self.resolve_import(source, fuel, depth)?;
                names
                    .iter()
                    .map(|name| Ok((name.clone(), exported(&bindings, name)?)))
                    .collect()
            }
            Import::Except(source, names) => {
                let mut bindings = self.resolve_import(source, fuel, depth)?;
                for name in names {
                    exported(&bindings, name)?;
                    bindings.remove(name);
                }
                Ok(bindings)
            }
            Import::Prefix(source, prefix) => Ok(self
                .resolve_import(source, fuel, depth)?
                .into_iter()
                .map(|(name, binding)| (format!("{prefix}{name}"), binding))
                .collect()),
            Import::Rename(source, renames) => {
                let mut bindings = self.resolve_import(source, fuel, depth)?;
                let renamed = renames
                    .iter()
                    .map(|(from, to)| {
                        let binding = exported(&bindings, from)?;
                        bindings.remove(from);
                        Ok((to.clone(), binding))
                    })
                    .collect::<Result<Vec<_>>>()?;
                for (name, binding) in renamed {
                    insert(&mut bindings, name, binding)?;
                }
                Ok(bindings)
            }
        }
    }

    fn load_library(&mut self, name: &Name, fuel: &mut u64, depth: usize) -> Result<Arc<Exports>> {
        if depth >= 128 {
            return Err(Error::new("library dependency limit exceeded"));
        }
        if let Some(base) = standard(name) {
            let primitives = Primitive::BINDINGS.iter().filter_map(|&(name, primitive)| {
                let included = match base {
                    "base" => base_primitive(name),
                    "cxr" => matches!(name, "caddr" | "cadddr"),
                    "read" => name == "read",
                    "write" => {
                        matches!(name, "write" | "write-shared" | "write-simple" | "display")
                    }
                    _ => false,
                };
                included.then(|| (name.to_owned(), Binding::Primitive(primitive)))
            });
            match base {
                "base" => {
                    return Ok(Arc::new(
                        primitives
                            .chain(
                                BASE_SYNTAX
                                    .iter()
                                    .map(|&name| (name.to_owned(), Binding::Syntax(name))),
                            )
                            .collect(),
                    ));
                }
                "cxr" | "read" | "write" => return Ok(Arc::new(primitives.collect())),
                "case-lambda" => {
                    return Ok(Arc::new(Exports::from([(
                        "case-lambda".into(),
                        Binding::Syntax("case-lambda"),
                    )])));
                }
                _ => return Err(Error::new(format!("unknown library: {}", describe(name)))),
            }
        }
        let entry = self
            .libraries
            .definitions
            .get_mut(name)
            .ok_or_else(|| Error::new(format!("unknown library: {}", describe(name))))?;
        let declaration = match entry {
            Library::Loaded(exports) => return Ok(Arc::clone(exports)),
            Library::Failed(error) => return Err(error.clone()),
            Library::Loading => {
                return Err(Error::new(format!(
                    "cyclic library import: {}",
                    describe(name)
                )));
            }
            Library::Declared(declaration) => Arc::clone(declaration),
        };
        *entry = Library::Loading;

        let imports = match self.resolve_imports(&declaration.imports, fuel, depth + 1) {
            Ok(imports) => imports,
            Err(error) => {
                self.libraries
                    .definitions
                    .insert(name.clone(), Library::Declared(declaration));
                return Err(error);
            }
        };
        let namespace = self.libraries.add_namespace(imports);
        let result = self
            .initialize_library(&declaration, namespace, fuel)
            .map(Arc::new);
        let saved = match &result {
            Ok(exports) => Library::Loaded(Arc::clone(exports)),
            Err(error) => Library::Failed(error.clone()),
        };
        self.libraries.definitions.insert(name.clone(), saved);
        result
    }

    fn initialize_library(
        &mut self,
        declaration: &Declaration,
        namespace: Namespace,
        fuel: &mut u64,
    ) -> Result<Exports> {
        let function = crate::compiler::compile(self, &declaration.body, namespace)?;
        let environment = self.libraries.environment(namespace);
        let mut bindings = Exports::new();
        for (private, public) in &declaration.exports {
            let binding = environment
                .get(private)
                .ok_or_else(|| Error::new(format!("unbound library export: {private}")))?
                .binding;
            insert(&mut bindings, public.clone(), binding)?;
        }
        self.eval_compiled(function, fuel)?;
        Ok(bindings)
    }
}
