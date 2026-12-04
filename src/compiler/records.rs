use std::collections::{HashMap, HashSet};

use super::{Compiler, identifier, syntax};
use crate::{
    Result,
    reader::Datum,
    vm::{Index, Op, Reg, Value, records::RecordAction},
};

struct Definition<'a> {
    name: &'a str,
    constructor: &'a str,
    predicate: &'a str,
    parameters: Reg,
    fields: Vec<Field<'a>>,
    initializers: Vec<Option<Reg>>,
}

struct Field<'a> {
    accessor: &'a str,
    mutator: Option<&'a str>,
}

impl<'a> Definition<'a> {
    fn parse(args: &'a [Datum]) -> Result<Self> {
        let [name, constructor, predicate, fields @ ..] = args else {
            return Err(syntax(
                "define-record-type expects a type, constructor, and predicate",
            ));
        };
        let [constructor, parameters @ ..] = constructor.list()? else {
            return Err(syntax("missing record constructor name"));
        };
        let name = identifier(name)?;
        let constructor = identifier(constructor)?;
        let predicate = identifier(predicate)?;
        let count =
            Reg::try_from(parameters.len()).map_err(|_| syntax("too many record arguments"))?;
        Reg::try_from(fields.len()).map_err(|_| syntax("too many record fields"))?;
        let mut indices = HashMap::new();
        let mut parsed_fields = Vec::with_capacity(fields.len());
        for (index, field) in fields.iter().enumerate() {
            let (name, accessor, mutator) = match field.list()? {
                [name, accessor] => (name, accessor, None),
                [name, accessor, mutator] => (name, accessor, Some(identifier(mutator)?)),
                _ => {
                    return Err(syntax(
                        "record field expects a name, accessor, and optional mutator",
                    ));
                }
            };
            if indices.insert(identifier(name)?, index).is_some() {
                return Err(syntax("duplicate record field"));
            }
            parsed_fields.push(Field {
                accessor: identifier(accessor)?,
                mutator,
            });
        }
        let mut initializers = vec![None; fields.len()];
        for (parameter, field) in parameters.iter().enumerate() {
            let index = indices
                .get(identifier(field)?)
                .ok_or_else(|| syntax("unknown field in record constructor"))?;
            if initializers[*index].replace(parameter as Reg).is_some() {
                return Err(syntax("duplicate field in record constructor"));
            }
        }
        let definition = Self {
            name,
            constructor,
            predicate,
            parameters: count,
            fields: parsed_fields,
            initializers,
        };
        let mut names = HashSet::new();
        if definition.names().any(|name| !names.insert(name)) {
            return Err(syntax("duplicate record definition binding"));
        }
        Ok(definition)
    }

    fn names(&self) -> impl Iterator<Item = &'a str> {
        [self.name, self.constructor, self.predicate]
            .into_iter()
            .chain(
                self.fields
                    .iter()
                    .flat_map(|field| std::iter::once(field.accessor).chain(field.mutator)),
            )
    }
}

enum Procedure<'a> {
    Constructor {
        arity: Reg,
        fields: &'a [Option<Reg>],
    },
    Predicate,
    Access(Reg),
    Mutate(Reg),
}

impl Procedure<'_> {
    fn arity(&self) -> Reg {
        match *self {
            Self::Constructor { arity, .. } => arity,
            Self::Predicate | Self::Access(_) => 1,
            Self::Mutate(_) => 2,
        }
    }
}

impl Compiler<'_> {
    pub(super) fn declare_record(&mut self, args: &[Datum], global: bool) -> Result<()> {
        for name in Definition::parse(args)?.names() {
            if global {
                self.define_global(self.namespace, name)?;
            } else {
                let slot = self.slots(1)?;
                self.bind(name, slot)?;
            }
        }
        Ok(())
    }

    pub(super) fn compile_record(&mut self, args: &[Datum], out: Reg, global: bool) -> Result<()> {
        let definition = Definition::parse(args)?;
        let kind = self.slots(1)?;
        self.emit(Op::RecordType(kind));
        self.store_record_binding(definition.name, kind, global)?;
        self.record_closure(
            kind,
            out,
            Procedure::Constructor {
                arity: definition.parameters,
                fields: &definition.initializers,
            },
        )?;
        self.store_record_binding(definition.constructor, out, global)?;
        self.record_closure(kind, out, Procedure::Predicate)?;
        self.store_record_binding(definition.predicate, out, global)?;
        for (index, field) in definition.fields.iter().enumerate() {
            self.record_closure(kind, out, Procedure::Access(index as Reg))?;
            self.store_record_binding(field.accessor, out, global)?;
            if let Some(name) = field.mutator {
                self.record_closure(kind, out, Procedure::Mutate(index as Reg))?;
                self.store_record_binding(name, out, global)?;
            }
        }
        self.set_constant(out, Value::Unspecified);
        Ok(())
    }

    fn store_record_binding(&mut self, name: &str, value: Reg, global: bool) -> Result<()> {
        if global {
            let slot = self.define_global(self.namespace, name)?;
            self.emit(Op::SetGlobal(slot, value));
        } else {
            let slot = self
                .local(name)?
                .ok_or_else(|| syntax("missing local record binding"))?;
            self.emit(Op::Assign(slot, value));
        }
        Ok(())
    }

    fn record_closure(&mut self, kind: Reg, out: Reg, operation: Procedure<'_>) -> Result<()> {
        let parent = self.current;
        let function = self.reserve_function();
        self.current = function;
        let arity = operation.arity();
        self.functions[function].arity = arity;
        self.slots(usize::from(arity))?;
        let captured = self.slots(1)?;
        self.functions[function]
            .captures
            .push((captured, kind, false));
        let result = self.slots(1)?;
        let action = match operation {
            Procedure::Constructor { fields, .. } => {
                let first = if fields.iter().copied().eq((0..arity).map(Some)) {
                    0
                } else {
                    let first = self.slots(fields.len())?;
                    for (index, input) in fields.iter().enumerate() {
                        let output = first + index as Reg;
                        if let Some(input) = input {
                            self.emit(Op::Move(output, *input));
                        } else {
                            self.set_constant(output, Value::Unspecified);
                        }
                    }
                    first
                };
                RecordAction::Construct {
                    first,
                    count: fields.len() as Reg,
                }
            }
            Procedure::Predicate => RecordAction::Predicate,
            Procedure::Access(field) => RecordAction::Access(field),
            Procedure::Mutate(field) => RecordAction::Mutate(field),
        };
        self.emit(Op::Record(result, captured, action));
        self.emit(Op::Return(result));
        self.current = parent;
        self.emit(Op::Closure(
            out,
            (self.vm.functions.len() + function) as Index,
        ));
        Ok(())
    }
}
