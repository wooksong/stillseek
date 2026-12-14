//! Where an account's key comes from, and fetching it only when the account is used.
//!
//! - `Plain`: from `key` or `key_env`, known at startup.
//! - `Keyring`: the OS credential store, entry service "stillseek", user = account id.
//!   macOS goes through /usr/bin/security: the keychain ties access to the program that
//!   asks, and a rebuilt stillseek binary would be a new program every time.
//!   Linux uses Secret Service (GNOME Keyring, KWallet), Windows the Credential Manager.
//! - `Cmd`: any command that prints the key (`op read ...`, `pass show ...`).
//!
//! A fetched key is kept in memory for the life of the process. A failed fetch is
//! remembered for a few minutes so a cancelled unlock prompt is not shown on every search.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub const SERVICE: &str = "stillseek";
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(300);
const CMD_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone)]
pub enum Source {
    Plain(String),
    Keyring(String),
    Cmd(String),
}

/// A fetched key, or why fetching failed and when.
type Cached = Option<Result<String, (String, Instant)>>;

#[derive(Clone)]
pub struct Secret {
    source: Source,
    cache: Arc<Mutex<Cached>>,
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.source {
            Source::Plain(_) => f.write_str("Secret(plain, redacted)"),
            Source::Keyring(id) => write!(f, "Secret(keyring {id})"),
            Source::Cmd(_) => f.write_str("Secret(cmd, redacted)"),
        }
    }
}

impl Secret {
    pub fn new(source: Source) -> Self {
        Self {
            source,
            cache: Arc::new(Mutex::new(None)),
        }
    }

    pub fn plain(key: impl Into<String>) -> Self {
        Self::new(Source::Plain(key.into()))
    }

    /// Local status must never run key_cmd or open a credential store.
    pub fn known(&self) -> Option<String> {
        if let Source::Plain(k) = &self.source {
            return Some(k.clone());
        }
        self.cache.try_lock().ok()?.as_ref()?.as_ref().ok().cloned()
    }

    pub async fn get(&self) -> Result<String, String> {
        if let Source::Plain(k) = &self.source {
            return Ok(k.clone());
        }
        // Holding the lock while fetching makes concurrent searches wait for one
        // unlock prompt instead of each opening their own.
        let mut slot = self.cache.lock().await;
        match &*slot {
            Some(Ok(k)) => return Ok(k.clone()),
            Some(Err((e, at))) if at.elapsed() < RETRY_AFTER_FAILURE => return Err(e.clone()),
            _ => {}
        }
        let got = match &self.source {
            Source::Plain(_) => unreachable!(),
            Source::Keyring(id) => {
                let id = id.clone();
                tokio::task::spawn_blocking(move || keyring_get(&id))
                    .await
                    .unwrap_or_else(|e| Err(format!("keyring task failed: {e}")))
            }
            Source::Cmd(cmd) => run_cmd(cmd).await,
        };
        let got = got.and_then(|k| {
            let k = k.trim().to_string();
            if k.is_empty() {
                Err("key source returned nothing".into())
            } else {
                Ok(k)
            }
        });
        *slot = Some(got.clone().map_err(|e| (e, Instant::now())));
        got
    }
}

async fn run_cmd(cmd: &str) -> Result<String, String> {
    #[cfg(windows)]
    let mut c = {
        let mut c = tokio::process::Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", cmd]);
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = tokio::process::Command::new("sh");
        c.args(["-c", cmd]);
        c
    };
    // stdin is the MCP channel when serving; never hand it to the command.
    c.stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(CMD_TIMEOUT, c.output())
        .await
        .map_err(|_| format!("key_cmd took longer than {}s", CMD_TIMEOUT.as_secs()))?
        .map_err(|e| format!("key_cmd could not start: {e}"))?;
    if !out.status.success() {
        // Neither output stream is safe to expose or retain on failure.
        return Err(format!("key_cmd failed ({})", out.status));
    }
    String::from_utf8(out.stdout).map_err(|_| "key_cmd printed non-UTF-8".into())
}

// ---- macOS: /usr/bin/security ------------------------------------------------

#[cfg(target_os = "macos")]
pub fn keyring_get(id: &str) -> Result<String, String> {
    let out = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", SERVICE, "-a", id, "-w"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run security: {e}"))?;
    if out.status.success() {
        String::from_utf8(out.stdout).map_err(|_| "keychain item is not UTF-8".into())
    } else if out.status.code() == Some(44) {
        Err(format!(
            "no keychain item for {id}; run: stillseek key set {id}"
        ))
    } else {
        Err(format!(
            "keychain read failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Uses `security -i` and feeds the command on stdin, so the key never shows up
/// in the process list as an argument.
#[cfg(all(feature = "cli", target_os = "macos"))]
pub fn keyring_set(id: &str, key: &str) -> Result<(), String> {
    use std::io::Write;
    let line = format!(
        "add-generic-password -U -s {} -a {} -l {} -w {}\n",
        quote(SERVICE),
        quote(id),
        quote(&format!("stillseek {id}")),
        quote(key)
    );
    let mut child = std::process::Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run security: {e}"))?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(line.as_bytes())
        .map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() || !err.trim().is_empty() {
        return Err(format!("keychain write failed: {}", err.trim()));
    }
    // `security -i` exits 0 even when a command inside fails; read it back to be sure.
    match keyring_get(id) {
        Ok(k) if k.trim() == key => Ok(()),
        _ => Err("keychain write did not stick".into()),
    }
}

#[cfg(all(feature = "cli", target_os = "macos"))]
pub fn keyring_delete(id: &str) -> Result<(), String> {
    let out = std::process::Command::new("/usr/bin/security")
        .args(["delete-generic-password", "-s", SERVICE, "-a", id])
        .output()
        .map_err(|e| format!("cannot run security: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(44) => Err(format!("no keychain item for {id}")),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

/// Double-quoted for `security -i`, which splits lines like a shell.
#[cfg(all(any(feature = "cli", test), target_os = "macos"))]
fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

// ---- Linux / Windows: keyring crate -----------------------------------------

#[cfg(not(target_os = "macos"))]
fn entry(id: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, id).map_err(|e| store_hint(&e))
}

#[cfg(not(target_os = "macos"))]
fn store_hint(e: &keyring::Error) -> String {
    if cfg!(windows) {
        format!("Credential Manager: {e}")
    } else {
        format!(
            "Secret Service: {e}. No desktop keyring here (SSH, WSL, container)? \
             Use key_cmd with pass or another password manager instead."
        )
    }
}

#[cfg(not(target_os = "macos"))]
pub fn keyring_get(id: &str) -> Result<String, String> {
    match entry(id)?.get_password() {
        Ok(k) => Ok(k),
        Err(keyring::Error::NoEntry) => Err(format!(
            "no keyring entry for {id}; run: stillseek key set {id}"
        )),
        Err(e) => Err(store_hint(&e)),
    }
}

#[cfg(all(feature = "cli", not(target_os = "macos")))]
pub fn keyring_set(id: &str, key: &str) -> Result<(), String> {
    entry(id)?.set_password(key).map_err(|e| store_hint(&e))
}

#[cfg(all(feature = "cli", not(target_os = "macos")))]
pub fn keyring_delete(id: &str) -> Result<(), String> {
    match entry(id)?.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Err(format!("no keyring entry for {id}")),
        Err(e) => Err(store_hint(&e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cmd_output_is_trimmed_and_cached() {
        let s = Secret::new(Source::Cmd("echo '  sk-test  '".into()));
        assert_eq!(s.get().await.unwrap(), "sk-test");
        assert!(matches!(&*s.cache.lock().await, Some(Ok(_))));
    }

    #[tokio::test]
    async fn failing_cmd_hides_both_streams_and_is_remembered() {
        #[cfg(windows)]
        let cmd = "Write-Output 'half-secret'; [Console]::Error.WriteLine('vault locked'); exit 3";
        #[cfg(not(windows))]
        let cmd = "echo half-secret; echo 'vault locked' >&2; exit 3";
        let s = Secret::new(Source::Cmd(cmd.into()));
        let e = s.get().await.unwrap_err();
        assert!(
            !e.contains("vault locked")
                && !e.contains("half-secret")
                && !format!("{s:?}").contains("half-secret"),
            "{e}"
        );
        // Second call answers from memory without running the command again.
        *s.cache.lock().await = Some(Err(("remembered".into(), Instant::now())));
        assert_eq!(s.get().await.unwrap_err(), "remembered");
    }

    #[tokio::test]
    async fn empty_output_is_an_error() {
        let s = Secret::new(Source::Cmd("exit 0".into()));
        assert_eq!(s.get().await.unwrap_err(), "key source returned nothing");
    }

    #[test]
    fn debug_never_prints_a_plain_key() {
        assert!(!format!("{:?}", Secret::plain("sk-live-123")).contains("sk-live"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quote_escapes_for_security_i() {
        assert_eq!(quote(r#"a"b\c"#), r#""a\"b\\c""#);
    }
}
