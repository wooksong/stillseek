# StillSeek

Web search with an `.or_else()` that remembers.

Say you use Tavily first and Brave as a backup. Halfway through a batch of
searches, Tavily reports that you've used up your monthly quota. StillSeek
sends the same query to Brave. The **next** search goes straight to Brave,
even if you quit the program and start it again.

Use StillSeek as a [Rust library](#rust-library), a [CLI](#first-search) or a
[stdio MCP server](#mcp). They share a SQLite ledger by default, so a limit
you hit in the terminal also applies to your editor. You get the first
nonempty set of results after filtering, not a mix of results from several
providers.

## Supported providers

Web search finds pages that match a query. [Content extraction](#fetching-a-page)
reads the text of a page at a URL you supply. A check mark means StillSeek
can use that provider for the operation. Balance Lookup means that
`status --refresh` can ask the provider directly. It isn't a prerequisite
for searching.

| Provider | Web Search | Content Extraction | Balance Lookup |
|---|:---:|:---:|:---:|
| Brave | ✓ | — | — |
| Exa | ✓ | ✓ | — |
| Firecrawl | ✓ | ✓ | ✓ |
| Jina | ✓ | ✓ | — |
| Kagi | ✓ | — | — |
| Keenable | ✓ | ✓ | ✓ |
| Linkup | ✓ | — | ✓ |
| Parallel | ✓ | — | — |
| SearXNG | ✓ | — | — |
| SerpApi | ✓ | — | ✓ |
| Serper | ✓ | — | — |
| Tavily | ✓ | ✓ | ✓ |

See [config.example.toml](config.example.toml) for provider names and default
tiers. SearXNG is self-hosted and needs no API key. Set `base_url` and enable
`json` under `search.formats` in the instance's `settings.yml`.

## First search

From the repository root, with a recent stable Rust toolchain:

```sh
cargo install --locked --path .
mkdir -p ~/.config/stillseek
```

Save this as `~/.config/stillseek/config.toml`. The amounts are examples.
Choose your own local limits and reset days. If you only have one key,
keep just that account.

```toml
[[account]]
provider = "tavily"
key_env = "TAVILY_API_KEY"
tier = 1
quota = { kind = "monthly", amount = 1000, reset_day = 1 }

[[account]]
provider = "brave"
key_env = "BRAVE_API_KEY"
tier = 2
quota = { kind = "monthly", amount = 500, reset_day = 1 }
```

Export the corresponding environment variables in your shell, then run:

```sh
stillseek status
stillseek search "sqlite wal checkpoint starvation" -n 3
```

`status` reads the local ledger. It doesn't contact the providers or check
whether your keys work. If an environment variable is missing, StillSeek
prints a warning and leaves that account out.

## Rust library

For a project next to this checkout, add these dependencies to `Cargo.toml`.
Disabling default features leaves out the CLI and MCP dependencies.

```toml
[dependencies]
stillseek = { path = "../stillseek", default-features = false }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

With the [accounts above](#first-search), no extra key setup is needed:

```rust
use stillseek::{Brave, StillSeek, Tavily};

#[tokio::main]
async fn main() -> Result<(), stillseek::Error> {
    let client = StillSeek::builder()
        .providers(Tavily::new().or_else(Brave::new()))
        .build()?;

    let answer = client.search("sqlite wal checkpoint starvation").await?;
    for hit in answer.results {
        println!("{}: {}", hit.title, hit.url);
    }
    Ok(())
}
```

Each selector uses the enabled accounts for that provider in the TOML file.
An explicit chain tries Tavily first even if Brave has a better tier. Tier
and remaining quota still rank accounts **within** a provider. Omit
`.providers(...)` to use the CLI's ordering across all accounts.

- `answer.attempts` and `error.attempts` distinguish calls from skips.
- `client.fetch(url).await?` uses extraction providers. An explicit chain
  never falls back to direct HTTP. Without a chain, the [CLI rules](#fetching-a-page) apply.
- `client.status()?` is local. `client.refresh_status().await?` requests
  optional balance snapshots. After a top-up, use
  `client.forget_failure("tavily").await?` to clear remembered exhaustion.
- Override paths with `.config(path)` and `.ledger(path)` before `.build()`.
  Use `.in_memory()` for a private ledger that lasts only as long as the client
  and its clones.

Run `cargo doc --no-deps --lib --open` in this checkout for request options,
typed errors and cancellation.

## Why did the provider change?

If Tavily rejects a request, the default output shows who answered and why
StillSeek switched:

```text
via brave (brave:default)
  tavily:default → quota exhausted (HTTP 432)
```

On the next search, StillSeek skips Tavily without sending it your query.
Use `--verbose` to see every decision, or `--quiet` to print just the results.

```console
$ stillseek search "sqlite busy timeout" --verbose
via brave (brave:default)
  tavily:default → skipped: quota exhausted until 2027-01-01T00:00:00+00:00
  brave:default → success
```

Both `search` and `fetch` accept `--json`. The `attempts` array is in routing
order. For example, if a Firecrawl search needs two credits and the ledger
shows one left, StillSeek skips that request without disabling the account:

```json
{
  "provider": "firecrawl",
  "account": "firecrawl:default",
  "outcome": "skipped",
  "source": "local_estimate",
  "reason": "insufficient_credits",
  "required": 2,
  "remaining": 1
}
```

`outcome` is now a code, not a message. Use `success` instead of the old
`ok`, and check `reason` rather than parsing strings like `skipped (exhausted)`.

| Outcome | What happened |
|---|---|
| `skipped` | StillSeek didn't send the request to this account. |
| `failed` | A call failed. Check `reason` and, when available, `http_status`. |
| `empty` | The call returned no usable results or text, including after filtering. |
| `success` | This call supplied the results or page text. |

For skips and failures, `source` distinguishes a provider response
(`provider_response`), a network problem (`transport`), a previous decision
(`cached_state`), the ledger balance (`local_estimate`), or another local
check (`local`). A local estimate doesn't mean StillSeek just checked a
provider's balance.

## Choosing a provider

Lower `tier` numbers go first. Within a tier, StillSeek prefers the account
with more quota left. File order doesn't matter. To send a query to just one
provider, use `--provider`.

```sh
stillseek search "wal autocheckpoint" --provider brave
stillseek search "wal autocheckpoint" --include sqlite.org --exclude forum.sqlite.org
stillseek fetch https://www.sqlite.org/wal.html --max-chars 8000
```

To try Tavily → Keenable → Brave, set a different tier on each account.
Here's a complete example, not a block to append to the first one. The
overrides apply only to these accounts. Without them, Keenable goes first.

```toml
[[account]]
provider = "tavily"
key_env = "TAVILY_API_KEY"
tier = 1
quota = { kind = "monthly", amount = 1000 }

[[account]]
provider = "keenable"
key_env = "KEENABLE_API_KEY"
tier = 2

[[account]]
provider = "brave"
key_env = "BRAVE_API_KEY"
tier = 3
```

If Tavily returns HTTP 432, Keenable gets the same query. Brave sees it
only if Keenable can't answer and the failure allows another attempt.

Domain filters include subdomains and run **after** the provider receives
the query. If no results survive, StillSeek tries another provider. A single
search can therefore send your query to several services.

| What happened | What StillSeek does |
|---|---|
| The provider confirmed exhaustion | Try the next eligible key or account. [Remember the rejection](#after-a-top-up) across restarts. |
| The provider rate-limited a request | Try the next account. Wait for the reported delay or 60 seconds by default before using the first account again. |
| The provider rejected a key | Skip that key, not its siblings. Replace the key and restart any running server. |
| An unexplained HTTP 403 | Try another account. Don't permanently disable the key. |
| No matching results, a timeout, or a server error | Skip the rest of that provider's accounts for this request. |
| The query itself was invalid | Stop and return the error. |

For scripts, add `--json` to `search`, `fetch` or `status`. On failure after
argument parsing, the command exits with 1 and writes `code`, `error` and
`attempts` to stdout. See [JSON examples and error codes](docs/interfaces.md).

## Fetching a page

`fetch` tries the configured extraction services first. If none returns text,
StillSeek can fetch the page directly and convert the HTML to text. This also
works with an empty config file.

To keep a page request with one extraction service, specify it:

```sh
stillseek fetch https://www.sqlite.org/wal.html --provider tavily
```

With `--provider`, failure stops at that provider. Without it, each service
tried receives the URL, including its query string. Don't submit private or
signed URLs. A third party resolves names and follows redirects on its own
network. StillSeek cannot control those connections.

For direct HTTP, StillSeek checks the initial address and each redirect
before connecting. It rejects non-public destinations and mixed DNS answers,
connects only to the checked addresses, bypasses environment proxies and
follows up to five redirects. HTTPS cannot redirect to HTTP. Use network
egress rules as well, especially if internal services use public addresses.

Page and provider responses over 5 MiB are rejected during download.
`--max-chars` limits the returned text, not the download. Use
`--timeout-secs 30` to give the whole operation 30 seconds instead of 90.
[Cancellation and deadlines](docs/interfaces.md#cancellation-and-deadlines)
apply across fallback attempts.

## Accounts and quotas

An account is identified by `provider:label`. The label defaults to
`default`. Give separate accounts different labels. If two keys draw from
the same balance, put them in one account:

```toml
[[account]]
provider = "tavily"
label = "work"
keys_env = ["TAVILY_KEY_1", "TAVILY_KEY_2"]
quota = { kind = "daily", amount = 50 }
```

Daily and monthly **local** limits reset at midnight UTC. Monthly limits
default to the first day of the month. Use `kind = "once"` for a limit that
never resets, or omit `quota` for no local limit. These settings don't tell
StillSeek when a provider will refill your account.

```sh
stillseek status                 # local usage and any saved snapshots
stillseek status --refresh       # ask supported providers for a new snapshot
```

`left` is your local allowance. Firecrawl uses estimated credits (two for a
search and one for a single page). Other accounts count in requests. A
provider rejection can block a call even when `left` is positive. A timeout
can still cost money, so StillSeek keeps that reservation as uncertain.
See [status fields](docs/interfaces.md#status) for details.

A lookup never overwrites local usage. StillSeek also saves the remaining
credits Keenable reports on a call and Brave's remaining monthly requests
when a monthly limit applies. Snapshots can be stale. Neither a failed
lookup nor a zero in a snapshot prevents a search.

**Configure spending controls with the provider.** A provider may use prepaid
credit or bill for overages. StillSeek doesn't know whether your next call
will be free.

### After a top-up

```sh
stillseek forget-failure tavily:work   # just this account
stillseek forget-failure tavily        # all configured Tavily accounts
```

This clears the remembered quota rejection and its backoff, not the keys,
local usage, rate limits or authentication blocks. It doesn't send a test
query. A running server sharing the ledger sees the change on its next call.
If you've also hit your own local limit, that limit still applies.

When there's no reliable reset time, repeated exhaustion delays the next
attempt by 10 minutes, 30 minutes, 1 hour, 3 hours, 6 hours, then at most
12 hours. No timer runs in the background. The next eligible request tests
the account. A successful call resets that backoff. Keenable's explicit
`insufficient_credits` error requires a top-up and `forget-failure` instead.
Ambiguous 429s from Linkup or Kagi get a cooldown, not a monthly ban.

Tavily 432 and Exa 402 can mean a key limit, so StillSeek can try a sibling
key. Tavily 433 applies to the account. Put keys that share an organization
limit in the same account. StillSeek doesn't infer relationships across labels.

### Files

| File | Default path | Environment variable | CLI override |
|---|---|---|---|
| Config | `~/.config/stillseek/config.toml` | `STILLSEEK_CONFIG` | `--config` |
| Ledger | `~/.local/share/stillseek/ledger.db` | `STILLSEEK_DB` | `--db` |

If you're moving from `search-pool`, stop the old processes and point
`--config` and `--db` at your existing files to keep the usage history.
Re-add any keyring entries under the new service name, `stillseek`.
See [ledger upgrades](docs/interfaces.md#ledger-upgrades) before sharing a database across versions.

## Keeping keys out of the config file

Instead of `key_env`, use `key_from = "keyring"` and store the key with:

```sh
stillseek key set tavily       # prompts without echo
stillseek key set tavily:work  # for label = "work"
```

`stillseek key rm tavily` removes the default entry. On Linux the keyring
usually needs an unlocked desktop session.

On a headless machine, `key_cmd` can read from a password manager instead:

```toml
key_cmd = "op read op://Dev/Tavily/credential"
```

Only load **trusted configuration**. `key_cmd` executes a shell command as
your user. Its stdin is closed and stderr is discarded. Print only the key
to stdout. A `base_url` override selects the server that receives your
credentials and queries, including balance lookups. Use a trusted HTTPS
endpoint. Provider requests never follow redirects.

| OS | `key_cmd` shell | `keyring` backend |
|---|---|---|
| Linux | `sh -c` | Secret Service |
| macOS | `sh -c` | Keychain via `/usr/bin/security` |
| Windows | Windows PowerShell (`powershell.exe`) | Credential Manager |

CI exercises each shell with dummy output, including empty output and command
failures. It builds the keyring backends but does not read or write real
credentials. The macOS tests also check quoting for `security -i`.

Keyring and command lookups happen on first use. A running server caches
successful lookups until it exits and failed lookups for five minutes.
Restart it after rotating a key.

## MCP

Configure your client to run `stillseek serve` over stdio. For Claude Code:

```sh
claude mcp add stillseek -- ~/.cargo/bin/stillseek serve
```

In Pi, name the MCP server `stillseek`. Pi exposes its search tool as
`mcp__stillseek__web_search`, so it can coexist with an extension that
already provides `web_search`.

If you use `key_env`, the process that launches the server must have those
variables. A GUI client may not inherit them from your shell.

For `web_search` and `web_fetch`, the text response summarizes the first
fallback. Read `structuredContent` for the [same results and routing trace
as CLI JSON](docs/interfaces.md), including attempts on failure.

- `web_search` takes `query` and optionally `max_results` (1–10, default 5),
  `include_domains`, `exclude_domains` and `provider`.
- `web_fetch` takes `url` and optionally `max_chars` (500–200,000, default 40,000)
  and `provider` (disables direct HTTP and other providers).
  Treat search results and pages as untrusted data, including in JSON.
- `pool_status` reads local state unless you explicitly pass `{"refresh":true}`.
  Read `structuredContent.accounts` for the rows.
- `pool_forget_failure` takes a `target`, for example `{"target":"tavily:work"}`.
  Only approve it when you intend to clear a quota rejection.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked --no-default-features --test library
```

[CI](.github/workflows/ci.yml) runs these checks on Linux, macOS and Windows,
installs the CLI from the checkout and runs the installed `stillseek --help`.
The default tests need no API keys. [Live checks](docs/live-checks.md) require
an approved account and call budget. The [release roadmap](ROADMAP.md) lists
planned work and [results from tests against real provider APIs](ROADMAP.md#live-checks).

## License

You may use StillSeek under either the [MIT License](LICENSE-MIT) or the
[Apache License, Version 2.0](LICENSE-APACHE), at your option.
