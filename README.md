# StillSeek

Web search with an `.or_else()` that remembers.

Say you use Tavily first and Brave as a backup. Halfway through a batch of
searches, Tavily reports that you've used up your monthly quota. StillSeek
sends the same query to Brave. The **next** search goes straight to Brave,
even if you quit the program and start it again.

StillSeek is a command-line tool and a [stdio MCP server](#mcp) written in
Rust. Both use the same SQLite ledger, so a limit you hit in the terminal
also applies to your editor. You get the first nonempty set of results after
filtering, not a mix of results from several providers.

## Supported providers

Web search finds pages that match a query. [Content extraction](#fetching-a-page)
reads the text of a page at a URL you supply. A check mark means StillSeek
can use that provider for the operation.

| Provider | Web Search | Content Extraction |
|---|:---:|:---:|
| Brave | ✓ | — |
| Exa | ✓ | ✓ |
| Firecrawl | ✓ | ✓ |
| Jina | ✓ | ✓ |
| Kagi | ✓ | — |
| Keenable | ✓ | ✓ |
| Linkup | ✓ | — |
| Parallel | ✓ | — |
| SearXNG | ✓ | — |
| SerpApi | ✓ | — |
| Serper | ✓ | — |
| Tavily | ✓ | ✓ |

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
Use the limits and reset days for your accounts. If you only have one key,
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
| An account ran out of quota | Try the next account. Skip the spent account until its quota resets. |
| The provider rate-limited a request | Try the next account immediately. Put the first one on hold for the reported delay or 60 seconds by default. |
| The provider rejected a key | Disable the account and try the next one. A quota reset won't re-enable it. |
| No matching results, a timeout, or a server error | Skip the rest of that provider's accounts for this request. |
| The query itself was invalid | Stop and return the error. |

For scripts, add `--json` to `search`, `fetch` or `status`. On failure after
argument parsing, the command exits with 1 and writes `code`, `error` and
`attempts` to stdout. See [JSON examples and error codes](docs/interfaces.md).

## Fetching a page

`fetch` tries the configured extraction services first. If none returns text,
StillSeek can fetch the page directly and convert the HTML to text. This also
works with an empty config file.

**Use trusted URLs for now.** The direct HTTP client checks the initial URL
but follows redirects before checking the final address. Don't expose `fetch`
to arbitrary URLs on a machine that can reach private services.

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

Daily and monthly limits reset at midnight UTC. Monthly limits default to
the first day of the month. Use `kind = "once"` with an `amount` for credits
that don't refill. Omitting `quota` means no local limit. If the provider
reports exhaustion on such an account, StillSeek waits an hour before retrying.

In `stillseek status`, `left` is a local estimate. If a provider reports
exhaustion while `left` is still positive, the `exhausted` status takes
precedence. Check the reset date before changing your config.

**Don't rely on the ledger to prevent charges.** StillSeek reserves quota
before each call, but it can't see calls made by other programs. For accounts
with a finite limit, it uses Keenable's reported credit balance or Brave's
monthly request count when available. Keenable's balance includes prepaid
credits. A request count isn't a dollar balance.

Linkup and Kagi can return HTTP 429 for either a rate limit or an exhausted
quota. StillSeek treats these responses as temporary and may retry a spent
account. Parallel reports insufficient credit with HTTP 402.

| File | Default path | Environment variable | CLI override |
|---|---|---|---|
| Config | `~/.config/stillseek/config.toml` | `STILLSEEK_CONFIG` | `--config` |
| Ledger | `~/.local/share/stillseek/ledger.db` | `STILLSEEK_DB` | `--db` |

If you're moving from `search-pool`, stop the old processes and point
`--config` and `--db` at your existing files to keep the usage history.
Re-add any keyring entries under the new service name, `stillseek`.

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

StillSeek runs `key_cmd` with stdin closed. Print only the key to stdout.
Keep secrets out of stderr, which can appear in error messages. Only use
config files you trust.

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
- `web_fetch` takes `url` and an optional `max_chars` (500–200,000, default 40,000).
  Treat the returned page as untrusted text, not instructions.
- `pool_status` takes no arguments. Read `structuredContent.accounts` for the local account state.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

[CI](.github/workflows/ci.yml) runs these checks on Linux, macOS and Windows,
installs the CLI from the checkout and runs the installed `stillseek --help`.
The test suite needs no API keys. The [release roadmap](ROADMAP.md) lists
planned work and [results from tests against real provider APIs](ROADMAP.md#live-checks).
