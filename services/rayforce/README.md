# Chart history from the Rayforce front process

Terminal's data comes from one Rayforce process, the **front** (`ocaml/src/rftp/rfl/front.rfl`
in deepmarker/dm). It is the only address Terminal is configured with. It holds no data: it
describes what the host serves, lists the listings, and answers history by asking the service
that owns the data (today the bars service; quotes, book and congress follow the same way).

Terminal holds no venue, symbol or series. A listing is named to the front by a dict,
`{venue: 'BFU symbol: 'BTCUSDT}`: nothing is read out of a string, and spot and perpetual stay
distinct because their venues are. Which listings exist, what they are and what they cover come
from the front's `front_listings`: every listing is qualified there (kind, base, quote, margin,
status, liveness), from IH, never inferred from its symbol. A chart's market key is how a person
types a listing, `TICKER VENUE LABEL` (`BTCUSDT BFU Perp`, label `Curncy` for spot, `Perp`, `Fut`
for a dated future): Terminal builds it from a listing's fields, looks it up among the front's
listings to find its venue and symbol, and sends those as the dict. The key itself never goes
to the front. A listing whose kind has no label (an option, an index, one IH does not know) has
no key. The command line reads the same text: `BTCUSDT BFU Perp`, `BTCUSDT_260626 BFU Fut`,
`BTCUSDT BIN Curncy` (venue, then the key), and a bare `BTCUSDT` is the front's listing when it
lists it once, or a question when it lists it on several venues or kinds.

```lisp
(front_listings null 5000)    ; the listings: id venue symbol kind base quote margin status live
                              ;   expiry listing delisting first_bar last_bar
(front_history (dict ['venue 'symbol] (list 'BFU 'BTCUSDT)) 0D01:00:00 null 500)
                              ; a listing; scrollback: end is exclusive. Its reply names the listing
                              ; as the same fields, as a dict
```

Timeframes map to a timespan (1m to 1D) or to the calendar buckets `'week` and `'month`; the
service rolls up any resolution it does not store. Nothing is synthesized: an hour without a
trade has no bar. A listing the front does not know is refused, never answered with invented
bars.

## Configure the desktop client

`prefs.toml`, in the directory of `settings.toml` (typically `~/.config/terminal/` on Linux),
has one table:

```toml
[data]
rayforce = "127.0.0.1:5017"
```

It is the app's file: the app keeps the table when it saves its preferences. Without it, or with
no `rayforce` key, the built-in providers serve every chart. With it, the keys the front lists
are served by the front and the others by the built-in providers.

- The front's key list is asked for once a minute. A front that has never been reached serves
  nothing, so the built-in providers answer until it is. A front that goes away keeps the keys
  it served, and their charts report the failure instead of showing another source's bars.
- The chart reads its initial history and scrollback through Rayforce IPC. It attaches no live
  feed.

Build with `cargo run --locked --features rayforce-history`. The client is `rayforce-rs-ipc`,
fetched from <https://github.com/deepmarker/rayforce-rs-ipc> at the revision pinned in
`app/Cargo.toml`: a TCP connection and the wire format, with no C library and no embedded
engine.

## Run the front

On the host that holds the data, see the "Front process" and "Historical bars service" sections
of `ocaml/src/rftp/README.md` in dm. In short, `bars.rfl` serves the bars databases and the
front, configured with where bars and IH (its `[rayforce]` endpoint) listen, answers Terminal:

```sh
RFTP_CONFIG=/etc/deepmarker/rftp.rfl rayforce -p 127.0.0.1:5017 rfl/front.rfl
```

## Check it from a shell

`terminal cli …` runs the app's own resolution and data paths without the window, reading the
same `prefs.toml` and environment, so a surprising chart can be reproduced and checked:

```sh
terminal cli config                       # what the app is configured with
terminal cli describe                     # the front and whether its upstreams answer
terminal cli listings doge                # what the front lists, with coverage
terminal cli resolve BTCUSD               # what a typed command becomes, and whether the front serves it
terminal cli history BTCUSD 1H --rows 3   # a page of bars, from the source the chart would use
terminal cli search DOGE [--net]          # the dropdown's suggestions
terminal cli news [AAPL]                  # cached market or ticker headlines
terminal cli book 'BTCUSDT BIN Curncy' 50 # spot depth from an enabled FHV2 book replica
```

`history` and `search --net` use the built-in providers *without* their sample-data fallback:
a symbol the sources do not know is an error (`yahoo DOGEEE: HTTP 404`), never generated bars.
`history` also accepts a front listing typed as its display id (`BFU/DOGEUSDT`), which it looks
up in the front's rows for the venue and the symbol and sends as a dict; the command line itself
cannot reach it (it reads `BFU/DOGEUSDT` as a pair), and `resolve` says so. The Rayforce commands
need `--features rayforce-history`.

## Test the client

`front.stub.rfl` stands in for the front with fixed answers, so the client can be tested against
a real engine (`app/src/rayforce_history.rs` includes it):

```sh
rayforce -p 5017 front.stub.rfl
```

With a front running over real data, name its port to run the live test too:

```sh
TERMINAL_FRONT_PORT=5017 cargo test --features rayforce-history -p terminal rayforce_history
```

Working on the client? Point the build at a local checkout rather than editing the pin:

```toml
# .cargo/config.toml
[patch."https://github.com/deepmarker/rayforce-rs-ipc"]
rayforce-rs-ipc = { path = "../rayforce-rs-ipc" }
```
