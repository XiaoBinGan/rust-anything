//! JS errors: what the original throws, with its class, for the bindings to rethrow.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Error,
    TypeError,
    RangeError,
    SyntaxError,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsError {
    pub kind: Kind,
    pub message: String,
}

pub type JsResult<T> = Result<T, JsError>;

impl JsError {
    pub fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn type_error(message: impl Into<String>) -> Self {
        Self::new(Kind::TypeError, message)
    }

    pub fn range(message: impl Into<String>) -> Self {
        Self::new(Kind::RangeError, message)
    }

    pub fn syntax(message: impl Into<String>) -> Self {
        Self::new(Kind::SyntaxError, message)
    }
}

impl fmt::Display for JsError {
    /// `TypeError: message`, which the bindings turn back into a `TypeError`; a plain `Error`
    /// is its message alone.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            Kind::Error => write!(f, "{}", self.message),
            Kind::TypeError => write!(f, "TypeError: {}", self.message),
            Kind::RangeError => write!(f, "RangeError: {}", self.message),
            Kind::SyntaxError => write!(f, "SyntaxError: {}", self.message),
        }
    }
}

impl From<JsError> for String {
    fn from(e: JsError) -> Self {
        e.to_string()
    }
}
