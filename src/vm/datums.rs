use std::{collections::HashMap, sync::Arc};

use crate::{
    Error, Result,
    macros::spelling,
    reader::{Datum, Label, LabelTable},
};

use super::{Engine, Object, Value};

#[derive(Default)]
pub(crate) struct LiteralCache(HashMap<usize, LabelValues>);

struct LabelValues {
    // Keep the table alive while its address identifies constants in this
    // compilation. Table slots may be shared by distinct quote expressions.
    _table: Arc<LabelTable>,
    values: HashMap<usize, Value>,
}

struct Builder<'a> {
    engine: &'a mut Engine,
    cache: &'a mut LiteralCache,
    mutable: bool,
}

impl LiteralCache {
    pub(crate) fn build(
        &mut self,
        engine: &mut Engine,
        datum: &Datum,
        mutable: bool,
    ) -> Result<Value> {
        Builder {
            engine,
            cache: self,
            mutable,
        }
        .datum(datum, None, 0, None)
    }
}

impl Builder<'_> {
    fn datum(
        &mut self,
        datum: &Datum,
        table: Option<&Arc<LabelTable>>,
        depth: usize,
        anchor: Option<Value>,
    ) -> Result<Value> {
        if depth >= 192 {
            return Err(Error::new("datum nesting limit exceeded"));
        }
        let mutable = self.mutable;
        Ok(match datum {
            Datum::Int(n) => Value::Integer(*n),
            Datum::Float(n) => Value::Float(*n),
            Datum::Bool(b) => Value::Boolean(*b),
            Datum::Char(c) => Value::Character(*c),
            Datum::Text(s) => self.engine.allocate(Object::Text(s.clone(), mutable)),
            Datum::Name(name) => self.engine.symbol(spelling(name)),
            Datum::List(values, tail) => {
                let mut result = if let Some(tail) = tail {
                    self.datum(tail, table, depth + 1, None)?
                } else {
                    Value::Nil
                };
                for (index, datum) in values.iter().enumerate().rev() {
                    let value = self.datum(datum, table, depth + 1, None)?;
                    let object = Object::Pair(value, result, mutable);
                    result = self.populate(object, anchor.filter(|_| index == 0))?;
                }
                result
            }
            Datum::Vector(values) => {
                let values = values
                    .iter()
                    .map(|value| self.datum(value, table, depth + 1, None))
                    .collect::<Result<_>>()?;
                self.populate(Object::Vector(values, mutable), anchor)?
            }
            Datum::Bytevector(values) => self
                .engine
                .allocate(Object::Bytevector(values.clone(), mutable)),
            Datum::Label(label) => return self.label(label, table, depth),
        })
    }

    fn populate(&mut self, object: Object, anchor: Option<Value>) -> Result<Value> {
        if let Some(slot) = anchor {
            *self.engine.object_mut(slot)? = object;
            Ok(slot)
        } else {
            Ok(self.engine.allocate(object))
        }
    }

    fn label(
        &mut self,
        label: &Label,
        context: Option<&Arc<LabelTable>>,
        depth: usize,
    ) -> Result<Value> {
        let table = label
            .table
            .as_ref()
            .or(context)
            .ok_or_else(|| Error::new("missing datum label table"))?;
        let (slot, target) = table.target(label.slot);
        let key = Arc::as_ptr(table) as usize;
        let values = self.cache.0.entry(key).or_insert_with(|| LabelValues {
            _table: Arc::clone(table),
            values: HashMap::new(),
        });
        if let Some(&value) = values.values.get(&slot) {
            return Ok(value);
        }
        let anchor =
            match target {
                Datum::List(items, _) if !items.is_empty() => Some(self.engine.allocate(
                    Object::Pair(Value::Unspecified, Value::Unspecified, self.mutable),
                )),
                Datum::Vector(_) => Some(
                    self.engine
                        .allocate(Object::Vector(Vec::new(), self.mutable)),
                ),
                _ => None,
            };
        if let Some(anchor) = anchor {
            values.values.insert(slot, anchor);
        }
        let value = self.datum(target, Some(table), depth + 1, anchor)?;
        self.cache
            .0
            .get_mut(&key)
            .unwrap()
            .values
            .insert(slot, value);
        Ok(value)
    }
}
