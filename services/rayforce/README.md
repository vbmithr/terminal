# Local Rayforce chart history

Terminal and standalone clients use native Rayforce IPC over TCP. The local
service reads a configuration file and loads a routing script that defines `bar_source(series, before, limit)`.
The included Coinlake route forwards to a `bars_history` IPC endpoint for one
listing at the 1H chart interval.
Run from `services/rayforce`. Copy the example once and edit the
upstream and listing in your local copy:

```sh
cd services/rayforce
cp -n history.example.rfl history.config.rfl
rayforce -c 1 -p 127.0.0.1:5017 history.rfl -- --config history.config.rfl
```

Pass a relative or absolute path after `-- --config`. Without that option,
`history.rfl` uses `history.config.rfl` in the working directory. It parses the
chosen file with `read-value`.
The file contains data only. The listener address stays on Rayforce's command
line.

For example, a standalone Rayforce client can call:

```lisp
(.ipc.transport 'tcp)
(set h (.ipc.open "127.0.0.1:5017" 1000))
(.ipc.send h (list 'bar_history_v1 'coinlake_bfu_btcusdt_1h null 500) 5000)
```

The first parameter is an opaque series symbol assigned by the operator. Give
different listings, feeds, intervals, adjustment modes or sessions different
series IDs. The second parameter is an exclusive Rayforce timestamp for
scrollback, or null for the latest page. The limit is 1 to 5000.

The reply is a dictionary with `page`, `fetched_at`, and `cache_hit`. A routing
script returns the `page` dictionary with `bars`, `coverage_start`,
`coverage_end`, and `has_more`. Bars are a table with a timestamp column
`ts` and F64 columns `open`, `high`, `low`, `close`, and `volume`.
Coverage describes the available upstream history and can be null. For
scrollback, pass the oldest returned bar timestamp as the next cutoff.

The cache holds up to 64 exact request pages in memory for one minute. Repeating
a fresh request uses that page even if the upstream is down. After expiry,
the service needs a working upstream. Restarting the local process clears the cache.

To configure the desktop Terminal client, create `terminal.toml` in the same
directory as `prefs.toml` (typically `~/.config/terminal/` on Linux):

```toml
[rayforce_history]
port = 5017
chart_key = "BTCUSD Curncy"
series = "coinlake_bfu_btcusdt_1h"
```

Set `chart_key` to the exact Terminal market key you want to map to the service's
configured listing. Choose this mapping deliberately: a spot listing and a
perpetual on the same underlying are distinct. The configured chart reads its
initial history and scrollback through Rayforce IPC. It does not attach a live
feed.

Build with `cargo run --locked --features rayforce-history`. The client is
`rayforce-rs-ipc`, fetched from <https://github.com/deepmarker/rayforce-rs-ipc> at
the revision pinned in `app/Cargo.toml`: a TCP connection and the wire format, no
C library, no embedded engine, and nothing to build beyond the crate itself. An
absent `terminal.toml` or absent `[rayforce_history]` table leaves the existing
chart provider active.

Working on the client? Point the build at a local checkout rather than editing
the pin:

```toml
# .cargo/config.toml
[patch."https://github.com/deepmarker/rayforce-rs-ipc"]
rayforce-rs-ipc = { path = "../rayforce-rs-ipc" }
```

`history.stub.rfl` is a stand-in for `history.rfl` with one fixed page and no
upstream, so the desktop's history client can be tested against a real engine
(`app/src/rayforce_history.rs` includes it):

```sh
rayforce -p 5017 history.stub.rfl
```
