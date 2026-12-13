mod config;
mod fetch_plain;
mod ledger;
mod mcp;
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
use pool::{Pool, SearchArgs};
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
        query: String,
        #[arg(short = 'n', long, default_value_t = 5)]
        max: usize,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long = "include")]
        include_domains: Vec<String>,
        #[arg(long = "exclude")]
        exclude_domains: Vec<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Fetch one page and print its text.
    Fetch {
        url: String,
        #[arg(long, default_value_t = 40_000)]
        max_chars: usize,
        #[command(flatten)]
        output: Output,
    },
    /// Show quota and state for every account.
    Status {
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

#[tokio::main]
async fn main() -> Result<()> {
    // stdout carries MCP messages; logs go to stderr only.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("STILLSEEK_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let cli = Cli::parse();
    if let Cmd::Key { action } = &cli.cmd {
        return key_cmd(action);
    }
    let accounts = config::load(&cli.config.unwrap_or_else(config::default_config_path))?;
    let ledger = ledger::Ledger::open(&cli.db.unwrap_or_else(config::default_db_path))?;
    let pool = Pool::new(accounts, ledger);

    match cli.cmd {
        Cmd::Serve => {
            use rmcp::ServiceExt;
            let running = mcp::Server::new(pool)
                .serve(rmcp::transport::stdio())
                .await?;
            running.waiting().await?;
        }
        Cmd::Search {
            query,
            max,
            provider,
            include_domains,
            exclude_domains,
            output,
        } => {
            let Output {
                json,
                verbose,
                quiet,
            } = output;
            let provider = provider
                .map(|p| p.parse())
                .transpose()
                .map_err(anyhow::Error::msg)?;
            let args = SearchArgs {
                query,
                max_results: max.clamp(1, 10),
                include_domains,
                exclude_domains,
                provider,
            };
            match pool.search(&args).await {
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
            url,
            max_chars,
            output:
                Output {
                    json,
                    verbose,
                    quiet,
                },
        } => match pool.fetch(&url, max_chars).await {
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
        Cmd::Status { json } => {
            let rows = pool.status();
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
                }
            }
        }
    }
    Ok(())
}

fn exit_err(e: pool::PoolError, json: bool) -> Result<()> {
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
