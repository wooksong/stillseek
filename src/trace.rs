//! Routing decisions shared by CLI and MCP. Never put raw provider or key errors here.
use crate::ledger::{State, Status};
use crate::signal::{CallErr, Signal};
use serde::Serialize;
use std::fmt;

#[derive(Debug, Serialize)]
/// One routing decision. A skip does not make a provider request.
pub struct Attempt {
    pub provider: &'static str,
    pub account: String,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[non_exhaustive]
/// Result of evaluating an account, in the same order as the routing decisions.
pub enum Outcome {
    Success,
    Empty,
    Skipped {
        source: Source,
        reason: SkipReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<String>,
        #[serde(flatten)]
        budget: Option<Budget>,
    },
    Failed {
        source: Source,
        reason: Failure,
        #[serde(skip_serializing_if = "Option::is_none")]
        http_status: Option<u16>,
    },
}

#[derive(Debug, Serialize)]
/// Local cost compared with the remaining configured allowance.
pub struct Budget {
    pub required: u64,
    pub remaining: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "snake_case")]
/// Evidence that led to a failure or skip.
pub enum Source {
    ProviderResponse,
    CachedState,
    LocalEstimate,
    Local,
    Transport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "snake_case")]
/// Reason for bypassing an account before dispatch.
pub enum SkipReason {
    QuotaExhausted,
    InsufficientCredits,
    Cooldown,
    Disabled,
    KeyUnavailable,
    LedgerUnavailable,
    ProviderSkipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[non_exhaustive]
#[serde(rename_all = "snake_case")]
/// Classified failure of a request, without the raw provider response.
pub enum Failure {
    QuotaExhausted,
    RateLimited,
    LimitUnknown,
    AccessDenied,
    KeyRejected,
    RequestRejected,
    ProviderError,
    NetworkError,
    Timeout,
    Cancelled,
    InvalidResponse,
    FetchFailed,
}

impl Outcome {
    pub(crate) fn local_skip(reason: SkipReason) -> Self {
        Self::Skipped {
            source: Source::Local,
            reason,
            until: None,
            budget: None,
        }
    }

    /// Use the state from the reservation transaction, not the earlier sort snapshot.
    pub(crate) fn denied(state: &State, required: u64) -> Self {
        let reason = match state.status {
            Status::Ok => {
                let remaining = state
                    .remaining
                    .expect("denied reservation on a finite account");
                return Self::Skipped {
                    source: Source::LocalEstimate,
                    reason: if remaining == 0 {
                        SkipReason::QuotaExhausted
                    } else {
                        SkipReason::InsufficientCredits
                    },
                    until: None,
                    budget: Some(Budget {
                        required,
                        remaining,
                    }),
                };
            }
            Status::Exhausted => SkipReason::QuotaExhausted,
            Status::Cooldown => SkipReason::Cooldown,
            Status::Disabled => SkipReason::Disabled,
        };
        Self::Skipped {
            source: Source::CachedState,
            reason,
            until: state
                .until
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                .map(|t| t.to_rfc3339()),
            budget: None,
        }
    }

    pub(crate) fn failure(signal: Signal, err: &CallErr) -> Self {
        let (source, http_status) = match err {
            CallErr::Http { status, .. } => (Source::ProviderResponse, Some(*status)),
            CallErr::Transport | CallErr::Timeout => (Source::Transport, None),
            CallErr::Decode => (Source::ProviderResponse, None),
            CallErr::Unsupported => (Source::Local, None),
        };
        let reason = match signal {
            Signal::AccessDenied => Failure::AccessDenied,
            Signal::Limited(_) => Failure::LimitUnknown,
            Signal::Exhausted
            | Signal::ExhaustedFor(_)
            | Signal::KeyExhausted
            | Signal::TopUpRequired => Failure::QuotaExhausted,
            Signal::RateLimited(_) => Failure::RateLimited,
            Signal::AuthFailed => Failure::KeyRejected,
            Signal::ClientError => Failure::RequestRejected,
            Signal::Transient => match err {
                CallErr::Timeout | CallErr::Http { status: 408, .. } => Failure::Timeout,
                CallErr::Transport => Failure::NetworkError,
                CallErr::Decode => Failure::InvalidResponse,
                _ => Failure::ProviderError,
            },
        };
        Self::Failed {
            source,
            reason,
            http_status,
        }
    }
}

impl Attempt {
    pub(crate) fn plain_http(success: bool) -> Self {
        let outcome = if success {
            Outcome::Success
        } else {
            Outcome::Failed {
                source: Source::Local,
                reason: Failure::FetchFailed,
                http_status: None,
            }
        };
        Self {
            provider: "plain-http",
            account: "plain-http".into(),
            outcome,
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Success => write!(f, "success"),
            Self::Empty => write!(f, "no usable results"),
            Self::Skipped {
                reason,
                until,
                budget,
                ..
            } => {
                let message = match reason {
                    SkipReason::QuotaExhausted => "quota exhausted",
                    SkipReason::InsufficientCredits => "insufficient quota",
                    SkipReason::Cooldown => "cooling down",
                    SkipReason::Disabled => "account disabled",
                    SkipReason::KeyUnavailable => "key unavailable",
                    SkipReason::LedgerUnavailable => "ledger unavailable",
                    SkipReason::ProviderSkipped => "provider already tried",
                };
                write!(f, "skipped: {message}")?;
                if let Some(b) = budget {
                    write!(
                        f,
                        " ({} required, {} remaining, estimated)",
                        b.required, b.remaining
                    )?;
                }
                if let Some(t) = until {
                    write!(f, " until {t}")?;
                }
                Ok(())
            }
            Self::Failed {
                reason,
                http_status,
                ..
            } => {
                let message = match reason {
                    Failure::QuotaExhausted => "quota exhausted",
                    Failure::RateLimited => "rate limited",
                    Failure::LimitUnknown => "limit reached (cause unknown)",
                    Failure::AccessDenied => "access denied",
                    Failure::KeyRejected => "key rejected",
                    Failure::RequestRejected => "request rejected",
                    Failure::ProviderError => "provider error",
                    Failure::NetworkError => "network error",
                    Failure::Timeout => "timeout",
                    Failure::Cancelled => "cancelled",
                    Failure::InvalidResponse => "invalid response",
                    Failure::FetchFailed => "direct fetch failed",
                };
                write!(f, "{message}")?;
                if let Some(code) = http_status {
                    write!(f, " (HTTP {code})")?;
                }
                Ok(())
            }
        }
    }
}

/// A successful route ends with the winning account, already named in the header.
#[cfg(feature = "cli")]
pub fn route(attempts: &[Attempt], verbose: bool) -> String {
    let mut result = String::new();
    let Some((last, previous)) = attempts.split_last() else {
        return result;
    };
    if verbose {
        for a in attempts {
            result.push_str(&format!("\n  {} → {}", a.account, a.outcome));
        }
    } else if let Some(first) = previous.first() {
        result.push_str(&format!("\n  {} → {}", first.account, first.outcome));
        if previous.len() > 1 {
            result.push_str(&format!(" (+{} more)", previous.len() - 1));
        }
    }
    debug_assert!(matches!(last.outcome, Outcome::Success));
    result
}
