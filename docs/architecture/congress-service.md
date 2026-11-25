# Congress disclosures service: design

Status: proposal, nothing built. The desktop keeps its local SQLite store and 30-minute ingest
until phase 4 below. This document covers moving STOCK Act disclosure ingest and storage out of
the Terminal client and into a service of its own; the market-data gateway in
[server.md](server.md) is a different service and stays separate.

Fact markers follow [server.md](server.md#interim-public-feed): **[repo]** is what the code in this
checkout does, **[unverified]** is an assumption nobody has checked, **[target]** is a goal.

## Why a service

- Every desktop ingests the same public filings on its own schedule. N machines fetch the same
  Senate eFD pages and House Clerk PDFs every 30 minutes, against two government sites that
  publish no API and rate-limit nothing politely. One ingester is also the only way to keep the
  fetch rate low enough to stay welcome there **[repo]**.
- The browser build has nothing. `crates/congress/src/db_web.rs` is a stub that returns empty
  results, and neither site allows cross-origin requests, so the Congress panes are desktop-only
  today **[repo]**.
- Normalisation is a moving target: parser fixes, roster merges, amendment handling. Each fix
  currently only reaches rows that machine fetches afterwards. A shared store reparses once and
  serves everyone.
- The dataset is public and read-only, append-mostly, and small. It has none of the properties
  that want a per-client database.

## What the desktop does today

| Piece | Behaviour | Code |
|---|---|---|
| Senate | eFD agreement + CSRF session, DataTables search API, HTML transaction tables | `crates/congress/src/senate.rs` |
| House | yearly `{year}FD.zip` XML index, PTR PDFs parsed with pure-Rust text extraction; scanned papers detected and recorded as `scanned` | `crates/congress/src/house.rs` |
| Rosters | clerk.house.gov `MemberData.xml`, senate.gov `senators_cfm.xml`; party/state, politicians keyed by bioguide ID | `crates/congress/src/roster.rs` |
| Ingest | incremental: rescan from `last_refresh_date` minus 7 days, current + previous year on first run, cap 2,000 new filings per chamber per run, 4-way concurrency | `crates/congress/src/refresh.rs` |
| Store | SQLite (WAL) at `<data dir>/congress.sqlite3`: `politicians`, `filings`, `trades`, `tracked`, `alerts`, `meta` | `crates/congress/src/db.rs` |
| Schedule | every 30 min in the app worker (`TR_CONGRESS_REFRESH_MIN`, `0` disables), plus `REFRESH`/F6 | `app/src/worker.rs` |
| Keys | filing `house:<DocID>` / `senate:<uuid>`; trades unique on `(filing_id, row_idx)`; alerts unique on `filing_id` | `crates/congress/src/db.rs` |
| Alerts | a new filing from a tracked politician inserts an alert row and emits `NewTradeAlert` (toast, `ALERTS n` badge) | `refresh.rs`, `app/src/worker.rs` |
| Performance | estimated per-trade returns from trades **plus market prices**, computed in the client | `crates/congress/src/performance.rs` |

Politeness is the `HttpSource` client: one user agent (`terminal/<version> (STOCK Act disclosure
reader; …)`), a cookie jar for the eFD session, 60 s timeouts, 300 ms between Senate search
pages, and the per-run cap **[repo]**.

## Scope and ownership

In scope: fetch, parse, normalise, store, serve read queries, and announce new filings.

Out of scope: per-user state (tracked politicians, seen alerts), notification delivery, anything
price-dependent (performance estimates stay where the prices are), and trading.

Proposed layout:

```text
services/congress/          new: ingest worker, store, RFL query surface, health
  ingest/                   Rust binary; depends on tr-congress (feature "ingest")
  query.rfl                 congress_*_v1 functions over Rayforce IPC
  README.md                 run, config, ports
crates/congress/            shared model/parsers; house/senate/roster/refresh stay server-side
```

`crates/congress` already splits along this line: `model` and `performance` build everywhere,
while `house`, `senate`, `roster`, `refresh` and `db` are behind the `ingest` feature **[repo]**.
The service uses the same parsers the desktop uses today; only the process owning them moves.

## Data model

Three public tables, the same shape as today's, minus the per-user ones:

| Table | Columns | Notes |
|---|---|---|
| `politicians` | `id`, `name`, `chamber`, `party`, `state`, `district`, `bioguide` | unique on `(chamber, name)`; bioguide joins across chambers and repairs source typos |
| `filings` | `id`, `chamber`, `politician_id`, `filed_date`, `url`, `kind`, `status`, `error`, `is_amendment`, `fetched_at` | `status` is `parsed` / `scanned` / `error`; `kind` is `electronic` / `paper` |
| `trades` | `filing_id`, `row_idx`, `politician_id`, `ticker`, `asset_name`, `asset_type`, `owner`, `tx_type`, `amount_min`, `amount_max`, `tx_date`, `notification_date`, `filed_date`, `comment` | unique on `(filing_id, row_idx)`; indexes on `(ticker, tx_date)`, `(politician_id, tx_date)` and `filed_date` |

Decisions to keep:

- Amounts stay as the disclosed band (`amount_min`/`amount_max`), never a single number. The
  midpoint is a client-side weighting choice (`AmountRange::midpoint`) **[repo]**.
- `tx_type` keeps partial sales distinct (`SalePartial`), because scoring a partial sale like a
  full one would overstate the avoided move.
- Every trade row carries its filing's `url`, so any client can link to the source document
  without the service serving the document itself.
- Raw PDFs and HTML are fetched, parsed and dropped today **[repo]**. Whether the service should
  keep them is an open question (below).

## Ingest

- Cadence stays 30 minutes incremental, with the same 7-day re-scan window; the index is
  sometimes late, and re-scanning is cheaper than missing a filing.
- One ingester, with a lease (advisory lock or a `meta` row with an expiry) so a second replica
  idles instead of double-fetching. Ingest is idempotent anyway: filing IDs are the primary key,
  and a run that repeats a filing writes nothing new.
- First run backfills the current and previous year, as now. Extending coverage further back is a
  one-off, capped run; the public record reaches to 2012.
- Failures are recorded per filing (`status = error` plus the message) instead of aborting the
  run. Add an attempt counter and stop retrying a filing that has failed repeatedly, so one
  broken PDF cannot cost a fetch every 30 minutes forever **[target]**.
- Rosters refresh daily rather than every run: they change rarely and are two extra requests.
- A scanned paper filing is recorded, not parsed. It stays visible in the feed as a filing with
  no trades, which is what the UI shows today **[repo]**. OCR is out of scope.

## Storage

v1 uses **SQLite on the service host**, with the schema above, WAL, and the queries the client
already has. Rationale:

- Ingest is a transaction-like loop (insert a filing and its trades). SQLite gives that for
  free, including the `UNIQUE` constraints that make re-ingest harmless.
- The dataset is small: order 10⁵ trades over several years **[unverified]**, single-digit tens
  of MB.
- Rayforce is not a drop-in replacement here. The bindings give in-memory tables with a
  select/agg/where/join/insert/upsert builder, plus **splayed** (one file per column) and parted
  tables that are loaded and saved whole; there is no SQL, no transactions and no per-row durable
  write. Swapping it in today would mean rewriting every query and owning write-back, for a
  dataset that fits in a page cache.

The schema is column-shaped on purpose, so moving to splayed Rayforce tables later is mechanical:
one directory per table, `filed_date` as the partition or the sort key, symbol columns against a
symfile. Revisit only if the service grows analytics that need it, or if the client-side
performance estimates move server-side.

Backups are a nicety, not a requirement: the data is public and re-ingesting reproduces it
(assuming the upstream sites still behave).

## Service surface

Read queries over Rayforce IPC, the transport Terminal already uses for chart history
(`app/src/rayforce_history.rs`, which calls the dm bars service directly) **[repo]**. A Rayforce process
loads `query.rfl`, which answers named functions; the Rust ingester owns the database file and the
RFL side reads a snapshot it exports on each refresh (or queries SQLite through a small Rust
function surface — see open questions).

| Function | Arguments | Reply |
|---|---|---|
| `congress_latest_v1` | `limit`, `chamber`, `party`, `side` | `page` dict: `trades` table, `fetched_at`, `coverage_end` |
| `congress_ticker_v1` | `ticker`, `limit` | `page` dict, same shape (feeds chart markers and the per-ticker pane) |
| `congress_politician_v1` | `bioguide`, `limit` | `politician` dict + `trades` table |
| `congress_politicians_v1` | `query`, `limit` | `politicians` table for the directory and `POL` search |
| `congress_filings_v1` | `since` (filing watermark), `limit` | new `filings` table, for alert evaluation |
| `congress_meta_v1` | — | `last_refresh`, `last_refresh_summary`, counts, coverage window |

Shapes follow the history service: a dict with a `page` key holding tables, timestamps as
Rayforce temporals, symbol columns for tickers and parties. The limit is clamped per function,
as the chart history client clamps its limit to 5,000.

Versioning: the `_v1` suffix stays, and a breaking change adds `_v2` rather than changing a
column, matching the history service's contract **[repo]**.

Push: whether the Rayforce IPC layer can push to a slow subscriber is **[unverified]**. v1 polls
`congress_filings_v1` every 30 s from the client, which is enough for filings that arrive at most
a few times an hour. A push topic is a later optimisation.

For the browser, TCP IPC is not reachable. The web needs the planned gateway to expose these
queries over the same WebSocket the market data uses (server.md §3.5, §4), or an equivalent HTTP
facade next to the service. Until one exists, `db_web.rs` stays.

## Per-user state

Tracked politicians and alerts are **not** part of the public dataset and must not become
server-side rows without accounts:

- The client keeps a set of tracked bioguide IDs and a filing watermark in its own settings
  (`prefs.toml` on the desktop, `localStorage` in the browser) **[target]**.
- On each refresh it asks for filings newer than its watermark, raises a toast/badge locally for
  the ones filed by tracked politicians, and advances the watermark. Message formatting moves to
  the client; the service only supplies filings and trades.
- When accounts exist (server.md §8), the same records can move into the user document store, so
  tracking and alerts follow a person across devices and the server can push. That is a gateway
  concern, not a congress-service one.

## Client integration

- A `congress_client` module in the app, modelled on `rayforce_history.rs`: a dedicated thread
  with a Rayforce runtime and a `TcpClient`, requests over a bounded channel, replies by
  `oneshot`. Configuration in `terminal.toml`:

  ```toml
  [congress_service]
  port = 5018
  ```

- The worker's existing `Request::{Latest, TickerTrades, Profile, SearchPoliticians, Track,
  Alerts, RefreshCongress}` keep their shapes, so the panes do not change; only where they read
  from does (`app/src/worker.rs`) **[repo]**.
- Chart markers keep coming from `congress_ticker_v1`; `has_congress_trades` becomes a cache
  lookup instead of a SQL query.
- Performance estimates stay client-side, because they need market prices and the perp-versus-
  stock labelling rules (server.md §13, risk 2) that only the client's provider layer knows.
- The `congress` Cargo feature loses its meaning once ingest is remote: the desktop builds
  without SQLite again, which is what the default build does today **[repo]**.

## Legal and display

- Congressional disclosures carry statutory limits on commercial use (Ethics in Government Act);
  still **[unverified]** for our use, and it needs review before the service serves them to the
  public web.
- Every row keeps its `url`, so attribution and "open the filing" stay possible even when a
  `DisplayPolicy` restricts the data itself (server.md §3.1).
- No enrichment beyond what the filings say: no inferred amounts, no third-party annotations.

## Operations

- One small VM, ideally the host that already runs the Rayforce history service; the ingest needs
  no CPU for long stretches and the store is tiny. Cost is in the single-digit dollars a month,
  against about $80 for the market-data gateway **[repo]**.
- `/healthz`, `/readyz`, and metrics for: refresh duration and outcome, new filings and trades per
  run, parse errors, the scanned backlog, and database size. Alert when no successful refresh has
  happened in 2× the interval, and when error filings for one chamber exceed a threshold in a day
  — that is usually a site change.
- Logs: one line per run with the existing `RefreshReport::summary()` shape, which already
  carries counts per chamber.

## Phased plan

| # | Change | Proves |
|---|---|---|
| 1 | `services/congress` binary runs the existing refresh into the existing SQLite schema; the desktop `congress` feature turns off by default | ingest leaves the app process and produces identical rows |
| 2 | `query.rfl` + `congress_*_v1` over IPC; the app reads through `congress_client` while keeping its local DB as a fallback | the feed, ticker, profile and marker panes are byte-for-byte equivalent |
| 3 | Tracked IDs and the watermark move to client settings; alerts are evaluated client-side | alerts still fire with the server holding no user state |
| 4 | Delete the local ingest and `db.rs` from the desktop path (the crate keeps `model` and `performance`) | the desktop builds without SQLite and the Congress panes work against the service only |
| 5 | Web: gateway or HTTP facade serves `congress_*`; delete `db_web.rs` | the browser gets the Congress panes |

Each phase is a small PR that leaves the app working. Phase 4 is the point of no return for local
storage; until then the desktop stays self-sufficient.

## Risks

1. **Scraping fragility, now shared.** One ingester means one point of failure. Mitigation: the
   fixture tests already cover multi-page PDFs, page-break rows, scanned filings and Senate
   tables **[repo]**; add a canary that fetches one page per site per hour and records shape
   changes.
2. **Legal and display limits** on the public web, still **[unverified]**.
3. **Browser transport.** Rayforce IPC is TCP; the web path needs the gateway. Until then the web
   keeps the stub, which is no worse than today.
4. **Amendments.** A PTR that amends an earlier one should not double-count trades. Today both
   filings are stored and `is_amendment` is only a flag **[repo]**. Decide explicitly (below).
5. **Single-instance assumption.** Two ingesters without a lease would double-fetch; the cap and
   idempotency limit the damage but do not remove it.

## Open questions

1. Keep raw documents on the service (link targets, and reparsing after a parser fix without
   re-fetching)? PTR PDFs are on the order of 100 KB–1 MB each **[unverified]**, so a few years of
   them is a few GB.
2. Amendments: replace the superseded trades on ingest, or keep both filings and let clients
   filter by `is_amendment`?
3. How far back does the backfill go (the public record reaches 2012)?
4. RFL reading a Rust-owned SQLite database, or the Rust side exporting splayed tables for RFL? The
   first keeps one writer and no export step; the second keeps RFL purely on Rayforce data.
5. Is `services/congress` the same deployment as the Rayforce history service, or a sibling?
