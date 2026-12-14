# Release checks against provider accounts

Normal tests use mock servers. Run the rehearsal with
`cargo test --locked --test live`. The one real test is ignored, even if
keys are present. A passing rehearsal is not a live verification.

## Before sending a request

1. Get the account owner's approval for **one** provider. Confirm available
   free credits, no card requirement and the account's billing settings in
   the dashboard. Don't proceed if the next two operations might draw on
   paid credit or if you cannot confirm the terms. Pause other activity
   on that account so balance changes can be attributed to the test.
2. Approve at most **five API requests**: one search, one single-page
   extraction and three read-only lookups (before, between and after).
   This is a call count, not a spending guarantee. The test does not retry.
3. Set only the selected key in the shell using a secret manager. Never put
   it in the command line, the repository, a CI variable or a test report.

Balance observations are optional. The owner must confirm the test budget
in advance even when the API reports a positive balance. An explicit
shortfall stops the probe to protect the account; missing data is not a
shortfall. A lookup does not authorize spending.

| Provider | Key variable | Lookup | Optional comparison |
|---|---|---|---|
| Tavily | `TAVILY_API_KEY` | `/usage` | Plan balance down one credit after each operation. |
| Keenable | `KEENABLE_API_KEY` | `/v1/billing` | Organization USD down after each operation; per-page remaining credits one below the search response. |
| Firecrawl | `FIRECRAWL_API_KEY` | `/v2/team/credit-usage` | Team balance down two credits for search and one for extraction. |

## Run one check

From a clean checkout, record `git rev-parse HEAD`. For example, after
approval for Tavily, run this in a POSIX shell:

```sh
STILLSEEK_LIVE_APPROVAL=tavily:1-search:1-fetch:3-lookups \
  cargo test --locked --test live release_check -- --ignored --exact --nocapture
```

For the other providers, substitute `keenable` or `firecrawl` before the
first colon. Scope the approval to one invocation. Don't export it.

[The probe](../tests/live.rs) starts the CLI with a temporary config, one
key supplied through the environment and a new SQLite ledger. It uses
the default provider endpoint, not a configured proxy. Each operation
must have a single successful attempt with the selected provider.
Extraction cannot fall back to direct HTTP. The probe checks three
search results and the URL and text of the SQLite WAL article. It checks
local request counts, usage and uncertainty before and after refreshing.

For this fixture only, the probe accepts both `https://www.sqlite.org/wal.html`
and `https://sqlite.org/wal.html`. [Both served identical HTML](../ROADMAP.md#keenable).
The text must still contain `sqlite`, `wal` and `checkpoint`. StillSeek does
not rewrite URLs or treat other hosts with and without `www.` as equivalent.

## Record the result

Record UTC date, revision, provider, search and extraction results, cost
units, lookup source and any discrepancy in the
[release log](../ROADMAP.md#live-checks). Don't paste raw replies, account
identifiers, keys or balances. Local units for Keenable and Tavily are
requests, not money. A decrease in USD doesn't identify the funding source.

Mark the functional check **Verified** when the required search, page URL
and content, route and local counters pass. A wrong page or a ledger error
still fails the check. Record billing separately as **matched**, **not
reconciled** or **unavailable**. The probe waits eight seconds before each
post-call lookup. Usage may lag longer. Missing, delayed or inconsistent
provider balances never block a release or require another paid operation.

Never force an invalid key or exhaustion against a real account. Use
[mock routing tests](../tests/routing.rs) instead.
