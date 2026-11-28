# Market-data interfaces and Coinlake integration

Status: proposal for discussion, not an implemented interface. The first milestone is a
trustworthy read-only quote for one exact listing. This document separates general changes
that could be proposed to Terminal from the Coinlake-specific adapter and services.

## Motivation and current boundaries

Terminal's `tr-data` crate provides `MarketData`, built-in providers, provider routing and a
SQLite bar cache. The app's worker calls the trait off the UI thread. The data crate also
constructs the router, so an external provider cannot simply register itself with the default
application without application or router changes. The trait takes display-oriented strings,
and `Quote` requires a last price and previous close. Its live feed is a stream of bars, not
general quote or trade events. `Fallback` can substitute simulated data on provider errors.

Terminal also has a separate server-side provider interface for its gateway. This proposal
initially addresses the desktop client interface; it does not assume that the two provider
interfaces or their protocols are interchangeable. The browser has different networking and
runtime constraints and is not a first-milestone target.

## Outcomes

- A user can select an exact listing and see its venue, product type, price currency, source,
  observation time and freshness without mistaking a different market for that listing.
- Unsupported, unavailable, stale, simulated and real observations remain distinguishable.
- A provider can be developed independently of the UI, other providers and the cache engine.
- Existing non-Coinlake workflows keep working during an incremental transition.
- Historical bars, when available, retain listing, source and resolution identity in the cache.

## Proposed ownership

`tr-core` continues to own shared timeframes and bar types. A small, provider-neutral interface
crate would contain listing references, observation and history metadata, errors, and the
provider contract. Existing providers and routing stay in `tr-data` initially. An independent
`tr-coinlake` adapter depends on the interface and its own clients, but not on the UI or the
other providers. An application-level composition root chooses and wires providers; a common
interface crate must not depend on concrete implementations.

```text
Terminal app ──> router / built-in providers ──> market-data interface ──> tr-core
             └─> Coinlake adapter ─────────────> market-data interface
                         ├─> Instrhandler GraphQL
                         └─> Rayforce quote-state IPC
```

The crate names and whether extraction belongs upstream are open decisions. A separate crate
is not a runtime plugin: Rust code still has to be compiled into and wired into the app.
Feature-gating the native Coinlake adapter can keep its C toolchain and platform requirements out
of default and browser builds. The current `rayforce-rs` runtime and values are single-thread
bound; if used, a dedicated thread owns the runtime and IPC client, converts replies into owned
Rust data, and communicates with async callers through channels. Check wire compatibility,
timeouts, cancellation and reconnect behavior with the deployed service before selecting a
particular client revision.

## Listing identity

Do not derive identity from `BTCUSD Curncy` or equate BTC/USD with BTC/USDT. A listing reference
must distinguish at least its identity authority, venue, native symbol and product type. It may
include a catalog-assigned ID only when the catalog actually provides one. Where necessary,
include the validity interval or resolution time; symbol reuse and temporal identity must be
resolved by the catalog rather than guessed by Terminal. Base and quote currencies, precision,
status and display labels are metadata associated with that reference.

For example, `BIN / BTCUSDT / spot` and `BFU / BTCUSDT / perpetual` must never share an identity
or cache entry. The exact stability and uniqueness of any tuple or catalog ID must be verified
against Instrhandler; this proposal does not claim the tuple is a permanent global identifier.
Aliases and user-friendly Bloomberg-style labels are for search and presentation, not storage
identity. Ambiguous search results should be presented as choices rather than silently guessed.

## Observation and routing contract

The common interface needs to represent supported operations per listing. A provider can support
quotes without history or live bars. Distinguish unsupported, unknown listing, temporarily
unavailable, invalid response and stale observation; do not use a fabricated value as a status.
Batch operations need per-listing outcomes so that one missing listing does not hide others.

A quote should carry its exact listing, provider/source, optional last trade and bid/ask, price
currency and observation metadata. Event time, receive time, retrieval time and freshness have
different meanings; fetching an old observation again must not make it fresh. Each field or
observation needs its own timestamp and stale state where they differ. Retain explicit nulls,
sequence and source precision where relevant. Display a previous close or percentage change only
when its definition and period are known. A presentation conversion to floating point must be
checked and must not turn integer null sentinels into zero.

The router must use an explicit provider/listing mapping, not assume every crypto key is covered.
Where a fallback is allowed, it must name the actual source and preserve exact listing semantics;
a different venue, USD versus USDT, or a sample series is not the same observation. In normal
use, unavailable real data should be visibly unavailable. Simulated data should require explicit
demo mode or an explicit choice and be labelled per observation. Cached data should be labelled
with its source and age. Apply the same distinction to portfolio valuations, not just charts.

## Coinlake first slice

Start with exact `BIN / BTCUSDT / spot` lookup through Instrhandler. Query the existing quote
service for its mapped publisher and native symbol. Validate the result and expose last trade and
best bid/ask independently, including unavailable and stale states. The integration handoff in
`~/code/gloom-coinlake/docs/integration-handoff.md` describes the quote RPC and its known unit,
timestamp and null conventions. Its machine and deployment observations are dated and must be
rechecked, not treated as current service health.

The quote service is a state snapshot, not a durable history store or an established streaming
API. The first slice may poll with bounded frequency and timeouts; it must not manufacture a live
bar stream or a 24-hour close. Historical candles and streaming each require separate, verified
service contracts. Existing Terminal chart data from another provider must be labelled as such,
not presented as Coinlake history.

## History and cache

When the historical contract exists, define timestamp epoch and precision, time boundaries,
ordering, duplicate and correction policy, coverage, resolution, paging and partial results.
The cache key must include a verified listing identity, actual provider/dataset, timeframe and
bar timestamp; include any additional adjustment or aggregation parameters that change meaning.
Cache metadata must preserve observation and fetch times and provenance. A cache hit is not proof
of freshness and cannot substitute data from another source or product.

The current SQLite cache is a disposable chart-startup optimization. A Rayforce-backed cache is
an independent design decision: compare both against representative read, update and restart
workloads, and establish crash recovery, concurrency, eviction and migration behavior before
changing it. Coinlake's Rayforce quote service can be used without replacing this local cache.

## Delivery and validation

- Establish an upstream-neutral interface proposal and solicit feedback before committing to a
  large refactor. If upstream declines, maintain the narrow interface changes in the fork while
  keeping the Coinlake adapter separate; track the upstream base and rebase through normal
  integration work without rewriting published commits.
- Prototype exact catalog and quote calls with mocked services and a pinned IPC client. Test
  typed nulls, fixed-point conversion, timestamp epochs and precision, independent freshness,
  disconnects, timeouts and ambiguous or missing instruments.
- Wire one exact listing into a read-only Terminal quote view. Verify with an actual configured
  feed, compare the returned venue observation and record evidence, without injecting test data
  into the production pipeline. Show no-data and stale states honestly.
- Add structured identities and provenance through search, routing, display, portfolio repricing
  and cache in small, independently reviewable steps. Preserve old layouts through an explicit
  versioned migration and test ambiguous legacy symbols rather than silently mapping them.
- Specify and validate history before adding chart bars; specify stream semantics before adding
  streaming. Benchmark cache alternatives on the intended dataset and machine before replacement.

## Decisions still needed

- Confirm listing ID semantics, temporal resolution and publisher-to-venue mapping in
  Instrhandler and the active Coinlake deployment.
- Confirm the quote service's actual availability, endpoint, RPC compatibility, units and
  freshness behavior with the chosen Rust client.
- Agree on the location and compatibility policy for the common interface, and whether upstream
  will accept it. The present XDG PR is a useful signal but is unrelated to this design.
- Determine the history service and its entitlement, availability and timestamp contracts.
- Choose whether and how users select fallbacks and whether cached stale observations are shown.

## Upstream discussion draft

Terminal already has a useful `MarketData` trait. Would you be interested in a small,
provider-neutral interface boundary that external adapters can implement without depending on
the built-in providers? My use case is a local market-data source with exchange-specific spot
and perpetual listings, but the general problems also apply to multiple public providers.

I would propose incremental changes rather than a provider rewrite: first agree on a structured
listing reference and on how observations carry their actual source, timestamp and freshness;
then make provider composition possible outside the built-in router. Existing providers and
layouts would retain a compatibility path. A separate Coinlake adapter and its dependencies
would remain outside Terminal. It would be helpful to know whether you would consider that
direction and whether a separate interface crate or a smaller change within `tr-data` fits your
plans better.
