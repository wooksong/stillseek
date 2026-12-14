//! The quota ledger. One SQLite file shared by every stillseek process.
//!
//! Local limits count reservations. Provider snapshots are observations, never refunds.

mod retry;
use crate::config::Quota;
use crate::signal::Signal;
use anyhow::Result;
use chrono::{DateTime, Datelike, Days, Months, NaiveDate, TimeZone, Utc};
pub use retry::fingerprint;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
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
    pub requests: u64,
    pub uncertain: u64,
    pub balances: Vec<Balance>,
    holds: Vec<retry::Restriction>,
    pub remaining: Option<u64>,
    pub status: Status,
    /// Unix seconds: when an exhausted account refills or a cooldown ends.
    pub until: Option<i64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Optional, possibly stale provider observation. Compare only like units and scopes.
pub struct Balance {
    pub scope: String,
    pub unit: String,
    pub remaining: serde_json::Number,
    pub source: String,
    pub observed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<String>,
}

impl Balance {
    pub(crate) fn response(id: &str, remaining: u64, now: DateTime<Utc>) -> Self {
        let (scope, unit) = if id.starts_with("brave:") {
            ("subscription_month", "requests")
        } else {
            ("organization", "credits")
        };
        Self {
            scope: scope.into(),
            unit: unit.into(),
            remaining: remaining.into(),
            source: "provider_response".into(),
            observed_at: now.to_rfc3339(),
            reset_at: None,
        }
    }
}

/// A single-use handle. Only its owner can settle this request.
#[derive(Debug)]
pub struct Reservation {
    id: String,
    serial: i64,
    key: Vec<u8>,
}

pub enum Settlement {
    /// Cancelled before the provider future was polled. No attempt took place.
    NotSent,
    Success(Option<u64>),
    Failed(Signal, String),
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
        conn.execute_batch(retry::SCHEMA)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS account (
                id TEXT PRIMARY KEY,
                period TEXT NOT NULL,
                used INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'ok',
                until INTEGER,
                note TEXT
            );
            CREATE TABLE IF NOT EXISTS meter (
                id TEXT PRIMARY KEY,
                requests INTEGER NOT NULL DEFAULT 0,
                uncertain INTEGER NOT NULL DEFAULT 0,
                observed INTEGER NOT NULL DEFAULT 0,
                balances TEXT NOT NULL DEFAULT '[]'
            );
            CREATE TABLE IF NOT EXISTS pending (
                serial INTEGER PRIMARY KEY AUTOINCREMENT,
                id TEXT NOT NULL, period TEXT NOT NULL, cost INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS pending_account ON pending(id);",
        )
    }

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

    #[cfg(test)]
    fn reserve(
        &self,
        id: &str,
        quota: &Quota,
        cost: u64,
        now: DateTime<Utc>,
    ) -> Result<(Option<Reservation>, State)> {
        self.reserve_for(id, quota, cost, now, vec![])
    }

    /// Check and reserve in one transaction, shared across processes.
    pub fn reserve_for(
        &self,
        id: &str,
        quota: &Quota,
        cost: u64,
        now: DateTime<Utc>,
        key: Vec<u8>,
    ) -> Result<(Option<Reservation>, State)> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut st = load(&tx, id, quota, now)?;
        st.apply_key(&key);
        let mut ticket = None;
        if st.status == Status::Ok && st.remaining.is_none_or(|n| n >= cost) {
            let cost = i64::try_from(cost)?;
            tx.execute(
                "UPDATE account SET used=used+?2 WHERE id=?1",
                params![id, cost],
            )?;
            tx.execute(
                "INSERT INTO pending(id,period,cost) SELECT id,period,?2 FROM account WHERE id=?1",
                params![id, cost],
            )?;
            ticket = Some(Reservation {
                id: id.into(),
                serial: tx.last_insert_rowid(),
                key,
            });
        } else if st.status == Status::Ok && st.remaining == Some(0) {
            set_status(
                &tx,
                id,
                "exhausted",
                period(quota, now).1,
                Some(LOCAL_EXHAUSTION),
            )?;
        }
        tx.commit()?;
        Ok((ticket, st))
    }

    /// Allocate an observation order on the same clock as searches. No units
    /// are reserved and no provider call happens while the database is locked.
    pub fn begin_lookup(&self, id: &str) -> Result<i64> {
        let mut db = self.conn.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO pending(id,period,cost) VALUES (?1,'lookup',0)",
            [id],
        )?;
        let serial = tx.last_insert_rowid();
        tx.execute("DELETE FROM pending WHERE serial=?1", [serial])?;
        tx.commit()?;
        Ok(serial)
    }

    pub fn record_lookup(&self, id: &str, serial: i64, balances: &[Balance]) -> Result<()> {
        let db = self.conn.lock().unwrap();
        save_balances(&db, id, serial, balances)
    }

    /// An expired reservation cannot refund a new period. A transaction failure
    /// leaves the original hold in place rather than silently permitting overspend.
    pub fn settle(
        &self,
        ticket: Reservation,
        quota: &Quota,
        now: DateTime<Utc>,
        outcome: Settlement,
    ) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = &ticket.id;
        let serial = ticket.serial;
        let Some((window, cost)) = tx
            .query_row(
                "SELECT period,cost FROM pending WHERE id=?1 AND serial=?2",
                params![id, serial],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?
        else {
            return Ok(());
        }; // rollover retired this request
        tx.execute("DELETE FROM pending WHERE serial=?1", [serial])?;
        if window != period(quota, now).0 {
            return Ok(tx.commit()?);
        }

        let unknown = matches!(outcome, Settlement::Failed(Signal::Transient, _));
        if !unknown && !matches!(outcome, Settlement::Success(_)) {
            tx.execute(
                "UPDATE account SET used=used-?2 WHERE id=?1 AND period=?3",
                params![id, cost, window],
            )?;
        }
        if matches!(outcome, Settlement::NotSent) {
            return Ok(tx.commit()?);
        }
        tx.execute(
            "UPDATE meter SET requests=requests+1, uncertain=uncertain+?2 WHERE id=?1",
            params![id, if unknown { cost } else { 0 }],
        )?;
        retry::record(&tx, &ticket, now.timestamp(), &outcome)?;
        match outcome {
            Settlement::Success(Some(n)) => {
                save_balances(&tx, id, serial, &[Balance::response(id, n, now)])?;
            }
            Settlement::Failed(Signal::RateLimited(wait) | Signal::Limited(wait), note) => {
                // Deadlines use whole seconds. Rounding down can turn a one
                // second Retry-After into an almost immediate retry.
                let base = now.timestamp() + i64::from(now.timestamp_subsec_nanos() != 0);
                let until = deadline(base, wait.unwrap_or(60));
                tx.execute(
                    "UPDATE account SET status='cooldown', until=?2,note=?3
                     WHERE id=?1 AND (status!='cooldown' OR until<?2)",
                    params![id, until, note],
                )?;
            }
            _ => {}
        }
        Ok(tx.commit()?)
    }
}

fn deadline(now: i64, secs: u64) -> i64 {
    now.saturating_add(i64::try_from(secs).unwrap_or(i64::MAX))
        .min(DateTime::<Utc>::MAX_UTC.timestamp())
}

fn save_balances(db: &Connection, id: &str, serial: i64, balances: &[Balance]) -> Result<()> {
    db.execute(
        "UPDATE meter SET balances=?2,observed=?3 WHERE id=?1 AND observed<?3",
        params![id, serde_json::to_string(balances)?, serial],
    )?;
    Ok(())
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
    conn.execute("INSERT OR IGNORE INTO meter(id) VALUES (?1)", [id])?;
    let (stored_period, mut used, mut status, mut until, mut note): Row = conn.query_row(
        "SELECT period,used,status,until,note FROM account WHERE id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    anyhow::ensure!(used >= 0, "invalid local usage");
    // M1 could disable an entire account for a bare 403 and did not record
    // which credential failed. Give it one fresh validation after a short wait.
    if status == "disabled" {
        status = "cooldown".into();
        until = Some(now.timestamp() + 60);
        note = Some("legacy credential needs revalidation".into());
        set_status(conn, id, &status, until, note.as_deref())?;
    }

    // Only local usage rolls over. Provider restrictions have their own deadlines.
    if stored_period != period_key {
        used = 0;
        conn.execute("DELETE FROM pending WHERE id=?1", [id])?;
        conn.execute("UPDATE meter SET requests=0,uncertain=0 WHERE id=?1", [id])?;
        if status == "exhausted" && note.as_deref() == Some(LOCAL_EXHAUSTION) {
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
        "ok" => Status::Ok,
        _ => anyhow::bail!("unrecognized ledger status"),
    };
    let (requests, uncertain, data) = conn.query_row(
        "SELECT requests, uncertain + COALESCE((SELECT SUM(cost) FROM pending WHERE id=?1),0),
                balances FROM meter WHERE id=?1",
        [id],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        },
    )?;
    let mut state = State {
        holds: retry::active(conn, id, now.timestamp())?,
        requests: requests.try_into()?,
        uncertain: uncertain.try_into()?,
        balances: serde_json::from_str(&data)?,
        used,
        remaining: quota.amount().map(|a| a.saturating_sub(used)),
        status,
        until,
        note,
    };
    state.apply_key(&[]);
    Ok(state)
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
            assert!(l.reserve("t:a", &MONTHLY, 1, now).unwrap().0.is_some());
        }
        let (ok, st) = l.reserve("t:a", &MONTHLY, 1, now).unwrap();
        assert!(ok.is_none());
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
        book(&l, 2, now);
        assert!(l.reserve("t:a", &MONTHLY, 2, now).unwrap().0.is_none());
        book(&l, 1, now);
    }

    fn book(l: &Ledger, cost: u64, now: DateTime<Utc>) -> Reservation {
        l.reserve("t:a", &MONTHLY, cost, now).unwrap().0.unwrap()
    }

    #[test]
    fn refund_reopens_a_locally_exhausted_account() {
        let l = Ledger::in_memory().unwrap();
        let now = at(2026, 12, 11);
        let a = book(&l, 3, now);
        assert!(l.reserve("t:a", &MONTHLY, 1, now).unwrap().0.is_none());
        l.settle(
            a,
            &MONTHLY,
            now,
            Settlement::Failed(Signal::ClientError, "400".into()),
        )
        .unwrap();
        let b = book(&l, 1, now);
        l.settle(
            b,
            &MONTHLY,
            now,
            Settlement::Failed(Signal::Exhausted, "quota".into()),
        )
        .unwrap();
        assert!(l.reserve("t:a", &MONTHLY, 1, now).unwrap().0.is_none());
    }

    #[test]
    fn out_of_order_balances_never_change_local_usage() {
        let l = Ledger::in_memory().unwrap();
        let now = at(2026, 12, 11);
        let older = book(&l, 1, now);
        let newer = book(&l, 2, now);
        l.settle(newer, &MONTHLY, now, Settlement::Success(Some(999)))
            .unwrap();
        l.settle(older, &MONTHLY, now, Settlement::Success(Some(1000)))
            .unwrap();
        let s = l.state("t:a", &MONTHLY, now).unwrap();
        assert_eq!((s.used, s.requests, s.uncertain), (3, 2, 0));
        assert_eq!(s.balances[0].remaining, serde_json::Number::from(999));
    }

    #[test]
    fn late_refund_cannot_spend_another_periods_reservation() {
        let l = Ledger::in_memory().unwrap();
        let dec = at(2026, 12, 31);
        let jan = at(2027, 1, 1);
        let old = book(&l, 2, dec);
        let current = book(&l, 1, jan);
        l.settle(
            old,
            &MONTHLY,
            jan,
            Settlement::Failed(Signal::ClientError, "400".into()),
        )
        .unwrap();
        l.settle(
            current,
            &MONTHLY,
            jan,
            Settlement::Failed(Signal::Transient, "timeout".into()),
        )
        .unwrap();
        let s = l.state("t:a", &MONTHLY, jan).unwrap();
        assert_eq!((s.used, s.requests, s.uncertain), (1, 1, 1));
    }

    #[test]
    fn cancellation_before_dispatch_returns_the_hold_without_counting_a_request() {
        let l = Ledger::in_memory().unwrap();
        let now = at(2026, 12, 11);
        l.settle(book(&l, 1, now), &MONTHLY, now, Settlement::NotSent)
            .unwrap();
        let state = l.state("t:a", &MONTHLY, now).unwrap();
        assert_eq!((state.used, state.requests, state.uncertain), (0, 0, 0));
    }

    #[test]
    fn retry_after_is_a_minimum_even_near_the_second_boundary() {
        let l = Ledger::in_memory().unwrap();
        let now = at(2026, 12, 11) + chrono::Duration::milliseconds(990);
        let t = book(&l, 1, now);
        l.settle(
            t,
            &MONTHLY,
            now,
            Settlement::Failed(Signal::RateLimited(Some(1)), "429".into()),
        )
        .unwrap();
        let later = now + chrono::Duration::milliseconds(100);
        assert_eq!(
            l.state("t:a", &MONTHLY, later).unwrap().status,
            Status::Cooldown
        );
    }

    #[test]
    fn cooldown_survives_refill_but_expires_at_its_deadline() {
        let l = Ledger::in_memory().unwrap();
        let now = at(2026, 12, 31);
        let a = book(&l, 1, now);
        l.settle(
            a,
            &MONTHLY,
            now,
            Settlement::Failed(Signal::RateLimited(Some(86400)), "429".into()),
        )
        .unwrap();
        assert!(
            l.reserve("t:a", &MONTHLY, 1, now + chrono::Duration::hours(15))
                .unwrap()
                .0
                .is_none()
        );
        book(&l, 1, now + chrono::Duration::days(1));
    }

    #[test]
    fn upgrade_keeps_usage_and_avoids_permanent_anonymous_key_blocks() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE account(id TEXT PRIMARY KEY, period TEXT NOT NULL,
          used INTEGER NOT NULL DEFAULT 0,status TEXT NOT NULL DEFAULT 'ok', until INTEGER,note TEXT);
          INSERT INTO account VALUES('a','-',2,'disabled',NULL,'old key');
          INSERT INTO account VALUES('b','-',1,'exhausted',NULL,'provider rejected');").unwrap();
        let l = Ledger::init(conn).unwrap();
        let now = at(2026, 12, 11);
        let q = Quota::Once { amount: 5 };
        assert_eq!(l.state("a", &q, now).unwrap().status, Status::Cooldown);
        assert_eq!(l.forget_failure(&["a", "b"]).unwrap(), ["b"]);
        let a = l
            .state("a", &q, now + chrono::Duration::seconds(61))
            .unwrap();
        assert_eq!((a.status, a.used, a.requests), (Status::Ok, 2, 0));
        assert_eq!(l.state("b", &q, now).unwrap().used, 1);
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
                        .filter(|_| l.reserve("s:x", &q, 1, now).unwrap().0.is_some())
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
