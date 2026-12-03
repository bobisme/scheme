//! Ahead-of-time Rust emission for standalone, first-order Scheme programs.
//!
//! This backend accepts a subset of the interpreter's language and rejects
//! unsupported forms before emitting code. The emitted program links normally
//! with a Rust host. No native code is loaded dynamically.

mod emit;

pub use emit::emit_rust;

use crate::{Error, Result};

/// The values supported by emitted programs. Input lists are immutable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value<'a> {
    Integer(i64),
    Boolean(bool),
    List(&'a [i32]),
    Vector(usize),
    Unspecified,
}

impl Value<'_> {
    #[inline]
    pub fn integer(self) -> Result<i64> {
        match self {
            Self::Integer(value) => Ok(value),
            _ => Err(Error::new("expected an exact integer")),
        }
    }

    #[inline]
    pub fn truthy(self) -> bool {
        self != Self::Boolean(false)
    }

    #[inline]
    pub fn car(self) -> Result<Self> {
        match self {
            Self::List([first, ..]) => Ok(Self::Integer(i64::from(*first))),
            _ => Err(Error::new("expected a pair")),
        }
    }

    #[inline]
    pub fn cdr(self) -> Result<Self> {
        match self {
            Self::List([_, rest @ ..]) => Ok(Self::List(rest)),
            _ => Err(Error::new("expected a pair")),
        }
    }
}

pub type Host = fn(i32, i32) -> i32;

/// Per-invocation storage for mutable vectors and statically named host imports.
#[derive(Default)]
pub struct Context<'a> {
    vectors: Vec<Vec<Value<'a>>>,
}

impl<'a> Context<'a> {
    #[inline]
    pub fn make_vector(&mut self, size: Value<'a>, value: Value<'a>) -> Result<Value<'a>> {
        let size = index(size)?;
        let mut vector = Vec::new();
        vector
            .try_reserve_exact(size)
            .map_err(|_| Error::new("vector too large"))?;
        vector.resize(size, value);
        let handle = self.vectors.len();
        self.vectors.push(vector);
        Ok(Value::Vector(handle))
    }

    #[inline]
    pub fn vector_ref(&self, vector: Value<'a>, position: Value<'a>) -> Result<Value<'a>> {
        let position = index(position)?;
        let Value::Vector(handle) = vector else {
            return Err(Error::new("expected a vector"));
        };
        self.vectors
            .get(handle)
            .and_then(|v| v.get(position))
            .copied()
            .ok_or_else(|| Error::new("vector index out of range"))
    }

    #[inline]
    pub fn vector_set(
        &mut self,
        vector: Value<'a>,
        position: Value<'a>,
        value: Value<'a>,
    ) -> Result<Value<'a>> {
        let position = index(position)?;
        let Value::Vector(handle) = vector else {
            return Err(Error::new("expected a vector"));
        };
        let slot = self
            .vectors
            .get_mut(handle)
            .and_then(|v| v.get_mut(position))
            .ok_or_else(|| Error::new("vector index out of range"))?;
        *slot = value;
        Ok(Value::Unspecified)
    }
}

#[inline]
fn index(value: Value<'_>) -> Result<usize> {
    usize::try_from(value.integer()?).map_err(|_| Error::new("expected a nonnegative index"))
}

#[inline]
pub fn host_argument(value: Value<'_>) -> Result<i32> {
    i32::try_from(value.integer()?).map_err(|_| Error::new("expected a 32-bit exact integer"))
}

#[inline]
pub fn modulo(left: i64, right: i64) -> Result<i64> {
    crate::primitives::floor_rem(left, right)
}

#[inline]
pub fn remainder(left: i64, right: i64) -> Result<i64> {
    crate::primitives::trunc_rem(left, right)
}

#[cold]
pub fn overflow() -> Error {
    Error::new("integer overflow")
}
