# Verifying live quotes from Terminal

How to check, from Terminal, that the Alpaca endpoint works: that a stock's quote comes from the front, which asks the
quotes service (`equotes`), which asks Alpaca. The service side, how to ask Alpaca without the service, and what each
failure in its log means are in `equotes/doc/verifying.md`; the picture is in [overview.md](overview.md) and
[backends.md](backends.md). Do the service check first if a step here fails: it says where in the chain it broke.

## What you need

- A Terminal: `cargo run --release` (the CLI is `terminal cli ...`, the same binary). The Rayforce client is always
  built in; without `data.rayforce` there is no front and everything comes from the providers.
- `data.rayforce` in `~/.config/terminal/prefs.toml` pointing at the front (`10.0.0.1:5017` on `arjuna`).

```sh
terminal cli config
config dir        /home/vb/.config/terminal
prefs.toml        present
data.rayforce     10.0.0.1:5017
```

## 1. The front lists the stock

```sh
terminal cli search AAPL
  Equity   AAPL US Equity           Apple Inc          # from the front's listings
  Perp     xyz:AAPL                 Apple Inc perp     # Hyperliquid's, a different instrument

terminal cli listings AAPL
10.0.0.1:5017: 1 of 134 listing(s)
  EQ/AAPL            AAPL US Equity   1980-12-12 .. 2026-11-27     # the coverage of its daily bars
```

If `AAPL US Equity` is not there, the front does not serve it (wrong front, or the reference data lacks it): nothing
below will use the front. Its quote's source is decided by the listing's kind (a stock or an ETF), which the front
gives.

## 2. The quote comes from the front, from Alpaca

```sh
terminal cli quotes "AAPL US Equity" "SPY US Equity" "US10Y Govt"
AAPL US Equity     last   358.6800  prev   355.5800  chg  +3.1000 ( +0.87%)  2026-11-27 18:00  8 closes  [rayforce front 10.0.0.1:5017]
SPY US Equity      last   728.3500  prev   716.7350  chg +11.6150 ( +1.62%)  2026-11-27 18:19  8 closes  [rayforce front 10.0.0.1:5017]
US10Y Govt         last     4.9400  prev     4.8500  chg  +0.0900 ( +1.86%)  2026-11-27 00:00  8 closes  [rayforce front 10.0.0.1:5017]
```

Each line ends with the source that answered it. What to look for:

- **`[rayforce front ...]` on the stocks** means the whole chain worked: the front asked `equotes`, which held a
  snapshot from Alpaca. `[provider yahoo+binance ...]` means the front or `equotes` could not, and Terminal asked the
  provider instead (step 4).
- **The time** is the last trade's, in UTC. Outside the market's hours it is the last session's last trade (on the
  IEX feed, possibly an after-hours print: the 18:00 above is the early close of the day after Thanksgiving, with the
  trade printed after it). The Treasury yield's time is its daily close, at midnight.
- **`8 closes`** is the sparkline's length: the last eight daily closes from the stored bars. `0 closes` with a quote
  means the closes could not be had (the bars service is away, or it stores none for the stock); the quote itself is still
  live.
- **`last` against `prev`**: `prev` is the previous session's close, from Alpaca. Check it against the stored daily bars:
  it must equal, to the cent, the close of the bar before the session `last` belongs to.

```sh
terminal cli history "AAPL US Equity" 1d --limit 2
bars       2  2026-11-25 00:00 .. 2026-11-27 00:00
  2026-11-25 00:00        353.48       356.75       345.13       355.58       54285300     # = prev above
  2026-11-27 00:00        358.21        359.5       355.64       358.54       22683900     # the session of `last`
```

(The 26th was Thanksgiving: no bar.) During a session the newest stored bar *is* the previous session, since the
loaders run after the close.

## 3. Compare with the provider

The same command with an empty configuration directory has no front and asks the provider:

```sh
TR_DATA_DIR=$(mktemp -d) terminal cli quotes "AAPL US Equity"
AAPL US Equity     last   358.5400  prev   355.5800  chg  +2.9600 ( +0.83%)  2026-11-27 14:30  10 closes  [provider yahoo+binance (no sample fallback)]
```

`prev` must be the same to the cent. `last` differs: the front's is the last trade on IEX (a few per cent of the
market's volume, including after-hours prints), the provider's is the consolidated price (here the official close,
358.54, against an IEX print of 358.68). A difference of cents is the feed; a difference of dollars on a liquid stock
while the market is open is worth a look.

## 4. The fallback, when `equotes` is away

Stop the service on the machine that runs it, ask, start it again:

```sh
ssh arjuna.local 'systemctl --user stop equotes'
terminal cli quotes "AAPL US Equity" "SPY US Equity" "US10Y Govt"
front quotes: the front answered domain: the quotes service is not reachable at 127.0.0.1:5020: {code:io msg:"connection refused: 127.0.0.1:5020"}
AAPL US Equity     last   358.5400  ...  [provider yahoo+binance (no sample fallback)]
SPY US Equity      last   728.3200  ...  [provider yahoo+binance (no sample fallback)]
US10Y Govt         last     4.9400  ...  [rayforce front 10.0.0.1:5017]
ssh arjuna.local 'systemctl --user start equotes'
```

The first line is the front's own message, the stocks fall back to the provider, and the yield, which does not need
`equotes`, is still the front's. Restart the service and the stocks are the front's again within a few seconds. (With
the front itself away the behaviour is designed (the stocks fall back, the yield has no source) but not tried here.)

## 5. Is it live?

During the market's hours (9:30 to 16:00 New York time) run step 2 twice, ten seconds apart: for a liquid stock such as
SPY the time and the price move. If they never do while the service's `observed` time keeps moving, Alpaca answers
with stale data: see `equotes/doc/verifying.md`, section 4.

## 6. In the app

The app uses the same code and the same routing as the CLI (`Worker::quotes`), so what step 2 prints is what it asks.
The app exposes source and timestamps on `DES` and `GP`:

- **Description** (`AAPL DES`): the market snapshot shows the quote's source and UTC timestamp, plus feed, delay,
  and observation time where supplied. For direct crypto ticker snapshots the timestamp is when Terminal received
  the snapshot. A missing timestamp is shown as unavailable.
- **Daily price preview** in `DES` uses the same daily history route as `GP`, independently of the quote.
  It shows up to 52 weeks ending at the latest available bar. The line plots daily closes and the
  range uses daily lows and highs. With a shorter history, the label says **Available range**.
  Click the preview to open `GP` for the listing.
- **Listing details** in `DES` use the same resolved listing as `GP`. For `BTCUSDT BFU Perp DES`, check the
  venue, contract kind, base, quote, margin, venue status and listing state, even when a market snapshot is
  unavailable. Dated contracts also show expiry when supplied. Listing and delisting times, and the first
  and latest stored bars, appear wherever the front reports them. The listing table fetch time is
  independent of the quote timestamp.
- **Issuer profiles** in an equity’s `DES` come through `front_issuer` independently of prices. With
  the EDGAR cache loaded in RFTP, look for the issuer name, SEC industry, website when provided, filing excerpt and link, and
  profile refresh timestamp. An absent optional field, such as the website, leaves the rest of the profile visible.
  A listing with no cached issuer can still show its market snapshot.
  Run `terminal cli issuer NVDA` to exercise the same Rust lookup and decoder against the configured front.
  It exits with an error if the lookup fails or there is no cached profile.
- **Annual financials** in an equity’s `DES` show the filing's current and prior fiscal years,
  with calendar dates and reporting currency. Revenue and net income are displayed in millions and
  diluted EPS in currency per share. The issuer's filing link applies to both columns.
  `terminal cli issuer NVDA` prints the same values in full currency units.
- **A watchlist** (F5, or `W` in the command line; `W ADD AAPL SPY` adds symbols): the last, the change and the
  sparkline come from the same quotes.
- **The status bar** shows `front quotes: ...` with the front's message when a quote could not be had from it, as in
  step 4, while the stocks keep their provider quotes.
- **Price chart** (`AAPL GP`): the footer identifies the source that answered and shows the latest loaded bar
  when space permits. Hover over the source or, in a narrow pane, the bar count for the interval and first and
  latest loaded bar times in UTC. These timestamps describe the loaded bars. The CLI can also show how the
  front routes a request:

```sh
terminal cli history "AAPL US Equity" 1d --limit 2     # source: rayforce front (stored, finalized)
terminal cli history "AAPL US Equity" 5m --limit 2     # source: rayforce front (equotes: Alpaca, IEX volume)
terminal cli history "SPX Index" 5m --limit 2          # source: rayforce front (equotes: Yahoo)
terminal cli history "US10Y Govt" 5m --limit 2         # source: provider yahoo+binance
```

- **`data.adjusted = true`** in `prefs.toml` makes a stock's daily chart use the adjusted close. It does not change
  quotes, which are always the live price.

## 7. Pushed crypto quotes

Where the front advertises a stream (`front_stream` among the functions of `terminal cli describe`; the `rftp`
settings are `QUOTES_BIND` and `RFTP_FRONT_STREAM_ADDRESS`), Terminal subscribes at the quotes service for the
watchlist and followed charts, and lays what is pushed over the polls. `DES` shows the quote as last polled and
does not tick. Only listings the feed handler publishes get ticks. To watch them:

```sh
terminal cli stream "BTCUSDT BIN Curncy" "ETHUSDT BIN Curncy" --seconds 10
```

A tick carries the last trade and the best bid and ask, without sizes. The quote's source reads `Rayforce stream`
once a pushed trade is shown; if the stream stops, the polled quotes take over as they move past it. A pushed
trade moves the newest bar of a chart up to a day wide; the volume, and the opening of a new bar, come from the
next poll.
