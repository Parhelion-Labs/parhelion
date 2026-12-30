use crate::rpc::get_ledger_entries::MAX_KEYS_PER_REQUEST;

/// Errors returned by [`RpcClient`](super::RpcClient).
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The request could not be sent, or the response could not be read.
    #[error("HTTP error calling {method}: {source}")]
    Http {
        method: &'static str,
        /// The provider called.
        url: String,
        source: reqwest::Error,
    },

    /// The server answered with a JSON-RPC error object.
    #[error("RPC error from {method} ({code}): {message}")]
    Rpc {
        method: &'static str,
        code: i64,
        message: String,
    },

    /// The response was well-formed JSON but not a valid result for the method.
    #[error("invalid response from {method}: {reason}")]
    InvalidResponse {
        method: &'static str,
        reason: String,
    },

    /// A ledger key or entry could not be encoded or decoded.
    #[error("XDR error: {0}")]
    Xdr(#[from] crate::xdr::Error),

    /// More keys were requested than one call accepts.
    #[error("{0} keys requested, at most {MAX_KEYS_PER_REQUEST} per request")]
    TooManyKeys(usize),
}

/// Why the provider could not serve a call, when the provider itself is to blame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderFailure {
    /// HTTP 429 Too Many Requests.
    RateLimited,
    /// No answer within the request timeout.
    TimedOut,
    /// No connection could be made.
    Unreachable,
    /// Any other HTTP error status, such as 503.
    Status(u16),
}

impl Error {
    pub fn provider_failure(&self) -> Option<ProviderFailure> {
        let Error::Http { source, .. } = self else {
            return None;
        };
        if let Some(status) = source.status() {
            return Some(if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                ProviderFailure::RateLimited
            } else {
                ProviderFailure::Status(status.as_u16())
            });
        }
        if source.is_timeout() {
            Some(ProviderFailure::TimedOut)
        } else if source.is_connect() {
            Some(ProviderFailure::Unreachable)
        } else {
            None
        }
    }

    /// One line for the user when the provider is to blame: what happened, and how to switch
    /// providers, with `--rpc-url` or the environment variable `url_variable` if there is one.
    /// Every surface that reports a provider failure uses it, so they all read the same.
    pub fn provider_message(&self, url_variable: Option<&str>) -> Option<String> {
        let Error::Http { url, .. } = self else {
            return None;
        };
        let (what, first) = match self.provider_failure()? {
            ProviderFailure::RateLimited => (
                "is limiting requests (HTTP 429)".to_owned(),
                "Wait and retry",
            ),
            ProviderFailure::TimedOut => ("did not answer in time".to_owned(), "Retry"),
            ProviderFailure::Unreachable => (
                "could not be reached".to_owned(),
                "Check the URL and your connection",
            ),
            ProviderFailure::Status(status) => (format!("answered HTTP {status}"), "Retry later"),
        };
        let switch = match url_variable {
            Some(variable) => format!("pass --rpc-url <URL> or set {variable}"),
            None => "pass --rpc-url <URL>".to_owned(),
        };
        Some(format!(
            "the RPC provider {url} {what}. {first}, or use another provider: {switch}"
        ))
    }
}

/// Result alias for this module.
pub type Result<T, E = Error> = std::result::Result<T, E>;
