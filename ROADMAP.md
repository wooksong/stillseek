# StillSeek release roadmap

If a provider runs out of quota halfway through a research session, StillSeek
should send the same query to the next provider. Restarting the CLI or switching
to MCP should not send the next query back to the exhausted account. Users
should be able to see why StillSeek made each decision.

The first release, `stillseek` 0.1.0 on crates.io, will include the public
Rust library with `.or_else()`, the CLI with JSON output and the stdio MCP
server in one package. Release notes will be on
[GitHub](https://github.com/wooksong/stillseek).

The [README](README.md) and [example configuration](config.example.toml)
describe current behavior. Unchecked items below are planned work.

| Milestone | Ready when |
|---|---|
| M0 · Build and CI | A clean checkout builds, passes tests and installs without credentials. |
| M1 · CLI & MCP Parity | Equivalent requests follow the same input rules and produce the same results, errors and routing decisions. |
| M2 · Failure memory and usage | Fallback works without a balance lookup. Usage and confirmed limits survive restarts. |
| M3 · Release candidate | Safety tests pass and three providers pass the required tests against real APIs. |
| M4 · Public release | A separate Rust project can use the published library, and a clean install runs the CLI and stdio MCP server. |

## M0 · Build and CI

StillSeek supports 12 search providers, five content extraction services and
direct HTTP fetching. The CLI and MCP server share a SQLite ledger. StillSeek
returns the first usable response rather than merging results.

- [x] Build, test and install from a standalone checkout without Pi or the research repository. All 35 Linux tests from `learn-deep-research/search-pool` at `56df09f` passed before and after the split. StillSeek adds four regression tests for the ledger, Firecrawl and Keenable.
- [x] Keep formatting in a separate commit. [CI](.github/workflows/ci.yml) runs `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked` without provider credentials.
- [x] Check Linux, macOS and Windows. The [platform notes](README.md#keeping-keys-out-of-the-config-file) distinguish shell tests from keyring builds. CI does not test access to a user's credential store.

**Passed on 2026-12-13 UTC:** [CI run 49073531975](https://github.com/wooksong/stillseek/actions/runs/49073531975)
started from a clean checkout on each OS, installed with `cargo install --locked --path .`
into an isolated directory and ran the installed `stillseek --help`. Linux and
Windows passed 39 tests each. macOS passed 40, including a quoting test for
`security -i`.

## M1 · CLI & MCP Parity

The CLI and MCP server share one implementation of search, extraction and
account status. Given the same input, ledger state and provider responses,
they should agree on the outcome. CLI flags, exit codes and MCP message
formats can differ.

- [x] Use [shared arguments](src/input.rs) and the same validation, defaults and limits for search and extraction.
- [x] Distinguish failed calls, skipped accounts, empty responses and successful calls for both `search` and `fetch`. The CLI offers a summary, `--verbose`, `--quiet` and `--json`. MCP exposes the same trace in `structuredContent.attempts`.
- [x] Document [JSON examples, error codes and compatibility rules](docs/interfaces.md) for `search`, `fetch` and `status`. Distinguish configuration and database errors. Keep logs on stderr.
- [x] Keep the MCP tools `web_search`, `web_fetch` and `pool_status`. Test tool discovery and invocation over stdio without requiring a specific client.
- [x] Show how to [set tiers for Tavily → Keenable → Brave](README.md#choosing-a-provider) without changing the defaults. Keep `status` local by default: no provider or keyring calls.

**Passed on Linux, 2026-12-13 UTC:** Run `cargo test --locked --test parity --test routing`
to repeat the 13 integration tests. [Interface tests](tests/parity.rs) and
[routing tests](tests/routing.rs) start CLI and stdio MCP processes with
temporary configs, isolated ledgers and mock providers. They compare results,
error categories, ordered routing traces and account state, not rendered text.

1. When Tavily returns HTTP 432, Keenable receives the **same query**. If Keenable succeeds, Brave receives nothing.
2. Restart StillSeek. It skips the exhausted Tavily key until its next eligible attempt. A rate-limited account becomes eligible again after its cooldown.
3. Empty results and 5xx responses skip the remaining accounts for that provider. An invalid query stops the search. If all candidates fail, the caller can tell why.
4. Omit the result count and page length, then test values at and beyond their limits. Both interfaces apply the same defaults and bounds.
5. After a CLI search exhausts an account, an MCP search using the same ledger skips it. Repeat in the opposite direction. Both status commands report the same account state without contacting a provider.

**Optional compatibility check:** Connect Pi or another MCP client and run a
search. No particular client is required to complete M1 or publish StillSeek.

## M2 · Remember failures and track usage

An unknown balance is not an exhausted account. Try the request if local
limits and known restrictions allow it. A provider may continue serving
requests from prepaid credit or through automatic billing after a free
allowance runs out. StillSeek does not enforce free-only usage. Configure
spending controls with the provider.

**Passed on Linux, 2026-12-13 UTC.** The checks below use mock providers,
not live accounts. See [account recovery](README.md#after-a-top-up) and
[the interface contract](docs/interfaces.md#status). The Rust method is
now public as `StillSeek::forget_failure()` (M4.1).

### M2.1 · Ledger accuracy

- [x] Reserve quota separately for search and single-page extraction. Firecrawl reserves two credits for a search of up to ten results and one for a basic Markdown extraction. With one credit left, StillSeek skips the search but can still extract a page.
- [x] Store the provider's last reported balance separately from usage observed by StillSeek. Refreshing a balance must not change local usage or configured limits.
- [x] Record request counts separately from costs. Mark the unit or upper bound as unknown when it depends on factors such as search depth or result count and cannot be determined in advance.
- [x] In [the retry store](src/ledger/retry.rs), distinguish shared account limits from key-specific restrictions. A rejected key should not disable other valid keys. Document how to recover after replacing a key without editing the database.
- [x] Tie each reservation to an account, period and request. A late response must not clear another reservation or credit a new period. Do not automatically refund a timeout after transmission if the charge is unknown.
- [x] Report ledger read, reservation and settlement errors separately from exhaustion or missing accounts. If a mandatory local limit cannot be checked, do not send the request.

### M2.2 · Retry decisions

- [x] Prefer provider error codes and retry hints. Record exhaustion only for the affected key, account or organization. Use the provider's reset time when available. Otherwise apply bounded backoff on demand, unless the provider requires a top-up. A configured account represents one shared quota; organization membership is not inferred across labels.
- [x] Retry rate-limited accounts after the cooldown. If HTTP 429 can mean either insufficient credit or too many concurrent calls, as with Linkup, try the next provider without blocking the first until the end of the month.
- [x] Compare cost and balance only when the balance is current and the units and scope match. A request that costs too much must not block a cheaper one. Show why the CLI or MCP skipped a request or why an actual call failed.
- [x] After a top-up, let users clear the quota backoff and consecutive exhaustion count for a provider (`tavily`) or one account (`tavily:personal`). Use `stillseek forget-failure` in the CLI, `pool.forget_failure()` in Rust and `pool_forget_failure` in MCP. Make no network call. Keep provider rate limits, authentication blocks, local usage and configured limits intact.

### M2.3 · Optional balance lookup

- [x] Keep `status` local. Add `status --refresh` for accounts that support a lookup. Otherwise use information from search and extraction responses when available. A failed lookup or stale balance does not prove exhaustion.
- [x] Show the unit, scope, source (provider, local estimate or unknown), observation time and next retry time. Distinguish no configured limit from an unknown provider balance.

| Provider | What the tests cover |
|---|---|
| Tavily | Distinguish key, account and pay-as-you-go limits in `/usage`. Handle HTTP 432 and 433 separately. |
| Keenable | Compare search `usage` with extraction `results[0].usage`. `/v1/billing` combines balances. `paid` describes a completed call. |
| Firecrawl | Check the team balance and billing period in `/v2/team/credit-usage`. The balance alone does not tell us whether overages are enabled. |
| Brave | Read monthly requests remaining only when a monthly limit applies. Do not interpret request counts as a dollar balance. |
| Linkup | Read account credits. An ambiguous 429 does not prove exhaustion. |
| SerpApi | Distinguish plan and total searches; the renewal date is optional. |

**Acceptance tests:** [Routing](tests/routing.rs), [balance lookup](tests/balances.rs),
[interface parity](tests/parity.rs) and [ledger tests](src/ledger.rs) run with
`cargo test --locked`. With mock servers, show that an unknown balance or failed
lookup still permits a search, confirmed exhaustion survives a restart only
for the affected accounts, and calls resume after a cooldown. Test local usage
across refreshes, conflicting key and account limits, out-of-order responses,
period boundaries and concurrent CLI and MCP requests. Verify that
`forget-failure` is local and idempotent, and cannot lift rate limits,
credential restrictions or locally configured limits.

## M3 · Release candidate

**Complete · 2026-12-14 UTC.** Tavily, Keenable and Firecrawl passed the
functional checks below. The production code was unchanged across those runs.
At `d6762a4`, all 90 offline tests, formatting and Clippy passed on Linux.
The live checks were not repeated to reassess existing evidence.
Provider balance reconciliation is not a release requirement.

### M3.1 · External input and credentials

- [x] Validate the initial destination and every redirect **before** connecting. [Direct HTTP](src/fetch_plain.rs) pins the validated addresses and uses no environment proxy. [Third-party extraction](README.md#fetching-a-page) runs on the provider's network.
- [x] Enforce a [5 MiB streaming limit](src/body.rs) for direct pages and provider responses. Apply [cancellation and a shared deadline](docs/interfaces.md#cancellation-and-deadlines) across the fallback sequence.
- [x] Test query keys, authorization headers, provider errors and command output against CLI JSON, MCP output, trace logs and SQLite using [dummy credentials](tests/safety.rs). Document the trust required for `key_cmd` and `base_url`.
- [x] Escape untrusted search and page fields inside MCP text boundaries. [Test titles, URLs, snippets, dates and page bodies](tests/parity.rs) while preserving ordinary JSON strings.

**Linux, 2026-12-13 UTC, `a90439b`:** A clean checkout with an isolated home
and no provider credentials passed formatting, Clippy with warnings denied,
87 offline tests and a debug install smoke test. The live test was ignored.
A separate CLI Ctrl+C check against a mock server stopped an in-flight call
and left one settled, uncertain request. No provider API was used.

<a id="live-checks"></a>

### M3.2 · Tests against real provider APIs

The [provider table](README.md#supported-providers) lists implemented features.
The records below describe individual test runs, not current service health
or automatic balance updates. **Verified** means search, page identity and
content, routing and local counters passed. **Partial** means a functional
check remains open. Billing observations are optional. Neither missing data
nor a discrepancy with provider billing blocks a release.

| Provider | Date (UTC) | Functional checks | Billing observations (optional) |
|---|---|---|---|
| Firecrawl | 2026-12-14 | Verified | Team credit changes matched. |
| Tavily | 2026-12-13 | Verified | Plan changes did not reconcile. |
| Keenable | 2026-12-14 | Verified | Page credits matched; organization USD did not reconcile. |
| Exa | 2026-12-12 | Historical search and extraction pass | Team balance not checked. |

Each run used an isolated ledger and a single provider. A successful search
returned three results with titles, URLs and snippets. The extraction target
was the [SQLite WAL documentation](https://www.sqlite.org/wal.html).

#### Firecrawl

**2026-12-14 UTC · `7e6edd7` · Verified.** Search returned three valid results.
The Markdown contained `sqlite`, `wal` and `checkpoint`. Each operation took
one Firecrawl attempt with no fallback. The adapter reports the requested URL,
so this check does not independently establish the final redirect destination.

Three CLI refreshes against `/v2/team/credit-usage` confirmed a two-credit
decrease after search and a one-credit decrease after extraction. The local
ledger counted 0 → 2 → 3 credits, two requests and no uncertain calls.
The run used five API calls in total.

**2026-12-12 UTC · Verified.** One search and one Markdown extraction each took a single Firecrawl call.
The text contained `write-ahead logging` and `checkpoint`. Separate reads of
`/v2/team/credit-usage` matched the ledger: two credits for the search and one
for extraction. This run used separate reservation costs for the two operations.
The CLI did not make the balance lookups.

#### Tavily

**2026-12-13 UTC · `83babe0` · Verified under the functional criteria.** Basic search returned three valid
results. The extracted URL matched the SQLite article and the text contained
`sqlite`, `wal` and `checkpoint`. Each operation took one Tavily attempt,
without fallback. The isolated ledger counted 0 → 1 → 2 requests with no
uncertain calls.

All three `/usage` lookups succeeded: before search and eight seconds after
each operation. The plan balance did not show the expected one-credit drop
at both steps. The probe cannot distinguish reporting lag from a different
charge. The original probe failed on that comparison alone. No calls were
made beyond the five approved requests.

**2026-12-12 UTC · Partial.** One Basic search and one extraction returned `provider = tavily` without
fallback. The first 8,000 characters contained `checkpoint` but did not match
the exact phrase `write-ahead logging`. Local `used` went from 0 to 1 to 2.
The `/usage` readings immediately after each call showed no change. Those
readings alone cannot establish the cost. This run predates the routing trace.

#### Keenable

**2026-12-14 UTC · `5517b3b` · Verified under the functional criteria.** Search returned three valid results.
Search and extraction each took one Keenable attempt. The page contained
`sqlite`, `wal` and `checkpoint`. The returned URL was `https://sqlite.org/wal.html`,
not the requested `https://www.sqlite.org/wal.html`. Only the `www.` prefix
changed. The original probe flagged the difference. On the same day, direct
requests to both URLs returned HTTP 200 and identical 42,143-byte HTML
responses (SHA-256: `f3467b530b883d4a00574fe1a898b3d121ed72764ae28cf66941080ac0badb9e`).
The [probe](tests/live.rs) accepts only this specific pair as aliases and
still checks the page text. No production URL handling changed.

The isolated ledger counted 0 → 1 → 2 requests with no uncertain calls.
The extraction result reported one fewer remaining credit than the search
response. All three `/v1/billing` lookups succeeded. The organization USD
balance decreased after search but did not decrease again at the check eight
seconds after extraction. That does not establish whether extraction was free
or billing was delayed. Check the dashboard before another run. The probe
used exactly the five approved calls.

**2026-12-12 UTC · Partial.** An initial HTTP 401 produced `key_rejected` and disabled the temporary account.
A new key and a separate ledger produced one successful search and one
successful extraction without fallback. The search used one free credit and
the reported balance matched the ledger. The page contained `sqlite`, `wal`
and `checkpoint`, but the returned URL did not exactly match the input.

After extraction, the ledger showed two credits used. At the time of the
check, `/v1/billing` showed a decrease equivalent to one credit. The adapter
now reads [per-page usage](https://docs.keenable.ai/credits), with a mock
regression test. The 2026-12-14 run above confirmed the one-credit change.

#### Exa

After confirming available free credits, we ran one `auto` search and one
single-URL extraction with separate reservation costs enabled. Both calls
succeeded without fallback. The page URL and title matched, and the text
contained `write-ahead logging` and `checkpoint`.

The responses reported `costDollars.total` of $0.007 for `search.neural` and
$0.001 for `contents.text`. The lowest [advertised search price](https://exa.ai/pricing)
does not apply to every search. Local `used` counted requests (0 → 1 → 2),
not dollars. We did not check the team balance after the calls.

#### Release verification procedure

- [x] Keep [the real API test](tests/live.rs) ignored by default. Require explicit approval for one provider and a fixed call budget. Reproduce exhaustion and authentication errors only on mock servers.
- [x] Rehearse with [mock providers](tests/live/mock.rs), a temporary config and a fresh ledger. Validate titles, URLs, snippets, page text, the chosen provider and a single successful attempt. Never count direct HTTP as extraction.
- [x] Verify local counters independently of optional provider observations. A refresh must not rewrite usage.
- [x] Verify Tavily using the [live procedure](docs/live-checks.md). Functional checks passed on `83babe0`.
- [x] Verify Keenable. The `5517b3b` results passed after confirming the two SQLite WAL URLs served identical HTML.
- [x] Verify Firecrawl or Exa. Firecrawl passed on `7e6edd7`.

Record the UTC date, revision, result by operation and local units. Include
provider observations and their source when available. Keep credentials, account identifiers and raw responses private.

For these development tests, start with providers that offer a monthly free
allowance without a payment card. Confirm the account's available free credits
and billing terms before making calls. Defer providers that require a card,
even if they offer credits. Keep their adapters and mock tests.

| Priority | Providers | Required checks |
|---|---|---|
| P0 · Required for release | [Tavily](https://www.tavily.com/pricing), [Keenable](https://keenable.ai/) and either [Firecrawl](https://www.firecrawl.dev/pricing) or [Exa](https://exa.ai/pricing) | Search, extraction, routing and local usage for all three |
| P1 · Recommended | Whichever of Firecrawl or Exa was not selected for P0, plus Jina | Search and extraction |
| P2 | SerpApi, Serper, Linkup, Parallel | Search |
| P3 | SearXNG | Search on a self-hosted instance |
| Deferred | [Brave](https://brave.com/search/api/), Kagi | Search with a card or paid account |

**Acceptance test:** Pass the safety regression suite and record verified
results for all three P0 providers. Missing credentials or budget leave a
check open. Mock results cannot substitute for a real API test.

## M4 · Public Rust library and release

### M4.1 · Public Rust API

- [x] Add `src/lib.rs` to the existing `stillseek` package. Share the routing loop, failure memory and ledger with the CLI and MCP server. Keep transport and storage details private.
- [x] Support explicit provider composition with `a.or_else(b)` returning `OrElse<A, B>`. Try the left side first. Rank accounts within each stage, never across stages. Keep the existing tier and remaining-quota order for configuration-driven pools.
- [x] Expose async search and extraction, typed results and errors, ordered routing traces, local status and `forget_failure()`. Let callers choose the ledger shared across runs. Balance lookup remains optional.
- [x] Add rustdoc examples and an external consumer test. Exercise the public API without credentials against mock providers. Keep the CLI and MCP regression suites passing.

**Acceptance test:** In a separate Rust project, compose `a.or_else(b)` with
`b` in a higher-priority tier. Confirm that `a` is called first and that `b`
receives the same query only after `a` reports exhaustion. Reopen the ledger and verify
that the next search skips the exhausted account without calling it. The trace
must distinguish the initial failure from the later skip. Verify that the CLI
and MCP server see the same failure memory.

**Passed on Linux, 2026-12-14 UTC · `b581aa3`.** The default build passed
99 tests including two rustdoc examples. With default features disabled,
63 passed. The real API probe stayed disabled. Formatting, Clippy and
rustdoc checks passed. See [library tests](tests/library.rs) and the
[cross-interface recovery test](tests/routing.rs).

A separate project built the [README example](README.md#rust-library)
against the unpacked local crate with default features disabled. The mock
server saw Tavily → Brave, then only Brave on restart, even though Brave had
the better tier. The CLI and stdio MCP server installed from that package
reported the same ledger state. This was a local debug install, not a
crates.io release. Recheck the final package after adding the license.

### M4.2 · Packaging and publication

- [x] Dual-license StillSeek under `MIT OR Apache-2.0`. Include both license texts in the crate.
- [ ] **Owner decision:** Choose target operating systems. Document how `search-pool` users can migrate config paths, environment variables, keyring entries and the ledger. Verify that usage and exhaustion records survive migration.
- [ ] Verify the package description, repository and README. Set a tested minimum Rust version in `Cargo.toml`. Include a changelog and instructions for installation, configuration, MCP integration and troubleshooting.
- [ ] Check repository and crates.io permissions and recheck the crate name just before publishing. From a clean release commit, inspect `cargo package --list --locked` for private config, databases, keys and logs. Pass `cargo publish --dry-run --locked`. Test both a Rust consumer and a CLI installation against the unpacked crate.
- [ ] **Only after explicit release approval**, tag the tested commit and publish to crates.io. Create a GitHub Release from the same tag with the supported features, known limitations and installation command.
- [ ] In a clean install directory, run `cargo install stillseek --version '=0.1.0' --locked`. Retest the CLI and stdio MCP server. Document how to yank a broken release, publish a fix and notify users.

**Acceptance test:** Without a repository checkout, add `stillseek = "=0.1.0"`
to a new Rust project and run the documented `.or_else()` example. Install
the binary separately, run a search, extract a page and inspect local usage.

## After the first release

| Priority | Candidate | When to consider it |
|---|---|---|
| Optional | Per-run call budget | When a caller needs a cap across retries and fallback. Count each actual call, not skipped accounts. Stop only that run. Consider a monetary cap only when the maximum cost is known before a call. |
| 1 | Batch search and extraction, concurrency limits, caching, Tavily Advanced | Usage traces show repeated requests, long waits or insufficient search depth. |
| 2 | An `academic` scope for arXiv, OpenAlex, Semantic Scholar and Crossref | Evaluations show that general web search misses relevant papers. |
| 3 | Prebuilt binaries, HTTP server | Users need installation without a compiler or remote access. |
| Experiment | Parallel search, deduplication and rank fusion | A fixed query set shows enough improvement over sequential fallback to justify the extra cost. |

Research applications handle question decomposition, evidence management,
checkpoints, citation checks and report writing. These tasks are outside
StillSeek's scope.
