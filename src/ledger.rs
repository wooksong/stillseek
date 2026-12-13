//! The quota ledger. One SQLite file shared by every stillseek process.
//!
//! The ledger is an estimate: it counts what this tool spent. A provider's own
//! "quota exhausted" answer, or a remaining-count it reports, always wins.

use crate::config::Quota;
use anyhow::Result;
use chrono::{DateTime, Datelike, Days, Months, NaiveDate, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::Path;
use std::sync::Mutex;

pub struct Ledger {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Ok,
    Exhausted,
    Cooldown,
    Disabled,
}

#[derive(Debug, Clone)]
pub struct State {
    pub used: u64,
    pub remaining: Option<u64>,
    pub status: Status,
    /// Unix seconds: when an exhausted account refills or a cooldown ends.
    pub until: Option<i64>,
    pub note: Option<String>,
}

const LOCAL_EXHAUSTION: &str = "ledger: not enough quota left";

/// The current quota period: a key that changes when the quota refills, and
/// when that next happens.
pub fn period(quota: &Quota, now: DateTime<Utc>) -> (String, Option<i64>) {
    let today = now.date_naive();
    match *quota {
        Quota::Monthly { reset_day, .. } => {
            let this = clamp_day(today.year(), today.month(), reset_day);
            let start = if this <= today {
                this
            } else {
                let prev = today.checked_sub_months(Months::new(1)).unwrap_or(today);
                clamp_day(prev.year(), prev.month(), reset_day)
            };
            let after = start.checked_add_months(Months::new(1)).unwrap_or(start);
            let next = clamp_day(after.year(), after.month(), reset_day);
            (start.to_string(), Some(midnight(next)))
        }
        Quota::Daily { .. } => {
            let next = today.checked_add_days(Days::new(1)).unwrap_or(today);
            (today.to_string(), Some(midnight(next)))
        }
        Quota::Once { .. } | Quota::Unlimited => ("-".into(), None),
    }
}

fn clamp_day(y: i32, m: u32, d: u32) -> NaiveDate {
    let mut day = d.clamp(1, 31);
    loop {
        if let Some(date) = NaiveDate::from_ymd_opt(y, m, day) {
            return date;
        }
        day -= 1;
    }
}

fn midnight(d: NaiveDate) -> i64 {
    Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
        .timestamp()
}

impl Ledger {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?)
    }

    fn setup(conn: &Connection) -> rusqlite::Result<()> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS account (
                id TEXT PRIMARY KEY,
                period TEXT NOT NULL,
                used INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'ok',
                until INTEGER,
                note TEXT
            );",
        )
    }

    #[cfg(test)]
    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        const WAIT: std::time::Duration = std::time::Duration::from_secs(10);
        conn.busy_timeout(WAIT)?;
        // Switching a new file to WAL needs an exclusive lock, and when other
        // connections are opening the same file SQLite can answer SQLITE_BUSY at
        // once instead of calling the busy handler. Retry for as long as the
        // busy timeout would have waited.
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            match Self::setup(&conn) {
                Ok(()) => break,
                Err(e) if is_busy(&e) && std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Read an account's state, rolling it into the current period first.
    pub fn state(&self, id: &str, quota: &Quota, now: DateTime<Utc>) -> Result<State> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let st = load(&tx, id, quota, now)?;
        tx.commit()?;
        Ok(st)
    }

    /// Spend `cost` if the account can take it. Returns the state seen, and
    /// whether the spend happened.
    pub fn reserve(
        &self,
        id: &str,
        quota: &Quota,
        cost: u64,
        now: DateTime<Utc>,
    ) -> Result<(bool, State)> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let st = load(&tx, id, quota, now)?;
        let ok = st.status == Status::Ok && st.remaining.is_none_or(|r| r >= cost);
        if ok {
            tx.execute(
                "UPDATE account SET used = used + ?2 WHERE id = ?1",
                params![id, cost as i64],
            )?;
        } else if st.status == Status::Ok && st.remaining == Some(0) {
            // A positive balance can still pay for a cheaper operation.
            let (_, next) = period(quota, now);
            set_status(&tx, id, "exhausted", next, Some(LOCAL_EXHAUSTION))?;
        }
        tx.commit()?;
        Ok((ok, st))
    }

    /// Give back a reservation for a call the provider did not bill.
    pub fn refund(&self, id: &str, cost: u64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE account SET used = MAX(0, used - ?2) WHERE id = ?1",
            params![id, cost as i64],
        )?;
        Ok(())
    }

    /// The provider said the quota is gone. Hold the account until it refills.
    pub fn mark_exhausted(
        &self,
        id: &str,
        quota: &Quota,
        now: DateTime<Utc>,
        note: &str,
    ) -> Result<()> {
        let (_, next) = period(quota, now);
        // Unlimited accounts can't be "exhausted"; a 402 there means billing trouble: pause an hour.
        let until = match quota {
            Quota::Unlimited => Some(now.timestamp() + 3600),
            _ => next,
        };
        let conn = self.conn.lock().unwrap();
        set_status(&conn, id, "exhausted", until, Some(note))
    }

    pub fn mark_cooldown(&self, id: &str, secs: u64, now: DateTime<Utc>, note: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        set_status(
            &conn,
            id,
            "cooldown",
            Some(
                now.timestamp()
                    .saturating_add(i64::try_from(secs).unwrap_or(i64::MAX))
                    .min(DateTime::<Utc>::MAX_UTC.timestamp()),
            ),
            Some(note),
        )
    }

    pub fn mark_disabled(&self, id: &str, note: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        set_status(&conn, id, "disabled", None, Some(note))
    }

    /// The provider told us how much is left: trust it over our count.
    pub fn set_remaining(&self, id: &str, quota: &Quota, remaining: u64) -> Result<()> {
        if let Some(amount) = quota.amount() {
            let used = amount.saturating_sub(remaining);
            let conn = self.conn.lock().unwrap();
            conn.execute(
                "UPDATE account SET used = ?2 WHERE id = ?1",
                params![id, used as i64],
            )?;
        }
        Ok(())
    }
}

fn set_status(
    conn: &Connection,
    id: &str,
    status: &str,
    until: Option<i64>,
    note: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE account SET status = ?2, until = ?3, note = ?4 WHERE id = ?1",
        params![id, status, until, note],
    )?;
    Ok(())
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::DatabaseBusy)
}

type Row = (String, i64, String, Option<i64>, Option<String>);

fn load(conn: &Connection, id: &str, quota: &Quota, now: DateTime<Utc>) -> Result<State> {
    let (period_key, _) = period(quota, now);
    conn.execute(
        "INSERT OR IGNORE INTO account (id, period) VALUES (?1, ?2)",
        params![id, period_key],
    )?;
    let row: Option<Row> = conn
        .query_row(
            "SELECT period, used, status, until, note FROM account WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let (stored_period, mut used, mut status, mut until, mut note) =
        row.expect("row inserted above");

    // New period: the quota refilled. Disabled (bad key) stays disabled.
    if stored_period != period_key {
        used = 0;
        if status != "disabled" {
            status = "ok".into();
            until = None;
            note = None;
        }
        conn.execute(
            "UPDATE account SET period = ?2, used = 0, status = ?3, until = ?4, note = ?5 WHERE id = ?1",
            params![id, period_key, status, until, note],
        )?;
    }
    // Older ledgers marked positive balances exhausted after an expensive request.
    // Never lift a provider's explicit rejection based on our local estimate.
    let local_credit_available = status == "exhausted"
        && note.as_deref() == Some(LOCAL_EXHAUSTION)
        && quota.amount().is_none_or(|n| n > used.max(0) as u64);
    let expired = (status == "cooldown" || status == "exhausted")
        && until.is_some_and(|t| t <= now.timestamp());
    if local_credit_available || expired {
        status = "ok".into();
        until = None;
        note = None;
        set_status(conn, id, "ok", None, None)?;
    }

    let used = used.max(0) as u64;
    let status = match status.as_str() {
        "exhausted" => Status::Exhausted,
        "cooldown" => Status::Cooldown,
        "disabled" => Status::Disabled,
        _ => Status::Ok,
    };
    Ok(State {
        used,
        remaining: quota.amount().map(|a| a.saturating_sub(used)),
        status,
        until,
        note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap()
    }

    const MONTHLY: Quota = Quota::Monthly {
        amount: 3,
        reset_day: 1,
    };

    #[test]
    fn period_handles_reset_day_and_short_months() {
        let q = Quota::Monthly {
            amount: 1,
            reset_day: 31,
        };
        let (key, next) = period(&q, at(2026, 2, 15));
        assert_eq!(key, "2026-01-31");
        assert_eq!(
            next,
            Some(midnight(NaiveDate::from_ymd_opt(2026, 2, 28).unwrap()))
        );
        let (key, _) = period(&q, at(2026, 2, 28));
        assert_eq!(key, "2026-02-28");
    }

    #[test]
    fn reserve_spends_until_empty_then_refills_next_month() {
        let l = Ledger::in_memory().unwrap();
        let now = at(2026, 12, 11);
        for _ in 0..3 {
            assert!(l.reserve("t:a", &MONTHLY, 1, now).unwrap().0);
        }
        let (ok, st) = l.reserve("t:a", &MONTHLY, 1, now).unwrap();
        assert!(!ok);
        assert_eq!(st.remaining, Some(0));
        assert_eq!(
            l.state("t:a", &MONTHLY, now).unwrap().status,
            Status::Exhausted
        );
        let next = l.state("t:a", &MONTHLY, at(2027, 1, 2)).unwrap();
        assert_eq!((next.status, next.used), (Status::Ok, 0));
    }

    #[test]
    fn a_large_request_does_not_block_a_cheaper_one() {
        let l = Ledger::in_memory().unwrap();
        let now = at(2026, 12, 11);
        assert!(l.reserve("t:a", &MONTHLY, 2, now).unwrap().0);
        assert!(!l.reserve("t:a", &MONTHLY, 2, now).unwrap().0);
        assert!(l.reserve("t:a", &MONTHLY, 1, now).unwrap().0);
    }

    #[test]
    fn a_refund_reopens_only_a_locally_exhausted_account() {
        let l = Ledger::in_memory().unwrap();
        let now = at(2026, 12, 11);
        assert!(l.reserve("t:a", &MONTHLY, 3, now).unwrap().0);
        assert!(!l.reserve("t:a", &MONTHLY, 1, now).unwrap().0);
        l.refund("t:a", 1).unwrap();
        assert!(l.reserve("t:a", &MONTHLY, 1, now).unwrap().0);
        l.mark_exhausted("t:a", &MONTHLY, now, "HTTP 432").unwrap();
        l.refund("t:a", 1).unwrap();
        assert!(!l.reserve("t:a", &MONTHLY, 1, now).unwrap().0);
    }

    #[test]
    fn refund_and_provider_remaining() {
        let l = Ledger::in_memory().unwrap();
        let now = at(2026, 12, 11);
        l.reserve("t:a", &MONTHLY, 2, now).unwrap();
        l.refund("t:a", 2).unwrap();
        assert_eq!(l.state("t:a", &MONTHLY, now).unwrap().used, 0);
        l.set_remaining("t:a", &MONTHLY, 1).unwrap();
        assert_eq!(l.state("t:a", &MONTHLY, now).unwrap().remaining, Some(1));
    }

    #[test]
    fn cooldown_expires_and_disabled_survives_refill() {
        let l = Ledger::in_memory().unwrap();
        let now = at(2026, 12, 11);
        l.state("t:a", &MONTHLY, now).unwrap();
        l.mark_cooldown("t:a", 60, now, "429").unwrap();
        assert!(!l.reserve("t:a", &MONTHLY, 1, now).unwrap().0);
        let later = now + chrono::Duration::seconds(61);
        assert!(l.reserve("t:a", &MONTHLY, 1, later).unwrap().0);

        l.state("t:b", &MONTHLY, now).unwrap();
        l.mark_disabled("t:b", "401").unwrap();
        assert_eq!(
            l.state("t:b", &MONTHLY, at(2027, 2, 1)).unwrap().status,
            Status::Disabled
        );
    }

    #[test]
    fn processes_share_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("l.db");
        let q = Quota::Once { amount: 50 };
        let now = at(2026, 12, 11);
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let p = path.clone();
                std::thread::spawn(move || {
                    let l = Ledger::open(&p).unwrap();
                    (0..10)
                        .filter(|_| l.reserve("s:x", &q, 1, now).unwrap().0)
                        .count()
                })
            })
            .collect();
        let spent: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(
            spent, 50,
            "exactly the quota, never more, across connections"
        );
    }
}
