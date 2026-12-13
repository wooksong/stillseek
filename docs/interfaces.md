# CLI JSON and MCP tools

Use `--json` for scripts. A successful command exits with 0 and writes one
JSON value to stdout. An MCP client calls the corresponding tool over stdio
and reads `result.structuredContent`. The text in `result.content` is for people.

| CLI | MCP tool | Success payload |
|---|---|---|
| `search QUERY --json` | `web_search` | Same object on both interfaces |
| `fetch URL [--provider NAME] --json` | `web_fetch` | Same object on both interfaces |
| `status [--refresh] --json` | `pool_status` | CLI array; MCP wraps that array in `{"accounts": [...]}` |
| `forget-failure TARGET --json` | `pool_forget_failure` | Same object on both interfaces |

To share account state between processes, use the same [config and ledger](../README.md#accounts-and-quotas).
Two **successive** requests aren't identical experiments: the first can spend
quota or cause the second to skip an account.

## Search

`stillseek search wal -n 1 --json` and `web_search` with
`{"query":"wal","max_results":1}` can return:

```json
{
  "provider": "tavily",
  "account": "tavily:default",
  "results": [
    {"title": "SQLite", "url": "https://www.sqlite.org/wal.html", "snippet": "WAL mode"}
  ],
  "attempts": [
    {"provider": "tavily", "account": "tavily:default", "outcome": "success"}
  ]
}
```

- `-n` / `--max` maps to `max_results`. The default is 5. Nonnegative integers
  are clamped to 1–10. A result may also have `published` and `score`.
- Repeated `--include` and `--exclude` flags map to the `include_domains` and
  `exclude_domains` arrays. StillSeek may request ten hits before filtering.
- `--provider` maps to `provider`. Names are case-insensitive. Omit it to
  allow all configured providers. A blank query or an empty or unknown
  provider name fails before any provider call.

## Fetch

`stillseek fetch https://www.sqlite.org/wal.html --json` and `web_fetch`
with `{"url":"https://www.sqlite.org/wal.html"}` can return:

```json
{
  "provider": "tavily",
  "account": "tavily:default",
  "page": {
    "url": "https://www.sqlite.org/wal.html",
    "title": "SQLite",
    "content": "WAL mode"
  },
  "attempts": [
    {"provider": "tavily", "account": "tavily:default", "outcome": "success"}
  ]
}
```

`--max-chars` maps to `max_chars`. The default is 40,000. Both interfaces
now clamp nonnegative integers to 500–200,000, including CLI values that
previously passed through unchanged. The limit counts Unicode scalar values
in the page text, **before** the truncation notice. A missing title is
`null`. A direct fetch sets both `provider` and `account` to `plain-http`.

Set `provider` (`--provider NAME`) to allow only that provider's extraction
accounts. A search-only provider is invalid. With the option omitted, an
empty or exhausted pool can still [fetch directly](../README.md#fetching-a-page).

Treat titles, URLs, snippets, publication dates and pages as untrusted data.
The MCP text view escapes them inside `<results trust="untrusted">` and
`<page ... trust="untrusted">`. The JSON fields remain ordinary strings.
Don't interpolate them into markup or execute instructions found in them.

## Cancellation and deadlines

`--timeout-secs` accepts 1–600, default 90. For `serve` this sets a fresh
deadline for each search, fetch or refresh, not the session. DNS, credential
lookups, provider attempts and direct fallback share the same time budget.
Individual requests also time out after 30 seconds (10 for balance lookups).
A per-request timeout can trigger fallback; the overall deadline stops it.

Use Ctrl+C in the CLI or send MCP `notifications/cancelled` with the original
`requestId`. The server stays available for other requests and the transport
can suppress the cancelled reply. A reservation cancelled before dispatch
is refunded. An interrupted provider call counts as uncertain because the
provider may already have done the work. Earlier results, including balance
observations, are not rolled back. Cancellation is cooperative: SQLite
settlement or a blocking OS or HTML parsing task may outlive the deadline.

## Status

`stillseek status --json` returns an array. Call `pool_status` with `{}` for
the same rows in `structuredContent.accounts`. Neither command resolves
keyring or command credentials. An unresolved key may turn out to be
blocked when the next request resolves it.

```json
[
  {
    "account": "tavily:default", "tier": 2, "used": 2, "remaining": 998,
    "requests": 2, "uncertain": 0, "local_unit": "requests",
    "estimated_cost": null, "balances": [],
    "status": "ok", "until": null, "note": null
  }
]
```

- `used` includes pending reservations and calls whose charges are uncertain.
  `uncertain` is that portion in local units, **not** an extra charge.
  `remaining: null` means no configured local limit. The routing check compares
  the operation's reservation with the current local limit in one transaction.
- `requests` counts settled attempts, including rejections. It excludes skips,
  lookups and direct HTTP. A rejected call can increase `requests` without
  increasing `used`. Timeouts, transport failures, unreadable responses and
  server errors retain their reservation. A process crash can leave a hold
  until the local period rolls over; one-time limits have no rollover.
- `estimated_cost` is null unless StillSeek has a credit estimate. For
  Firecrawl it contains `amount`, `unit: "credits"` and `source: "local_estimate"`.
  It is neither a bill nor a guaranteed upper bound.
- States are `ok`, `exhausted`, `cooling down` and `disabled`. When present,
  `until` is the earliest retry time, in RFC 3339, not proof of recovery.
  A key rejection follows the credential, not its position in the config.
  Replace it at its source and restart the server to load the replacement.
- `balances: []` means no reported balance. Each snapshot has `scope`, `unit`,
  `remaining`, `source` (`provider_response` or `provider_lookup`) and
  `observed_at`. Optional `reset_at` is a reported timestamp or calendar date.
  These are historical observations, never an authorization to spend.

### Explicit refresh

Use `status --refresh --json` or `pool_status` with `{"refresh":true}`.
This may unlock credentials and sends at most one lookup per configured
account, using the first available non-rejected key. `refresh` is `updated`,
`unsupported`, `skipped` or `failed`. Failure keeps the previous snapshot
and does not mark an account exhausted. A refresh replaces the last
snapshot, not the local counters or failure state.

| Provider | Lookup | What the numbers mean |
|---|---|---|
| Tavily | `GET /usage` | Separate key, plan and pay-as-you-go allowances when both usage and limit are known. Don't add them together. |
| Keenable | `GET /v1/billing` | Organization USD balance including prepaid funds. Search and extraction responses report credits instead. |
| Firecrawl | `GET /v2/team/credit-usage` | Team credits and billing period end, when available. |
| Linkup | `GET /v1/credits/balance` | Account credits. |
| SerpApi | `GET /account.json` | Plan and total searches remaining. The renewal date may be absent. |

### Forget a quota failure

`stillseek forget-failure tavily:work --json` and `pool_forget_failure`
with `{"target":"tavily:work"}` can return:

```json
{"cleared":["tavily:work"]}
```

Use `tavily` to target all its configured accounts. The operation is local
and idempotent: an empty array means there was nothing to clear. A malformed
target returns `invalid_input`; a known provider with no matching account
returns `no_account`. This does not erase usage, remove credentials or
cancel a cooldown. Keep this tool behind user approval.

### Ledger upgrades

Stop older clients before upgrading. The first open adds SQLite tables in
place. Existing local `used` estimates are retained; old request counts and
balances cannot be reconstructed. A legacy account-wide disabled flag lacks
a key identity, so it becomes a one-time 60-second cooldown before revalidation.
New key restrictions use an account-specific SHA-256 digest, not the raw key.
Do not run old and new writers on the same database.

## Errors and compatibility

After command parsing, a failed JSON command exits with 1 and writes the
error object to stdout. A failed MCP tool sets `isError: true` and puts that
object in `structuredContent`. For example, a provider rejecting the query
stops fallback:

```json
{
  "code": "request_rejected",
  "error": "tavily rejected the request",
  "attempts": [
    {
      "provider": "tavily", "account": "tavily:default", "outcome": "failed",
      "source": "provider_response", "reason": "request_rejected", "http_status": 400
    }
  ]
}
```

| Code | Meaning |
|---|---|
| `config_error` | The configuration could not be loaded. |
| `database_error` | See `ledger_phase`: `open`, `read`, `reserve`, `settle`, `refresh` or `forget`. A failed settlement can follow a successful provider call; do not blindly retry it. |
| `invalid_input` | Invalid query, provider name or URL. |
| `no_account` | No configured account matches the requested provider or recovery target. |
| `no_results` | Search exhausted its options. Inspect attempts for empty results, skips and failures. |
| `request_rejected` | A provider rejected the request; routing stopped. |
| `fetch_failed` | No permitted extraction or direct HTTP attempt returned a page. |
| `deadline_exceeded` | The overall time budget expired. No further provider will be tried. |
| `cancelled` | The caller stopped the operation. |

- Branch on `code` and [ordered attempts](../README.md#why-did-the-provider-change),
  not on `error`, `note` or rendered text. When routing hasn't started,
  `attempts` is empty. Allow new fields and handle unknown codes.
- CLI syntax errors (exit 2) and malformed JSON-RPC calls are handled by
  their respective parsers, outside the tool error contract.
- Unlike earlier builds, `--json` includes config and database startup
  errors. If `serve` fails before initialization, there's no tool call to
  answer: it writes the startup error as JSON to stderr and exits with 1.
  Logs always go to stderr, never to the JSON or JSON-RPC output stream.
