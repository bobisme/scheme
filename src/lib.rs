#![forbid(unsafe_code)]

//! An embeddable Scheme bytecode runtime.

mod casefold;
mod compiler;
mod libraries;
mod macros;
pub mod native;
mod numbers;
mod primitives;
mod reader;
mod vm;

pub use libraries::{LibraryNamePart, SourceRequest};
pub use vm::{Engine, HeapStats, Procedure, Value};

/// An error raised while reading, compiling, or running Scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
