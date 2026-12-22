//! Errors from the virtual filesystem. Adapters map these to OS codes.
//! The window never shows these strings.

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VfsError {
    #[error("no such file or directory")]
    NotFound,
    #[error("file exists")]
    Exists,
    #[error("directory not empty")]
    NotEmpty,
    #[error("is a directory")]
    IsDir,
    #[error("not a directory")]
    NotDir,
    #[error("this drive is read-only")]
    ReadOnly,
    #[error("saving is paused until the account has funds")]
    LowBalance,
    #[error("invalid path")]
    Invalid,
    #[error("the drive is closed")]
    Closed,
    #[error("sync anchor expired")]
    AnchorExpired,
    #[error("{0}")]
    Message(String),
}

impl VfsError {
    pub fn is_payment_required(text: &str) -> bool {
        let lower = text.to_lowercase();
        lower.contains("402")
            || lower.contains("payment_required")
            || lower.contains("insufficient balance")
            || lower.contains("not enough funds")
            || lower.contains("top up")
            || lower.contains("too low")
    }
}

pub type Result<T> = std::result::Result<T, VfsError>;
