use crate::USAGE;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{USAGE}")]
    Usage,
    #[error("{0} must be set")]
    Unset(&'static str),
    /// Bot API URLs carry the bot token, so `without_url()` strips it before logging.
    #[error("{0}")]
    Http(reqwest::Error),
    #[error("the Bot API refused {method}: {description}")]
    Refused {
        method: &'static str,
        description: String,
    },
    #[error("Telegram would not hand over the file ({0})")]
    Download(reqwest::StatusCode),
    #[error("{0} took too long")]
    TimedOut(&'static str),
    #[error("the bridge could not keep the file while it downloaded: {0}")]
    Spool(std::io::Error),
    #[error("that file is larger than the 5 GiB the large-file store takes")]
    TooBig,
    #[error("the large-file store {0}")]
    Store(String),
    #[error("the core refused the message: {0}")]
    Core(String),
    #[error("receipts file: {0}")]
    Receipts(#[from] std::io::Error),
}

impl Error {
    pub(crate) fn http(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}
