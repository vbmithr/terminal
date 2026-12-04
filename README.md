# Terminal

A fast, keyboard-driven market terminal in pure Rust: TradingView-class GPU charting with a
Bloomberg Terminal look (dense tiled panes, monospace numbers, a command line like `AAPL`)
across **stocks, ETFs, indices, FX, crypto, US Treasuries, futures/commodities and options**,
plus **congressional trade tracking ingested directly from the official STOCK Act disclosure
systems**. Native compact UI, themes from Bloomberg amber
to Solarized, and a fully dockable
workspace with saved layouts.

Trading and account management are handled upstream. Saved portfolio panes from older builds
open as watchlists, and obsolete trading hotkeys are ignored.

![Terminal: AAPL chart with congress trade markers and RSI, the Congress trades feed, world markets and a multi-asset watchlist](docs/img/overview.png)

> **Built from reverse-engineering research.** Chart UX was studied behaviourally on
> tradingview.com with [REA](https://github.com/morluto/rea) in website mode (passive captures of
> the public, logged-out chart page), then given a Bloomberg Terminal look. Findings, evidence IDs
> and their design implications are in [`docs/analysis/`](docs/analysis/README.md). Only behaviour
> was studied: no TradingView or Bloomberg code, scripts, icons, fonts or other assets are used or
> included here. The disclosure parsers were likewise built by examining the public Senate eFD and
> House Clerk sites and their filings.

## Screenshots

| | |
|---|---|
| ![Bloomberg theme: NVDA chart with congress markers and Nancy Pelosi's trade history with estimated returns](docs/img/bloomberg-politician.png) | ![Options chain (OMON) for AAPL with bid/ask, IV and delta per strike beside the chart](docs/img/options-omon.png) |
| **Bloomberg theme** — `NVDA`, `POL PELOSI`: party-coloured B/S markers and a politician profile with estimated return, hit rate and disclosure lag | **Options** — `AAPL OMON`: every expiry, calls and puts by strike, IV and greeks, spot line |
| ![Terminal Light theme with the latest congressional trades feed](docs/img/light-congress.png) | ![Nord theme, sidebar on the right, dragging a Watchlist tab onto the chart pane's dock compass](docs/img/docking-nord.png) |
| **Terminal Light** — the latest STOCK Act filings with party, chamber, owner and amount filters | **Docking** (Nord theme, sidebar on the right) — drag a tab onto the compass to tab or split |
| ![Live theme editor: Monokai applied to the chart while its colours are shown in Settings](docs/img/theme-editor.png) | ![Theme gallery in Settings › Appearance](docs/img/theme-gallery.png) ![Congress marker hover card with disclosure lag](docs/img/hover-card.png) |
| **Theme editor** — edit any colour, font or density live; save, duplicate, import/export TOML | **Theme gallery** and the **marker hover card** (politician, amount, traded/filed, disclosure lag) |

Screenshots are from the Linux build under Xvfb with live data (October 2026); on macOS the same UI
gets the native title bar with traffic lights, window vibrancy behind the sidebar and SF fonts.

## Features

- **Multi-asset with Bloomberg-style market keys** — `AAPL <EQUITY>`, `SPY <EQUITY>`,
  `SPX <INDEX>`, `BTCUSD <CRNCY>`, `EURUSD <CRNCY>`, `US10Y <GOVT>`, `CL1 <CMDTY>` (keys display
  as `AAPL US Equity`, `BTCUSD Curncy`, `US10Y Govt`, `CL1 Comdty`). The yellow key is optional for
  known tickers. A built-in catalog covers ~120 instruments (regional indices, equity index futures,
  energy/metals/grains, the full Treasury curve, majors and crosses, top crypto, popular ETFs and
  large caps); anything else resolves by convention.
- **Command line and search** — `<SECURITY> [<FUNCTION>]`, run with Enter; typing anywhere
  starts a command, with a live interpretation underneath (`5` → "Interval 5 minutes") and symbol
  matches across all asset classes (catalog instantly, plus Yahoo search after a short pause);
  ↑/↓ selects and Tab and Shift+Tab cycle. Click a match or press Right or Enter on a highlighted match
  to insert its key. Press Enter to run the completed command. Right-click the field and choose
  **Copy Command** to copy its contents. The copy shortcut also copies the whole command. Middle-click the field or choose **Paste** in the same
  menu to paste from the regular clipboard.
  A ticker alone opens its chart. Security functions such as `GP`, `DES`, `CN` and `OMON` focus a matching tab or open one beside
  the current tab. Shift+Enter on a named security function opens another copy.
  ↑/↓ browses history when there are no matches. `SECF gold cmdty` opens a full search panel.
- **Charts** — GPU-rendered candles, OHLC bars, line and area; 1m, 5m, 15m, 30m, 1H, 4H, 1D, 1W,
  1M plus quick ranges (1D … ALL); volume; 151 indicators; `CMP <SYM>` compare; log scale;
  crosshair with OHLC legend; smooth pan and zoom over a million bars. Chart history comes from
  the configured Rayforce service; live ticks will arrive over the same IPC feed (the offline
  sample provider simulates them today).
- **Indicators** — 151 built-in studies: 23 moving averages (SMA, EMA, WMA, Hull, DEMA/TEMA, KAMA,
  ALMA, T3, McGinley, VIDYA, FRAMA, MAMA/FAMA, Ehlers filters, GMMA…), 8 bands and channels
  (Bollinger, Keltner, Donchian, STARC, standard-error and VWAP bands…), 43 momentum oscillators
  (RSI, MACD, Stochastic, StochRSI, CCI, Williams %R, TSI, KST, Fisher, Schaff, QQE, WaveTrend,
  Connors RSI…), 22 trend tools (ADX/DMI, Aroon, Vortex, Parabolic SAR, SuperTrend, Ichimoku,
  Alligator, ZigZag, fractals, Chandelier and Chande Kroll stops…), 16 volatility measures (ATR,
  close-to-close and Parkinson, Garman-Klass, Rogers-Satchell and Yang-Zhang estimators, Ulcer,
  Mass index, squeeze momentum…), 23 volume studies (OBV, A/D, CMF, MFI, Klinger, NVI/PVI, VZO…),
  11 rolling statistics and five pivot-point families. Type a code with optional parameters
  (`RSI`, `SMA 200`, `BB 20 2.5`), browse and search with `IND`, or right-click the chart.
  Oscillators get their own panes (up to six) with reference levels; moving averages can be added
  several times; indicators are saved with the layout.
- **Drawings** — trendline (Alt+T), horizontal (Alt+H), vertical (Alt+V) and fib retracement
  (Alt+F), stored in (time, price) so they survive zoom and timeframe changes; magnet (Alt+M) snaps
  to OHLC; click to select, Del to remove.
- **Options** (`AAPL OMON`, ⌘⇧O) — full chains from Yahoo for US equities, ETFs and indices
  (SPX via ^SPX): every expiration, calls and puts by strike with bid/ask/last, change, volume,
  open interest and IV, plus Black-Scholes greeks (Δ, Γ, Θ/day, vega) from each contract's IV, the
  dividend yield and the 3-month T-bill rate; in-the-money shading, spot line, ±10/±20/all
  strikes; offline mode shows a flagged simulated chain.
- **Markets** — `WEI` world markets (Americas/EMEA/Asia-Pacific indices, futures, Treasuries, FX,
  crypto and commodities with sparklines), `GC` US Treasury yield curve (now vs 1M and 1Y ago,
  2s10s / 3m10y / 5s30s), **news** (`CN` or `AAPL CN`; requires a news-enabled Rayforce front.
  Visible panels refresh every 15 seconds, and crypto spot headlines follow the pair's base asset) and
  **order book** depth (`BTCUSDT BIN Curncy OB 50` or `ETHUSDT BIN Curncy OB 50` through the
  Rayforce front). Other crypto listings require front coverage for live depth.
- **Market data behind a trait** (`tr_data::MarketData`), routed per asset class to free sources:

  | Asset class | History | Quotes |
  |---|---|---|
  | Crypto | Rayforce where listed at the requested timeframe. | Rayforce where quotes are enabled. |
  | US Treasuries | The Rayforce front (Treasury.gov's daily par yields, loaded server-side by dm's `ust` loader); Yahoo `^IRX/^FVX/^TNX/^TYX` intraday | The front (last two closes) |
  | FX, indices, futures | Yahoo Finance (`EURUSD=X`, `^GSPC`, `CL=F`) | Yahoo spark (batched) |
  | Stocks, ETFs | Rayforce where listed, Yahoo otherwise | Front-routed EQ listings use the front. Other listings can use Yahoo spark. |

  These sources are polled, not streamed: live ticks will arrive over IPC from the Rayforce service.

  HIP-3 perpetuals such as `xyz:AAPL` remain distinct from listed stocks.
  Chart history for them requires a configured source such as the Rayforce service.

  No keys are required. `TR_PROVIDER=sample` runs fully offline on deterministic, class-aware sample
  data (BTCUSD near 65,000, EURUSD near 1.09, US10Y near 4.2%) **with simulated live ticks**, and
  the live router falls back to sample data when a source is unreachable. The worker keeps active
  bars in memory and pages in older history as you scroll left. Charts show the full series as
  soon as the bars arrive.
- **Congress trades** (desktop, opt in with `--features congress`)
  - Ingests Periodic Transaction Reports from the **Senate eFD** (efdsearch.senate.gov: agreement
    + CSRF session, DataTables search API, HTML transaction tables) and the **House Clerk**
    (disclosures-clerk.house.gov: yearly `{year}FD.zip` XML index, PTR PDFs parsed with pure-Rust
    text extraction). Scanned paper filings are detected and recorded as such.
  - Normalises politician, party, chamber, state, ticker, buy/sell, amount range, transaction date
    and filed date into SQLite. Party comes from the official rosters (clerk.house.gov
    `MemberData.xml`, senate.gov `senators_cfm.xml`); politicians are keyed by bioguide ID, which
    also repairs typos in the source index.
  - Refreshed on a schedule (every 30 minutes by default, `TR_CONGRESS_REFRESH_MIN`, `0` disables;
    `REFRESH`/F6 forces one), incrementally — only unseen filings are fetched.
  - Panels: latest trades feed with party/chamber/side filters (`CONG`); per-ticker "who in
    Congress traded it" (`NVDA CONG`, or right-click any ticker); politician profile with trade
    history and **estimated performance** (amount-weighted directional return, hit rate, average
    disclosure lag) (`POL PELOSI`); directory (`POL`).
  - **Chart overlay**: B/S markers at transaction dates coloured by party (blue D, red R, purple
    I); hover for a card with politician, amount, owner, traded/filed dates and the disclosure lag.
  - **Alerts**: `TRACK <name>` (or ☆ in the directory/profile); when a tracked politician files a
    new PTR you get a toast, an `ALERTS n` badge and an entry in `ALERTS`.

- **Dockable workspace and saved layouts**
  - Any panel (chart, watchlist, news, order book, world markets, yield curve, options, Congress
    feed, politicians, alerts, search, settings, help) docks anywhere: drag a tab (or a pane's
    header) onto another pane and drop on the compass (centre adds a tab, arrows split), with a
    ghost preview and a labelled landing highlight, or drag to a window edge. Resize with
    dividers (double-click to equalise), tabs in every pane, grid presets (`LAYOUT 1|2|2H|3|4|6`
    or the toolbar), and pop any pane out into its own native window (close it to dock back).
    Add panels from each pane's **+** menu, `NEW <PANEL>` / `SPLIT [DOWN] <PANEL>` or ⌘1…⌘0.
  - **Link groups**: give panes a colour (`LINK BLUE`, or the tab menu) and one security change
    drives every linked chart, description, order book, news, options and per-ticker Congress pane.
    Press backtick or right-click a tab and choose **Change Security…** to change its security
    and retarget its link group. While the picker is open, the command bar highlights the tab
    being changed.
    Clicking a row in a linked watchlist or world-markets pane loads it into the group.
  - **Saved layouts**: save, name, rename, duplicate, delete and switch (`LAYOUT <name>`, the
    sidebar list, ⌥1…⌥9); the active layout autosaves and is restored on launch. Each layout is a
    TOML file in `~/Library/Application Support/terminal/layouts` (`$XDG_CONFIG_HOME/terminal/layouts` on Linux)
    and can be imported or exported (`LAYOUT EXPORT`/`IMPORT`, or Settings › Layouts). Per-pane
    settings (chart type, indicators, drawings, filters, depth, link, tab title) and, optionally,
    the theme (`LAYOUT THEME ON`) save with the layout.
- **Themes** — built-in Terminal Dark, Terminal Light, Bloomberg (amber on black, monospace,
  compact), High Contrast, Solarized Dark/Light, Nord and Monokai. A theme sets every colour
  (backgrounds, panels, text, accent, up/down, candles, grid, series), the interface and number
  fonts and size, and density (compact, regular, comfortable). Pick one from the gallery in
  Settings › Appearance, the View menu, `THEME <name>` (prefix match), `THEME NEXT|PREV|LIST` or
  ⌘⌥T; `THEME SYSTEM` follows the OS with a chosen dark and light theme. Settings › Themes is a
  live editor: editing a built-in makes a copy (built-ins stay read-only); duplicate, rename,
  delete, import or export as TOML. Custom themes are TOML files in the `themes` folder
  next to `layouts`; a partial file inherits everything else from Terminal Dark or Light.
- **Native, compact UI** — a macOS unified compact toolbar with the traffic lights inset, a
  translucent source-list sidebar with window vibrancy (`NSVisualEffectView` via `objc2`, in
  `crates/macos`) that can sit on either side (`SIDEBAR LEFT|RIGHT`, ⌘⌥S; the toolbar toggle moves
  and mirrors with it, right-click it for the View menu), SF Pro for chrome and SF Mono for
  numbers, segmented controls, spring animations, hover states and context menus. The System
  theme follows the OS appearance and accent colour; charts render at native retina scale with
  4x MSAA.
- **Command palette** — ⌘K (Ctrl+K on Linux and Windows) opens a centred, theme-matched palette
  that fuzzy-searches every function code (`OMON`, `THEME`, `WEI`, …), tickers
  (load the quote and chart), new panels, layout presets and saved layouts, themes, Settings tabs
  and workspace actions such as moving the sidebar. Each row shows its shortcut;
  recent picks come first. ↑↓ select, ↵ open, Esc close.
- **Hotkeys and preferences** — every hotkey is rebindable from a native shortcut table in
  Settings › Hotkeys and Help (click a binding, press the new keys); defaults for new charts and
  order books; everything persists in `prefs.toml`.

## Running

On Arch Linux, a local pacman package can be built from the pinned revision in
`packaging/arch/PKGBUILD` (this requires network access for the source and Rust
dependencies):

```sh
cd packaging/arch
makepkg -si
market-terminal
```

The package installs a desktop launcher and can be removed with
`sudo pacman -R market-terminal`. It builds the pinned revision, not uncommitted
changes in this checkout. A working Vulkan or OpenGL driver is needed for the
GPU interface. Alternatively, run the current checkout directly with Cargo:

```sh
cargo run --release                  # Yahoo data
TR_PROVIDER=sample cargo run --release   # offline
```

For the optional Rayforce chart history path, see [Local Rayforce chart history](services/rayforce/README.md).
Terminal follows listing pages when the front advertises `front_listings_page`. Older fronts
provide their single listing response.

Desktop preferences and workspace settings are written to `prefs.toml` and
`settings.toml`. Older JSON configuration files are ignored.

On Linux, preferences, settings, layouts and themes live in `$XDG_CONFIG_HOME/terminal`
(`~/.config/terminal` by default); persistent data and credentials live in
`$XDG_DATA_HOME/terminal` (`~/.local/share/terminal`). On first launch, existing configuration is
copied from the data directory without overwriting files already in the config directory; the
old files are kept as a backup. On macOS, files live
in `~/Library/Application Support/terminal`. Setting `TR_DATA_DIR` keeps all files together in
that directory and disables the Linux split. Versions from before the project was renamed
used a `terminal-rs` folder in the same place; the first launch moves it to `terminal` and leaves
a link at the old path, so builds that still use the old name find the same files.

The default desktop executable has no SQLite dependency. With `--features congress`,
the first Congress ingest covers the current and previous year (a few minutes; it runs in the background
while you work).
`cargo run -p tr-congress --example ingest -- congress.sqlite3` runs one ingest from the CLI.

Appearance: `TR_THEME=light|dark|<theme name>` overrides the saved theme, `TR_MSAA=1|2|4|8` sets
chart anti-aliasing (default 4 on macOS), `TR_VIBRANCY=0` disables the translucent sidebar, and
⌃⌘S (Ctrl+Shift+S elsewhere) toggles the sidebar. `scripts/bundle-macos.sh` builds a retina-capable
`Terminal.app` (icon from `scripts/build-icon.sh`); `scripts/release-macos.sh` builds the universal (Apple Silicon + Intel) app,
signs it with a Developer ID certificate, notarizes it and packages `Terminal.dmg`,
plus the zip and signed `appcast.xml` that installed copies update from (one-time credential
setup is at the top of the script). The app checks that feed once a day through
[Sparkle](https://sparkle-project.org) and offers to install a newer release; Terminal › Check
for Updates… or `UPDATE` checks at once. `scripts/check-macos-cross.sh` compiles
and lints the whole workspace for aarch64-apple-darwin from Linux (zig as the C cross-compiler;
linking needs the macOS SDK).

## Keyboard shortcuts and commands

Press **F1** (or type `HELP`) for the full, searchable list; every hotkey can be rebound in
Settings › Hotkeys. On Linux and Windows ⌘ is Ctrl and ⌥ is Alt.

| Keys | Action |
|---|---|
| ⌘K (Ctrl+K) | command palette: fuzzy search over commands, tickers, panels, layouts, themes, settings and actions |
| F1 · F2 · F3 · F4 · F5 · F6 · F12 | help · Congress feed · politicians · alerts · watchlist · refresh filings · frame timing |
| Tab · ⇧Tab | next · previous pane |
| ⌘1 … ⌘0 · ⌘⇧O | new chart, watchlist, news, order book, world markets, yield curve, Congress, politicians, alerts, search pane · options chain |
| ⌘D · ⌘⇧D · ⌘T · ⌘W · ⌘⇧P | split right · split down · new tab · close pane · pop out |
| ⌘⇧T | reopen a closed tab (Ctrl+Shift+T on Linux) |
| ⌘PageDown · ⌘PageUp · ⌘⇧PageDown · ⌘⇧PageUp | next · previous tab of the group · move the tab right · left (or drag it along the tab strip) |
| ⌘S · ⌥1 … ⌥9 | save layout · switch to saved layout 1–9 |
| ⌃⌘S (Ctrl+Shift+S) · ⌘⌥S | toggle sidebar · move sidebar to the other side |
| ⌘⌥T · ⌘, | cycle theme · settings |
| ⌥T · ⌥H · ⌥V · ⌥F · ⌥M | draw trendline · horizontal · vertical · fib · magnet |
| ⌥R · ⌥L · Esc · Del | reset chart view · log scale · cancel · delete selected drawing |
| wheel · drag · drag axes · double-click | zoom · pan · stretch · reset |

| Command | Action |
|---|---|
| `AAPL` · `AAPL US EQUITY` | focus an existing chart or open one in a new tab |
| `BTCUSD <CRNCY>` · `EURUSD <CRNCY>` · `US10Y <GOVT>` · `CL1 <CMDTY>` · `SPX <INDEX>` | other asset classes |
| `5` `1H` `D` `1W` `1M` · `YTD` `5Y` `ALL` | interval · quick range |
| `RSI` `MACD` `SMA 200` `BB 20 2.5` · `IND` `IND VOLUME` · `CLEAR` | toggle any of the 151 indicators (optional parameters) · indicator picker · remove all |
| `CMP MSFT` · `LOG` · `CANDLE` `BAR` `LINE` `AREA` | compare · log scale · chart type |
| `AAPL GP` · `GP` | focus an existing price chart for the named or active security, or open an independent tab |
| `AAPL DES` · `DES` | describe the named or active security. Focuses a matching description or opens an independent tab. Also available from a security tab’s context menu. |
| `AAPL OMON` · `AAPL CN` · `BTCUSDT BIN Curncy OB` · `WEI` · `GC` · `SECF <query>` | options · news · order book · world markets · yield curve · search |
| `CONG` · `NVDA CONG` · `POL PELOSI` · `TRACK PELOSI` · `ALERTS` · `REFRESH` | Congress feed · who traded it · profile · track · alerts · refresh |
| `NEW BOOK` · `SPLIT DOWN NEWS` · `POP` · `LINK GREEN` · `CLOSE` | add, split, pop out, link, close panes |
| `REOPEN` | reopen the most recently closed tab in this workspace |
| `LAYOUT 4` · `LAYOUT SAVE Macro` · `LAYOUT Macro` · `LAYOUT RENAME Rates` · `LAYOUT DUP` · `LAYOUT DEL` · `LAYOUT EXPORT` | grid preset · saved layouts |
| `THEME BLOOMBERG` · `THEME NEXT` · `THEME SYSTEM` · `THEME EDIT` · `THEME COMPACT` · `LAYOUT THEME ON` | themes |
| `SIDEBAR RIGHT` · `SIDEBAR` · `PREFS` · `HELP` | sidebar side or visibility · settings · help |
| right-click chart / watchlist / feed row / sidebar toggle | context menu (chart type, indicators, draw, add to watchlist, who traded it, View menu) |

### Hand-authored layout presets

Run `LAYOUT IMPORT examples/equity-research.toml` from the repository checkout, or use the file’s
absolute path. The [example preset](examples/equity-research.toml) opens a daily chart above an hourly
chart on the left and a description pane on the right. All three start on the security declared
under `[links.blue]`.

- Set `preset_version = 1` and give the workspace a `name`.
- Give each `[[panes]]` entry an `id` and a `function`. Supported functions are `GP`, `DES`, `CN`,
  `OB`, `OMON`, `CONG`, `WL`, `WEI` and `GC`. For a security pane, specify its `security` or use
  `link` to inherit it from a named color under `[links]`. `CN` and `CONG` can also open general feeds.
- List pane IDs in `columns`, from left to right. Each column lists its panes from top to bottom.
  Place every pane once. Set `focus` to the pane ID you want selected on open.
- For `GP`, set `interval` and `indicators` if you want to override the chart defaults.
  Use `indicators = []` for a chart without indicators.

Terminal validates the preset, saves a regular workspace, and opens it. If the name already exists,
the import gets a numbered suffix. You can then move panes and change the linked security with
**Change Security…**. Autosave writes those changes to the imported workspace. The source preset
remains available to import again.

### Reopening a closed tab

Run `REOPEN` or choose **Reopen Closed Tab** in **Pane Options**. Terminal remembers the last
20 closes in the active workspace during this session. It restores the tab's settings and link
group. If the dock structure is unchanged, it restores the original position, including a split
that collapsed when its last tab closed. Otherwise it places the tab by a surviving neighbour
or beside the focused tab.

### Scripted panes

From the repository checkout, run `NVDA SCRIPT examples/financial-trends.rhai` to open a
[Financial Trends pane](examples/financial-trends.rhai). Use an absolute path when Terminal
is started from elsewhere. Omit `NVDA` to use the active security. Use **Change Security…**
or add the pane to a link group with `LINK BLUE` to recalculate it for another ticker.

The script receives `symbol` and `annual` and `quarterly` arrays with the cached fiscal periods,
newest first. Each period has `period_start`, `period_end`, `currency`, `revenue`, `gross_profit`,
`operating_income`, `net_income`, `operating_cash_flow`, `capital_expenditures`, `free_cash_flow`,
and `diluted_eps`. Every quarterly row also has a `prior_year` map when there is a comparable
quarter in the same currency within 350–380 days of both period boundaries. Missing facts
and comparisons are Rhai’s `()`. Quarterly rows also have `revenue_calculated` and
`gross_profit_calculated`, `operating_income_calculated`, `net_income_calculated`,
`operating_cash_flow_calculated`, and `capital_expenditures_calculated` flags. The script returns an array of metric maps with
`label`, a numeric `value` or `()`, and optional `unit` text. Terminal fetches the data and
evaluates the script on a worker. The script runs with bounded execution and has no module
imports or access to the filesystem, network, or pane controls.

If the issuer lookup fails, both financial arrays are empty and `issuer_unavailable` is true.
A script can still use the price series.

Both SCRIPT and DES receive `daily`, an oldest-first array of up to 372 daily bars covering
roughly the last 52 weeks of available history. Each bar has `ts` (Unix seconds), `date` (UTC),
`open`, `high`, `low`, `close`, and `volume`. `daily_source` names the history provider and
`daily_covers_year` says whether the series reaches the start of the window within one week.
When history is unavailable, `daily` is empty and `daily_source` is `()`. The data follows the
same provider and price adjustment settings as GP. DES shares this series with its preview chart.

Run `NVDA SCRIPT examples/price-range.rhai` to see a
[scripted high, low, and price return](examples/price-range.rhai). The example labels short
histories by their available dates.

SCRIPT and DES expose two numerical functions from `rhai-sci`: `std(values)` gives sample
standard deviation and `prctile(values, p)` gives a linearly interpolated percentile on a
0–100 scale. They take up to 372 finite numbers. Standard deviation needs at least two
observations and a percentile needs at least one.

Run `NVDA SCRIPT examples/return-distribution.rhai` to see
[realized volatility and daily return percentiles](examples/return-distribution.rhai).
The example annualizes volatility with 252 trading sessions and uses close-to-close price
returns.

Saved layouts embed the script text. Run `SCRIPT` with the file again after editing it to open
the revised script.

### Customizing DES

Terminal creates `scripts/des.rhai` in its configuration directory on startup if the file is
missing. On Linux the usual path is `~/.config/terminal/scripts/des.rhai`. Right-click a DES
tab and choose **Open Script** to open the configured file in the editor named by `VISUAL`
or `EDITOR`. With neither variable set, Terminal uses the desktop's default plain-text editor
on Linux and macOS. DES reloads the configured file when you save it. **Reload Script** in the
tab menu also lets you retry manually. Scheduled data refreshes and security changes within
the tab reuse the loaded script. Subsequent launches preserve your edits.

To use a different file, set `des_script` in the existing `[panels]` section of `prefs.toml`, then
restart Terminal:

```toml
[panels]
des_script = "~/path/to/des.rhai"
```

If a reload fails, DES keeps the last working layout and shows the error on hover. If the file
fails to load or evaluate the first time, DES uses the bundled [`des.rhai`](examples/des.rhai).

The script returns the complete, ordered list of blocks. Add, remove, or move these widget maps
to change the layout:

| `widget` | Configuration |
| --- | --- |
| `security` | Security name and symbol |
| `quote` | `fields` array drawn in order from `"price"`, `"snapshot"`, and `"details"` |
| `price_preview` | Daily preview with click-through to GP |
| `news` | The current security’s Rayforce headlines. Optional `title` (default `"News"`) and `limit` (1–25, default 5). |
| `listing` | Text `title` and an ordered `fields` array of `[key, label]` pairs, as shown in the bundled script |
| `issuer_sources` | SEC filing, issuer website, and profile refresh time |
| `quarterly_sources` | SEC filing links for calculated quarter values |
| `functions` | Menu for related functions |

A custom text or table block needs a text `title` and can include text `lines`, a text `caption`,
or a table with `columns` and `rows`. Table cells are strings. An optional `column_hints` array
supplies header hover text. `decimal(value, places)` formats a number and displays an em dash
for missing values.

The script receives `symbol`, `asset_class` (for example `"Equity"` or `"Future"`), and the same
`annual` and `quarterly` arrays as a SCRIPT pane. The `issuer` map has `name`, `industry`, `business`, `cik`,
`filing_label`, `filing_date`, and `refreshed_at`. When there is no profile, `issuer` is `()`
and both arrays are empty. `issuer_unavailable` is true if the profile lookup failed.

Beside the price preview, DES computes the high, low, and close-to-close price return from
`daily` in Rhai. The default window is 52 weeks, or the available period when history is
shorter. DES annualizes the sample standard deviation of the last 30 daily percentage returns
using 365 sessions for crypto and perpetuals or 252 for other price series. Volatility requires
31 positive closes. For Treasury yields, DES shows the yield change in basis points. Edit
`price_window_days` or `price_statistics` in `des.rhai` to customize the summary.
`price_text(value)` formats a price using the security's display precision.

The bundled layout shows **Quarterly financials** when the front has reported fiscal-quarter
data, with revenue growth for quarters that have a comparable prior-year period. When the
front calculates a Q4 figure from the full year and first nine months, DES labels it
**Calculated** and links to the filings, which open in your default browser. Diluted EPS appears
when the quarter has a reported value. Both tables divide gross profit, operating income, and net income by positive revenue
to show their respective margins. Gross and operating margins are marked **Calculated**
when a Q4 input was derived. Free cash flow is operating cash flow minus capital expenditures. Capex uses cash payments for
property, plant, and equipment, or the issuer's broader productive-assets line when applicable.
DES marks standalone quarters derived from cumulative cash-flow figures
**Calculated** and links their source filings. Fronts without quarterly
data still show annual figures. Installed copies of `scripts/des.rhai`
are preserved. To add the section to an existing customized script, copy the quarterly block
and its helper functions from the bundled example.

## Architecture

```
app/            eframe shell: command line, docked panes, chart widget, panels
  dock.rs       docking tree (splits + tab groups): insert/move/remove, layout, resize, presets
  layouts.rs    saved layout documents (TOML) and the layouts folder store
  prefs.rs      appearance, keymap and panel defaults (prefs.toml)
  themes.rs     theme model, built-in themes, TOML theme files and the themes folder
  app/          workspace (drag and drop, pop-out windows, link groups), panels, settings, chrome
  worker.rs     tokio runtime: network, chart preparation and optional Congress ingest
  storage.rs    saved files in the data folder
crates/core     Bar/Series, timeframes, market keys + security catalog, indicators and their
                registry (codes, parameters, panes, levels), sample data
crates/data     MarketData trait; built-in Yahoo router,
                sample provider with simulated ticks;
                and a tokio task shim
crates/chart    wgpu renderer, LOD pyramids, viewport math, axes, drawings, egui paint callback
crates/congress Senate eFD + House Clerk parsers, rosters, SQLite store, refresh, alerts, performance
docs/analysis   REA research notes on TradingView chart UX
```

**Rendering.** Bars are uploaded once per data version into a storage buffer as a level-of-detail
pyramid (level *k* merges 2^k bars), and geometry is generated in the vertex shader (one instance
per bar or line segment). Each frame picks the level that keeps instances at ≥ 2 px, so the work per
frame is bounded by the plot width, not the series length: a 1M-bar chart fully zoomed out draws
about 800 instances. Pan and zoom only rewrite a few hundred bytes of uniforms; bar indices are split
into integer and fraction for f32 precision at millions of bars. Axes, legend, crosshair, drawings and
markers are cheap egui shapes.

**Threading.** The UI thread sends requests to the worker and drains responses each frame; history
fetches, pyramid building (≈ 200 ms for 1M bars), indicators and optional Congress storage and ingest
all run on tokio tasks. The worker owns each chart's bar series, so initial history, paging and live
ticks merge into one copy; live updates are coalesced to at most four GPU re-uploads a second.

## Performance

Measured on Linux with Mesa **llvmpipe (a CPU software rasterizer)** — a real GPU is much faster:

- **Cold start**: window and GPU ready in **143 ms** in the benchmark build. Charts paint when
  the worker receives history.
- **1M-bar pan/zoom** (`cargo run --release -p tr-chart --example framebench`, 1600×900, candles +
  volume + 2 overlays, 300 frames per phase):

  | phase | CPU per frame p50 / p99 | until GPU done p50 / p99 |
  |---|---|---|
  | zoom out to all 1M bars | 0.07 / 0.20 ms | 3.09 / 5.27 ms |
  | pan across history | 0.06 / 0.18 ms | 1.40 / 3.93 ms |
  | zoom in to 8 px/bar | 0.05 / 0.19 ms | 1.34 / 2.63 ms |

  All within the 8.33 ms budget for 120 fps even on the software rasterizer. Criterion versions:
  `cargo bench -p tr-chart --bench frame`.
- **In the app** (F12 readout, interactive wheel-zoom + drag): UI CPU ≈ 0.2 ms per frame, 118 fps.
  To try a million bars interactively:
  `TR_PROVIDER=sample TR_SAMPLE_BARS=1000000 TR_HISTORY_LIMIT=1000000 TR_FPS=1 cargo run --release`, then type `1` and press Enter.
  With all 1M one-minute bars visible on llvmpipe under Xvfb the app measured UI CPU 0.36 ms and
  76 fps for the whole window (software rasterization and presentation bound; the chart pass itself
  is the benchmark above).
- **Indicators over 1M bars** (`cargo bench -p tr-core`): SMA 1.8 ms, EMA 2.2 ms, VWAP 7.0 ms,
  Bollinger 29 ms; RSI and MACD are single-pass (≈ 12 ms and 26 ms including first-touch of their
  output memory). The whole 151-indicator catalogue at default parameters over 100k one-minute
  bars takes ≈ 134 ms on macOS (Ichimoku, the slowest, 6.6 ms).

## Tests

```sh
cargo test --workspace                       # unit + fixture tests (parsers, indicators, chart, app)
cargo test -p tr-data -- --ignored           # live tests: every asset class, quotes, curve, search
cargo bench -p tr-core && cargo bench -p tr-chart
```

- Parsers are tested against real filings captured from the official sources
  (`crates/congress/tests/fixtures`): multi-page House PDFs with partial sales and page-break rows,
  spouse/joint owners, wrapped and open-ended amounts, CUSIP vs ticker, exchanges, private holdings,
  a scanned paper filing, Senate search JSON (electronic, paper and amended reports) and PTR tables.
  An end-to-end refresh test covers discovery, roster joins, idempotency and alerts.
- Yahoo chart, spark and search parsers are tested against captured responses. The front client is tested against a stub and the real engine. Market-key parsing, catalog search and symbol mapping per source are unit
  tested; opt-in live tests hit the real sources.
- Indicators are checked against reference values (Wilder's RSI example, hand-computed EMA, MACD,
  population-SD Bollinger, session VWAP) and hand-computed windows (stochastic, %R, CCI, WMA,
  true range, Donchian, envelopes, %B, OBV and A/D, CMF, Aroon, pivots). Every catalogue entry
  runs on intraday and daily random walks and on degenerate input (no bars, one to three bars,
  flat zero-volume bars) at its default, minimum and maximum parameters, checking alignment,
  declared ranges and no panics; layouts saved in the old indicator format still load.
- Layouts: the dock tree (insert, split, tab, move, remove/normalise, resize clamping, presets,
  TOML round trip and repair of hand-edited files), layout documents (every panel kind and its
  settings, links, popped windows, partial documents), the store (save, list, rename, duplicate,
  delete, import, export, safe file names), prefs and
  keymap parsing/rebinding.
- Themes: every built-in round-trips through TOML, partial theme files inherit from the
  dark/light base, the themes folder store (save, rename, delete, name collisions), copy-on-write
  names and migration of older appearance preferences.
## Platform notes and limitations

- macOS is the primary target (wgpu Metal backend); Linux works with Vulkan or GL. This repository
  was developed and run on Linux (X11, software Vulkan). For macOS, the GPU and UI stack (`tr-core`,
  `tr-chart`, `tr-macos`, eframe/winit) is cross-checked for `aarch64-apple-darwin`, and CI
  (`.github/workflows/ci.yml`) builds, tests, lints and launches the app with screenshots on macOS
  arm64 and Intel runners.
- Scanned paper filings (some House PTRs and Senate `/paper/` reports) are recorded and alerted but
  not OCR'd, so their trades are not itemised.
- Estimated performance uses disclosed value bands (midpoints), so it is an estimate of trade-level
  skill, not a reconstruction of anyone's portfolio.
- Yahoo's chart endpoint is unofficial and rate-limited; the Rayforce front (`data.rayforce`) serves stocks from Alpaca's supported feed.
  Senate eFD terms prohibit using the data for commercial purposes or credit decisions; the terminal
  accepts the eFD agreement on your behalf for personal research use.
