//! Reads `config.toml` and turns each `[[account]]` into a resolved `Account`.

use crate::providers::ProviderId;
use crate::secret::{Secret, Source};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
pub struct ConfigFile {
    #[serde(default)]
    pub account: Vec<AccountCfg>,
}

#[derive(Debug, Deserialize)]
pub struct AccountCfg {
    pub provider: String,
    pub label: Option<String>,
    /// A key written in the file. Prefer `key_env`.
    pub key: Option<String>,
    /// Name of an environment variable holding the key.
    pub key_env: Option<String>,
    /// Several keys of ONE account. They share the account's quota.
    pub keys_env: Option<Vec<String>>,
    /// `"keyring"`: the OS credential store (see `stillseek key set`).
    pub key_from: Option<String>,
    /// A command that prints the key, e.g. `op read op://Dev/Tavily/credential`.
    pub key_cmd: Option<String>,
    pub base_url: Option<String>,
    #[serde(default)]
    pub quota: Quota,
    pub tier: Option<u8>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Quota {
    /// Refills every month on `reset_day` (UTC).
    Monthly {
        amount: u64,
        #[serde(default = "first_day")]
        reset_day: u32,
    },
    /// Refills every UTC day.
    Daily { amount: u64 },
    /// Given once, never refilled.
    Once { amount: u64 },
    #[default]
    Unlimited,
}

fn first_day() -> u32 {
    1
}

impl Quota {
    pub fn amount(&self) -> Option<u64> {
        match *self {
            Quota::Monthly { amount, .. } | Quota::Daily { amount } | Quota::Once { amount } => {
                Some(amount)
            }
            Quota::Unlimited => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Account {
    /// `provider:label`, the ledger's key.
    pub id: String,
    pub provider: ProviderId,
    pub keys: Vec<Secret>,
    pub base_url: Option<String>,
    pub quota: Quota,
    pub tier: u8,
    /// All TOML accounts compete in stage zero unless the caller orders providers.
    pub stage: usize,
}

pub fn default_config_path() -> PathBuf {
    if let Ok(p) = std::env::var("STILLSEEK_CONFIG") {
        return PathBuf::from(p);
    }
    home().join(".config/stillseek/config.toml")
}

pub fn default_db_path() -> PathBuf {
    if let Ok(p) = std::env::var("STILLSEEK_DB") {
        return PathBuf::from(p);
    }
    home().join(".local/share/stillseek/ledger.db")
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn load(path: &Path) -> Result<Vec<Account>> {
    let text = std::fs::read_to_string(path).with_context(|| {
        format!(
            "cannot read {}. Copy config.example.toml there and fill in your accounts.",
            path.display()
        )
    })?;
    parse(&text)
}

pub fn parse(text: &str) -> Result<Vec<Account>> {
    let file: ConfigFile = toml::from_str(text).context("config.toml is not valid")?;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for cfg in file.account {
        if !cfg.enabled {
            continue;
        }
        let provider: ProviderId = cfg
            .provider
            .parse()
            .map_err(|e: String| anyhow::anyhow!(e))?;
        let label = cfg.label.clone().unwrap_or_else(|| "default".into());
        let id = format!("{}:{}", provider.name(), label);
        if !seen.insert(id.clone()) {
            bail!("account {id} appears twice; give one of them a different label");
        }
        let keys = resolve_keys(&cfg, &id)?;
        if provider.needs_key() && keys.is_empty() {
            // A missing env var is common (key not exported in this shell). Skip, don't fail.
            tracing::warn!(
                "{id}: no key found (key, key_env, keys_env, key_from or key_cmd), account skipped"
            );
            continue;
        }
        if provider == ProviderId::Searxng && cfg.base_url.is_none() {
            bail!("{id}: searxng needs base_url");
        }
        out.push(Account {
            id,
            provider,
            keys,
            base_url: cfg.base_url.clone(),
            quota: cfg.quota,
            tier: cfg.tier.unwrap_or_else(|| provider.default_tier()),
            stage: 0,
        });
    }
    Ok(out)
}

fn resolve_keys(cfg: &AccountCfg, id: &str) -> Result<Vec<Secret>> {
    let mut keys = Vec::new();
    if let Some(k) = &cfg.key {
        keys.push(Secret::plain(k.clone()));
    }
    let mut envs: Vec<&String> = cfg.key_env.iter().collect();
    if let Some(list) = &cfg.keys_env {
        envs.extend(list.iter());
    }
    for name in envs {
        if let Ok(v) = std::env::var(name)
            && !v.trim().is_empty()
        {
            keys.push(Secret::plain(v.trim()));
        }
    }
    // These two are fetched on first use, so an account deep in the order
    // never triggers an unlock prompt unless the pool actually reaches it.
    match cfg.key_from.as_deref() {
        None => {}
        Some("keyring") => keys.push(Secret::new(Source::Keyring(id.to_string()))),
        Some(other) => {
            bail!("{id}: key_from = \"{other}\" is not known; the only value is \"keyring\"")
        }
    }
    if let Some(cmd) = &cfg.key_cmd {
        keys.push(Secret::new(Source::Cmd(cmd.clone())));
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quota_kinds_and_defaults() {
        let accts = parse(
            r#"
            [[account]]
            provider = "tavily"
            key = "k1"
            quota = { kind = "monthly", amount = 1000 }

            [[account]]
            provider = "searxng"
            base_url = "http://localhost:8888"
            "#,
        )
        .unwrap();
        assert_eq!(accts.len(), 2);
        assert_eq!(accts[0].id, "tavily:default");
        assert_eq!(
            accts[0].quota,
            Quota::Monthly {
                amount: 1000,
                reset_day: 1
            }
        );
        assert_eq!(accts[1].quota, Quota::Unlimited);
        assert_eq!(accts[1].tier, ProviderId::Searxng.default_tier());
    }

    #[test]
    fn skips_account_without_key() {
        let accts = parse(
            r#"
            [[account]]
            provider = "exa"
            key_env = "STILLSEEK_TEST_SURELY_UNSET"
            "#,
        )
        .unwrap();
        assert!(accts.is_empty());
    }

    #[test]
    fn rejects_duplicate_ids() {
        let err = parse(
            r#"
            [[account]]
            provider = "exa"
            key = "a"
            [[account]]
            provider = "exa"
            key = "b"
            "#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("twice"));
    }

    #[test]
    fn lazy_sources_keep_the_account() {
        let accts = parse(
            r#"
            [[account]]
            provider = "brave"
            key_from = "keyring"
            [[account]]
            provider = "exa"
            key_cmd = "pass show exa"
            "#,
        )
        .unwrap();
        assert_eq!(accts.len(), 2);
        assert!(format!("{:?}", accts[0].keys).contains("keyring brave:default"));
        assert!(parse("[[account]]\nprovider = \"exa\"\nkey_from = \"vault\"").is_err());
    }
}
