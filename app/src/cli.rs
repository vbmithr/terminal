//! `terminal cli <command>`: the app's own resolution and data paths, without the window.
//!
//! It answers "what does this typed command become?" and "what does this source say?" with the
//! code the app runs, reading the same preferences and environment, so a surprising chart can be
//! reproduced and checked from a shell. Each command prints plain text; a failure prints
//! `error: …` and exits 1, a usage mistake exits 2.
//!
//! `history` uses the provider *without* its sample-data fallback: a symbol the sources do not
//! know is an error here, as it should be everywhere.

use std::fmt::Write as _;

use anyhow::{Context as _, Result, bail};
use tr_core::{Bar, Timeframe, catalog};
use tr_data::{Quote, SearchHit, YieldCurves};

use crate::command::{self, Command, Function};
use crate::markets_view;

const USAGE: &str = "usage: terminal cli <command> [args]

  config                       what the app is configured with
  resolve <input…>             what a typed command becomes, and whether the Rayforce front serves it
  search <query…> [--net]      the dropdown's suggestions; --net adds the provider's own search
  history <key> [tf] [--limit N] [--end UNIX] [--rows N]
                               a page of bars from the source the chart would use (no sample fallback)
  quotes <key…>                last, previous close and change, from the source the watchlist would use
  stream <key…> [--seconds N]  print the ticks the front's stream pushes (10 s unless said)
  issuer <key>                 cached SEC issuer profile from the same front lookup as DES
  curve                        the Treasury curve now, a month and a year ago, and the source it came from
  listings [query]             what the Rayforce front lists, with coverage
  describe                     what the Rayforce front says it is, and whether its upstreams answer
  news [symbol]                headlines from the Rayforce front
  book <key> [depth]           order-book levels from the Rayforce front

The Rayforce commands need `data.rayforce` in prefs.toml.";

/// What the bare program says of itself, before the commands of `cli`.
const PROGRAM: &str = "terminal: a market-data workstation

  terminal                     start the app
  terminal --help              this text
  terminal --version           the version
  terminal cli <command>       the app's own resolution and data paths, without the window (below)
";

/// The text of the arguments that only ask a question of the program, `--help` and `--version`:
/// they must not start the window. `None` for anything else.
fn plain_answer(args: &[String]) -> Option<String> {
    match args.first().map(String::as_str)? {
        "--help" | "-h" | "help" => Some(format!("{PROGRAM}\n{USAGE}\n")),
        "--version" | "-V" => Some(format!("terminal {}\n", env!("CARGO_PKG_VERSION"))),
        _ => None,
    }
}

/// A usage mistake, reported with the usage text and exit status 2.
#[derive(Debug)]
struct Usage(String);

impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Usage {}

/// Run the CLI when `args` (the arguments after the program name) start with `cli`; `None` means
/// the app should start as usual. The result is the process exit status.
pub fn try_run(args: &[String]) -> Option<i32> {
    if let Some(text) = plain_answer(args) {
        print!("{text}");
        return Some(0);
    }
    if args.first().map(String::as_str) != Some("cli") {
        return None;
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: cannot start the runtime: {error}");
            return Some(1);
        }
    };
    Some(match runtime.block_on(run(&args[1..])) {
        Ok(out) => {
            print!("{out}");
            0
        }
        Err(error) if error.is::<Usage>() => {
            eprintln!("{error}\n\n{USAGE}");
            2
        }
        Err(error) => {
            eprintln!("error: {error:#}");
            1
        }
    })
}

async fn run(args: &[String]) -> Result<String> {
    let Some((name, rest)) = args.split_first() else {
        return Err(Usage("missing command".into()).into());
    };
    match name.as_str() {
        "news" => news(rest).await,
        "book" => book(rest).await,
        "help" | "--help" | "-h" => Ok(format!("{USAGE}\n")),
        "config" => Ok(config_report()),
        "resolve" => resolve(rest).await,
        "search" => search(rest).await,
        "history" => history(rest).await,
        "quotes" => quotes(rest).await,
        "stream" => stream(rest).await,
        "issuer" => issuer(rest).await,
        "curve" => curve().await,
        "listings" => listings(rest).await,
        "describe" => describe().await,
        other => Err(Usage(format!("unknown command: {other}")).into()),
    }
}

async fn book(args: &[String]) -> Result<String> {
    let usage = || Usage("book takes a market key and optional depth (1–50)".into());
    let (key, depth) = match args {
        [key] => (key, 20),
        [key, depth] => (key, depth.parse::<usize>().ok().filter(|n| (1..=50).contains(n)).ok_or_else(usage)?),
        _ => return Err(usage().into()),
    };
    let history = crate::rayforce_history::History::configured()?.context("Rayforce front is not configured")?;
    let book = history.order_book(key, depth).await?.context("the front does not serve this order book")?;
    let mut out = format!("{} · {}\n", book.symbol, book.source);
    for (side, levels) in [("bid", book.bids), ("ask", book.asks)] {
        for (price, size) in levels {
            use std::fmt::Write as _;
            let _ = writeln!(out, "{side} {price} {size}");
        }
    }
    Ok(out)
}

async fn news(args: &[String]) -> Result<String> {
    let ticker = match args {
        [] => None,
        [input] => Some(input.as_str()),
        _ => return Err(Usage("news takes one optional symbol".into()).into()),
    };
    let history = crate::rayforce_history::History::configured()?.context("Rayforce front is not configured")?;
    let items = history.news(ticker).await?.context("the front does not serve news")?;
    if items.is_empty() {
        return Ok("No headlines\n".into());
    }
    Ok(items.into_iter().map(|item| format!(
        "{}  {}  {}\n  {}\n", clock(item.ts), item.publisher, item.title, item.link
    )).collect())
}

// ---- what the Rayforce front says (the only part that needs the client) ---------------------

/// One row the front lists.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    /// For display and search (`BFU/BTCUSDT`); never sent to the front, which takes a listing as
    /// a venue and a symbol.
    id: String,
    venue: String,
    symbol: String,
    alias: String,
    /// The front has no intraday bars for it (`Listing::daily_only`, the same rule the app uses): an intraday chart
    /// of it is not the front's.
    daily_only: bool,
    first_bar: Option<i64>,
    last_bar: Option<i64>,
}

/// What asking the front gave.
#[derive(Debug)]
enum FrontView {
    /// No `data.rayforce`.
    NotConfigured,
    Down {
        address: String,
        error: String,
    },
    Up {
        address: String,
        rows: Vec<Row>,
    },
}

/// What the front's listings suggest for `query`: its own rows, none when it is not configured or
/// does not answer.
async fn front_hits(query: &str) -> Vec<SearchHit> {
    match crate::rayforce_history::History::configured() {
        Ok(Some(history)) => history.hits(query, 8).await,
        _ => Vec::new(),
    }
}


async fn front_view() -> FrontView {
    let history = match crate::rayforce_history::History::configured() {
        Ok(Some(history)) => history,
        Ok(None) => return FrontView::NotConfigured,
        Err(error) => return FrontView::Down { address: "(prefs.toml)".into(), error: format!("{error:#}") },
    };
    let address = history.address();
    match history.listing_rows().await {
        Ok(rows) => FrontView::Up {
            address,
            rows: rows
                .into_iter()
                .map(|l| {
                    let alias = l.alias().unwrap_or_default();
                    let daily_only = l.daily_only();
                    Row {
                        id: l.id,
                        venue: l.venue,
                        symbol: l.symbol,
                        alias,
                        daily_only,
                        first_bar: l.first_bar,
                        last_bar: l.last_bar,
                    }
                })
                .collect(),
        },
        Err(error) => FrontView::Down { address, error: format!("{error:#}") },
    }
}


/// Where a history request goes.
#[derive(Debug, Clone, PartialEq)]
enum Route {
    /// To the front, by the alias it gives a listing (what a chart's market key is).
    Alias(String),
    /// To the front, by listing exactly: the venue and the symbol of one of its rows.
    Listing { venue: String, symbol: String },
    /// To the built-in providers.
    Provider,
}

async fn fetch_from_front(route: &Route, tf: Timeframe, end: Option<i64>, limit: usize) -> Result<Vec<Bar>> {
    let Some(history) = crate::rayforce_history::History::configured()? else {
        bail!("data.rayforce is not set in prefs.toml");
    };
    match route {
        Route::Alias(key) => history.fetch(key, tf, end, limit).await,
        Route::Listing { venue, symbol } => {
            let listing = crate::rayforce_history::ListingRef { venue: venue.clone(), symbol: symbol.clone() };
            history.fetch_listing(&listing, tf, end, limit).await
        }
        Route::Provider => bail!("not a front route"),
    }
}


async fn issuer(args: &[String]) -> Result<String> {
    let input = args.join(" ");
    let Some(Command::Symbol(key)) = command::parse(&input) else {
        return Err(Usage("issuer needs one security, for example NVDA US Equity".into()).into());
    };
    let Some(history) = crate::rayforce_history::History::configured()? else {
        bail!("data.rayforce is not set in prefs.toml");
    };
    let Some(profile) = history.issuer_profile(&key).await? else {
        bail!("the front holds no cached issuer profile for {key}");
    };
    Ok(issuer_report(&key, &history.address(), &profile))
}

fn issuer_report(key: &str, front: &str, profile: &crate::rayforce_history::IssuerProfile) -> String {
    let mut out = format!("listing    {key}\nsource     SEC EDGAR via {front}\nCIK        {}\n", profile.cik);
    for (label, value) in [
        ("issuer", profile.name.as_str()),
        ("industry", &profile.industry),
        ("website", &profile.website),
        ("form", profile.filing_label().unwrap_or("")),
        ("filed", &profile.filing_date),
        ("filing", &profile.filing_url),
        ("refreshed", &profile.refreshed_at),
        ("business", &profile.business),
    ] {
        if !value.is_empty() {
            let _ = writeln!(out, "{label:<11}{value}");
        }
    }
    for (frequency, periods) in [("annual", &profile.annual), ("quarterly", &profile.quarterly)] {
        for period in periods {
            let _ = writeln!(out, "{frequency:<11}{} to {} ({})", period.period_start, period.period_end, period.currency);
            let sources = period.sources.as_deref();
            for (label, value, ytd_url) in [
                ("revenue", period.revenue, sources.map(|s| s.revenue_ytd_url.as_str())),
                ("gross_profit", period.gross_profit, sources.map(|s| s.gross_profit_ytd_url.as_str())),
                ("operating_income", period.operating_income, sources.map(|s| s.operating_income_ytd_url.as_str())),
                ("net_income", period.net_income, sources.map(|s| s.net_income_ytd_url.as_str())),
                ("operating_cash_flow", period.operating_cash_flow, sources.map(|s| s.operating_cash_flow_ytd_url.as_str())),
                ("capital_expenditures", period.capital_expenditures, sources.map(|s| s.capital_expenditures_ytd_url.as_str())),
                ("free_cash_flow", period.free_cash_flow(), None),
                ("diluted_eps", period.diluted_eps, None),
            ] {
                let value = value.map_or_else(|| "unavailable".into(), |v| v.to_string());
                if let Some(ytd_url) = ytd_url.filter(|url| !url.is_empty())
                    && let Some(sources) = sources
                {
                    let _ = writeln!(out, "  {label:<22}{value} (calculated)");
                    let _ = writeln!(out, "    current filing {}", sources.filing_url);
                    let _ = writeln!(out, "    earlier period {ytd_url}");
                } else {
                    let _ = writeln!(out, "  {label:<22}{value}");
                }
            }
        }
    }
    out
}

async fn describe() -> Result<String> {
    let Some(history) = crate::rayforce_history::History::configured()? else {
        bail!("data.rayforce is not set in prefs.toml");
    };
    let d = history.describe().await?;
    let mut out = String::new();
    let _ = writeln!(out, "front      {} ({})", history.address(), d.service);
    let _ = writeln!(out, "functions  {}", d.functions.join(" "));
    for u in &d.upstreams {
        let _ = writeln!(out, "upstream   {:<8} {:<22} {}", u.name, u.address, u.state);
    }
    Ok(out)
}


// ---- commands ------------------------------------------------------------------------------

fn config_report() -> String {
    let dir = crate::worker::config_dir();
    let prefs_path = dir.join("prefs.toml");
    let prefs = crate::prefs::Prefs::load(&prefs_path);
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let mut out = String::new();
    let _ = writeln!(out, "config dir        {}", dir.display());
    let _ = writeln!(out, "prefs.toml        {}", if prefs_path.exists() { "present" } else { "absent (defaults)" });
    let _ =
        writeln!(out, "data.rayforce     {}", prefs.data.rayforce.as_deref().unwrap_or("not set (built-in providers)"));
    let _ = writeln!(out, "TR_PROVIDER       {}", env("TR_PROVIDER").unwrap_or_else(|| "unset".into()));
    out
}

async fn resolve(args: &[String]) -> Result<String> {
    if args.is_empty() {
        return Err(Usage("resolve needs what you would type on the command line".into()).into());
    }
    let input = args.join(" ");
    Ok(resolve_report(&input, &front_view().await))
}

/// What `input` becomes on the command line, and what the front makes of the key it produces.
fn resolve_report(input: &str, front: &FrontView) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "input      {input}");
    let Some(cmd) = command::parse(input) else {
        // A symbol that no equity ticker spells (`1000PEPEUSDT`) is no command either, but the
        // command line still asks the front whether it lists it.
        if let (Some(ticker), FrontView::Up { rows, .. }) = (command::bare_exchange_symbol(input), front) {
            let _ = writeln!(out, "command    a bare word: the command line asks the front for {ticker}");
            let _ = writeln!(out, "bare       {}", bare_line(&ticker, rows));
        } else {
            let _ = writeln!(out, "command    not a command (HELP lists the functions)");
        }
        return out;
    };
    let _ = writeln!(out, "command    {cmd:?}");
    let symbol = match &cmd {
        Command::Symbol(s) | Command::SymbolFunction(s, _) => Some(s.as_str()),
        Command::Function(_) => None,
    };
    let Some(symbol) = symbol else {
        let _ = writeln!(out, "security   none: a function, not a security");
        return out;
    };
    let sec = tr_data::security(symbol);
    let key = sec.key();
    let _ = writeln!(out, "security   key {key:?}, class {:?}", sec.class);
    match catalog::by_security(&sec) {
        Some(listing) => {
            let _ = writeln!(out, "catalog    {} ({})", listing.name, listing.ticker);
        }
        None => {
            let _ =
                writeln!(out, "catalog    no entry: the app treats it as {} and asks the provider", sec.class.label());
        }
    }
    let _ = writeln!(out, "front      {}", front_line(front, &key, input));
    if let (Some(ticker), FrontView::Up { rows, .. }) = (command::bare_exchange_symbol(input), front) {
        let _ = writeln!(out, "bare       {}", bare_line(&ticker, rows));
    }
    let served =
        matches!(front, FrontView::Up { rows, .. } if rows.iter().any(|r| !r.alias.is_empty() && r.alias == key));
    // A bare word the front lists once is opened as that listing, whatever the equity guess says.
    let bare_one = matches!(
        (command::bare_exchange_symbol(input), front),
        (Some(t), FrontView::Up { rows, .. })
            if rows.iter().filter(|r| r.symbol.eq_ignore_ascii_case(&t) && !r.alias.is_empty()).count() == 1
    );
    let opens = match command::needs_check(&cmd, &std::collections::HashSet::new()) {
        _ if served || bare_one => "at once: the front lists it",
        Some(_) => "after the sources confirm the symbol (a pane opens only if they know it)",
        None => "at once",
    };
    let _ = writeln!(out, "opens      {opens}");
    out
}

/// What a bare symbol means to the front's listings: the one it names, several to ask about, or none.
fn bare_line(ticker: &str, rows: &[Row]) -> String {
    let keys: Vec<&str> = rows
        .iter()
        .filter(|r| r.symbol.eq_ignore_ascii_case(ticker))
        .map(|r| r.alias.as_str())
        .filter(|a| !a.is_empty())
        .collect();
    match keys.as_slice() {
        [] => format!("{ticker} is no listing of the front"),
        [key] => format!("{ticker} is the front's {key:?}, and opens it"),
        several => format!("{ticker} is listed as {}: the command line asks which", several.join(", ")),
    }
}

/// What the front makes of `key` (what the chart holds), and of the raw `input` when different.
fn front_line(front: &FrontView, key: &str, input: &str) -> String {
    match front {
        FrontView::NotConfigured => "not configured".into(),
        FrontView::Down { address, error } => format!("{address} unreachable: {error}"),
        FrontView::Up { address, rows } => {
            // The app serves a key the front gives a listing as an alias; a display id is no key.
            let serves = |text: &str| rows.iter().any(|r| !r.alias.is_empty() && r.alias == text);
            let lists_id = |text: &str| rows.iter().any(|r| r.id == text);
            if serves(key) {
                format!("{address} serves {key:?}")
            } else if input.trim() != key && lists_id(input.trim()) {
                format!(
                    "{address} lists {:?}, but the command line turns it into {key:?}, which it does not serve",
                    input.trim()
                )
            } else {
                format!("{address} does not serve {key:?}")
            }
        }
    }
}

async fn search(args: &[String]) -> Result<String> {
    let net = args.iter().any(|a| a == "--net");
    let query = args.iter().filter(|a| *a != "--net").cloned().collect::<Vec<_>>().join(" ");
    if query.trim().is_empty() {
        return Err(Usage("search needs a query".into()).into());
    }
    // The front's listings come first, as in the dropdown, then the provider's own hits.
    let mut hits = front_hits(query.trim()).await;
    if net {
        for hit in tr_data::from_env_strict()?.search(query.trim()).await? {
            if !hits.iter().any(|h| h.key == hit.key) {
                hits.push(hit);
            }
        }
    }
    Ok(search_report(query.trim(), &hits, net))
}

/// The dropdown's rows for `query`: catalog, perps, then the provider's own hits.
fn search_report(query: &str, network: &[SearchHit], net: bool) -> String {
    let perps: Vec<&str> = tr_core::perps::LINKS.iter().map(|link| link.coin).collect();
    let mut hits = markets_view::merged_hits(query, network, &perps);
    hits.truncate(8); // what the dropdown shows
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} suggestion(s) for {query:?} ({})",
        hits.len(),
        if net {
            "the front's listings, catalog, perps and the provider's search"
        } else {
            "the front's listings, catalog and perps; --net adds the provider"
        }
    );
    for h in &hits {
        let _ = writeln!(out, "  {:<8} {:<24} {}", h.class.label(), h.key, h.name);
    }
    out
}

/// The arguments of `history`.
#[derive(Debug, PartialEq)]
struct HistoryArgs {
    key: String,
    tf: Timeframe,
    limit: usize,
    end: Option<i64>,
    rows: usize,
}

fn parse_history_args(args: &[String]) -> Result<HistoryArgs> {
    let mut positional = Vec::new();
    let (mut limit, mut end, mut rows) = (500_usize, None, 5_usize);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut number = |what: &str| -> Result<i64> {
            it.next().and_then(|v| v.parse::<i64>().ok()).ok_or_else(|| Usage(format!("{what} needs a number")).into())
        };
        match arg.as_str() {
            "--limit" => {
                limit = usize::try_from(number("--limit")?).map_err(|_| Usage("--limit is negative".into()))?
            }
            "--end" => end = Some(number("--end")?),
            "--rows" => rows = usize::try_from(number("--rows")?).map_err(|_| Usage("--rows is negative".into()))?,
            flag if flag.starts_with("--") => return Err(Usage(format!("unknown option: {flag}")).into()),
            _ => positional.push(arg.as_str()),
        }
    }
    let (key, tf) = match positional.as_slice() {
        [key] => (*key, Timeframe::default()),
        [key, tf] => (*key, parse_timeframe(tf)?),
        _ => return Err(Usage("history takes a key and optionally a timeframe".into()).into()),
    };
    Ok(HistoryArgs { key: key.to_string(), tf, limit: limit.clamp(1, 5000), end, rows })
}

/// A timeframe as the command line spells it (`1H`, `1D`, `5`, `1W`, `1M`).
fn parse_timeframe(text: &str) -> Result<Timeframe> {
    match command::parse(text) {
        Some(Command::Function(Function::Timeframe(tf))) => Ok(tf),
        _ => Err(Usage(format!("not a timeframe: {text}")).into()),
    }
}

/// Where a history request for `input` goes. The chart holds the key the command line produced
/// (`chart_key`); the front serves it when it gives a listing that alias. A front listing typed
/// as its display id is looked up in the front's rows for its venue and symbol (nothing is split),
/// so the front can be exercised for listings the command line cannot reach.
fn route_for(front: &FrontView, input: &str, chart_key: &str, tf: Timeframe) -> Route {
    let FrontView::Up { rows, .. } = front else {
        return Route::Provider;
    };
    // A listing the front has daily bars of only is not the front's at an intraday timeframe.
    let serves = |r: &&Row| !r.alias.is_empty() && !(tf.is_intraday() && r.daily_only);
    if rows.iter().filter(serves).any(|r| r.alias == chart_key) {
        return Route::Alias(chart_key.to_string());
    }
    let input = input.trim();
    if let Some(row) = rows.iter().filter(serves).find(|r| r.alias == input) {
        return Route::Alias(row.alias.clone());
    }
    match rows.iter().find(|r| r.id == input) {
        Some(row) => Route::Listing { venue: row.venue.clone(), symbol: row.symbol.clone() },
        None => Route::Provider,
    }
}

async fn history(args: &[String]) -> Result<String> {
    let a = parse_history_args(args)?;
    let front = front_view().await;
    let chart_key = tr_data::security(&a.key).key();
    let route = route_for(&front, &a.key, &chart_key, a.tf);
    let address = front_address(&front);
    let (source, key, bars) = match &route {
        Route::Alias(alias) => {
            (format!("rayforce front {address}"), alias.clone(), fetch_from_front(&route, a.tf, a.end, a.limit).await)
        }
        Route::Listing { venue, symbol } => (
            format!("rayforce front {address} (the listing typed as is)"),
            format!("{venue}/{symbol}"),
            fetch_from_front(&route, a.tf, a.end, a.limit).await,
        ),
        Route::Provider => {
            let provider = tr_data::from_env_strict()?;
            let source = format!("provider {} (no sample fallback)", provider.name());
            (source, chart_key.clone(), provider.history(&chart_key, a.tf, a.end, a.limit).await)
        }
    };
    let bars = bars.map_err(|e| e.context(format!("{source} for {key:?}")))?;
    Ok(history_report(&source, &key, &a, &bars))
}

/// The quotes of `keys`: the ones the Rayforce front serves from it, the rest from the provider
/// (no sample fallback), as the watchlist asks. Each answer says its source, and the front's
/// failure is reported first. Front-routed EQ and Treasury quotes stay with the front.
async fn quotes(args: &[String]) -> Result<String> {
    if args.is_empty() {
        return Err(Usage("quotes needs market keys".into()).into());
    }
    let keys: Vec<String> = args.iter().map(|a| tr_data::security(a).key()).collect();
    let (front, rest, address, note) = front_quotes(&keys).await?;
    let mut sections = vec![(format!("rayforce front {address}"), front)];
    if !rest.is_empty() {
        let provider = tr_data::from_env_strict()?;
        let from_provider = tr_data::MarketData::quotes(provider.as_ref(), &rest).await?;
        sections.push((format!("provider {} (no sample fallback)", provider.name()), from_provider));
    }
    let mut out = note.map(|note| format!("{note}\n")).unwrap_or_default();
    out.push_str(&quotes_report(&keys, &sections));
    Ok(out)
}

/// Print the ticks the front's stream pushes for these keys, for a few seconds.
async fn stream(args: &[String]) -> Result<String> {
    let usage = || Usage("stream takes market keys, then optionally --seconds N".into());
    let (words, seconds) = match args.iter().position(|a| a == "--seconds") {
        Some(at) => {
            let [_, n] = &args[at..] else { return Err(usage().into()) };
            (&args[..at], n.parse::<u64>().ok().filter(|n| *n > 0).ok_or_else(usage)?)
        }
        None => (args, 10),
    };
    if words.is_empty() {
        return Err(usage().into());
    }
    let keys: Vec<String> = words.iter().map(|a| tr_data::security(a).key()).collect();
    let history = std::sync::Arc::new(
        crate::rayforce_history::History::configured()?.context("Rayforce front is not configured")?,
    );
    let mut feed = history.stream(&keys).await.context("the front streams none of these keys")?;
    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds);
    let mut count = 0_u64;
    while let Ok(Some(tick)) = tokio::time::timeout_at(until, feed.recv()).await {
        let price = |p: Option<f64>| p.map_or_else(|| "-".to_string(), |p| p.to_string());
        let (last, at) = tick.last.map_or((None, 0), |(p, ts)| (Some(p), ts));
        println!("{}  last {} @ {at}  bid {}  ask {}", tick.symbol, price(last), price(tick.bid), price(tick.ask));
        count += 1;
    }
    Ok(format!("{count} ticks in {seconds} s\n"))
}

/// The front quotes, keys eligible for the built-in provider, front address, and any front error.
async fn front_quotes(keys: &[String]) -> Result<(Vec<Quote>, Vec<String>, String, Option<String>)> {
    let Some(history) = crate::rayforce_history::History::configured()? else {
        return Ok((Vec::new(), keys.to_vec(), String::new(), None));
    };
    let (mut served, mut rest) = (Vec::new(), Vec::new());
    for key in keys {
        if history.quotes_from_front(key).await {
            served.push(key.clone());
        } else {
            rest.push(key.clone());
        }
    }
    let (quotes, note) = if served.is_empty() {
        (Vec::new(), None)
    } else {
        match history.quotes(&served).await {
            Ok(quoted) => (quoted.quotes, quoted.failed.map(|failed| format!("front quotes: {failed}"))),
            Err(e) => (Vec::new(), Some(format!("front quotes: {e:#}"))),
        }
    };
    for key in &served {
        if !quotes.iter().any(|q| &q.symbol == key) && history.quote_has_fallback(key).await {
            rest.push(key.clone());
        }
    }
    Ok((quotes, rest, history.address(), note))
}


/// One line per key asked, in the order asked, under the source that answered it; a key no source
/// answered says so.
fn quotes_report(keys: &[String], sections: &[(String, Vec<Quote>)]) -> String {
    let mut out = String::new();
    for key in keys {
        match sections.iter().find_map(|(source, quotes)| quotes.iter().find(|q| &q.symbol == key).map(|q| (source, q))) {
            Some((source, q)) => {
                let _ = writeln!(
                    out,
                    "{key:<18} last {:>10.4}  prev {:>10.4}  chg {:>+8.4} ({:>+6.2}%)  {}  {} closes  [{source}]",
                    q.last,
                    q.prev_close,
                    q.change(),
                    q.change_pct(),
                    clock(q.ts),
                    q.spark.len()
                );
                // What the front sends beyond the last trade, as it sends it: nothing for a part it does not have.
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
                for line in q.detail_lines(tr_data::security(key).decimals(q.last), now) {
                    let _ = writeln!(out, "  {line}");
                }
            }
            None => {
                let _ = writeln!(out, "{key:<18} no source answered");
            }
        }
    }
    out
}

/// The Treasury curve, from the Rayforce front when one is configured and from the provider
/// otherwise (which has no Treasury source: it says so).
async fn curve() -> Result<String> {
    match front_curves().await? {
        Some((curves, address)) => Ok(curve_report(&format!("rayforce front {address}"), &curves)),
        None => {
            let provider = tr_data::from_env_strict()?;
            let curves = tr_data::MarketData::yield_curves(provider.as_ref()).await?;
            Ok(curve_report(&format!("provider {} (no sample fallback)", provider.name()), &curves))
        }
    }
}

async fn front_curves() -> Result<Option<(YieldCurves, String)>> {
    match crate::rayforce_history::History::configured()? {
        Some(history) => Ok(Some((history.yield_curves().await?, history.address()))),
        None => Ok(None),
    }
}


fn curve_report(source: &str, curves: &YieldCurves) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "source     {source}");
    for (label, curve) in [("now", Some(&curves.current)), ("a month ago", curves.month_ago.as_ref()), ("a year ago", curves.year_ago.as_ref())] {
        match curve {
            Some(curve) => {
                let levels: Vec<String> = curve.points.iter().map(|p| format!("{} {:.2}", p.ticker, p.yield_pct)).collect();
                let _ = writeln!(out, "{label:<12} {}  {}", clock(curve.ts), levels.join("  "));
            }
            None => {
                let _ = writeln!(out, "{label:<12} none held");
            }
        }
    }
    out
}

fn front_address(front: &FrontView) -> &str {
    match front {
        FrontView::Up { address, .. } | FrontView::Down { address, .. } => address,
        FrontView::NotConfigured => "",
    }
}

fn history_report(source: &str, key: &str, a: &HistoryArgs, bars: &[Bar]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "source     {source}");
    let _ = writeln!(out, "key        {key}");
    let end = a.end.map_or_else(|| "none".to_string(), |e| format!("{e} ({})", clock(e)));
    let _ = writeln!(out, "request    {} limit {} end {end}", a.tf.label(), a.limit);
    match (bars.first(), bars.last()) {
        (Some(first), Some(last)) => {
            let _ = writeln!(out, "bars       {}  {} .. {}", bars.len(), clock(first.ts), clock(last.ts));
        }
        _ => {
            let _ = writeln!(out, "bars       0 (the source answered no bars)");
            return out;
        }
    }
    let _ = writeln!(
        out,
        "  {:<17} {:>12} {:>12} {:>12} {:>12} {:>14}",
        "time (UTC)", "open", "high", "low", "close", "volume"
    );
    for b in bars.iter().skip(bars.len().saturating_sub(a.rows)) {
        let _ = writeln!(
            out,
            "  {:<17} {:>12} {:>12} {:>12} {:>12} {:>14}",
            clock(b.ts),
            number(b.open),
            number(b.high),
            number(b.low),
            number(b.close),
            number(b.volume)
        );
    }
    out
}

async fn listings(args: &[String]) -> Result<String> {
    let query = args.join(" ");
    match front_view().await {
        FrontView::NotConfigured => {
            bail!("data.rayforce is not set in prefs.toml, or this build has no Rayforce client")
        }
        FrontView::Down { address, error } => bail!("{address} unreachable: {error}"),
        FrontView::Up { address, rows } => Ok(listings_report(&address, &rows, query.trim())),
    }
}

fn listings_report(address: &str, rows: &[Row], query: &str) -> String {
    let q = query.to_ascii_uppercase();
    let shown: Vec<&Row> = rows
        .iter()
        .filter(|r| q.is_empty() || r.id.to_ascii_uppercase().contains(&q) || r.alias.to_ascii_uppercase().contains(&q))
        .collect();
    let mut out = String::new();
    let _ = writeln!(out, "{address}: {} of {} listing(s)", shown.len(), rows.len());
    for r in shown {
        let day = |t: Option<i64>| t.map_or_else(|| "-".to_string(), |t| clock(t)[..10].to_string());
        let _ = writeln!(out, "  {:<18} {:<16} {} .. {}", r.id, r.alias, day(r.first_bar), day(r.last_bar));
    }
    out
}

/// `ts` as `YYYY-MM-DD HH:MM` UTC.
fn clock(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0).map_or_else(|| format!("{ts}?"), |t| t.format("%Y-%m-%d %H:%M").to_string())
}

/// A price or volume without trailing noise.
fn number(x: f64) -> String {
    let s = format!("{x:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {

    /// A listing the front has daily bars of only is the front's at daily and wider timeframes and the
    /// provider's at intraday ones, as in the app; one with intraday bars is the front's at every one.
    #[test]
    fn a_daily_only_listing_is_the_provider_s_intraday() {
        let front = FrontView::Up {
            address: "127.0.0.1:5017".into(),
            rows: vec![
                Row { daily_only: true, ..row("YH/SPX", "SPX Index") },
                row("BFU/BTCUSDT", "BTCUSDT BFU Perp"),
            ],
        };
        for tf in [Timeframe::D1, Timeframe::W1] {
            assert_eq!(route_for(&front, "SPX Index", "SPX Index", tf), Route::Alias("SPX Index".into()), "{tf:?}");
        }
        assert_eq!(route_for(&front, "SPX Index", "SPX Index", Timeframe::M5), Route::Provider);
        assert_eq!(route_for(&front, "SPX Index", "SPX Index", Timeframe::H1), Route::Provider);
        assert_eq!(
            route_for(&front, "BTCUSDT BFU Perp", "BTCUSDT BFU Perp", Timeframe::M5),
            Route::Alias("BTCUSDT BFU Perp".into()),
            "intraday bars are the front's for crypto"
        );
    }

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn help_and_version_are_answered_without_starting_the_app() {
        for flag in ["--help", "-h", "help"] {
            let text = plain_answer(&words(&[flag])).expect("an answer");
            assert!(text.contains("terminal cli <command>") && text.contains("quotes <key"), "{flag}: {text}");
            assert!(text.contains("start the app"), "the bare program is described too: {text}");
        }
        for flag in ["--version", "-V"] {
            let text = plain_answer(&words(&[flag])).expect("an answer");
            assert!(text.starts_with("terminal ") && text.trim_end().len() > "terminal ".len(), "{text}");
        }
        assert_eq!(plain_answer(&[]), None, "no argument starts the app");
        assert_eq!(plain_answer(&words(&["cli", "history"])), None, "cli has its own dispatch");
    }

    fn quote(symbol: &str, last: f64, prev: f64) -> Quote {
        Quote { source: None, symbol: symbol.into(), last, prev_close: prev, ts: 1_795_000_000, spark: vec![prev, last], detail: None }
    }

    #[test]
    fn quotes_say_their_source_in_the_order_asked() {
        let keys = vec!["US10Y Govt".to_string(), "AAPL".to_string(), "ZZZ".to_string()];
        let sections = vec![
            ("rayforce front 127.0.0.1:5017".to_string(), vec![quote("US10Y Govt", 4.94, 4.85)]),
            ("provider yahoo (no sample fallback)".to_string(), vec![quote("AAPL", 200.0, 198.0)]),
        ];
        let out = quotes_report(&keys, &sections);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3, "{out}");
        assert!(lines[0].starts_with("US10Y Govt") && lines[0].contains("+0.0900") && lines[0].ends_with("[rayforce front 127.0.0.1:5017]"), "{out}");
        assert!(lines[1].starts_with("AAPL") && lines[1].contains("[provider yahoo"), "{out}");
        assert!(lines[2].contains("no source answered"), "a key nobody answered says so: {out}");
    }

    #[test]
    fn the_curve_says_its_source_and_what_it_holds() {
        use tr_data::{CurvePoint, YieldCurve};
        let curve = |ts: i64, y2: f64| YieldCurve {
            ts,
            points: vec![
                CurvePoint { ticker: "US2Y".into(), tenor_years: 2.0, yield_pct: y2 },
                CurvePoint { ticker: "US10Y".into(), tenor_years: 10.0, yield_pct: y2 + 0.25 },
            ],
        };
        let curves = YieldCurves { current: curve(1_795_000_000, 4.69), month_ago: Some(curve(1_792_000_000, 4.67)), year_ago: None };
        let out = curve_report("rayforce front 127.0.0.1:5017", &curves);
        assert!(out.starts_with("source     rayforce front 127.0.0.1:5017\n"), "{out}");
        assert!(out.contains("now") && out.contains("US2Y 4.69  US10Y 4.94"), "{out}");
        assert!(out.contains("a month ago") && out.contains("US2Y 4.67"), "{out}");
        assert!(out.contains("a year ago   none held"), "a curve not held says so: {out}");
    }
    use super::*;
    use tr_core::AssetClass;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// A row for the display id `VENUE/SYMBOL` (a fixture: the front sends the venue and the
    /// symbol as columns of their own, and the app never takes the id apart).
    fn row(id: &str, alias: &str) -> Row {
        let (venue, symbol) = id.split_once('/').expect("a fixture id");
        Row {
            id: id.into(),
            venue: venue.into(),
            symbol: symbol.into(),
            alias: alias.into(),
            daily_only: false,
            first_bar: None,
            last_bar: None,
        }
    }

    fn up(rows: &[(&str, &str)]) -> FrontView {
        FrontView::Up {
            address: "127.0.0.1:5017".into(),
            rows: rows.iter().map(|(id, alias)| row(id, alias)).collect(),
        }
    }

    #[test]
    fn the_cli_is_only_for_its_own_word() {
        assert_eq!(try_run(&args(&[])), None);
        assert_eq!(try_run(&args(&["something"])), None, "an unknown argument still starts the app");
    }

    #[test]
    fn an_unknown_symbol_resolves_to_an_equity_the_catalog_does_not_know() {
        let out = resolve_report("DOGEEE", &FrontView::NotConfigured);
        assert!(out.contains("DOGEEE US Equity"), "{out}");
        assert!(out.contains(&format!("{:?}", AssetClass::Equity)), "{out}");
        assert!(out.contains("no entry"), "{out}");
        assert!(out.contains("not configured"), "{out}");
        assert!(out.contains("after the sources confirm the symbol"), "{out}");
    }

    #[test]
    fn a_catalog_symbol_resolves_to_its_listing() {
        let out = resolve_report("DOGEUSD", &FrontView::NotConfigured);
        assert!(out.contains("DOGEUSD Curncy"), "{out}");
        assert!(!out.contains("no entry"), "{out}");
        assert!(out.contains("opens      at once"), "{out}");
    }

    #[test]
    fn a_function_is_not_a_security() {
        let out = resolve_report("HELP", &FrontView::NotConfigured);
        assert!(out.contains("a function, not a security"), "{out}");
        assert!(resolve_report("", &FrontView::NotConfigured).contains("not a command"));
    }

    #[test]
    fn the_front_is_asked_about_the_key_the_chart_would_hold() {
        let front = up(&[("BFU/BTCUSDT", "BTCUSD Curncy")]);
        assert!(resolve_report("BTCUSD", &front).contains("serves"), "an alias is served");
        assert!(
            resolve_report("BTCUSD", &front).contains("127.0.0.1:5017 serves"),
            "{}",
            resolve_report("BTCUSD", &front)
        );
        let out = resolve_report("ETHUSD", &front);
        assert!(out.contains("does not serve"), "{out}");
    }

    #[test]
    fn a_listing_id_cannot_be_typed_and_the_report_says_so() {
        let front = up(&[("BFU/DOGEUSDT", "")]);
        let out = resolve_report("BFU/DOGEUSDT", &front);
        assert!(out.contains("lists \"BFU/DOGEUSDT\", but the command line turns it into"), "{out}");
    }

    #[test]
    fn a_history_request_goes_where_the_chart_would_send_it() {
        let front = up(&[("BFU/BTCUSDT", "BTCUSDT BFU Perp"), ("BFU/DOGEUSDT", "")]);
        // The chart's key is an alias the front gives a listing: by alias.
        assert_eq!(route_for(&front, "BTCUSDT BFU Perp", "BTCUSDT BFU Perp", Timeframe::D1), Route::Alias("BTCUSDT BFU Perp".into()));
        // A listing typed as its display id: looked up in the rows for its venue and symbol.
        assert_eq!(
            route_for(&front, "BFU/DOGEUSDT", "BFUDOGEUSDT US Equity", Timeframe::D1),
            Route::Listing { venue: "BFU".into(), symbol: "DOGEUSDT".into() }
        );
        // An id is never taken apart: a string that is no row's id or alias goes to the providers.
        assert_eq!(route_for(&front, "BFU/NOPE", "BFUNOPE US Equity", Timeframe::D1), Route::Provider);
        assert_eq!(route_for(&front, "AAPL", "AAPL US Equity", Timeframe::D1), Route::Provider);
        // Without a front there is only the providers.
        assert_eq!(route_for(&FrontView::NotConfigured, "BFU/DOGEUSDT", "x", Timeframe::D1), Route::Provider);
        let down = FrontView::Down { address: "a:1".into(), error: "refused".into() };
        assert_eq!(route_for(&down, "BTCUSDT BFU Perp", "BTCUSDT BFU Perp", Timeframe::D1), Route::Provider);
    }

    #[test]
    fn an_unreachable_front_is_reported_not_hidden() {
        let front = FrontView::Down { address: "127.0.0.1:1".into(), error: "connection refused".into() };
        let out = resolve_report("BTCUSD", &front);
        assert!(out.contains("unreachable: connection refused"), "{out}");
    }

    #[test]
    fn history_arguments_are_a_key_a_timeframe_and_options() {
        let a = parse_history_args(&args(&["BTCUSD", "1H", "--limit", "20", "--rows", "3"])).expect("parse");
        assert_eq!(a, HistoryArgs { key: "BTCUSD".into(), tf: Timeframe::H1, limit: 20, end: None, rows: 3 });
        let a = parse_history_args(&args(&["AAPL", "--end", "1700000000"])).expect("parse");
        assert_eq!((a.tf, a.end, a.limit), (Timeframe::default(), Some(1_700_000_000), 500));
        for bad in [&["AAPL", "NOPE"][..], &["AAPL", "1H", "extra"], &[], &["AAPL", "--limit"], &["AAPL", "--wat"]] {
            assert!(parse_history_args(&args(bad)).unwrap_err().is::<Usage>(), "{bad:?}");
        }
        let a = parse_history_args(&args(&["AAPL", "--limit", "99999"])).expect("parse");
        assert_eq!(a.limit, 5000, "the limit is clamped to what a front answers");
    }

    #[test]
    fn a_history_report_shows_the_source_and_the_last_rows() {
        let a = HistoryArgs { key: "X".into(), tf: Timeframe::H1, limit: 500, end: None, rows: 2 };
        let bars: Vec<Bar> =
            (0..4).map(|i| Bar::new(1_789_732_800 + i * 3600, 1.0, 2.0, 0.5, 1.5 + i as f64, 10.0)).collect();
        let out = history_report("rayforce front 127.0.0.1:5017", "BTCUSD Curncy", &a, &bars);
        assert!(out.contains("source     rayforce front 127.0.0.1:5017"), "{out}");
        assert!(out.contains("bars       4  2026-09-18 12:00 .. 2026-09-18 15:00"), "{out}");
        assert!(out.contains("\n  2026-09-18 14:00 "), "the third bar is a row: {out}");
        assert!(out.contains("\n  2026-09-18 15:00 "), "the last bar is a row: {out}");
        assert!(!out.contains("\n  2026-09-18 12:00 "), "only the last two rows are listed: {out}");
        assert!(out.contains("4.5"), "{out}");
        let none = history_report("p", "K", &a, &[]);
        assert!(none.contains("the source answered no bars"), "{none}");
    }

    #[test]
    fn listings_can_be_filtered_by_id_or_alias() {
        let rows = vec![
            Row { first_bar: Some(946_684_800), ..row("BFU/BTCUSDT", "BTCUSDT BFU Perp") },
            row("BFU/ETHUSDT", ""),
        ];
        let all = listings_report("a:1", &rows, "");
        assert!(all.contains("2 of 2"), "{all}");
        assert!(all.contains("2000-01-01 .. -"), "{all}");
        let one = listings_report("a:1", &rows, "perp");
        assert!(one.contains("1 of 2") && one.contains("BTCUSDT") && !one.contains("ETHUSDT"), "{one}");
    }

    #[test]
    fn search_shows_what_the_dropdown_would() {
        let out = search_report("DOGE", &[], false);
        assert!(out.contains("DOGEUSD Curncy"), "{out}");
        assert!(search_report("DOGEEE", &[], false).starts_with("0 suggestion(s)"));
    }

    #[test]
    fn prices_print_without_trailing_zeros() {
        assert_eq!(number(2506.8), "2506.8");
        assert_eq!(number(10.0), "10");
        assert_eq!(number(0.000123), "0.000123");
    }
}
