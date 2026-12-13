//! One cancellation token and absolute deadline per CLI command or MCP call.
use crate::pool::{ErrorCode, PoolError};
use crate::trace::{Failure, Outcome, Source};
use std::time::Duration;
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;

pub struct Operation {
    end: Instant,
    cancel: CancellationToken,
}

impl Operation {
    pub fn new(seconds: u64, cancel: CancellationToken) -> Self {
        Self {
            end: Instant::now() + Duration::from_secs(seconds),
            cancel,
        }
    }

    pub fn cli(seconds: u64) -> Self {
        let op = Self::new(seconds, CancellationToken::new());
        let cancel = op.cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        });
        op
    }

    pub fn check(&self) -> Result<(), Stop> {
        if self.cancel.is_cancelled() {
            Err(Stop::Cancelled)
        } else if Instant::now() >= self.end {
            Err(Stop::Deadline)
        } else {
            Ok(())
        }
    }

    pub async fn wait<T>(&self, work: impl Future<Output = T>) -> Result<T, Stop> {
        self.check()?;
        tokio::select! {
            biased;
            _=self.cancel.cancelled()=>Err(Stop::Cancelled),
            _=sleep_until(self.end)=>Err(Stop::Deadline),
            result=work=>Ok(result),
        }
    }
}

#[derive(Clone, Copy)]
pub enum Stop {
    Cancelled,
    Deadline,
}

impl Stop {
    pub fn outcome(self) -> Outcome {
        Outcome::Failed {
            source: Source::Local,
            reason: match self {
                Self::Cancelled => Failure::Cancelled,
                Self::Deadline => Failure::Timeout,
            },
            http_status: None,
        }
    }
}

impl From<Stop> for PoolError {
    fn from(reason: Stop) -> Self {
        match reason {
            Stop::Cancelled => PoolError::new(ErrorCode::Cancelled, "operation cancelled"),
            Stop::Deadline => {
                PoolError::new(ErrorCode::DeadlineExceeded, "operation deadline exceeded")
            }
        }
    }
}
