use super::{Engine, Object, ObjectRef, Reg, Value};
use crate::{Error, Result};

#[derive(Clone, Copy)]
pub(crate) enum RecordAction {
    Construct { first: Reg, count: Reg },
    Predicate,
    Access(Reg),
    Mutate(Reg),
}

impl Engine {
    pub(super) fn record_action(
        &mut self,
        base: usize,
        kind: ObjectRef,
        action: RecordAction,
    ) -> Result<Value> {
        // Accessors and mutators are ordinary fixed-arity procedures. Their
        // arguments begin at the base of the frame.
        let record = self.registers[base];
        match action {
            RecordAction::Construct { first, count } => {
                let first = base + usize::from(first);
                let fields = self.registers[first..first + usize::from(count)].into();
                Ok(self.allocate(Object::Record(kind, fields)))
            }
            RecordAction::Predicate => Ok(Value::Boolean(matches!(
                self.object(record),
                Ok(Object::Record(actual, _)) if *actual == kind
            ))),
            RecordAction::Access(field) => match self.object(record) {
                Ok(Object::Record(actual, fields)) if *actual == kind => {
                    Ok(fields[usize::from(field)])
                }
                _ => Err(wrong_record()),
            },
            RecordAction::Mutate(field) => {
                let value = self.registers[base + 1];
                match self.object_mut(record) {
                    Ok(Object::Record(actual, fields)) if *actual == kind => {
                        fields[usize::from(field)] = value;
                        Ok(Value::Unspecified)
                    }
                    _ => Err(wrong_record()),
                }
            }
        }
    }
}

fn wrong_record() -> Error {
    Error::new("expected a record of the declared type")
}
