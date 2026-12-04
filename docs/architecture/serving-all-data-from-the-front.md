# Serving all market data from the front

The big picture, from Terminal's side, is in [overview.md](overview.md), and what is behind the front (repositories,
services, machines, why it is cut this way) in [backends.md](backends.md); where it stands and where to resume is in
[next-steps.md](next-steps.md). This document is the plan and the dated
log of how it got there.

Status: plan, written 2026-11-26. It records what exists, what a security is, the phases that
retire the Rust data adapters, and the decisions still open. Phases 1 and 2 describe work not
yet done.

## Goal and principle

Terminal's data comes from one Rayforce process, the **front**
(`ocaml/src/rftp/rfl/front.rfl` in deepmarker/dm). Terminal knows its address and nothing else.
Each capability the front serves appears in `front_describe`, and Terminal enables panes from
that. An adapter in `crates/data` is deleted only once the front answers its operation, per
operation and per asset class, never before. A source that fails is an error the interface
shows; generated data is never substituted for bars, quotes or the yield curve (it is allowed
only where the data type carries its own `simulated` mark, and in the explicit demo mode
`TR_PROVIDER=sample`).

`terminal cli` is the acceptance tool at every step: it shows which source answered, and it
reads the same preferences and environment as the app.

## Where things stand

- **Terminal's data layer** is the `MarketData` trait: history, quotes, live, search, news,
  options, order book and the Treasury curve. The adapters behind it are about 1,960 lines:
  Yahoo, Binance and Coinbase, Treasury, Alpaca, RSS, a router and a sample provider.
- **The front** serves one operation, history, plus `front_listings` and `front_describe`,
  from the bars service, for 30 BFU (USDⓈ-M futures) symbols, 1m to 1M, up to 2026-10-10. That
  is a static snapshot: nothing is current.
- **dm has more that the front does not expose yet**: `quotes.rfl` (the latest trade, best bid
  and offer and statistics per instrument), `book.rfl` and `depth_rdb` (current books), a
  tickerplant, the instrument-identity registry, and a Congress service designed over the same
  IPC. The live stack was not running on the dev host when last checked.
- **Only crypto exists in Coinlake.** Equities, ETFs, FX, indices, commodities and rates have no
  source in dm; the Rust adapters are their only source.
- **Memory is bounded**: the front and the bars service run under `-m`, and a request reads a
  window, not a symbol's history (about 190 MB and 13 ms for the newest 500 hourly bars).

## What a security is

The Bloomberg yellow key (`Equity`, `Index`, `Curncy`, `Govt`, `Comdty`, …) is a coarse market
sector used to find a security. It does not say what contract it is, and it is wrong for most
of what Coinlake holds: a perpetual swap is not a currency pair, and `BTCUSD` in Bloomberg's own
usage is a USD-quoted spot pair, not a USDT-margined perpetual.

A security is therefore described by three fields, and the yellow key is only a display
mapping on top:

- **kind**: spot, perpetual, dated future, option, share or ETF, index, yield.
- **underlying**: crypto, FX, equity, commodity, rate, index; for derivatives also the margin
  or settlement asset, and later the multiplier, expiry, strike and side.
- **venue**: BIN, BINUS, BFU, BFC, HL xyz, and so on.

| Kind | Examples | Yellow key | In Coinlake today |
|---|---|---|---|
| Spot pair | EURUSD, BTCUSD | Curncy | BIN and BINUS archives exist, not loaded |
| Perpetual | BFU BTCUSDT, BFU XAUUSDT, HL `xyz:AAPL` | Perp | 30 BFU loaded |
| Dated future | BFU quarterlies (53 in the klines) | Fut (proposed) | in the klines, not loaded |
| Option | Binance options | not decided | none |
| Share or ETF | AAPL, SPY | Equity | none |
| Index | SPX | Index | none |
| Yield | US10Y | Govt | none |
| Commodity | CL1 | Comdty | only through perps on commodities |

The 30 loaded BFU symbols are 17 crypto USDT-margined perpetuals, 3 USDC-margined perpetuals
(BTCUSDC, ETHUSDC, SOLUSDC), and 10 perpetuals on non-crypto underlyings: metals (XAU, XAG),
oil (CL, BZ), stocks (SNDK, MU, SKHYNIX) and ETF-like contracts (SOXL, KORU, SPCX). None of the
30 is a `Curncy`.

### How the front names a listing

A listing is a dict, `{venue: 'BFU symbol: 'BTCUSDT}`: the venue, which says the product too, and
the venue's own symbol. Nothing is read out of a string. The same dict grows fields (kind,
margin, expiry) as the identity does, and a front refuses a field it does not know. An *alias*
is a string the front's configuration gives a listing, for a client whose keys are strings; it
is looked up, never parsed, and is a convenience, not an identity. The display id
`BFU/BTCUSDT` of a `front_listings` row is for display and search only.

### The listing on the wire is qualified (decided 2026-11-27)

What crosses the wire is already parsed. A `front_listings` row, and the `ref` a client sends
back, carry the fields of the identity, not a string a client must read:

| Field | Meaning | Example |
|---|---|---|
| `venue` | where it trades; says the product too | `'BFU` |
| `symbol` | the venue's own symbol | `'BTCUSDT` |
| `kind` | `'spot`, `'perp`, `'future` (later `'option`, …) | `'perp` |
| `underlying` | what it tracks: `'crypto`, `'fx`, `'equity`, … | `'crypto` |
| `margin` | the settlement asset of a derivative, else null | `'USDT` |
| `expiry` | a dated future's last day, else null | null |

The front passes these through from data and never infers one from a symbol's text. An alias
(`BTCUSDT BFU Perp`) is only how a person types or reads the record: a client parses it once, at
the edge, or builds it from the fields. The front therefore needs no generated aliases.

**Where the fields come from.** From IH, the instrument handler, which keeps a point-in-time
product record per listing (`proto/pb/dm/common/product.proto`: `Details.instrument` is a `Spot`
with base and quote, or a `Derivative` with `underlying`, `expiry` and a kind of `LINEAR`,
`INVERSE` or `QUANTO`; `GetProductHistory` serves it). The Binance adapter
(`instrhandler/lib_binance/instr_binance.ml`) fills it so: BIN and BINUS are spot with base and
quote tags; a BFU perpetual is a `LINEAR` future with no expiry (its delivery date, when it is
settled, goes to `delisting`); a dated BFU future has the delivery date as `expiry`; BFC is an
`INVERSE` future with `expiry` set from the venue's delivery date. What the Coinlake definition
schema serves drops almost all of this: it carries the quantity unit, the scales and an
`instrument_class` of `X` or `F`, and every other field is null
(`doc/instrument-definition-backfill.md`). So the data exists in IH, and the gap is in the export.

Open points, to check against IH's data before building on them: a BFC perpetual may carry a
far-future delivery date as `expiry`, so "no expiry means perpetual" holds for BFU only; the
Binance adapter does not set `underlying`, only the `base` and `quote` tags; margin is not a
field, but follows from the kind (linear: the quote asset; inverse: the base); and IH's history
starts when it started observing (2026), so listings that were delisted before then have no
record.

**How they reach the front: a Rayforce IPC endpoint on IH (decided 2026-11-27).** IH already
serves its product cache over Async-RPC (`Product.RPC`, the `state_rpc` update stream), over
Restate (`GetProductHistory`) and publishes each change on Aeron (`ProductUpdate`); a read-only
Rayforce IPC endpoint is one more facade over the same cache, and the front already pulls from
the bars service over IPC. The alternatives were rejected: IH linking a Rayforce client to push
(IH then carries the reconnect and backoff of a peer that may be down), and a consumer of the
Aeron `ProductUpdate` stream posting into a mirrored table (one more process, and a table that can
drift from IH's). The pull needs no stream to join and no initial fill.

- **IH (done 2026-11-27, dm `01b07c416`).** `ocaml/src/instrhandler/lib_rayforce` serves the
  product cache over the Async server that `ocaml/lib/rayforce-ipc` already had (it needed no
  new listener), started by `instrhandler_service --rayforce-port N [--rayforce-bind ADDR]`,
  read-only, answering from the cache without the actor queue, with no credentials: bind it to a
  private address. One call, `(.ipc.send h (list 'ih_listings 'BFU 'BFC))`, answers a table
  ordered by venue and symbol: `venue symbol kind base quote margin status live expiry
  listing delisting observed`, nulls as nulls, no argument meaning every venue. The mapping is in one
  place there: `kind` is IH's own `Product.kind_string` (`spot`, `perp`, `future`, `option`,
  `index`, else `unknown`), so a future with no expiry is a perpetual and one with an expiry a
  dated future; a settled perpetual's delivery date is its `delisting`, not an expiry; `margin`
  is the quote asset of a linear contract and the base of an inverse one; `base` and `quote`
  come from the spot record or the adapter's tags. Tested on the mapping, over the wire, and
  against a real `rayforce` process calling it. **Not yet run against the service itself or
  its real data.** What IH has is base and quote, not the category of the underlying (crypto,
  commodity, equity); the listing carries `base`, and a category is a separate field to source.
- **The front.** `front_catalog` joins the bars catalog with the `ih_listings` answer and caches
  it, refreshing when a lookup misses (as the generated-alias index does today). An IH that is
  down costs a stale cache, not history serving. A listing IH has no record of is listed with
  `kind` unknown, never labeled by a rule.
- **Removed from the front** once this works: `front_kind_of`, the venue table, the generated
  aliases and their index. The alias is built by the client from the fields.

Checked against IH's real records on the dev host (2026-11-27, 75,151 listings over 26 venues):

- **The 30 loaded BFU symbols are all there and all `perp`** with no expiry, margin in the quote
  asset (USDT or USDC), status `active`. That includes the ten non-crypto ones (XAU, XAG, CL,
  BZ, SNDK, MU, SKHYNIX, SOXL, KORU, SPCX). The risk read from the adapter's code, that
  `TRADIFI_PERPETUAL` would read as a dated future, did not show up in the data.
- **COIN-M perpetuals read as `perp`** with no expiry, margin in the base asset (`AAVEUSD_PERP`,
  margin `AAVE`), so the BFC risk did not show up either. BFC also lists a price index per
  asset (`AAVEUSD`, kind `index`, no base or quote): not a tradable listing, so the front leaves
  `index` out of `front_listings`.
- **A dated future's name does not say it is one.** `ANTHROPICUSDT` on BFU is a `future` with an
  expiry of 2026-11-17 and status `disabled`, and no underscore. A rule on the symbol's text
  would have called it a perpetual, which is the case for reading the fields.
- **`status` is the venue's last report, not the truth now.** `BTCUSDT_260925` expired in
  September and still reads `active`, with `expiry` and a `delisting` of the moment IH noticed
  it gone: when a symbol leaves a venue's listing IH keeps its last record and stamps
  `delisting`, and leaves `status` alone, by design. IH's own `is_live_at` already says the
  contract is not live, so the endpoint serves that verdict as a `live` column, computed per
  call. The front and Terminal filter on `live`, and never re-derive it from `status`,
  `expiry` and `delisting`.
- **Coverage:** every `perp` or `future` row has a margin, and no non-index row has an empty
  base. IH holds 7 BFU and 15 BFC dated futures, against the 53 in the klines archive: IH only
  knows what it has observed since 2026, so a listing delisted earlier has no record.
- **Freshness:** `observed` runs from 2026-08-22 to the moment of the check.

Still open: how the front treats a listing IH does not know (the archive's older dated
futures): listed with `kind` unknown, or left out.

### The key grammar, adapted for crypto (decided 2026-11-27)

Terminal follows the Bloomberg command shape: a security, optionally a function, then Enter. A
security is `TICKER [market] KEY`. For crypto the slots become:

| Slot | Bloomberg | Crypto |
|---|---|---|
| ticker | the security's symbol | the venue's own symbol (`BTCUSDT`, `BTCUSDT_260626`); `BTC/USDT` still rewrites to `BTCUSDT` |
| market | a country or pricing source (`US`, `BGN`) | the **venue** (`BFU`, `BFC`, `BIN`, `BINUS`, later `HL`); `US` stays the country of equities |
| key | the sector (`Equity`, `Curncy`, ...) | `Curncy` for spot, and our own `Perp` and `Fut` (later `Opt`) for derivatives |
| function | `GP`, `DES`, ... | unchanged |

- **The key names the kind of instrument, not what it tracks.** `XAUUSDT BFU Perp` is a perpetual
  contract and carries `Perp` though its underlying is a commodity.
- **A key is a name for a person.** The client builds it from a listing's fields (symbol, venue,
  kind) and looks it up among the front's listings, which sends back the `{venue symbol}` dict;
  nothing is parsed out of a symbol, and the key is never sent. `parse(key())` returns the same
  security, so saved layouts and watchlists reopen on the same listing.
- **`TICKER VENUE KEY` is only read when the market word is not `US` and the key is `Curncy`,
  `Perp` or `Fut`.** `AAPL Perp` with no venue stays the `PERP` function (switch to the HIP-3
  perp), and `CL1 FUT` with no venue stays a commodity. The label `Fut` beside a venue is ours.
- **No venue typed** (`BTCUSDT`): the front's listings with that ticker are the candidates. One
  match opens it; several are offered in the dropdown, each with its venue and kind, and the command
  line asks to pick one. There is no hidden default venue, no order of preference to remember.
  (A preference order may be added later if asking proves tedious.)
- **The dropdown** searches `front_listings` (id and base asset) beside the catalog and the
  providers; it shows a key only for a kind that has a label, and marks a listing that is not live.
  It shows the venue's code (`BFU`); a friendlier name may be shown beside it, but the typed key
  keeps the code.
- **No session.** Crypto trades around the clock, and daily bars roll on UTC midnight.
- **Hyperliquid fits the same scheme later:** a HIP-3 perp is a perpetual on the `HL` venue
  (`AAPL HL Perp`), which would retire the special `xyz:AAPL` key and the dedicated asset class.
  That touches more than a dozen sites, so it comes after this, gradually.

### Two worked examples

- `BTCUSDT BFU Perp`: kind perpetual, underlying crypto (margin USDT), venue BFU. The front
  has it; the key is typed with its venue because several venues and kinds share the ticker.
- `AAPL`: kind share, underlying equity, venue the US composite market. Its options (`OMON`)
  and the Hyperliquid perpetual (`xyz:AAPL`, reached by `PERP`) are separate instruments linked
  by the underlying, not the same key. For equities the request also carries what crypto does
  not need: adjustment (split and dividend), session (regular or extended hours), feed
  (consolidated or IEX-only), currency, and the exchange's session date for a daily bar
  (the bars service rolls days up on UTC midnight, which is right for crypto and wrong for AAPL).
  These belong to the request, not the identity, and to the cache key.

## Phases

Each phase is shippable and names what it lets us delete.

1. **Identity from the front.** The command line and the dropdown reach every listing in
   `front_listings`; the front generates an alias for each listing from the kind of contract
   its venue lists, not from hand-written configuration; `terminal cli resolve` agrees. No new
   data. Removes the crypto entries of the Rust catalog and the Binance symbol search. Exit:
   every listing the front lists opens from the command line and the dropdown.
   *Front half done (2026-11-27):* a listing is named by a `{venue symbol}` dict, never a
   string taken apart; `front_listings` and the history reply carry it qualified (`kind`,
   `base`, `quote`, `margin`, `status`, `live`, `expiry`, `listing`, `delisting`), read from IH
   through its Rayforce endpoint (dm `01b07c416`, `a76fa002e`, `06a9179bb`; the front, `0ec6c0723`).
   The front has no aliases and infers nothing from a symbol. Terminal's client builds the key
   `TICKER VENUE LABEL` from a listing's fields, finds the listing a key names among the
   front's, and sends the dict; `terminal cli listings`, `history` and `describe` work through
   the whole stack (bars, IH, front).
   *Terminal half done (2026-11-27):* the command line reads `TICKER VENUE KEY`
   (`BTCUSDT BFU Perp`, `BTCUSDT_260626 BFU Fut`, `BTCUSDT BIN Curncy`) into a `Security` with a
   venue; a bare symbol the front lists once opens that listing, and one it lists several times is
   asked about, never guessed; the dropdown and `terminal cli search` suggest the front's
   listings first, described in words (`XAU/USDT perpetual · USDT-margined`, `· not live`).
   *Left:* a friendlier venue name beside its code in the dropdown, and the live feed, which a
   front-served chart still does not have (phase 4).
2. **Current bars.** A scheduled append job, spot (BIN) and more symbols, and the gap after
   2026-10-10 closed. `front_listings` reports each listing's last bar. Then Binance and Coinbase
   history can go. Exit: `terminal cli history` shows the front for every crypto key, and the data
   is fresh.
   *Append tool done (2026-11-27, dm `d29d52a48`):* `scripts/rayforce-klines/append.sh` asks the
   Coinlake API only for what a bars database lacks and appends it as new partitions
   (`rfl/append.rfl`), without a rebuild; a row already held is never appended twice, so a rerun
   adds nothing; tested with exports that overlap, bring a new symbol and use wider integers, and
   against the bars service. A daily systemd timer is documented in the rftp README, not installed.
   *Catch-up done (2026-11-27):* the 30 BFU symbols now run to 2026-11-13 23:59 (53,570,018 rows,
   served by the front; checked through `front_listings` and `front_history`). Two facts about the
   source, not the tooling: the Coinlake archive itself ends at 2026-11-13 (a later window is refused
   with "no data available"; its range metadata says 2026-10-01 and is stale), so the bars are two
   weeks behind today; and the archive holds nothing between 2026-10-11 00:00 and 17:59 (18 h, a gap
   in every symbol, left as a gap, nothing synthesized).
   *Left:* get the archive current (a reconstruction run past 2026-11-13, then `append.sh` daily via
   the documented timer, not installed), BIN spot and more symbols (a database per venue and
   resolution, built with `replay.sh`). Crypto candles now require front coverage for the venue,
   symbol and timeframe.
3. **Quotes.** A batch `front_quotes` with last, previous close and per-field staleness, first
   from bars and then from `quotes.rfl`. Removes crypto quotes.
4. **Live.** A push channel from the tickerplant through the front for the open chart's
   current bar. Needs the live stack running. The adapters had none, so nothing is removed.
5. **Order books.** Arjuna serves BTCUSDT and ETHUSDT on BIN through `front_book` over
   `book.rfl`. Terminal’s direct Binance and Coinbase REST adapter has been removed.
   Saved panes for uncovered listings need a covered listing to show live data.
6. **Non-crypto.** Vendor adapters move server-side as scheduled loaders that write the same
   layout under new venue codes, so Terminal never calls a vendor. Order: the Treasury curve
   (small, official), then daily FX, indices and commodities, then equities; options and news
   last. Congress follows its own design (`congress-service.md`).
   *Decided 2026-11-27:* personal use of the data is fine for now (so Yahoo's daily bars are
   acceptable), and loaders run as systemd user timers on the laptop. Loaders are written in
   Python (standard library only), not in Rust; the writer is the Rayfall one crypto uses.
   *First slice done (2026-11-27, dm `24dbb1e98`, `37f7cafde`, `8ae7a989b`):* the bars service reloads
   its databases with `bars_reload`, with no restart; `ocaml/src/rftp/loaders/` holds the loader contract
   (`fetch.py --out bars.csv`) and `run.sh`, which appends through `append.rfl` and reloads; `ust` loads
   Treasury.gov's daily par yields 1990 to today (96,717 bars, venue `UST`, `US1M` ... `US30Y`, open = high
   = low = close = the yield). What a symbol IS comes from the **reference-data service**
   (`rfl/refdata.rfl`, decided 2026-11-28): a directory of `<VENUE>.csv` files (`refdata/ust.csv`), IH's
   listing columns plus `name`, `group`, `key` and the vendor's own `source_symbol`, served as
   `refdata_listings` (IH's table, so IH could replace or feed it later) and `refdata_catalog`. The front
   reads it like IH (IH wins for the venues it covers; the last answer is kept if it goes away), and a
   loader takes its symbols and their vendor names from the same file, so the two cannot drift. The earlier
   per-loader `listings.csv` and the bars service's `bars_listings` are gone. Terminal: a `yield` listing is
   the catalog's own `US10Y Govt` key, so `terminal cli history "US10Y Govt"` reports the front as its source.
   *Next, on the same service:* the universe grows (FX, indices, commodities, ETFs, stocks, from the symbols
   Terminal's catalog holds today), `front_listings` carries `name`, `group` and `key`, and Terminal's catalog
   shrinks to nothing as it takes them from the front; with the front listing every class, the dropdown's
   Yahoo search can go.
   *Treasury slice finished (2026-11-27, dm `168365ae7`):* `front_closes refs resolution limit` answers
   the newest closes of many listings in one table; Terminal makes its Govt quotes (last close, the
   one before it, the last eight closes) and the yield curve (the tenors' daily closes grouped by
   day, then a month and a year before) from it, `terminal cli quotes` and `terminal cli curve`
   report the source, and a yield is the front's at daily and wider timeframes only (its intraday
   charts stay Yahoo's, decided from the listing's kind). `treasury.rs`, its FRED fallback, its
   fixtures and the catalog's `treasury` and `fred` columns are deleted: with no front configured
   a Treasury key reports that the front serves it, rather than answering from another source.
   The `Govt` rows of a watchlist and the curve pane therefore need the front. A side effect:
   a front-served crypto key now gets a quote too, from its newest daily bars (stale when the
   bars are: its time is shown).
   *Yahoo slice done (2026-11-28, dm `0791fcf8a` to `708e5ee08`, Terminal `017b1fb`, `fb95c1d`):* the `YH`
   universe (`refdata/yh.csv`: 24 indices, 20 continuous futures and commodities, 11 FX pairs, seeded once from
   Terminal's catalog; USDCNH is out, Yahoo has no daily history for it) and `loaders/yahoo`: 437,164 daily
   bars from 1927. A listing the reference-data service describes is named by its own key (`SPX Index`,
   `CL1 Comdty`, `EURUSD Curncy`, `US10Y Govt`: the catalog's keys), so `front_listings` carries `name`, `group`
   and `key`, and Terminal's charts of them at daily and wider timeframes come from the front. Intraday charts
   and every quote except a yield's stay with the provider: the bars are end-of-day, and a daily close shown as
   the price all day would be stale. Two things the first load taught: Yahoo's `range=max` silently answers
   with a coarser interval (about one bar a quarter for the oldest years, whatever `interval=1d` says), so the
   loader asks explicit periods and refuses a series that is not daily; and an instrument Yahoo has no history for
   must fail the run, not vanish.
   *Running on arjuna (2026-11-28):* the bars service, the reference-data service, the front and the daily
   loaders run there as user units (`ocaml/src/rftp/deploy/`), served over WireGuard, and Terminal's
   `data.rayforce` is `10.0.0.1:5017`. IH still runs on the laptop (the installed `deepmarker-ih` service) and
   listens on all interfaces (`bind` in its `[rayforce]` section, which defaults to loopback); the front on arjuna
   reads it at `10.0.0.3:5018`, and keeps its last answer while IH is away (not yet tried with the laptop off).
   *Equities slice done (2026-11-28, dm uncommitted, Terminal uncommitted):* the `EQ` universe (`refdata/eq.csv`:
   the catalog's 20 ETFs and 18 stocks, key `US Equity`, so a listing is `AAPL US Equity`) and `loaders/yahoo
   --venue EQ`: 264,214 daily bars from 1962. Yahoo's own prices and volumes are *split-adjusted* (AAPL's close on
   2020-08-28 reads 124.81, it traded at 499.23), so the loader undoes the splits its chart reports and stores
   the prices as traded; the ninth column `adj_close` is Yahoo's adjusted close (splits and dividends). The bars
   service answers `adj_close` beside `close` (stored, and rolled up like the close), and the front passes it
   through. An adjusted close changes for the whole past whenever a dividend is paid, so the EQ database is
   *replaced* by every load (`run.sh -R`: built beside the old one, swapped in, the old kept as `1d.old`) and
   `eq-load.timer` does it daily at 23:30 UTC. Adjustment is the request's, not the identity's: Terminal's
   `data.adjusted` (default false) makes a front-served bar's close its adjusted close, with open, high and low
   scaled by the same factor and the volume left as traded. Checked against known facts: AAPL 499.23 and 46.9M
   shares on 2020-08-28, TSLA 891.29 before its 3:1 split, NVDA 1209.98 before its 10:1.
   *Live equity quotes (2026-11-28, Terminal uncommitted; rftp and equotes pushed):* a standalone service, `equotes`
   (OCaml, repository `deepmarker/equotes`: Alpaca's snapshots every few seconds, held in memory, served over Rayforce
   IPC, the free IEX feed), outside the deepmarker crypto path entirely: no Aeron, no DBN, no tickerplant, no IH. The
   front reads it (`front_quotes refs`, in the `rftp` repository, `deepmarker/rftp`), and Terminal asks the front: the
   quote of an ETF or a stock (the listing's kind, not its symbol) is the last trade against the previous session's
   close, with the sparkline from the stored daily closes; a stock the front cannot quote (the service away, the
   symbol not held, no trade yet) falls back to the provider, a yield has none. The IEX volume is not the market's
   (about 3% of it) and the quotes' bid and ask are thin and stale after the close, so the front gives the last trade
   and the times and leaves staleness to the client. Checked live against the real feed: AAPL 358.68 against a previous
   close of 355.58 (+0.87%), SPY +1.62%, through the front. Deployed on arjuna on 2026-11-28 from the `rftp` and `equotes` Arch packages (lingering enabled there), and checked from
   Terminal with its real configuration.
   *Left:* the dropdown's Yahoo search and Terminal's catalog go once equities have live quotes (a live feed:
   phase 3), since a daily close shown as the price all day would be stale, and once the universe is wider than
   the catalog's 38 (the same loader, a longer `eq.csv`); IH on arjuna, not the laptop (building it there is slow:
   `async_ssl` needs the OpenSSL 4 patch, branch `openssl-4` of the `vbmithr/async_ssl` fork); linger on arjuna
   (needs a privileged `loginctl enable-linger`) so its services outlive a login.
7. **Delete the providers of `tr-data`.** The trait shrinks to a client of the front; sample
   data stays for tests and the explicit demo mode.

### Terminal side of phase 1: how it is built

`Security` is a ticker, an asset class and now an optional **venue** (serde-defaulted, so every saved
key and layout still reads). `AssetClass::Perp` stays the Hyperliquid HIP-3 perpetual, unchanged;
exchange derivatives are two new classes, `Swap` (a perpetual on a venue, key `Perp`) and `Future`
(a dated future, key `Fut`), and spot crypto on a venue stays `Crypto` under `Curncy`. The two
perpetuals are separate until Hyperliquid moves to a venue (above). The parser reads
`TICKER VENUE KEY`, `Security::key()` writes it, and the front's listing key is the same string.

## Equity data: how it works and what it costs to use

There is no single source of US equity data. Stocks trade on about sixteen exchanges plus
off-exchange venues, and the SIP merges them into the consolidated price. Real-time data is
licensed by exchanges, with fees that depend on who you are and what you do with it (display,
process, redistribute); data delayed by 15 minutes is much cheaper to share. IEX is the free
slice, about 2.5% of volume, so IEX-only prices and volumes can differ from the consolidated
ones. Free and low-cost plans are generally "internal use"; showing the data to other people,
or serving it from a product, is a separate and much more expensive license.

Checked 2026-11-26 from vendor pages and third-party summaries, which disagree on some prices:
treat the figures as a guide and confirm with the vendor.

| Vendor | What it is | Notes |
|---|---|---|
| Alpaca | broker data API | [Free: real-time IEX only](https://alpaca.markets/docs/market-data); consolidated real-time is paid; [free users can pull consolidated history older than 15 minutes](https://forum.alpaca.markets/t/cant-read-spy-minutes/14293) |
| Tiingo | aggregator, strongest on daily history | [Free, Power and Commercial plans are internal use only](https://api.tiingo.com/products/iex-api); intraday is IEX only; a business tier mentions redistribution, with [ambiguous terms](https://api.tiingo.com/products/forex-api) |
| Massive (formerly Polygon) | aggregator | [Rebranded October 2025](https://apicostcalc.com/blog/polygon-massive-rebrand-api-pricing.html); roughly $29 to $199 a month per asset class, real-time on the upper tiers; redistribution is custom |
| Databento | normalized exchange feeds | Speaks the format Coinlake emits; [usage-priced history from about $0.40 per GB](https://databento.com/catalog/us-equities); Nasdaq feeds carry exchange fees, but a ["US Equities Mini" bundle has none](https://prnewswire.com/news-releases/databento-launches-the-industrys-first-us-equities-bundle-with-zero-license-fees-301960067.html) |
| Yahoo | free endpoints behind the current adapter | [Libraries built on it say personal use only](https://raw.githubusercontent.com/ranaroussi/yfinance/main/README.md); unofficial; terms can change without notice |

Three questions decide the equity path, and none needs TradFi expertise: who sees the data
(only the owner, or other people), what is needed from stocks (daily history is cheap and
plentiful; real-time and intraday depth is where exchange fees start), and whether to store
the data as with crypto or fetch it per request. Until they are answered, equities stay on the
existing adapters, and the front's model carries session, adjustment, feed and currency so a
vendor can plug in later.

## Decisions still open

1. ~~The key of a listing~~: decided, see "The key grammar, adapted for crypto" above.
2. **Non-crypto strategy.** Server-side ingest (which raises the Yahoo licensing question) or
   keeping those adapters in Terminal indefinitely.
3. **Where the live stack runs.** Phases 3 to 5 need it, and the transient units on the laptop
   will not do. *Decided 2026-11-28 for the bars side:* the always-on ARM machine (`arjuna.local`, Arch Linux
   ARM) runs the bars service, the front and the loaders with their timers, so a suspended laptop no
   longer decides whether the data stays fresh; Terminal points `data.rayforce` at its front over WireGuard. The unit
   files, the runbook and a smoke test (`check.sh`) are in dm's `ocaml/src/rftp/deploy/`. IH, which qualifies
   the crypto listings, still runs on the laptop (the front keeps its last answer while IH is away); moving it, and
   the tickerplant and the live stack of phases 3 to 5, is not done.
4. **The fate of the `MarketData` trait**: kept as a thin client of the front, or replaced.
## Constraints learned on the way

- A request for the newest bars reads a window grown back from the newest bar, not the symbol's
  whole history, and both services run with `-m SIZE`: Rayforce keeps decoded copies of
  compressed columns until its memory budget.
- Partition pruning works with literal or variable bounds and quoted symbols (`'TIMESTAMP`), not
  with the `(quote TIMESTAMP)` call form or a cast as a bound of a comparison; this is reported
  as RayforceDB/rayforce#1742.
- A symbol that cannot be vouched for (not in the catalog, not served by the front) is checked
  with the sources before a pane opens for it, and a failing source is an error, never
  generated bars.
