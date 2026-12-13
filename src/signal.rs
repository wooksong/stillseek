//! What a provider's failure means for the pool.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// Quota or credits are gone: hold the account until it refills.
    Exhausted,
    /// The quota window has an explicit reset delay.
    ExhaustedFor(u64),
    /// Access was denied, not necessarily because a key was revoked.
    AccessDenied,
    /// Ambiguous capacity or balance limit. Rest briefly without inferring either.
    Limited(Option<u64>),
    /// The provider may be limiting this key rather than the entire account.
    KeyExhausted,
    /// The provider explicitly forbids retrying before a top-up.
    TopUpRequired,
    /// Too fast: rest this account, try another one.
    RateLimited(Option<u64>),
    /// Bad or revoked key: take the account out.
    AuthFailed,
    /// Provider trouble (5xx, timeout, unreadable reply): try another provider.
    Transient,
    /// The request itself is wrong (bad query, bad URL): stop and report.
    ClientError,
}

/// An error from one provider call.
#[derive(Clone)]
pub enum CallErr {
    Http {
        status: u16,
        retry_after: Option<u64>,
        body: String,
    },
    Timeout,
    Transport,
    Decode,
    /// The provider has no such endpoint (e.g. no fetch).
    Unsupported,
}

impl std::fmt::Debug for CallErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::fmt::Display for CallErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallErr::Http { status, .. } => write!(f, "HTTP {status}"),
            CallErr::Timeout => write!(f, "timeout"),
            CallErr::Transport => write!(f, "network error"),
            CallErr::Decode => write!(f, "unreadable reply"),
            CallErr::Unsupported => write!(f, "not supported"),
        }
    }
}

/// The rule every provider starts from.
pub fn by_status(status: u16, retry_after: Option<u64>) -> Signal {
    match status {
        401 => Signal::AuthFailed,
        // A missing feature, disabled response format or proxy can also return 403.
        403 => Signal::AccessDenied,
        402 => Signal::Exhausted,
        429 => Signal::RateLimited(retry_after),
        300..=399 | 408 | 500..=599 => Signal::Transient,
        _ => Signal::ClientError,
    }
}

pub fn default_classify(e: &CallErr) -> Signal {
    match e {
        CallErr::Http {
            status,
            retry_after,
            ..
        } => by_status(*status, *retry_after),
        CallErr::Timeout | CallErr::Transport | CallErr::Decode | CallErr::Unsupported => {
            Signal::Transient
        }
    }
}
