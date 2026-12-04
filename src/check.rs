use std::fmt;

use crate::{Error, SourceLocation, reader};

/// Stable codes from the reader-only syntax check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReadErrorCode {
    InvalidDatum,
    UnexpectedCloseParen,
    UnclosedList,
    UnclosedVector,
    UnclosedBytevector,
    UnclosedString,
    UnclosedIdentifier,
    UnclosedBlockComment,
    InvalidEscape,
}

impl ReadErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidDatum => "invalid-datum",
            Self::UnexpectedCloseParen => "unexpected-close-paren",
            Self::UnclosedList => "unclosed-list",
            Self::UnclosedVector => "unclosed-vector",
            Self::UnclosedBytevector => "unclosed-bytevector",
            Self::UnclosedString => "unclosed-string",
            Self::UnclosedIdentifier => "unclosed-identifier",
            Self::UnclosedBlockComment => "unclosed-block-comment",
            Self::InvalidEscape => "invalid-escape",
        }
    }

    /// The closing delimiter for a form that remained open at end of input.
    pub fn expected_closer(self) -> Option<&'static str> {
        match self {
            Self::UnclosedList | Self::UnclosedVector | Self::UnclosedBytevector => Some(")"),
            Self::UnclosedString => Some("\""),
            Self::UnclosedIdentifier => Some("|"),
            Self::UnclosedBlockComment => Some("|#"),
            _ => None,
        }
    }
}

/// A reader diagnostic from [check_syntax].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    error: Error,
    code: ReadErrorCode,
    end_of_input: Option<SourceLocation>,
}

impl SyntaxError {
    #[cold]
    fn new(error: Error, source: &str) -> Self {
        use ReadErrorCode::*;
        let code = match error.message() {
            reader::UNEXPECTED_CLOSE_PAREN => UnexpectedCloseParen,
            reader::UNCLOSED_LIST => UnclosedList,
            reader::UNCLOSED_VECTOR => UnclosedVector,
            reader::UNCLOSED_BYTEVECTOR => UnclosedBytevector,
            reader::UNCLOSED_BLOCK_COMMENT => UnclosedBlockComment,
            reader::UNCLOSED_TEXT => match error.location() {
                Some(location) if source.as_bytes().get(location.byte_offset) == Some(&b'|') => {
                    UnclosedIdentifier
                }
                _ => UnclosedString,
            },
            reader::INVALID_ESCAPE | reader::INVALID_HEX_ESCAPE | reader::UNCLOSED_HEX_ESCAPE => {
                InvalidEscape
            }
            _ => InvalidDatum,
        };
        Self {
            error,
            code,
            end_of_input: code
                .expected_closer()
                .map(|_| SourceLocation::at(source, source.len())),
        }
    }

    pub fn code(&self) -> ReadErrorCode {
        self.code
    }

    pub fn message(&self) -> &str {
        self.error.message()
    }

    pub fn location(&self) -> Option<SourceLocation> {
        self.error.location()
    }

    /// The position where input ended while reading an unclosed form.
    pub fn end_of_input(&self) -> Option<SourceLocation> {
        self.end_of_input
    }
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for SyntaxError {}

/// Read datums without creating an engine or evaluating the source.
pub fn check_syntax(source: &str) -> Result<(), SyntaxError> {
    let mut position = 0;
    let mut fold_case = false;
    loop {
        let (datum, consumed, next_fold_case) = reader::read_next(source, position, fold_case)
            .map_err(|error| SyntaxError::new(error, source))?;
        if datum.is_none() {
            return Ok(());
        }
        position += consumed;
        fold_case = next_fold_case;
    }
}
