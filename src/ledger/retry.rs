//! Durable provider restrictions, independent of local quota periods.
//! An empty scope is the whole configured account; otherwise it's a key digest.
use super::*;
use sha2::{Digest, Sha256};

pub fn fingerprint(id: &str, key: &str) -> Vec<u8> {
    Sha256::new()
        .chain_update(id.as_bytes())
        .chain_update([0])
        .chain_update(key.as_bytes())
        .finalize()
        .to_vec()
}

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS retry (
    id TEXT NOT NULL, scope BLOB NOT NULL, serial INTEGER NOT NULL,
    failures INTEGER NOT NULL, until INTEGER, note TEXT, disabled INTEGER NOT NULL,
    PRIMARY KEY(id,scope)
);
CREATE TABLE IF NOT EXISTS cleared (id TEXT PRIMARY KEY, serial INTEGER NOT NULL);";

#[derive(Clone, Debug)]
pub struct Restriction {
    pub scope: Vec<u8>,
    pub until: Option<i64>,
    pub note: String,
    pub disabled: bool,
}

pub(super) fn active(db: &Connection, id: &str, now: i64) -> Result<Vec<Restriction>> {
    let mut st = db.prepare(
        "SELECT scope,until,note,disabled FROM retry WHERE id=?1
        AND (disabled OR (failures>0 AND (until IS NULL OR until>?2)))",
    )?;
    let rows = st.query_map(params![id, now], |r| {
        Ok(Restriction {
            scope: r.get(0)?,
            until: r.get(1)?,
            note: r.get(2)?,
            disabled: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl State {
    pub fn is_disabled(&self, key: &[u8]) -> bool {
        self.holds.iter().any(|h| h.disabled && h.scope == key)
    }

    pub fn apply_key(&mut self, key: &[u8]) {
        if self.status != Status::Ok {
            return;
        }
        if let Some(h) = self.holds.iter().find(|h| h.scope == key) {
            self.status = if h.disabled {
                Status::Disabled
            } else {
                Status::Exhausted
            };
            self.until = h.until;
            self.note = Some(h.note.clone());
        }
    }
}

const DELAYS: [i64; 6] = [600, 1800, 3600, 10800, 21600, 43200];

pub(super) fn record(
    db: &Connection,
    ticket: &Reservation,
    now: i64,
    outcome: &Settlement,
) -> Result<()> {
    let Reservation { id, serial, key } = ticket;
    let (signal, note) = match outcome {
        Settlement::NotSent => return Ok(()),
        Settlement::Success(_) => {
            // Normally no retry row (or credential digest) is needed after
            // success. Keep a watermark only while an older call can reply.
            let overlapping = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pending WHERE id=?1 AND serial<?2)",
                params![id, serial],
                |r| r.get::<_, bool>(0),
            )?;
            if !overlapping {
                db.execute(
                    "DELETE FROM retry WHERE id=?1 AND NOT disabled AND serial<?2
                    AND (length(scope)=0 OR scope=?3)",
                    params![id, serial, key],
                )?;
                return Ok(());
            }
            for scope in [&[][..], key.as_slice()] {
                db.execute(
                    "INSERT INTO retry VALUES (?1,?2,?3,0,NULL,NULL,0)
                    ON CONFLICT(id,scope) DO UPDATE SET failures=0,until=NULL,note=NULL,serial=?3
                    WHERE NOT disabled AND serial<?3",
                    params![id, scope, serial],
                )?;
            }
            return Ok(());
        }
        Settlement::Failed(signal, note) => (*signal, note),
    };
    let disabled = signal == Signal::AuthFailed;
    let scope = match signal {
        Signal::AuthFailed | Signal::KeyExhausted => key.as_slice(),
        Signal::Exhausted | Signal::ExhaustedFor(_) | Signal::TopUpRequired => &[][..],
        _ => return Ok(()),
    };
    if !disabled
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cleared WHERE id=?1 AND serial>=?2)",
            params![id, serial],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(());
    }
    let failures = db
        .query_row(
            "SELECT failures FROM retry WHERE id=?1 AND scope=?2",
            params![id, scope],
            |r| r.get::<_, u32>(0),
        )
        .optional()?
        .unwrap_or(0);
    let until = match signal {
        Signal::AuthFailed | Signal::TopUpRequired => None,
        Signal::ExhaustedFor(seconds) => Some(deadline(now, seconds)),
        Signal::Exhausted if id.starts_with("firecrawl:") => {
            // Only a future team billing boundary is relevant to this rejection.
            let data: String =
                db.query_row("SELECT balances FROM meter WHERE id=?1", [id], |r| r.get(0))?;
            let end = serde_json::from_str::<Vec<Balance>>(&data)?
                .into_iter()
                .find(|b| b.scope == "team" && b.unit == "credits")
                .and_then(|b| b.reset_at)
                .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
                .map(|t| t.timestamp())
                .filter(|t| *t > now);
            Some(end.unwrap_or(now + DELAYS[(failures as usize).min(DELAYS.len() - 1)]))
        }
        _ => Some(now + DELAYS[(failures as usize).min(DELAYS.len() - 1)]),
    };
    db.execute(
        "INSERT INTO retry VALUES (?1,?2,?3,1,?4,?5,?6)
        ON CONFLICT(id,scope) DO UPDATE SET serial=?3,failures=failures+1,
        until=?4,note=?5,disabled=?6 WHERE serial<?3 AND NOT disabled",
        params![id, scope, serial, until, note, disabled],
    )?;
    Ok(())
}

impl Ledger {
    /// Do not touch local quotas, authentication failures or server cooldowns.
    pub fn forget_failure(&self, ids: &[&str]) -> Result<Vec<String>> {
        let mut db = self.conn.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut cleared = vec![];
        for &id in ids {
            // Ignore exhaustion responses still in flight when the operator topped up.
            tx.execute("INSERT INTO cleared(id,serial) SELECT ?1, COALESCE(MAX(serial),0)
                FROM pending WHERE id=?1 ON CONFLICT(id) DO UPDATE SET serial=MAX(serial,excluded.serial)",[id])?;
            let holds = tx.execute(
                "DELETE FROM retry WHERE id=?1 AND NOT disabled AND failures>0",
                [id],
            )?;
            // Old databases stored all failures on the account.
            let legacy = tx.execute(
                "UPDATE account SET status='ok',until=NULL,note=NULL
                WHERE id=?1 AND status='exhausted' AND note IS NOT ?2",
                params![id, LOCAL_EXHAUSTION],
            )?;
            if holds + legacy > 0 {
                cleared.push(id.to_owned());
            }
        }
        tx.commit()?;
        Ok(cleared)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_late_rejection_cannot_undo_a_newer_success() {
        let l = Ledger::in_memory().unwrap();
        let q = Quota::Unlimited;
        let now = Utc::now();
        let reserve = || l.reserve_for("a", &q, 1, now, vec![1]).unwrap().0.unwrap();
        let old = reserve();
        let new = reserve();
        l.settle(new, &q, now, Settlement::Success(None)).unwrap();
        l.settle(
            old,
            &q,
            now,
            Settlement::Failed(Signal::KeyExhausted, "late".into()),
        )
        .unwrap();
        l.settle(reserve(), &q, now, Settlement::Success(None))
            .unwrap();
        let db = l.conn.lock().unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM retry", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn manual_recovery_supersedes_inflight_exhaustion_but_not_accounting() {
        let l = Ledger::in_memory().unwrap();
        let now = Utc::now();
        let q = Quota::Unlimited;
        let t = l.reserve("a", &q, 1, now).unwrap().0.unwrap();
        l.forget_failure(&["a"]).unwrap();
        l.settle(
            t,
            &q,
            now,
            Settlement::Failed(Signal::Exhausted, "late".into()),
        )
        .unwrap();
        let state = l.state("a", &q, now).unwrap();
        assert_eq!(state.status, Status::Ok);
        assert_eq!(state.requests, 1);
    }

    #[test]
    fn exhaustion_grows_then_success_resets_the_delay() {
        let l = Ledger::in_memory().unwrap();
        let mut now = Utc::now();
        let q = Quota::Unlimited;
        for delay in [600, 1800, 3600, 10800, 21600, 43200, 43200, 0, 600] {
            let t = l.reserve("a", &q, 1, now).unwrap().0.unwrap();
            let outcome = if delay == 0 {
                Settlement::Success(None)
            } else {
                Settlement::Failed(Signal::Exhausted, "out".into())
            };
            l.settle(t, &q, now, outcome).unwrap();
            if delay != 0 {
                assert_eq!(
                    l.state("a", &q, now).unwrap().until,
                    Some(now.timestamp() + delay)
                );
            }
            now += chrono::Duration::seconds(delay);
        }
    }
}
