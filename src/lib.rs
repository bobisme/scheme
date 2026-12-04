#![forbid(unsafe_code)]

//! An embeddable Scheme bytecode runtime.

mod casefold;
mod check;
mod compiler;
mod error;
mod libraries;
mod macros;
pub mod native;
mod numbers;
mod primitives;
mod reader;
mod vm;

pub use check::{ReadErrorCode, SyntaxError, check_syntax};
pub use error::{Error, ErrorKind, SourceLocation};
pub use libraries::{LibraryNamePart, SourceRequest};
pub use vm::{Engine, HeapStats, Procedure, Value};

pub type Result<T> = std::result::Result<T, Error>;
