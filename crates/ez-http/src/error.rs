use std::fmt;

/// Errors produced by the API client backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// Reading or writing a file failed.
    Io(String),
    /// A `.http` file or environment file could not be understood.
    Parse(String),
    /// A `{{variable}}` could not be resolved (the payload is the expression).
    UnresolvedVariable(String),
    /// The request is malformed (bad URL, bad header, ...).
    InvalidRequest(String),
    /// Connection, TLS or protocol failure.
    Transport(String),
    /// The request did not finish within its timeout.
    Timeout,
    /// The request was cancelled through its [`crate::CancelToken`].
    Cancelled,
    /// An importer (cURL, OpenAPI, Postman) rejected its input.
    Import(String),
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpError::Io(m) => write!(f, "I/O error: {m}"),
            HttpError::Parse(m) => write!(f, "parse error: {m}"),
            HttpError::UnresolvedVariable(v) => write!(f, "unresolved variable {{{{{v}}}}}"),
            HttpError::InvalidRequest(m) => write!(f, "invalid request: {m}"),
            HttpError::Transport(m) => write!(f, "request failed: {m}"),
            HttpError::Timeout => write!(f, "request timed out"),
            HttpError::Cancelled => write!(f, "request cancelled"),
            HttpError::Import(m) => write!(f, "import failed: {m}"),
        }
    }
}

impl std::error::Error for HttpError {}

impl HttpError {
    pub(crate) fn io(path: &std::path::Path, err: std::io::Error) -> Self {
        HttpError::Io(format!("{}: {err}", path.display()))
    }
}
