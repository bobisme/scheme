use crate::{Error, Result, primitives::Primitive};

use super::{Engine, Function, Op, Operand, PACKED_PAIR, Reg, Value, dynamic::Instruction};

pub(super) fn search_function(association: bool) -> Function {
    const KEY: Reg = 0;
    const LIST: Reg = 1;
    const COMPARE: Reg = 2;
    const FAST: Reg = 3;
    const ARG_KEY: Reg = 4;
    const ARG_ELEMENT: Reg = 5;
    const CANDIDATE: Reg = 6;
    const TEST: Reg = 7;

    let candidate = if association {
        Op::Unary(CANDIDATE, Primitive::Car, Operand::Register(LIST))
    } else {
        Op::Copy(CANDIDATE, LIST)
    };
    // The comparator runs in its own VM frame. A continuation captured there
    // can restore the cursor, the original arguments, and the pending result.
    Function {
        code: vec![
            Op::Copy(ARG_KEY, KEY),
            Op::Unary(TEST, Primitive::Null, Operand::Register(LIST)),
            Op::JumpTrue(TEST, 9),
            candidate,
            Op::Unary(ARG_ELEMENT, Primitive::Car, Operand::Register(CANDIDATE)),
            Op::Call(TEST, COMPARE, ARG_KEY, 2),
            Op::JumpTrue(TEST, 10),
            Op::Dynamic(Instruction::AdvanceList(LIST, FAST)),
            Op::Jump(1),
            Op::Constant(CANDIDATE, Value::Boolean(false)),
            Op::Return(CANDIDATE),
        ],
        slots: 8,
        arity: 4,
        rest: false,
        captures: Vec::new(),
        locals: Vec::new(),
        continuation_cells: Vec::new(),
        typed: None,
        scalar: false,
    }
}

impl Engine {
    pub(crate) fn make_list(&mut self, count: usize, fill: Value) -> Result<Value> {
        let additional = if self.temporary.is_some() {
            count
        } else {
            count.saturating_sub(self.free_objects.len())
        };
        let too_large = || Error::new("list too large");
        let end = self
            .objects
            .len()
            .checked_add(additional)
            .ok_or_else(too_large)?;
        if end > PACKED_PAIR as usize {
            return Err(too_large());
        }
        self.objects
            .try_reserve(additional)
            .map_err(|_| too_large())?;
        self.generations
            .try_reserve(end.saturating_sub(self.generations.len()))
            .map_err(|_| too_large())?;
        Ok(self.list(std::iter::repeat_n(fill, count)))
    }

    pub(crate) fn copy_list(&mut self, list: Value) -> Result<Value> {
        let mut items = Vec::new();
        let mut cursor = list;
        let mut fast = list;
        while let Ok((head, next)) = self.pair(cursor) {
            fast = self.list_fast_cursor(next, fast)?;
            items.push(head);
            cursor = next;
        }
        Ok(items
            .into_iter()
            .rfold(cursor, |tail, value| self.cons(value, tail)))
    }

    pub(super) fn list_fast_cursor(&self, next: Value, fast: Value) -> Result<Value> {
        let fast = self
            .pair(fast)
            .and_then(|(_, next)| self.pair(next))
            .map_or(Value::Nil, |(_, next)| next);
        if next != Value::Nil && next == fast {
            return Err(Error::new("expected an acyclic list"));
        }
        Ok(fast)
    }
}
