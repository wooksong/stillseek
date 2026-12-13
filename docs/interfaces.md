# CLI JSON and MCP tools

Use `--json` for scripts. A successful command exits with 0 and writes one
JSON value to stdout. An MCP client calls the corresponding tool over stdio
and reads `result.structuredContent`. The text in `result.content` is for people.

| CLI | MCP tool | Success payload |
|---|---|---|
| `search QUERY --json` | `web_search` | Same object on both interfaces |
| `fetch URL --json` | `web_fetch` | Same object on both interfaces |
| `status --json` | `pool_status` | CLI array; MCP wraps that array in `{"accounts": [...]}` |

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

Treat page content and search results as untrusted data, including in
structured responses. See the [direct fetch warning](../README.md#fetching-a-page).

## Status

`stillseek status --json` returns an array. `pool_status` takes no arguments;
its `structuredContent.accounts` contains the same rows:

```json
[
  {
    "account": "tavily:default", "tier": 2, "used": 2, "remaining": 998,
    "status": "ok", "until": null, "note": null
  }
]
```

Status reads local account state. It doesn't test credentials or call a
provider. `remaining: null` means no configured local limit. The states are
`ok`, `exhausted`, `cooling down` and `disabled`. When known, `until` is an
RFC 3339 timestamp. A positive estimate doesn't override `exhausted`.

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
| `database_error` | The ledger could not be opened or status could not be read. |
| `invalid_input` | Invalid query, provider name or URL. |
| `no_account` | No configured account matches the search. |
| `no_results` | Search exhausted its options. Inspect attempts for empty results, skips and failures. |
| `request_rejected` | A provider rejected the request; routing stopped. |
| `fetch_failed` | Neither extraction nor direct HTTP returned a page. |

- Branch on `code` and [ordered attempts](../README.md#why-did-the-provider-change),
  not on `error`, `note` or rendered text. When routing hasn't started,
  `attempts` is empty. Allow new fields and handle unknown codes.
- CLI syntax errors (exit 2) and malformed JSON-RPC calls are handled by
  their respective parsers, outside the tool error contract.
- Unlike earlier builds, `--json` includes config and database startup
  errors. If `serve` fails before initialization, there's no tool call to
  answer: it writes the startup error as JSON to stderr and exits with 1.
  Logs always go to stderr, never to the JSON or JSON-RPC output stream.
