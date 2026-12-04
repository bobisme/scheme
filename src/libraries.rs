use std::{collections::HashMap, sync::Arc};

use crate::{
    Error, ErrorKind, Result,
    macros::{Transformer, spelling},
    primitives::Primitive,
    reader::{self, Datum},
    vm::{Engine, Index, Value},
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

/// A component of a library name passed to the host source resolver.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LibraryNamePart {
    Identifier(String),
    Integer(i64),
}

use LibraryNamePart as NamePart;
type Name = Vec<NamePart>;

/// Source that the Scheme engine is asking the host to supply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceRequest<'a> {
    /// A library request expects one definition with this name.
    Library(&'a [LibraryNamePart]),
    /// An inclusion request supplies source text in the named library or program.
    Include {
        library: Option<&'a [LibraryNamePart]>,
        name: &'a str,
    },
}

type SourceResolver = dyn Fn(SourceRequest<'_>) -> Result<Option<String>> + Send + Sync;
type IncludeKey = (Option<Name>, String);

struct Declaration {
    imports: Vec<Import>,
    exports: Vec<(String, String)>,
    body: Vec<Datum>,
}

enum Library {
    Declared(Arc<[Datum]>),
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
    namespace_libraries: Vec<Name>,
    definitions: HashMap<Name, Library>,
    resolver: Option<Box<SourceResolver>>,
    include_sources: HashMap<String, Arc<str>>,
    resolved_includes: HashMap<IncludeKey, Arc<str>>,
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
    "...",
    "_",
    "=>",
    "and",
    "begin",
    "case",
    "cond",
    "cond-expand",
    "define",
    "define-record-type",
    "define-syntax",
    "define-values",
    "do",
    "else",
    "guard",
    "if",
    "include",
    "include-ci",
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

fn base_primitive(primitive: Primitive) -> bool {
    !primitive.is_cxr()
        && !matches!(
            primitive,
            Primitive::Read
                | Primitive::Write
                | Primitive::WriteShared
                | Primitive::WriteSimple
                | Primitive::Display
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

    pub(crate) fn variable_name(&self, index: Index) -> Option<&str> {
        std::iter::once(&self.root)
            .chain(&self.namespaces)
            .flat_map(|environment| environment.iter())
            .filter_map(|(name, entry)| {
                (!entry.imported && entry.binding == Binding::Variable(index))
                    .then_some(name.as_str())
            })
            .min()
    }

    fn add_namespace(&mut self, imports: Exports, library: Name) -> Namespace {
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
        self.namespace_libraries.push(library);
        self.namespaces.len()
    }
}

fn library_error(message: impl Into<String>) -> Error {
    Error::new_kind(ErrorKind::Library, message)
}

fn identifier(datum: &Datum) -> Result<String> {
    datum
        .name()
        .map(str::to_owned)
        .ok_or_else(|| library_error("expected an identifier in library declaration"))
}

fn name(parts: &[Datum]) -> Result<Name> {
    if parts.is_empty() {
        return Err(library_error("empty library name"));
    }
    parts
        .iter()
        .map(|part| match part {
            Datum::Name(part) => Ok(NamePart::Identifier(spelling(part).to_owned())),
            Datum::Int(part) if *part >= 0 => Ok(NamePart::Integer(*part)),
            _ => Err(library_error("invalid library name component")),
        })
        .collect()
}

fn standard(name: &Name) -> Option<&str> {
    match name.as_slice() {
        [NamePart::Identifier(prefix), NamePart::Identifier(name)] if prefix == "scheme" => {
            match name.as_str() {
                "base" | "case-lambda" | "cxr" | "read" | "write" => Some(name),
                _ => None,
            }
        }
        _ => None,
    }
}

fn reserved(name: &Name) -> bool {
    matches!(name.first(), Some(NamePart::Identifier(prefix)) if prefix == "scheme")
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
        return Err(library_error("expected two names in library rename"));
    };
    Ok((identifier(from)?, identifier(to)?))
}

impl Import {
    fn parse(datum: &Datum) -> Result<Self> {
        let parts = datum.list()?;
        match parts.first().and_then(Datum::name) {
            Some(operator @ ("only" | "except" | "prefix" | "rename")) => {
                let [_, import, modifiers @ ..] = parts else {
                    return Err(library_error("missing nested library import set"));
                };
                let source = Box::new(Self::parse(import)?);
                match operator {
                    "prefix" => {
                        let [prefix] = modifiers else {
                            return Err(library_error("prefix expects one identifier"));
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
    fn parse(engine: &mut Engine, library: &Name, clauses: &[Datum]) -> Result<Self> {
        let mut declaration = Self {
            imports: Vec::new(),
            exports: Vec::new(),
            body: Vec::new(),
        };
        declaration.append(engine, library, clauses, 0)?;
        Ok(declaration)
    }

    fn append(
        &mut self,
        engine: &mut Engine,
        library: &Name,
        clauses: &[Datum],
        depth: usize,
    ) -> Result<()> {
        if depth >= 96 {
            return Err(library_error(
                "library declaration expansion limit exceeded",
            ));
        }
        for clause in clauses {
            let [head, items @ ..] = clause.list()? else {
                return Err(library_error("empty library declaration"));
            };
            match head.name() {
                Some("import") => {
                    for item in items {
                        self.imports.push(Import::parse(item)?);
                    }
                }
                Some("export") => {
                    for item in items {
                        let export = if let Some(name) = item.name() {
                            (name.to_owned(), name.to_owned())
                        } else {
                            let [keyword, from, to] = item.list()? else {
                                return Err(library_error("invalid library export"));
                            };
                            if keyword.name() != Some("rename") {
                                return Err(library_error("invalid library export"));
                            }
                            (identifier(from)?, identifier(to)?)
                        };
                        self.exports.push(export);
                    }
                }
                Some("begin") => self.body.extend_from_slice(items),
                Some("include" | "include-ci") => {
                    self.body.extend(engine.read_includes(
                        Some(library),
                        items,
                        head.name() == Some("include-ci"),
                    )?);
                }
                Some("include-library-declarations") => {
                    let source = engine.read_includes(Some(library), items, false)?;
                    self.append(engine, library, &source, depth + 1)?;
                }
                Some("cond-expand") => {
                    let chosen = engine.select_feature_clause(items)?;
                    self.append(engine, library, chosen, depth + 1)?;
                }
                _ => return Err(library_error("unsupported library declaration")),
            }
        }
        Ok(())
    }
}

fn insert(exports: &mut Exports, name: String, binding: Binding) -> Result<()> {
    if exports.get(&name).is_some_and(|&old| old != binding) {
        return Err(library_error(format!(
            "conflicting library binding: {name}"
        )));
    }
    exports.insert(name, binding);
    Ok(())
}

fn exported(exports: &Exports, name: &str) -> Result<Binding> {
    exports
        .get(name)
        .copied()
        .ok_or_else(|| library_error(format!("library does not export: {name}")))
}

impl Engine {
    /// Supply missing Scheme source through a host callback.
    ///
    /// Return `Ok(None)` when the requested source is unavailable. The
    /// default engine resolves only its built-ins and source already supplied
    /// by the host or program. Resolved includes are cached by library and name.
    /// Replacing the resolver clears that cache.
    pub fn set_source_resolver(
        &mut self,
        resolver: impl Fn(SourceRequest<'_>) -> Result<Option<String>> + Send + Sync + 'static,
    ) {
        self.libraries.resolver = Some(Box::new(move |request| {
            resolver(request).map_err(|error| error.with_default_kind(ErrorKind::Host))
        }));
        self.libraries.resolved_includes.clear();
    }

    /// Register text under a name accepted by the include forms.
    /// Registered source takes precedence over the host resolver.
    pub fn register_include_source(
        &mut self,
        name: impl Into<String>,
        source: impl Into<Arc<str>>,
    ) {
        self.libraries
            .include_sources
            .insert(name.into(), source.into());
    }

    fn include_source(&mut self, library: Option<&Name>, name: &str) -> Result<Arc<str>> {
        if let Some(source) = self.libraries.include_sources.get(name) {
            return Ok(Arc::clone(source));
        }
        let key = (library.cloned(), name.to_owned());
        if let Some(source) = self.libraries.resolved_includes.get(&key) {
            return Ok(Arc::clone(source));
        }
        if let Some(resolver) = &self.libraries.resolver
            && let Some(source) = resolver(SourceRequest::Include {
                library: library.map(Vec::as_slice),
                name,
            })?
        {
            let source: Arc<str> = Arc::from(source);
            self.libraries
                .resolved_includes
                .insert(key, Arc::clone(&source));
            return Ok(source);
        }
        Err(library_error(format!("unknown include source: {name}")))
    }

    fn read_includes(
        &mut self,
        library: Option<&Name>,
        names: &[Datum],
        fold_case: bool,
    ) -> Result<Vec<Datum>> {
        if names.is_empty() {
            return Err(library_error("include expects at least one source name"));
        }
        let mut result = Vec::new();
        for name in names {
            let Datum::Text(name) = name else {
                return Err(library_error("include expects literal source names"));
            };
            let source = self.include_source(library, name)?;
            result.extend(
                reader::read_source(&source, fold_case)
                    .map_err(|error| error.with_source_name(name))?,
            );
        }
        Ok(result)
    }

    pub(crate) fn include_body(
        &mut self,
        namespace: Namespace,
        names: &[Datum],
        fold_case: bool,
    ) -> Result<Vec<Datum>> {
        let library = if namespace == TOP_LEVEL {
            None
        } else {
            Some(self.libraries.namespace_libraries[namespace - 1].clone())
        };
        self.read_includes(library.as_ref(), names, fold_case)
    }

    fn resolve_library_source(&self, requested: &Name) -> Result<Option<Arc<[Datum]>>> {
        let Some(resolver) = &self.libraries.resolver else {
            return Ok(None);
        };
        let Some(source) = resolver(SourceRequest::Library(requested))? else {
            return Ok(None);
        };
        let datums =
            reader::read(&source).map_err(|error| error.with_source_name(&describe(requested)))?;
        let [definition] = datums.as_slice() else {
            return Err(library_error(
                "library resolver must supply one library definition",
            ));
        };
        let [keyword, library, clauses @ ..] = definition.list()? else {
            return Err(library_error(
                "library resolver must supply a library definition",
            ));
        };
        if keyword.name() != Some("define-library") || name(library.list()?)? != *requested {
            return Err(library_error(format!(
                "resolver supplied a different definition for {}",
                describe(requested)
            )));
        }
        Ok(Some(Arc::from(clauses)))
    }

    fn supply_library(&mut self, name: &Name) -> Result<bool> {
        if self.libraries.definitions.contains_key(name) {
            return Ok(true);
        }
        if reserved(name) {
            return Ok(standard(name).is_some());
        }
        let Some(clauses) = self.resolve_library_source(name)? else {
            return Ok(false);
        };
        self.libraries
            .definitions
            .insert(name.clone(), Library::Declared(clauses));
        Ok(true)
    }

    pub(crate) fn features(&mut self) -> Value {
        let r7rs = self.symbol("r7rs");
        self.cons(r7rs, Value::Nil)
    }

    pub(crate) fn select_feature_clause<'a>(
        &mut self,
        clauses: &'a [Datum],
    ) -> Result<&'a [Datum]> {
        let mut selected = None;
        for (index, clause) in clauses.iter().enumerate() {
            let [condition, body @ ..] = clause.list()? else {
                return Err(library_error("empty cond-expand clause"));
            };
            if condition.name().map(spelling) == Some("else") {
                if index + 1 != clauses.len() {
                    return Err(library_error("cond-expand else clause must be last"));
                }
                return Ok(selected.unwrap_or(body));
            }
            if selected.is_none() && self.feature_available(condition)? {
                selected = Some(body);
            }
        }
        Ok(selected.unwrap_or_default())
    }

    fn feature_available(&mut self, condition: &Datum) -> Result<bool> {
        if let Some(feature) = condition.name() {
            return Ok(spelling(feature) == "r7rs");
        }
        let [keyword, args @ ..] = condition.list()? else {
            return Err(library_error("empty cond-expand feature requirement"));
        };
        match (keyword.name().map(spelling), args) {
            (Some("library"), [library]) => self.supply_library(&name(library.list()?)?),
            (Some("not"), [condition]) => Ok(!self.feature_available(condition)?),
            (Some(operator @ ("and" | "or")), conditions) => {
                let identity = operator == "and";
                for condition in conditions {
                    let available = self.feature_available(condition)?;
                    if available != identity {
                        return Ok(available);
                    }
                }
                Ok(identity)
            }
            _ => Err(library_error("invalid cond-expand feature requirement")),
        }
    }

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
                        return Err(library_error("define-library needs a name"));
                    };
                    let name = name(library.list()?)?;
                    if reserved(&name)
                        || self.libraries.definitions.contains_key(&name)
                        || declarations.contains_key(&name)
                    {
                        return Err(library_error(format!(
                            "library already defined or reserved: {}",
                            describe(&name)
                        )));
                    }
                    declarations.insert(name, Library::Declared(Arc::from(clauses)));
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
                    return Err(library_error(format!(
                        "conflicting library binding: {name}"
                    )));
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
            return Err(library_error("library dependency limit exceeded"));
        }
        if let Some(base) = standard(name) {
            let primitives = Primitive::BINDINGS.iter().filter_map(|&(name, primitive)| {
                let included = match base {
                    "base" => base_primitive(primitive),
                    "cxr" => primitive.is_cxr(),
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
                _ => {
                    return Err(library_error(format!(
                        "unknown library: {}",
                        describe(name)
                    )));
                }
            }
        }
        self.supply_library(name)?;
        let entry = self
            .libraries
            .definitions
            .get_mut(name)
            .ok_or_else(|| library_error(format!("unknown library: {}", describe(name))))?;
        let clauses = match entry {
            Library::Loaded(exports) => return Ok(Arc::clone(exports)),
            Library::Failed(error) => return Err(error.clone()),
            Library::Loading => {
                return Err(library_error(format!(
                    "cyclic library import: {}",
                    describe(name)
                )));
            }
            Library::Declared(clauses) => Arc::clone(clauses),
        };
        *entry = Library::Loading;

        let prepared = Declaration::parse(self, name, &clauses).and_then(|declaration| {
            let imports = self.resolve_imports(&declaration.imports, fuel, depth + 1)?;
            Ok((declaration, imports))
        });
        let (declaration, imports) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                self.libraries
                    .definitions
                    .insert(name.clone(), Library::Declared(clauses));
                return Err(error);
            }
        };
        let namespace = self.libraries.add_namespace(imports, name.clone());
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
                .ok_or_else(|| library_error(format!("unbound library export: {private}")))?
                .binding;
            insert(&mut bindings, public.clone(), binding)?;
        }
        self.eval_compiled(function, fuel)?;
        Ok(bindings)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    // R7RS-small Appendix A, with nonprinting separators removed.
    const BASE: &str = "
* + - ... / < <= = => > >= _ abs and append apply assoc assq assv begin
binary-port? boolean=? boolean? bytevector bytevector-append bytevector-copy
bytevector-copy! bytevector-length bytevector-u8-ref bytevector-u8-set!
bytevector? caar cadr call-with-current-continuation call-with-port
call-with-values call/cc car case cdar cddr cdr ceiling char->integer
char-ready? char<=? char<? char=? char>=? char>? char? close-input-port
close-output-port close-port complex? cond cond-expand cons current-error-port
current-input-port current-output-port define define-record-type define-syntax
define-values denominator do dynamic-wind else eof-object eof-object? eq?
equal? eqv? error error-object-irritants error-object-message error-object?
even? exact exact-integer-sqrt exact-integer? exact? expt features file-error?
floor floor-quotient floor-remainder floor/ flush-output-port for-each gcd
get-output-bytevector get-output-string guard if include include-ci inexact
inexact? input-port-open? input-port? integer->char integer? lambda lcm length
let let* let*-values let-syntax let-values letrec letrec* letrec-syntax list
list->string list->vector list-copy list-ref list-set! list-tail list?
make-bytevector make-list make-parameter make-string make-vector map max
member memq memv min modulo negative? newline not null? number->string number?
numerator odd? open-input-bytevector open-input-string open-output-bytevector
open-output-string or output-port-open? output-port? pair? parameterize
peek-char peek-u8 port? positive? procedure? quasiquote quote quotient raise
raise-continuable rational? rationalize read-bytevector read-bytevector!
read-char read-error? read-line read-string read-u8 real? remainder reverse
round set! set-car! set-cdr! square string string->list string->number
string->symbol string->utf8 string->vector string-append string-copy
string-copy! string-fill! string-for-each string-length string-map string-ref
string-set! string<=? string<? string=? string>=? string>? string? substring
symbol->string symbol=? symbol? syntax-error syntax-rules textual-port?
truncate truncate-quotient truncate-remainder truncate/ u8-ready? unless
unquote unquote-splicing utf8->string values vector vector->list
vector->string vector-append vector-copy vector-copy! vector-fill!
vector-for-each vector-length vector-map vector-ref vector-set! vector? when
with-exception-handler write-bytevector write-char write-string write-u8 zero?
";

    #[test]
    fn standard_library_exports_match_appendix_a() -> Result<()> {
        let cxr = [
            "aaa", "aad", "ada", "add", "daa", "dad", "dda", "ddd", "aaaa", "aaad", "aada", "aadd",
            "adaa", "adad", "adda", "addd", "daaa", "daad", "dada", "dadd", "ddaa", "ddad", "ddda",
            "dddd",
        ]
        .map(|path| format!("c{path}r"));
        let mut vm = Engine::new();
        for (library, expected) in [
            (
                "base",
                BASE.split_ascii_whitespace().collect::<BTreeSet<_>>(),
            ),
            ("case-lambda", BTreeSet::from(["case-lambda"])),
            ("cxr", cxr.iter().map(String::as_str).collect()),
            ("read", BTreeSet::from(["read"])),
            (
                "write",
                BTreeSet::from(["display", "write", "write-shared", "write-simple"]),
            ),
        ] {
            let mut fuel = u64::MAX;
            let exports = vm.load_library(
                &vec![
                    NamePart::Identifier("scheme".into()),
                    NamePart::Identifier(library.into()),
                ],
                &mut fuel,
                0,
            )?;
            let actual = exports.keys().map(String::as_str).collect::<BTreeSet<_>>();
            assert_eq!(actual, expected, "(scheme {library})");
        }
        Ok(())
    }
}
