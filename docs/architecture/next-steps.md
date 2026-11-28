# Where it stands, and where to resume

Written 2026-11-28, when the work was put on hold. It says what runs and what can go stale while nothing is done, what to
check before and after a pause, the decisions that are still open, and the next steps in order. The map of the system is
[overview.md](overview.md) (Terminal's side) and [backends.md](backends.md) (what is behind the front); the plan and its
dated log are [serving-all-data-from-the-front.md](serving-all-data-from-the-front.md); how to check live quotes is
[verifying-live-quotes.md](verifying-live-quotes.md).

## The state, in one paragraph

Terminal asks one address, the Rayforce front on `arjuna` (`10.0.0.1:5017`). It serves crypto perpetuals (Coinlake's
1-minute archive), Treasury yields, indices, futures and FX (Yahoo's daily bars), and 38 ETFs and stocks (daily bars as
traded, with the adjusted close beside them). Stocks and ETFs are also quoted live (Alpaca's IEX feed, through the
`equotes` service). Everything that can run on `arjuna` does, from two Arch packages (`rftp`, `equotes`). Only IH, the
instrument handler, stays on the laptop (`sita`), because building it on `arjuna` is too slow. Intraday charts and the
quotes of everything but yields and stocks are still the built-in providers'.

## What runs by itself, and what can go stale

| Runs | Where | If nothing is done |
|---|---|---|
| bars, refdata, front, equotes (user units, lingering on) | arjuna | keeps serving; restarts on failure |
| loaders on timers, Monday to Friday: UST 22:30, YH 23:10, EQ 23:30 UTC | arjuna | keep the daily bars current; **a loader that fails does so silently** (a failed unit, no notification) |
| equotes polling Alpaca every 5 seconds | arjuna | live quotes keep flowing while the key is valid |
| IH, and the FHV2 crypto stack | laptop | crypto listings are qualified only while the laptop is on; the front keeps its last answer meanwhile (never tried with the laptop off) |

What goes stale on its own: **the Coinlake archive ends on 2026-11-13** (appending is manual); a vendor change breaks a loader
(Yahoo's endpoints are unofficial); the Alpaca key can expire or be revoked; **`arjuna`'s `/home` is at 97% (14 GB free)**,
and the EQ database is replaced daily and keeps a `.old` copy, so a full disk would break the loaders.

**A weekly check** (a minute): on `arjuna`, `systemctl --user --failed` and `equotes/deploy/check.sh`; from anywhere,
`rftp/deploy/check.sh 10.0.0.1:5017` (all four upstreams up, the newest Treasury bar at most a few days old); and
`df -h /home` on `arjuna`. Nothing alerts you today.

## Before pausing

Done in this stretch: everything on `arjuna` is packaged and installed, the documents are written, the work is committed
in the four repositories. The earlier commits of `rftp` and `equotes` are on GitHub; what follows is not pushed yet.

- [ ] **Push.** `rftp` and `equotes` are each one commit ahead of their private GitHub repositories
  (`deepmarker/rftp`, `deepmarker/equotes`). `dm` has two unpushed commits (the squash that moves the Rayfall side out,
  and the IH-only package) and three `backup/pre-squash*` branches to delete once the squash is accepted. Terminal's
  branch `vb` tracks `myfork/vb` (`vbmithr/terminal`) and was up to date when last checked.
- [ ] **Bind IH to the WireGuard address.** It listens on all interfaces of the laptop and Rayforce IPC has no
  authentication. `bind` in the `[rayforce]` section of `/etc/deepmarker/ih_service.toml`, then restart; needs sudo (the
  file also holds exchange credentials).
- [ ] **`chmod 600 ~/alpaca.key`** on the laptop (it is world-readable). The copy on `arjuna`, `~/.config/equotes/env`, is 600.
- [ ] **The `dm` opam switch** (`~/code/dm/ocaml`) still carries pins and packages a mistaken install put there while the
  `equotes` dependencies were being set up: pins for `rayforce-ipc`, `rayforce-ipc-server`, `rayforce-ipc-async`,
  `async-uri`, and `async_ssl` (now the `openssl-4` branch of the `vbmithr/async_ssl` fork, which is an improvement to
  keep), and installs of `httpun`, `httpun-async`, `gluten`, `gluten-async`. They are harmless (the `dm` tree builds its own copies
  in place) but are not what `opam-deps.export` says.
- [ ] **`~/dm-ih` on `arjuna`** (2.3 GB) is the OCaml switch `equotes` was built in there. Delete it if OCaml is not to be
  built on `arjuna` (rebuilding `equotes` there later costs 30 to 40 minutes: the recipe is in the `equotes` README, "Building on a
  machine that cannot reach GitHub"), or keep it. The path pins `~/equotes-build` and `~/async_ssl-openssl4` are small and go with it.
- [ ] The failed `pr-new-m512` user unit on the laptop is not part of this project: `systemctl --user reset-failed`.

## Decisions still open

1. **Terminal's own Alpaca provider** (`crates/data/src/alpaca.rs`, intraday and daily bars when keys are set in the
   environment). It cannot go until the front serves **intraday** bars for stocks: then delete it, the keys on the
   Terminal machine, and the routing in `markets.rs`. Removing it now is possible (intraday would fall to Yahoo, which is
   unofficial and rate-limited) but loses the supported source.
2. **IH on `arjuna`.** Decided to leave it on the laptop. If it ever moves, the choices are a second, front-only IH on
   `arjuna` with its own database (the front does not use instrument ids), or the production IH itself (its database is
   the identity registry the FHV2 workers resolve against: a migration with FHV2 repointed, the riskiest option).
3. **Which commits go where**: whether `rftp` and `equotes` stay private, and the licence they declare (ISC).

## Next steps, in order

1. **Intraday bars for stocks and ETFs in the front.** A loader that fetches Alpaca's 1-minute bars into an `EQ/1m` database
   (the bars service already rolls minutes up to hours), and a way for the front to say which resolutions a listing has:
   Terminal today treats everything the reference data describes as daily only (`serves_at` in `rayforce_history.rs`).
   Then delete Terminal's Alpaca provider. Medium.
2. **Show what the front already sends**: bid, ask, sizes, the session's open, high and low, and the volume (the free feed's
   volume is IEX's own, a few per cent of the market's, and must say so). The data is in `front_quotes`; Terminal's quote
   type does not carry it. Small to medium, mostly UI.
3. **Append the Coinlake archive on a timer**, and catch up from 2026-11-13. A timer on `arjuna` running `append.sh`; it needs a
   Coinlake API key there (a credential: in an environment file like Alpaca's). Small.
4. **Phase 7: Terminal stops carrying its own data code**: drop the built-in catalog and the dropdown's Yahoo search, then
   shrink the providers to a client of the front, the sample data and the demo mode. Depends on 1. Medium.
5. **Alerts on `arjuna`**: the weekly check above, as something that tells you (a failed unit, a stale bar, a full disk). Small.
6. **A wider universe**: more ETFs and stocks is a longer `rftp/refdata/eq.csv`. The EQ database is replaced daily, so the load
   time and the disk grow with it. Small.
7. **Larger**: the live crypto path through the front (the tickerplant, quotes, book and depth already exist on the backend
   side: phases 3 to 5), push updates instead of polling, IH on `arjuna` (decision 2).

## Where things are

| | |
|---|---|
| Terminal | `~/code/terminal` (branch `vb`): the client of the front, `app/src/rayforce_history.rs`, `worker.rs`, `cli.rs`; documents in `docs/architecture/` |
| rftp | `~/code/rftp`, `github.com/deepmarker/rftp` (private): the front, bars, refdata, loaders, tickerplant and its services, the package; `README.md`, `doc/reference.md`, `deploy/README.md` |
| equotes | `~/code/equotes`, `github.com/deepmarker/equotes` (private): Alpaca snapshots served over Rayforce IPC; `README.md`, `doc/verifying.md`, `deploy/` |
| dm | `~/code/dm`: IH, the FHV2 workers, the Aeron bridge (`ocaml/src/rftp`), Coinlake, the IH-only package (`deploy/arch/ih`) |
| the machines | the laptop (`sita`) and `arjuna` (`10.0.0.1` on WireGuard): [backends.md](backends.md) |
