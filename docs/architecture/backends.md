# What is behind the front

Status: 2026-11-28. [overview.md](overview.md) is Terminal's side: what it asks and where each kind of data comes from.
This is the other side: the repositories, the services, the machines and why it is cut this way. The plan and its dated
log are in [serving-all-data-from-the-front.md](serving-all-data-from-the-front.md).

## Repositories

| Repository | What it holds | Notes |
|---|---|---|
| **terminal** | the app, its built-in providers, the client of the front (`app/src/rayforce_history.rs`) | Rust |
| **rftp** (`deepmarker/rftp`, private, ISC) | the front, the bars service, the reference-data service, the loaders, the tickerplant and its services; deployment and an Arch package | Rayfall and Python; no code dependency on the rest |
| **equotes** (`deepmarker/equotes`, private, ISC) | live ETF and stock quotes: Alpaca's snapshots, served over Rayforce IPC | OCaml; standalone, shares nothing but the wire |
| **dm** (`deepmarker/dm`) | what the crypto production path is made of: the exchange workers (FHV2) that publish DBN on Aeron, IH (the instrument handler, a point-in-time registry of every product), the OCaml bridge from Aeron to the tickerplant, Coinlake and its archive scripts | the only code `rftp` and `equotes` do not own |
| **rayforce** (`RayforceDB/rayforce`) | the runtime every Rayfall service runs on | r691 or newer: the CSV readers are strict |

`rftp` began as a directory of `dm` and moved out with its history, because it is not the core business and is hacked on
without committing to `dm`. The OCaml bridge stayed in `dm`: it links `dm`'s libraries and is built into `dm` as
`dm rftp`. The two sides share only the wire, DBN over Aeron then `(upd table batch)` over Rayforce IPC.

## Services

Everything speaks Rayforce IPC. It has no authentication: a service binds loopback, or a private address for the one
other machines must reach.

| Service | Port | Repository | What it does |
|---|---|---|---|
| front | 5017 | rftp | the one address a client knows; holds no data; asks the services below; `FRONT_BIND` is its private address |
| bars | 5016 | rftp | history from on-disk databases `BARS_ROOT/<VENUE>/<resolution>` (venues BFU, UST, YH, EQ ...), windows and roll-ups |
| refdata | 5019 | rftp | what the non-crypto instruments *are*, from CSV files (`ust.csv`, `yh.csv`, `eq.csv`) |
| IH | 5018 | dm | what the crypto instruments are: kind, base, quote, margin, status, live, expiry |
| equotes | 5020 | equotes | the latest trade, quote and session statistics of each ETF and stock |
| tickerplant, quotes, book, depth, checker | 5010 to 5015 | rftp | the live crypto stack; fed by the bridge; not yet read by the front |

## Where the data comes from

- **Crypto history.** Coinlake's archive of 1-minute bars (Parquet) is turned into the `BFU/1m` database by
  `scripts/rayforce-klines/replay.sh` and kept current by `append.sh`, which asks Coinlake's API for what is missing and
  appends partitions. 30 symbols, 53.6 million rows, to 2026-11-13; the appending is manual so far. Hours, days, weeks
  and months are rolled up on read.
- **Crypto qualification.** IH, in `dm`, serves its product cache (`ih_listings`) over Rayforce IPC, so no client reads a
  kind out of a symbol's text. The front caches IH's answer and keeps the last one if IH goes away.
- **Everything else's identity.** The reference-data service reads one CSV per source (strictly: a bad row stops it,
  naming file, line and column). The loaders take their symbols and the vendor's own names from the same files, so a
  listing and its data cannot drift apart.
- **Loaders** (Python, standard library only), each run by `loaders/run.sh`, which fetches, appends and tells the bars
  service to reload, with no restart:
  - `ust`: Treasury.gov's daily par yields, 1990 on (venue UST);
  - `yahoo`: Yahoo's daily bars for 55 indices, continuous futures and FX pairs, back to 1927 (venue YH);
  - `yahoo --venue EQ`: 38 ETFs and stocks from 1962 (venue EQ), as traded, with the adjusted close beside it. An
    adjusted close changes for the whole past whenever a dividend is paid, so this database is *replaced* by every load,
    not appended to.
- **Live equity quotes.** `equotes` polls Alpaca's snapshots (the free IEX feed) every few seconds, holds the latest in
  memory and serves it. The front's `front_quotes` reads it. It is outside the crypto production path altogether: no
  Aeron, no DBN, no tickerplant, no IH.
- **Live crypto, built but not wired to the front.** The FHV2 workers publish DBN on Aeron; the bridge turns it into
  batches for a relay-only tickerplant, which feeds the quote state, an authoritative order book with a checker and
  replicas. Phases 3 to 5 of the plan are to serve from it through the front.

## Machines

| Machine | Runs |
|---|---|
| **laptop** | Terminal, IH (reachable by the other machine over WireGuard, at its `wg0` address), the development of everything |
| **arjuna** (always-on ARM, Arch Linux ARM, WireGuard `10.0.0.1`) | from the `rftp` and `equotes` packages: bars, refdata, the front and equotes as user units, lingering so they outlive a login; the three loaders on timers, Monday to Friday after the closes (UST 22:30, YH 23:10, EQ 23:30 UTC); the data in `~/bars-root`. Terminal's `data.rayforce` points at its front |

**Packaging.** `rftp` is an architecture-independent Arch package (`deploy/arch/PKGBUILD`): code in `/usr/lib/rftp`, user
units in `/usr/lib/systemd/user`, configuration in `/etc/rftp/rftp.rfl`. Rayforce itself is not packaged there: on
`arjuna` it is a binary in `~/.local/bin`, built for ARM on the laptop in about 90 seconds by `rftp/deploy/cross-build.sh`
(a native build there is slow). `equotes` is an Arch package too (`deploy/arch/PKGBUILD`, x86_64 and aarch64), built natively on each machine in an opam
switch that holds its dependencies; its pins include an OpenSSL 4 fix of `async_ssl` (branch `openssl-4` of the
`vbmithr/async_ssl` fork). `arjuna` has no GitHub key, so its switch has `rayforce-ipc` and `async-uri` pinned from
source copied by hand (and `rayforce-ipc` built there with `(lang dune 3.20)`, as that switch's dune is older than the
3.21 it declares). Both packages are installed there with `pacman -U`, which put their user units in
`/usr/lib/systemd/user`; the older copies under `~/.config/systemd/user` had to go, since they would shadow them.
The runbook for a machine is `rftp/deploy/README.md`.

## Why it is cut this way

- **The front holds no data.** It describes, lists and asks whoever owns the data, so each service can be replaced or
  moved without a client knowing: IH could one day answer for more venues, the quotes could come from another vendor.
- **Identity is qualified at the source of truth** (IH, the reference-data files), never inferred from a symbol's text. A
  perpetual and a spot pair with the same ticker are different listings because their venues are.
- **Nothing is made up.** A part a source does not report is null, a missing bar is a gap, a day Yahoo has no prices for
  is no bar, an instrument a loader cannot get fails the whole run instead of vanishing.
- **A failure costs only what needs it.** An away upstream is an error for the calls that need it; a stale IH answer is
  kept; the quotes service being away makes Terminal ask its provider.
- **The non-core data stays out of the crypto production path.** `rftp` and `equotes` are separate repositories, so a
  hack on market data never touches production crypto packaging; the one coupling is the wire, and the bridge, which
  needs `dm`'s libraries, stays there.
- **One protocol between services**, Rayforce IPC, each service in the language that fits: Rayfall next to the data,
  Python for the loaders (standard library only, no dependencies to install), OCaml for the service that holds a TLS
  connection and a credential.
- **Credentials are checked connections.** `equotes` verifies the server's certificate (through `async-uri`) because the
  request carries an API key; the ready-made HTTP clients' TLS defaults do not verify. The key is read from the
  environment, never from a repository.

## Operating notes

- Rayforce IPC is unauthenticated. The front listens on a private address (`FRONT_BIND`), never `0.0.0.0` on a shared
  network. IH on the laptop currently listens on all interfaces so that the other machine can reach it: bind it to the
  WireGuard address instead (`bind` in the `[rayforce]` section of `ih_service.toml`).
- Alpaca's key goes in `~/.config/equotes/env` (mode 600) on the machine that runs `equotes`.
- To check that the Alpaca endpoint works: `equotes/deploy/check.sh` and `equotes/doc/verifying.md` for the service (what to
  test, what each failure means, how to tell that the data is live and right), and
  [verifying-live-quotes.md](verifying-live-quotes.md) for what to run in Terminal.
- `deploy/check.sh <host:port>` in `rftp` is a smoke test of a front: its upstreams answer, it lists, it describes its
  functions.

## Open

- What the front does when the laptop (IH) is off has been designed for (it keeps the last answer) but not tried.
- Append the Coinlake archive on a timer, and past 2026-11-13.
- The live crypto path through the front (phases 3 to 5), and intraday data for indices, futures and FX.
- Terminal: drop the built-in catalog and the dropdown's Yahoo search, then shrink the providers (phase 7).
