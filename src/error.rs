use std::fmt;

/// The phase or boundary that produced a Scheme diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// Source could not be read as a Scheme datum.
    Read,
    /// A datum could not be compiled as Scheme code.
    Syntax,
    /// A library or include could not be resolved or declared.
    Library,
    /// An error while running code or calling a procedure.
    Runtime,
    /// A Rust callback or source resolver returned an error.
    Host,
    /// Evaluation reached the engine's instruction limit.
    InstructionLimit,
}

/// A position in UTF-8 source. The byte offset is zero-based. Line and column
/// are one-based, and columns count Unicode scalar values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceLocation {
    pub byte_offset: usize,
    pub line: usize,
    pub column: usize,
}

impl SourceLocation {
    #[inline]
    pub(crate) fn at(source: &str, byte_offset: usize) -> Self {
        let mut line = 1;
        let mut column = 1;
        let mut chars = source[..byte_offset].chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' | '\n' => {
                    if ch == '\r' {
                        chars.next_if_eq(&'\n');
                    }
                    line += 1;
                    column = 1;
                }
                _ => column += 1,
            }
        }
        Self {
            byte_offset,
            line,
            column,
        }
    }
}

/// An error raised while reading, compiling, or running Scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(Box<Diagnostic>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Diagnostic {
    message: String,
    kind: ErrorKind,
    source_name: Option<String>,
    location: Option<SourceLocation>,
}

impl Error {
    /// Create an error message. The engine classifies errors returned by host
    /// callbacks as [`ErrorKind::Host`].
    #[cold]
    pub fn new(message: impl Into<String>) -> Self {
        Self::new_kind(ErrorKind::Runtime, message)
    }

    #[cold]
    pub(crate) fn new_kind(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self(Box::new(Diagnostic {
            message: message.into(),
            kind,
            source_name: None,
            location: None,
        }))
    }

    pub fn kind(&self) -> ErrorKind {
        self.0.kind
    }

    /// The diagnostic message without any source name or position prefix.
    pub fn message(&self) -> &str {
        &self.0.message
    }

    /// The caller-supplied name, or the name of an included source or library.
    pub fn source_name(&self) -> Option<&str> {
        self.0.source_name.as_deref()
    }

    pub fn location(&self) -> Option<SourceLocation> {
        self.0.location
    }

    pub(crate) fn with_default_kind(mut self, kind: ErrorKind) -> Self {
        if self.kind() == ErrorKind::Runtime {
            self.0.kind = kind;
        }
        self
    }

    #[cold]
    pub(crate) fn with_source_name(mut self, name: &str) -> Self {
        if self.0.source_name.is_none() {
            self.0.source_name = Some(name.to_owned());
        }
        self
    }

    #[cold]
    pub(crate) fn at(mut self, source: &str, byte_offset: usize) -> Self {
        if self.0.location.is_none() {
            self.0.location = Some(SourceLocation::at(source, byte_offset));
        }
        self
    }

    #[cold]
    pub(crate) fn in_operation(mut self, name: &str) -> Self {
        self.0.message = format!("{name}: {}", self.message());
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(source) = self.source_name() {
            write!(f, "{source}:")?;
            if self.location().is_none() {
                f.write_str(" ")?;
            }
        }
        if let Some(location) = self.location() {
            write!(f, "{}:{}: ", location.line, location.column)?;
        }
        f.write_str(self.message())
    }
}

impl std::error::Error for Error {}
