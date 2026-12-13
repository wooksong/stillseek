mod body;
mod config;
mod fetch_plain;
mod input;
mod ledger;
mod mcp;
mod operation;
mod pool;
#[cfg(test)]
mod pool_tests;
#[cfg(test)]
mod provider_tests;
mod providers;
mod secret;
mod signal;
mod trace;

use anyhow::Result;
use clap::{Parser, Subcommand};
use input::{FetchArgs, SearchArgs};
use pool::{ErrorCode, Pool, PoolError};
use std::path::PathBuf;

/// Spread web searches over many search APIs and keys, by remaining quota.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Config file. Default: $STILLSEEK_CONFIG or ~/.config/stillseek/config.toml
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Ledger database. Default: $STILLSEEK_DB or ~/.local/share/stillseek/ledger.db
    #[arg(long, global = true)]
    db: Option<PathBuf>,
    /// Total seconds per search, fetch or refresh (1–600); per call when serving MCP.
    #[arg(long,global=true,default_value_t=90,value_parser=clap::value_parser!(u64).range(1..=600))]
    timeout_secs: u64,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(clap::Args)]
struct Output {
    /// Print results and structured routing decisions as JSON.
    #[arg(long, conflicts_with_all = ["verbose", "quiet"])]
    json: bool,
    /// Show every routing decision, including skipped accounts.
    #[arg(short, long, conflicts_with = "quiet")]
    verbose: bool,
    /// Omit the provider header and routing decisions on success.
    #[arg(short, long)]
    quiet: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run as an MCP server on stdin/stdout.
    Serve,
    /// Search once and print the results.
    Search {
        #[command(flatten)]
        args: SearchArgs,
        #[command(flatten)]
        output: Output,
    },
    /// Fetch one page and print its text.
    Fetch {
        #[command(flatten)]
        args: FetchArgs,
        #[command(flatten)]
        output: Output,
    },
    /// Clear only quota failures after a top-up. Does not contact providers.
    ForgetFailure {
        /// Provider or provider:label.
        target: String,
        #[arg(long)]
        json: bool,
    },
    /// Show quota and state for every account.
    Status {
        /// Query supported providers for a balance snapshot.
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Keep API keys in the OS credential store (macOS Keychain,
    /// Secret Service on Linux, Credential Manager on Windows).
    Key {
        #[command(subcommand)]
        action: KeyCmd,
    },
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Store a key. Asks for it without echo, or reads one line from a pipe.
    Set {
        /// Account id as in `status`: provider[:label], e.g. tavily or tavily:work
        account: String,
    },
    /// Remove a stored key.
    Rm { account: String },
}

fn open_pool(cli: &Cli) -> Result<Pool, PoolError> {
    let path = cli
        .config
        .clone()
        .unwrap_or_else(config::default_config_path);
    // Don't print the TOML parser's source excerpt: it can include a key.
    let accounts =
        config::load(&path).map_err(|e| PoolError::new(ErrorCode::ConfigError, e.to_string()))?;
    let db = cli.db.clone().unwrap_or_else(config::default_db_path);
    let ledger = ledger::Ledger::open(&db)
        .map_err(|_| PoolError::database("open", format!("cannot open ledger {}", db.display())))?;
    Ok(Pool::new(accounts, ledger))
}

#[tokio::main]
async fn main() -> Result<()> {
    // stdout carries MCP messages; logs go to stderr only.
    // Dependency debug logs can include request URIs and protocol frames.
    use tracing_subscriber::{filter::filter_fn, prelude::*};
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(filter_fn(|meta| meta.target().starts_with("stillseek::"))),
        )
        .with(
            tracing_subscriber::EnvFilter::try_from_env("STILLSEEK_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let cli = Cli::parse();
    if let Cmd::Key { action } = &cli.cmd {
        return key_cmd(action);
    }
    let pool = match open_pool(&cli) {
        Ok(pool) => pool,
        Err(e) => match &cli.cmd {
            // No MCP session exists yet. Keep stdout exclusively for JSON-RPC.
            Cmd::Serve => {
                eprintln!("{}", serde_json::to_string(&e)?);
                std::process::exit(1);
            }
            Cmd::Search { output, .. } | Cmd::Fetch { output, .. } => {
                return exit_err(e, output.json);
            }
            Cmd::Status { json, .. } | Cmd::ForgetFailure { json, .. } => {
                return exit_err(e, *json);
            }
            Cmd::Key { .. } => unreachable!("handled before opening the pool"),
        },
    };

    let operation = || operation::Operation::cli(cli.timeout_secs);
    match cli.cmd {
        Cmd::Serve => {
            use rmcp::ServiceExt;
            let running = mcp::Server::new(pool, cli.timeout_secs)
                .serve(rmcp::transport::stdio())
                .await?;
            running.waiting().await?;
        }
        Cmd::Search { args, output } => {
            let Output {
                json,
                verbose,
                quiet,
            } = output;
            match pool.search(&args, &operation()).await {
                Ok(out) if json => println!("{}", serde_json::to_string_pretty(&out)?),
                Ok(out) => {
                    if !quiet {
                        println!(
                            "via {} ({}){}",
                            out.provider,
                            out.account,
                            trace::route(&out.attempts, verbose)
                        );
                    }
                    for (i, h) in out.results.iter().enumerate() {
                        println!(
                            "{}. {}\n   {}\n   {}",
                            i + 1,
                            h.title,
                            h.url,
                            h.snippet.replace('\n', " ")
                        );
                    }
                }
                Err(e) => return exit_err(e, json),
            }
        }
        Cmd::Fetch {
            args,
            output:
                Output {
                    json,
                    verbose,
                    quiet,
                },
        } => match pool.fetch(&args, &operation()).await {
            Ok(out) if json => println!("{}", serde_json::to_string_pretty(&out)?),
            Ok(out) => {
                if !quiet {
                    if let Some(title) = &out.page.title {
                        println!("# {title}");
                    }
                    println!(
                        "via {}{}\n",
                        out.account,
                        trace::route(&out.attempts, verbose)
                    );
                }
                println!("{}", out.page.content);
            }
            Err(e) => return exit_err(e, json),
        },
        Cmd::Key { .. } => unreachable!("handled before the config is read"),
        Cmd::ForgetFailure { target, json } => match pool.forget_failure(&target).await {
            Ok(out) if json => println!("{}", serde_json::to_string_pretty(&out)?),
            Ok(out) => println!("{out}"),
            Err(e) => return exit_err(e, json),
        },
        Cmd::Status { json, refresh } => {
            let result = if refresh {
                pool.refresh_status(&operation()).await
            } else {
                pool.status()
            };
            let rows = match result {
                Ok(rows) => rows,
                Err(e) => return exit_err(e, json),
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else {
                for r in rows {
                    let left = r
                        .remaining
                        .map(|x| x.to_string())
                        .unwrap_or_else(|| "∞".into());
                    let until = r.until.map(|u| format!(" until {u}")).unwrap_or_default();
                    println!(
                        "tier {}  {:<24} left {:>7}  {}{}",
                        r.tier, r.account, left, r.status, until
                    );
                    println!(
                        "  local estimate: {} {} ({} uncertain); {} requests",
                        r.used, r.local_unit, r.uncertain, r.requests
                    );
                    if r.estimated_cost.is_none() {
                        println!("  provider cost: unknown");
                    }
                    if let Some(result) = r.refresh {
                        println!("  lookup: {result}");
                    }
                    if r.balances.is_empty() {
                        println!("  provider balance: unknown");
                    }
                    for b in r.balances {
                        println!(
                            "  {}: {} {} ({} at {})",
                            b.scope, b.remaining, b.unit, b.source, b.observed_at
                        );
                        if let Some(reset) = b.reset_at {
                            println!("    period ends: {reset}");
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn exit_err(e: PoolError, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&e)?);
    } else {
        eprintln!("{e}");
    }
    std::process::exit(1);
}

/// `provider` → `provider:default`; checks the provider name.
fn account_id(raw: &str) -> Result<String> {
    let (p, label) = raw.split_once(':').unwrap_or((raw, "default"));
    let p: providers::ProviderId = p.parse().map_err(anyhow::Error::msg)?;
    anyhow::ensure!(!label.is_empty(), "empty label in {raw}");
    Ok(format!("{}:{label}", p.name()))
}

fn key_cmd(action: &KeyCmd) -> Result<()> {
    use std::io::IsTerminal;
    match action {
        KeyCmd::Set { account } => {
            let id = account_id(account)?;
            let key = if std::io::stdin().is_terminal() {
                rpassword::prompt_password(format!("API key for {id} (not shown): "))?
            } else {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)?;
                line
            };
            let key = key.trim();
            anyhow::ensure!(!key.is_empty(), "no key given");
            secret::keyring_set(&id, key).map_err(anyhow::Error::msg)?;
            let (provider, label) = id.split_once(':').unwrap();
            eprintln!("Stored {id}. In config.toml the account needs:\n");
            println!("[[account]]\nprovider = \"{provider}\"");
            if label != "default" {
                println!("label = \"{label}\"");
            }
            println!("key_from = \"keyring\"");
        }
        KeyCmd::Rm { account } => {
            let id = account_id(account)?;
            secret::keyring_delete(&id).map_err(anyhow::Error::msg)?;
            eprintln!("Removed {id}.");
        }
    }
    Ok(())
}
