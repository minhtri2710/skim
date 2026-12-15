//! Errors of the read and analysis operations, by the class the CLI maps to an exit code
//! (failureExitCode): usage and target errors exit 2, everything else 1.

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A command line the CLI does not accept (UsageError).
    #[error("{0}")]
    Usage(String),
    /// A target, file or range that names nothing in the index (TargetError).
    #[error("{0}")]
    Target(String),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn target<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Target(message.into()))
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error::Other(s)
    }
}

impl From<crate::store::StoreError> for Error {
    fn from(e: crate::store::StoreError) -> Self {
        Error::Other(e.to_string())
    }
}

impl From<crate::git::GitError> for Error {
    fn from(e: crate::git::GitError) -> Self {
        Error::Other(e.to_string())
    }
}
