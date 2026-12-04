# Terminal's data architecture: the big picture

Status: 2026-11-28. This is the map from Terminal's side: what it talks to, where each kind of data comes from,
and what happens when something is away. What is behind the front (the services, repositories, machines) is in
[backends.md](backends.md). The plan and the dated log of how it got here are in
[serving-all-data-from-the-front.md](serving-all-data-from-the-front.md).

## Terminal in the picture

Terminal is a client. Live crypto candles, quotes, and books come from the Rayforce front for covered listings. It has its built-in providers (Yahoo, web sources, a
sample provider; `TR_PROVIDER=sample` runs offline), and **one optional address**, the *front*:

```toml
# ~/.config/terminal/prefs.toml
[data]
rayforce = "10.0.0.1:5017"   # host:port of the Rayforce front; absent: the built-in providers serve everything
adjusted = false             # true: stocks' and ETFs' bars use the adjusted close (see below)
```

With no front configured, nothing changes: the built-in providers serve every chart and quote (a Treasury yield is
the exception: no provider has a Treasury source any more, so a yield key then says that the front serves it). With
a front, what the front lists is served by it, and the providers keep the rest. The long-term direction is that the
front serves all market data and the providers shrink to nothing (phase 7 of the plan).

```
                        +--------------------------------------------+
   Terminal ----------> |  front  (Rayforce IPC, one address)        |
   (Rust)    5 calls    |  holds no data; asks whoever owns it       |
       |                +----+-----------+----------+----------+-----+
       |                     |           |          |          |
       |                  bars          IH       refdata    equotes      see backends.md
       |               (history)   (crypto      (everything  (live ETF
       |                           listings)    else listed)  and stock quotes)
       |
       '-- providers: Yahoo, web ... still serve what the front does not
```

## What Terminal asks the front

The client is `app/src/rayforce_history.rs`.

| Call | What for |
|---|---|
| `front_describe` | what the front serves and whether each of its upstreams answers now |
| `front_listings query limit` | every listing, qualified: this is what the command line and the dropdown search, and what decides which keys the front serves |
| `front_history ref resolution end limit` | the newest `limit` bars of one listing before `end`, in time order; weeks and months are rolled up on the server |
| `front_closes refs resolution limit` | the newest closes of many listings in one table: a yield's quote, the Treasury curve, sparklines |
| `front_quotes refs` | the live quote of each ETF or stock asked for |
| `front_issuer ref` | cached EDGAR issuer profile for the resolved listing, or null if it has no profile |

**A listing is a `{venue symbol}` dict, and nothing is read out of a symbol's text.** What it is (kind, base, quote,
margin, status, live, expiry) comes qualified from the source of truth, and what to call it comes from the front too:
the market key Terminal shows and accepts is `SYMBOL KEY`, the key label being the listing's own field
(`AAPL US Equity`, `SPX Index`, `US10Y Govt`, `CL1 Comdty`, `EURUSD Curncy`); crypto listings keep their venue and
kind (`BTCUSDT BFU Perp`). The kind of a listing, not its symbol, decides how it is routed.

## Where each kind of data comes from

| Data | History | Quote | Intraday charts |
|---|---|---|---|
| **Crypto perpetuals** (BFU) | the front, at every timeframe: Coinlake's 1-minute archive, rolled up | provider | the front |
| **Treasury yields** (`US10Y Govt`...) | the front, daily and wider | the front: the newest daily close; also the curve | provider (Yahoo): the front declares no intraday bars for them |
| **Indices, futures, FX** (`SPX Index`, `CL1 Comdty`, `EURUSD Curncy`) | the front, daily and wider (Yahoo's bars from 1927, loaded daily) | the front: live, from Yahoo through `equotes` (no bid or ask) | the front: Yahoo's bars through `equotes`, not stored |
| **ETFs and stocks** (`SPY US Equity`) | the front, daily and wider: the unadjusted close, with the adjusted one beside it | the front: live, last trade against the previous close (`front_quotes`, Alpaca's IEX feed); the provider if the front cannot | the front: Alpaca's bars through `equotes`, as traded (IEX volume), not stored |
| **Everything else** (news, options, Congress trades, Hyperliquid and the trading) | not through the front: their own services ([congress-service.md](congress-service.md), [trading-hyperliquid.md](trading-hyperliquid.md)) | | |

Three rules explain the table:

- **A daily close is not a live price.** The front's bars are end-of-day for everything but crypto, so a quote
  stays the provider's until the front has a live source for it: only yields (published once a day) and
  ETFs/stocks (a live feed) do.
- **Adjustment is the request's, not the identity's.** The front serves a stock's bars as traded (`close`) with
  Yahoo's adjusted close beside it (`adj_close`, which also folds in dividends). `data.adjusted = true` makes
  Terminal chart the adjusted close, scaling open, high and low by the same factor so a candle keeps its shape; the
  volume stays as traded. The default is the price as it traded. Quotes are always the live price.
- **The feed's own limits are kept, not hidden.** With the free IEX feed the volume is a few per cent of the market's
  and bid and ask are thin and stale after the close, so the front gives the last trade and the times, and leaves
  staleness to the client, which knows more than the service about what "stale" means at that moment.

## When something is away

| What fails | What Terminal does |
|---|---|
| No front configured, or none reachable at start | built-in providers for everything (yields excepted) |
| The front goes away | it keeps the last list of keys it served, so a key stays the front's; a chart of such a key reports the failure rather than quietly switching source |
| IH (crypto qualification) is away | the front lists and answers with the last qualification it had, or with `unknown` kinds; history is never lost for it |
| The quotes service (equities) is away | the front answers `front_quotes` with an error, and Terminal asks the provider for those stocks instead |
| A stock has no quote (not held, not traded yet) | the provider answers for that key |
| The loaders did not run | the front serves what it has, with its coverage dates: a chart shows the gap, nothing is made up |

Nothing is made up anywhere on the path: a part a source does not report is null, a missing bar is a gap, and an
empty answer is empty.

To check any of this from Terminal (the CLI and the app), see [verifying-live-quotes.md](verifying-live-quotes.md). Where it
stands and where to resume is in [next-steps.md](next-steps.md).

## What is left

- Crypto quotes are still the providers'; the live path for crypto
  (Aeron, a tickerplant) exists on the backend side but the front does not serve from it yet (phases 3 to 5).
- Terminal's built-in catalog and the dropdown's Yahoo search go once the front lists and quotes everything they
  cover; then the data crate's providers shrink to a client of the front, the sample data and the demo mode.
- The Coinlake archive that backs crypto history ends on 2026-11-13: it is appended by a script, not yet by a timer.
