//! Chart history over Rayforce IPC, from the front process.
//!
//! The front (`front.rfl` in dm's `ocaml/src/rftp`) is the one address Terminal is configured
//! with: `data.rayforce` in `prefs.toml`. It lists what it serves (`front_listings`), every listing
//! qualified (its kind, assets, margin, liveness) and answers history for a listing
//! (`front_history`), named by its venue and symbol as a dict. A chart's market key is how a
//! person types a listing, `TICKER VENUE LABEL` (`BTCUSDT BFU Perp`): Terminal builds it from the
//! listing's fields, and looks it up among the front's listings to find the dict to send. Spot and
//! perpetual stay distinct because the front's listings are, not because Terminal tells them
//! apart, and nothing is read out of a symbol's text.
//!
//! The client is the pure-Rust one from `rayforce-rs-ipc`: a TCP connection and the wire format,
//! with no embedded engine, no C build, and no thread of its own to keep. One request is one
//! blocking connection on the blocking pool, bounded by [`TIMEOUT`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use rayforce_ipc::{Conn, ConnectOptions, Sym, Value, temporal};
use tr_core::{AssetClass, Bar, Timeframe};
use tr_data::{LiveFeed, CurvePoint, NewsItem, OrderBook, Quote, SearchHit, YieldCurve, YieldCurves, pick_curves};

mod stream;
pub use stream::{Tick, TickFeed};

/// How long one request may take, connect and handshake included.
const TIMEOUT: Duration = Duration::from_secs(5);

/// How often a chart's newest bars are asked for again: a listing with a live quote, and one published daily.
/// A pushed trade moves the newest bar in between.
const FOLLOW_LIVE: Duration = Duration::from_secs(5);
const FOLLOW_PUBLISHED: Duration = Duration::from_secs(60);
/// The bars asked for each time, and when more than that went by.
const FOLLOW_PAGE: usize = 3;
/// How long a pushed trade is laid over a polled bar, which may be a few seconds old.
const TICK_FRESH: Duration = Duration::from_secs(2);
/// The least time between two polls that pushed trades past the newest bar ask for.
const FOLLOW_SOONEST: Duration = Duration::from_secs(1);
const FOLLOW_CATCH_UP: usize = 5000;
pub(crate) const BINANCE_BOOK_SOURCE: &str = "Binance spot · Rayforce";

/// How long the set of served keys is trusted before the front is asked again.
const KEYS_TTL: Duration = Duration::from_secs(60);

/// The most listings one `front_listings` call answers.
const LISTINGS_LIMIT: i64 = 5000;

/// The column names a bar page carries, in the order the request's rows are read.
const PRICE_COLUMNS: [&str; 5] = ["open", "high", "low", "close", "volume"];

/// A listing exactly: the venue (which says the product too) and the venue's own symbol. It is
/// sent to the front as a dict, never as a string the front would have to take apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingRef {
    pub venue: String,
    pub symbol: String,
}

impl ListingRef {
    /// The reference as the front takes it: a `{venue symbol}` dict of two symbols.
    fn value(&self) -> Value {
        Value::Dict(
            Box::new(Value::Syms(vec![Sym::intern("venue"), Sym::intern("symbol")])),
            Box::new(Value::List(vec![Value::Sym(Sym::intern(&self.venue)), Value::Sym(Sym::intern(&self.symbol))])),
        )
    }

    fn label(&self) -> String {
        format!("{}/{}", self.venue, self.symbol)
    }
}

/// One row of `front_listings`: a listing as the front qualifies it, a display id, and its first
/// and last bar as Unix seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    /// For display and search only (`BFU/BTCUSDT`): never sent back to the front.
    pub id: String,
    pub venue: String,
    pub symbol: String,
    /// `spot`, `perp`, `future`, `option`, `index` or `unknown`: IH's, never read from the symbol.
    pub kind: String,
    pub base: String,
    pub quote: String,
    /// The settlement asset of a derivative, empty otherwise.
    pub margin: String,
    /// The venue's last report. Not liveness: an expired contract keeps its last one.
    pub status: String,
    /// IH's verdict on whether the listing is live now.
    pub live: bool,
    /// What the reference-data service says of a listing it describes, empty for the rest: its display name,
    /// the menu it is in, and the label of its market key (`Govt`, `Index`, `Curncy`, `Comdty`).
    pub name: String,
    pub group: String,
    pub key: String,
    /// Venue lifecycle timestamps in Unix seconds, when the front reports them.
    pub listed_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub delisted_at: Option<i64>,
    pub first_bar: Option<i64>,
    pub last_bar: Option<i64>,
    /// What the front says it serves of the listing: bars below a day (`intraday`) and a live quote (`quotes`).
    /// `None` when the front does not declare it (an older front): the client then falls back on what it used to
    /// assume, that a listing the reference-data service describes is daily only and that only an ETF or a stock
    /// is quoted live.
    pub intraday: Option<bool>,
    pub quotes: Option<bool>,
}

impl Listing {
    /// Whether the front has no intraday bars for the listing: one the reference-data service describes, unless the
    /// front declares `intraday`. The one place that decides it, for the app and the command line.
    pub fn daily_only(&self) -> bool {
        !self.key.is_empty() && self.intraday != Some(true)
    }

    pub fn reference(&self) -> ListingRef {
        ListingRef { venue: self.venue.clone(), symbol: self.symbol.clone() }
    }

    /// How a person types the listing, and what a chart's market key is: `TICKER KEY` when the reference-data
    /// service gives the listing its key, else `TICKER VENUE LABEL` with the label of its kind (`Curncy` for
    /// spot, `Perp`, `Fut`). A kind without a label (an option, an index, one the front does not know) has
    /// no key.
    pub fn alias(&self) -> Option<String> {
        // A listing the reference-data service describes says its own key label: the market key the catalog
        // already uses, with no venue (`US10Y Govt`, `SPX Index`, `EURUSD Curncy`).
        if !self.key.is_empty() {
            return Some(format!("{} {}", self.symbol.to_ascii_uppercase(), self.key));
        }
        let label = match self.kind.as_str() {
            "spot" => "Curncy",
            "perp" => "Perp",
            "future" => "Fut",
            _ => return None,
        };
        // The text `Security::key()` writes, so a chart's key finds its listing.
        Some(format!("{} {} {label}", self.symbol.to_ascii_uppercase(), self.venue.to_ascii_uppercase()))
    }
}

impl Listing {
    /// The dropdown's row for the listing, under `key`: what it is, in words, beside its venue.
    fn hit(&self, key: String) -> SearchHit {
        let mut name = if self.name.is_empty() {
            let kind = match self.kind.as_str() {
                "spot" => "spot",
                "perp" => "perpetual",
                "future" => "future",
                other => other,
            };
            let pair = if self.base.is_empty() { self.symbol.clone() } else { format!("{}/{}", self.base, self.quote) };
            let mut name = format!("{pair} {kind}");
            if !self.margin.is_empty() {
                name.push_str(&format!(" · {}-margined", self.margin));
            }
            name
        } else {
            self.name.clone()
        };
        if !self.live {
            name.push_str(" · not live");
        }
        // The class follows the market key the service gave, else the kind.
        let class = match (self.key.as_str(), self.kind.as_str()) {
            ("Govt", _) => AssetClass::Govt,
            ("Index", _) => AssetClass::Index,
            ("Curncy", _) if !self.name.is_empty() => AssetClass::Fx,
            ("Comdty", _) => AssetClass::Cmdty,
            ("Equity" | "US Equity", "etf") => AssetClass::Etf,
            ("Equity" | "US Equity", _) => AssetClass::Equity,
            (_, "perp") => AssetClass::Swap,
            (_, "future") => AssetClass::Future,
            _ => AssetClass::Crypto,
        };
        SearchHit { key, name, class, exchange: Some(self.venue.clone()) }
    }
}

/// What `front_describe` answers: the service, its functions, and each upstream's state.
#[derive(Debug, Clone, PartialEq)]
pub struct Describe {
    pub service: String,
    pub functions: Vec<String>,
    pub upstreams: Vec<Upstream>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Upstream {
    pub name: String,
    pub address: String,
    pub state: String,
}

/// What the front listed when last asked: the market keys it serves, each with the listing it
/// names, and every row.
#[derive(Debug, Default)]
pub struct Served {
    keys: HashMap<String, usize>,
    /// Each key's kind, as the front qualifies it: what a listing can be asked at depends on it.
    kinds: HashMap<String, String>,
    /// The keys of the listings the reference-data service describes: their loaders are daily so far, so
    /// an intraday chart of one is not the front's.
    daily: std::collections::HashSet<String>,
    /// The keys whose quote is live from the front: declared by the front, or (a front that does not declare it)
    /// an ETF or a stock.
    live: std::collections::HashSet<String>,
    rows: Vec<Listing>,
}

impl Served {
    fn from_rows(rows: Vec<Listing>) -> Self {
        let keys = rows.iter().enumerate().filter_map(|(i, row)| row.alias().map(|alias| (alias, i))).collect();
        let kinds = rows.iter().filter_map(|row| row.alias().map(|alias| (alias, row.kind.clone()))).collect();
        // Daily only: a listing the reference-data service describes, unless the front says it has intraday bars.
        let daily = rows.iter().filter(|row| row.daily_only()).filter_map(Listing::alias).collect();
        let live = rows
            .iter()
            .filter(|row| row.quotes.unwrap_or_else(|| is_live_kind(&row.kind)))
            .filter_map(Listing::alias)
            .collect();
        Self { keys, kinds, daily, live, rows }
    }

    fn listing(&self, key: &str) -> Option<&Listing> {
        self.keys.get(key).map(|&i| &self.rows[i])
    }

    /// The keys of the listings whose own symbol is `ticker`, in any case, sorted.
    fn candidates(&self, ticker: &str) -> Vec<String> {
        let mut keys: Vec<String> =
            self.rows.iter().filter(|row| row.symbol.eq_ignore_ascii_case(ticker)).filter_map(Listing::alias).collect();
        keys.sort();
        keys
    }

    /// Suggestions for what is typed: listings whose id, key, base asset or name contains `query`, live
    /// ones first, at most `limit`. Only a kind that has a key is offered.
    fn hits(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let q = query.trim().to_ascii_uppercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut rows: Vec<(&Listing, String)> = self
            .rows
            .iter()
            .filter_map(|row| row.alias().map(|alias| (row, alias)))
            .filter(|(row, alias)| {
                row.id.to_ascii_uppercase().contains(&q)
                    || alias.to_ascii_uppercase().contains(&q)
                    || row.base.to_ascii_uppercase().contains(&q)
                    || row.name.to_ascii_uppercase().contains(&q)
            })
            .collect();
        rows.sort_by(|a, b| b.0.live.cmp(&a.0.live).then_with(|| a.1.cmp(&b.1)));
        rows.into_iter().take(limit).map(|(row, key)| row.hit(key)).collect()
    }
}

/// A listing's newest closes: `(Unix seconds, close)`, oldest first. A listing the front does not
/// hold has none.
#[derive(Debug, Clone, PartialEq)]
pub struct Closes {
    pub listing: ListingRef,
    pub points: Vec<(i64, f64)>,
}

/// How many closes make a quote: the last, the one before it, and a sparkline of the last eight.
const QUOTE_CLOSES: usize = 9;
/// How many daily closes the yield curve asks for: a year and a month, with margin for holidays.
const CURVE_CLOSES: usize = 300;

/// The quote of a market key from its newest closes: the last close and the one before it (the
/// last again when there is only one), the last bar's time and the last eight closes.
pub fn quote_of(key: &str, closes: &Closes) -> Option<Quote> {
    let &(ts, last) = closes.points.last()?;
    let prev_close = closes.points.len().checked_sub(2).map_or(last, |i| closes.points[i].1);
    let spark = closes.points.iter().rev().take(8).rev().map(|&(_, close)| close).collect();
    Some(Quote { source: Some("Rayforce daily closes".into()), symbol: key.to_string(), last, prev_close, ts, spark, detail: None })
}

/// The Treasury curve now, a month ago and a year ago from each tenor's daily closes: `series` is
/// the tenors in curve order, each with its ticker and its tenor in years. A day is a curve of the
/// tenors that have a close on it.
pub fn curves_of(series: &[(String, f64, Closes)]) -> Option<YieldCurves> {
    let mut by_day: std::collections::BTreeMap<i64, Vec<CurvePoint>> = std::collections::BTreeMap::new();
    for (ticker, tenor_years, closes) in series {
        for &(ts, close) in &closes.points {
            by_day.entry(ts).or_default().push(CurvePoint {
                ticker: ticker.clone(),
                tenor_years: *tenor_years,
                yield_pct: close,
            });
        }
    }
    pick_curves(by_day.into_iter().map(|(ts, points)| YieldCurve { ts, points }).collect())
}

#[derive(Debug, Clone, PartialEq)]
pub struct FinancialPeriod {
    pub period_start: String,
    pub period_end: String,
    pub currency: String,
    pub revenue: Option<f64>,
    pub net_income: Option<f64>,
    pub gross_profit: Option<f64>,
    pub operating_income: Option<f64>,
    pub operating_cash_flow: Option<f64>,
    pub capital_expenditures: Option<f64>,
    pub diluted_eps: Option<f64>,
    pub sources: Option<Box<QuarterSources>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuarterSources {
    pub filing_url: String,
    pub revenue_ytd_url: String,
    pub net_income_ytd_url: String,
    pub gross_profit_ytd_url: String,
    pub operating_income_ytd_url: String,
    pub operating_cash_flow_ytd_url: String,
    pub capital_expenditures_ytd_url: String,
}

impl FinancialPeriod {
    pub fn free_cash_flow(&self) -> Option<f64> {
        let cash = self.operating_cash_flow? - self.capital_expenditures?;
        cash.is_finite().then_some(cash)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IssuerProfile {
    pub cik: i64,
    pub name: String,
    pub industry: String,
    pub website: String,
    pub business: String,
    pub filing_url: String,
    pub filing_date: String,
    pub refreshed_at: String,
    pub annual: Vec<FinancialPeriod>,
    pub quarterly: Vec<FinancialPeriod>,
}

impl IssuerProfile {
    pub fn filing_label(&self) -> Option<&'static str> {
        let path = self.filing_url.strip_prefix("https://www.sec.gov/Archives/edgar/data/")?;
        let (cik, _) = path.split_once('/')?;
        Some(if cik.parse::<i64>().ok()? == self.cik { "10-K" } else { "Predecessor 10-K" })
    }
}

pub struct History {
    host: String,
    port: u16,
    /// What the front served when last asked, and when.
    served: Mutex<Option<(Instant, Arc<Served>)>>,
    functions: Mutex<Option<(Instant, Vec<String>)>>,
    /// Whether a bar's prices are its adjusted ones (`data.adjusted`), where the front has an adjusted close.
    adjusted: bool,
}

impl History {
    /// The front named by `data.rayforce` in `prefs.toml`, or none when the preferences name no
    /// front (the built-in providers then serve every chart).
    pub fn configured() -> anyhow::Result<Option<Self>> {
        let path = crate::worker::config_dir().join("prefs.toml");
        let data = crate::prefs::Prefs::load(&path).data;
        match data.rayforce {
            Some(address) => Self::at(&address).map(|history| Some(Self { adjusted: data.adjusted, ..history })),
            None => Ok(None),
        }
    }

    fn at(address: &str) -> anyhow::Result<Self> {
        let (host, port) =
            address.rsplit_once(':').with_context(|| format!("data.rayforce {address:?} is not host:port"))?;
        let port: u16 = port
            .parse()
            .ok()
            .filter(|port| *port != 0)
            .with_context(|| format!("data.rayforce {address:?} has no valid port"))?;
        anyhow::ensure!(!host.trim().is_empty(), "data.rayforce {address:?} has no host");
        Ok(Self { host: host.to_string(), port, served: Mutex::new(None), functions: Mutex::new(None), adjusted: false })
    }

    /// Whether the front served `key` when last asked: the cached answer, never a request, for
    /// the interface thread to decide with. False until the front has been asked once.
    pub fn knows(&self, key: &str) -> bool {
        self.served.lock().expect("served lock").as_ref().is_some_and(|(_, served)| served.keys.contains_key(key))
    }

    /// The same listing used for history requests, with the age of the cached listing table.
    /// Quote requests refresh that table on the worker. This lookup does no I/O.
    pub fn cached_listing(&self, key: &str) -> Option<(Listing, std::time::Duration)> {
        let cached = self.served.lock().expect("served lock");
        let (at, served) = cached.as_ref()?;
        Some((served.listing(key)?.clone(), at.elapsed()))
    }

    /// The keys of the listings whose symbol is `ticker`, from what the front last said (never a
    /// request): none when it has not been asked or lists none, one when `ticker` names a single
    /// listing, several when the same symbol is listed on more than one venue or kind.
    pub fn candidates(&self, ticker: &str) -> Vec<String> {
        self.served
            .lock()
            .expect("served lock")
            .as_ref()
            .map(|(_, served)| served.candidates(ticker))
            .unwrap_or_default()
    }

    /// Whether the front serves `key`, how a person types one of its listings (`BTCUSDT BFU Perp`).
    ///
    /// The answer is the front's own list, asked again once a minute. A front that cannot be
    /// asked keeps what it last said: a key it served stays its, and its charts then report the
    /// failure rather than quietly showing another source's bars. A front never reached serves
    /// nothing, so the built-in providers answer until it is.
    pub async fn serves(&self, key: &str) -> bool {
        self.resolve(key).await.is_some()
    }

    /// Whether the front serves `key` at timeframe `tf`. The front declares per listing whether it has intraday
    /// bars (`intraday`); a front that does not says nothing, and what the reference-data service describes is then
    /// taken as daily only, so an intraday chart of it is not the front's. Never a rule on the symbol.
    pub async fn serves_at(&self, key: &str, tf: Timeframe) -> bool {
        let Some(served) = self.served().await else { return false };
        served.keys.contains_key(key) && !(tf.is_intraday() && served.daily.contains(key))
    }

    /// Whether the front is the source of the quote of `key`: a Treasury yield, which is published once a day,
    /// so the last close is the quote, and an ETF or a stock, whose quote is live, from the front's quotes
    /// service (`front_quotes`). The quote of everything else is a provider's. The kind is the listing's own,
    /// as the front qualifies it, not a rule on the symbol.
    pub async fn quotes_from_front(&self, key: &str) -> bool {
        let Some(served) = self.served().await else { return false };
        served.kinds.get(key).is_some_and(|kind| kind == "yield") || served.live.contains(key)
    }

    /// Whether a front-routed quote may fall back to a built-in provider.
    pub async fn quote_has_fallback(&self, key: &str) -> bool {
        let Some(served) = self.served().await else { return false };
        served.live.contains(key) && served.listing(key).is_some_and(|listing| !matches!(listing.venue.as_str(), "EQ" | "BIN"))
    }

    /// The newest `limit` closes of each listing at `tf`, in the order asked, in one call.
    pub async fn closes(&self, refs: Vec<ListingRef>, tf: Timeframe, limit: usize) -> anyhow::Result<Vec<Closes>> {
        if refs.is_empty() {
            return Ok(Vec::new());
        }
        let (host, port) = (self.host.clone(), self.port);
        tokio::task::spawn_blocking(move || closes(&host, port, &refs, tf, limit))
            .await
            .context("Rayforce closes task")?
    }

    /// Quotes for the market keys the front serves; a key it does not serve is left out, and so is one it holds
    /// no quote for. A yield's is its newest daily close (one call, `front_closes`); an ETF's or a stock's is
    /// live (`front_quotes`, the last trade against the previous session's close), with the daily closes only for
    /// the sparkline, which is left empty when they cannot be had. The quotes come in the order asked.
    pub async fn quotes(&self, keys: &[String]) -> anyhow::Result<Quoted> {
        let Some(served) = self.served().await else { return Ok(Quoted::default()) };
        let asked: Vec<(&String, ListingRef)> =
            keys.iter().filter_map(|key| served.listing(key).map(|listing| (key, listing.reference()))).collect();
        let (live, daily): (Vec<_>, Vec<_>) = asked
            .into_iter()
            .partition(|(key, _)| served.live.contains(*key));
        let mut quotes: Vec<Quote> = Vec::new();
        let mut failed = None;
        if !daily.is_empty() {
            let closes = self
                .closes(daily.iter().map(|(_, listing)| listing.clone()).collect(), Timeframe::D1, QUOTE_CLOSES)
                .await?;
            quotes.extend(daily.iter().zip(&closes).filter_map(|((key, _), closes)| quote_of(key, closes)));
        }
        if !live.is_empty() {
            let refs: Vec<ListingRef> = live.iter().map(|(_, listing)| listing.clone()).collect();
            let (host, port, asked_refs) = (self.host.clone(), self.port, refs.clone());
            // The live quotes need the quotes service, which a yield's quote does not: its failure is reported beside
            // the quotes that could be had, not instead of them.
            let rows = match tokio::task::spawn_blocking(move || live_quotes(&host, port, &asked_refs))
                .await
                .context("Rayforce quotes task")?
            {
                Ok(rows) => rows,
                Err(e) => {
                    failed = Some(format!("{e:#}"));
                    Vec::new()
                }
            };
            let (spot, daily): (Vec<_>, Vec<_>) = rows.iter().map(|row| row.listing.clone())
                .partition(|listing| matches!(listing.venue.as_str(), "BIN" | "BFU"));
            let (daily, spot) = tokio::join!(
                self.closes(daily, Timeframe::D1, QUOTE_CLOSES),
                self.closes(spot, Timeframe::H1, QUOTE_CLOSES),
            );
            let mut closes = daily.unwrap_or_default();
            closes.extend(spot.unwrap_or_default());
            for (key, listing) in &live {
                let Some(row) = rows.iter().find(|row| &row.listing == listing) else { continue };
                let spark = closes
                    .iter()
                    .find(|c| &c.listing == listing)
                    .map(|c| c.points.iter().rev().take(8).rev().map(|&(_, close)| close).collect())
                    .unwrap_or_default();
                quotes.push(Quote {
                    source: Some("Rayforce front".into()),
                    symbol: (*key).clone(),
                    last: row.last,
                    prev_close: row.prev_close,
                    ts: row.ts,
                    spark,
                    detail: Some(row.detail.clone()),
                });
            }
        }
        quotes.sort_by_key(|quote| keys.iter().position(|key| *key == quote.symbol).unwrap_or(usize::MAX));
        Ok(Quoted { quotes, failed })
    }

    /// The Treasury curve from the front: the tenors of the catalog's curve that it lists, their daily
    /// closes, grouped by day.
    pub async fn yield_curves(&self) -> anyhow::Result<YieldCurves> {
        let served = self.served().await.context("the Rayforce front could not be asked what it serves")?;
        let tenors: Vec<(String, f64, ListingRef)> = tr_core::catalog::treasury_curve()
            .into_iter()
            .filter_map(|l| Some((l.ticker.to_string(), l.tenor_years?, served.listing(&l.key())?.reference())))
            .collect();
        anyhow::ensure!(!tenors.is_empty(), "the Rayforce front lists no Treasury yields");
        let closes = self.closes(tenors.iter().map(|(_, _, l)| l.clone()).collect(), Timeframe::D1, CURVE_CLOSES).await?;
        let series: Vec<(String, f64, Closes)> =
            tenors.into_iter().zip(closes).map(|((ticker, years, _), closes)| (ticker, years, closes)).collect();
        curves_of(&series).context("the Rayforce front holds no Treasury closes")
    }

    /// What the front lists: the cached answer, or a fresh one once the cache is a minute old. A
    /// front that cannot be asked keeps what it last said, and none ever asked says nothing.
    async fn served(&self) -> Option<Arc<Served>> {
        let cached = self.served.lock().expect("served lock").clone();
        if let Some((at, served)) = &cached
            && at.elapsed() < KEYS_TTL
        {
            return Some(served.clone());
        }
        let (host, port) = (self.host.clone(), self.port);
        let asked = tokio::task::spawn_blocking(move || listing_rows(&host, port)).await;
        match asked.map_err(anyhow::Error::from).and_then(|result| result) {
            Ok(rows) => {
                let served = Arc::new(Served::from_rows(rows));
                *self.served.lock().expect("served lock") = Some((Instant::now(), served.clone()));
                Some(served)
            }
            Err(error) => {
                tracing::warn!("Rayforce front {}:{} did not list its listings: {error:#}", self.host, self.port);
                cached.map(|(_, served)| served)
            }
        }
    }

    /// The listing a market key names, from the front's list.
    async fn resolve(&self, key: &str) -> Option<ListingRef> {
        self.served().await?.listing(key).map(Listing::reference)
    }

    /// Suggestions from the front's listings for what is typed, for the dropdown.
    pub async fn hits(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        self.served().await.map(|served| served.hits(query, limit)).unwrap_or_default()
    }

    /// A page of bars for a chart's market key, the name of a listing the front lists.
    pub async fn fetch(&self, key: &str, tf: Timeframe, end: Option<i64>, limit: usize) -> anyhow::Result<Vec<Bar>> {
        let listing = self.resolve(key).await.with_context(|| format!("the Rayforce front does not serve {key}"))?;
        self.fetch_listing(&listing, tf, end, limit).await
    }

    /// The newer bars of a chart's key as they come. The newest bars are asked for again, often for a listing with a
    /// live quote and seldom for one published daily; where the front advertises a stream, its trades move the newest
    /// bar in between. `since` is the open of the chart's latest bar. The feed lasts until its receiver is dropped; a
    /// front that cannot be asked is asked again.
    pub async fn follow(self: &Arc<Self>, key: &str, tf: Timeframe, since: i64) -> Option<LiveFeed> {
        let live = self.served().await?.live.contains(key);
        let every = if live { FOLLOW_LIVE } else { FOLLOW_PUBLISHED };
        let ticks = self.stream(&[key.to_owned()]).await;
        Some(self.follow_every(key.to_owned(), tf, since, every, ticks))
    }

    fn follow_every(
        self: &Arc<Self>,
        key: String,
        tf: Timeframe,
        mut since: i64,
        every: Duration,
        mut ticks: Option<TickFeed>,
    ) -> LiveFeed {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let history = self.clone();
        tr_data::rt::spawn(async move {
            // Pushed trades need a bar to move: with a stream the first poll is at once.
            let mut due = Instant::now() + if ticks.is_some() { Duration::ZERO } else { every };
            let mut polled = None::<Instant>;
            let mut newest = None::<Bar>;
            let mut traded = None::<(f64, i64, Instant)>;
            loop {
                tokio::select! {
                    () = tx.closed() => return,
                    () = tr_data::rt::sleep(due.saturating_duration_since(Instant::now())) => {
                        polled = Some(Instant::now());
                        due = Instant::now() + every;
                        match history.newer(&key, tf, since).await {
                            Ok(bars) => {
                                for mut bar in bars {
                                    since = since.max(bar.ts);
                                    if let Some((price, ts, at)) = traded
                                        && at.elapsed() < TICK_FRESH
                                    {
                                        trade_into(&mut bar, tf, price, ts);
                                    }
                                    if newest.is_none_or(|n| bar.ts >= n.ts) {
                                        newest = Some(bar);
                                    }
                                    if tx.send(bar).await.is_err() {
                                        return;
                                    }
                                }
                            }
                            Err(error) => tracing::debug!("following {key}: {error:#}"),
                        }
                    }
                    tick = next_tick(&mut ticks) => {
                        let Some(tick) = tick else {
                            ticks = None;
                            continue;
                        };
                        let Some((price, ts)) = tick.last else { continue };
                        if traded.is_some_and(|(_, seen, _)| ts < seen) {
                            continue;
                        }
                        traded = Some((price, ts, Instant::now()));
                        let Some(bar) = newest.as_mut() else { continue };
                        if past(bar, tf, ts) {
                            // A new bar is the front's to say: its open and volume are not in a conflated tick.
                            let soonest = polled.map_or_else(Instant::now, |at| at + FOLLOW_SOONEST);
                            due = due.min(soonest.max(Instant::now()));
                        } else if trade_into(bar, tf, price, ts) && tx.send(*bar).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
        rx
    }

    /// The bars of `key` from the one opening at `since` on. A short page that does not reach back to it means more
    /// went by than it holds (a laptop that slept, a front that was away): then a long one is asked for.
    async fn newer(&self, key: &str, tf: Timeframe, since: i64) -> anyhow::Result<Vec<Bar>> {
        let mut bars = self.fetch(key, tf, None, FOLLOW_PAGE).await?;
        if bars.first().is_some_and(|first| first.ts > since) {
            bars = self.fetch(key, tf, None, FOLLOW_CATCH_UP).await?;
        }
        bars.retain(|bar| bar.ts >= since);
        Ok(bars)
    }

    /// A page of bars for a listing exactly.
    pub async fn fetch_listing(
        &self,
        listing: &ListingRef,
        tf: Timeframe,
        end: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<Vec<Bar>> {
        let (host, port, listing, adjusted) = (self.host.clone(), self.port, listing.clone(), self.adjusted);
        // The client is blocking, so it runs on the blocking pool rather than on an async worker.
        tokio::task::spawn_blocking(move || request(&host, port, &listing, tf, end, limit, adjusted))
            .await
            .context("Rayforce history task")?
    }
}

impl History {
    /// The front's address, `host:port`.
    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    pub async fn issuer_profile(&self, key: &str) -> anyhow::Result<Option<IssuerProfile>> {
        let Some(listing) = self.resolve(key).await else { return Ok(None) };
        let (host, port) = (self.host.clone(), self.port);
        tokio::task::spawn_blocking(move || issuer_profile(&host, port, &listing))
            .await
            .context("Rayforce issuer profile task")?
    }

    /// What the front lists now, with coverage: one row per listing.
    pub async fn listing_rows(&self) -> anyhow::Result<Vec<Listing>> {
        let (host, port) = (self.host.clone(), self.port);
        tokio::task::spawn_blocking(move || listing_rows(&host, port)).await.context("Rayforce listings task")?
    }

    /// What the front says it is, and whether each of its upstreams answers.
    pub async fn describe(&self) -> anyhow::Result<Describe> {
        let (host, port) = (self.host.clone(), self.port);
        tokio::task::spawn_blocking(move || describe(&host, port)).await.context("Rayforce describe task")?
    }

    async fn supports(&self, name: &str) -> anyhow::Result<bool> {
        if let Some((at, functions)) = self.functions.lock().expect("front functions lock").as_ref()
            && at.elapsed() < KEYS_TTL
        {
            return Ok(functions.iter().any(|function| function == name));
        }
        let functions = self.describe().await?.functions;
        let supported = functions.iter().any(|function| function == name);
        *self.functions.lock().expect("front functions lock") = Some((Instant::now(), functions));
        Ok(supported)
    }

    pub async fn order_book(&self, key: &str, depth: usize) -> anyhow::Result<Option<OrderBook>> {
        let security = tr_data::security(key);
        if security.venue.as_deref() != Some("BIN") || !matches!(security.ticker.as_str(), "BTCUSDT" | "ETHUSDT")
            || security.class != AssetClass::Crypto || !self.supports("front_book").await?
        {
            return Ok(None);
        }
        let (host, port, key) = (self.host.clone(), self.port, key.to_owned());
        let listing = ListingRef { venue: "BIN".into(), symbol: security.ticker };
        let depth = depth.clamp(1, 50);
        tokio::task::spawn_blocking(move || {
            let request = Value::List(vec![
                Value::Sym(Sym::intern("front_book")),
                listing.value(),
                Value::I64(depth as i64),
            ]);
            let response = answered(connect(&host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce book")?)?;
            Ok(Some(decode_book(&response, key)?))
        }).await.context("Rayforce book task")?
    }

    pub async fn news(&self, symbol: Option<&str>) -> anyhow::Result<Option<Vec<NewsItem>>> {
        if !self.supports("front_news").await? {
            return Ok(None);
        }
        let security = symbol.map(tr_data::security);
        let served = match symbol {
            Some(_) => self.served().await,
            None => None,
        };
        let listed = symbol.zip(served.as_deref()).and_then(|(key, served)| crypto_listing(served.listing(key)));
        // A crypto key the front does not list is about the base of its pair.
        let pair = security.as_ref().filter(|security| security.class == AssetClass::Crypto)
            .and_then(|security| security.pair().map(|(base, _)| base));
        let request = match (listed, pair) {
            // What a listing of a crypto venue tracks (a coin, a stock, a commodity) is the front's to know.
            (Some(listing), _) => Value::List(vec![
                Value::Sym(Sym::intern("front_listing_news")),
                listing.reference().value(),
                Value::Str(coin_name(&listing.base)),
                Value::I64(25),
            ]),
            (None, Some(base)) => Value::List(vec![
                Value::Sym(Sym::intern("front_crypto_news")),
                Value::Str(base.to_owned()),
                Value::Str(coin_name(base)),
                Value::I64(25),
            ]),
            (None, None) => Value::List(vec![
                Value::Sym(Sym::intern("front_news")),
                security.map_or(Value::Null, |security| Value::Str(security.ticker)),
                Value::I64(25),
            ]),
        };
        let (host, port) = (self.host.clone(), self.port);
        tokio::task::spawn_blocking(move || {
            let response = answered(connect(&host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce news")?)?;
            Ok(Some(decode_news(&response)?))
        }).await.context("Rayforce news task")?
    }

    pub fn knows_news(&self) -> bool {
        self.functions.lock().expect("front functions lock").as_ref()
            .is_some_and(|(_, functions)| functions.iter().any(|function| function == "front_news"))
    }
}

/// The listing, among those the front's instrument handler qualifies, whose headlines are its base asset's: a
/// crypto venue's spot pair, perpetual or future (`BTCUSDT BFU Perp` is about BTC, and no headline names BTCUSDT).
fn crypto_listing(listing: Option<&Listing>) -> Option<&Listing> {
    listing.filter(|listing| {
        listing.key.is_empty() && matches!(listing.kind.as_str(), "spot" | "perp" | "future") && !listing.base.is_empty()
    })
}

/// Coin names headlines are searched by, until the front knows them.
const COIN_NAMES: [(&str, &str); 11] = [
    ("BTC", "Bitcoin"),
    ("ETH", "Ethereum"),
    ("SOL", "Solana"),
    ("XRP", "XRP"),
    ("BNB", "BNB"),
    ("DOGE", "Dogecoin"),
    ("ADA", "Cardano"),
    ("AVAX", "Avalanche"),
    ("LINK", "Chainlink"),
    ("LTC", "Litecoin"),
    ("DOT", "Polkadot"),
];

/// The name of a coin (`Bitcoin` for `BTC`), else empty.
fn coin_name(base: &str) -> String {
    COIN_NAMES.iter().find(|(coin, _)| *coin == base).map_or_else(String::new, |(_, name)| (*name).to_owned())
}

fn decode_book(table: &Value, symbol: String) -> anyhow::Result<OrderBook> {
    anyhow::ensure!(!matches!(table, Value::Null), "Binance spot book is synchronizing");
    let sides = texts(column(table, "side")?, "side")?;
    let prices = floats(table, "price")?;
    let sizes = floats(table, "size")?;
    anyhow::ensure!(sides.len() == prices.len() && sides.len() == sizes.len(), "Rayforce book columns differ in length");
    let mut book = OrderBook { symbol, bids: Vec::new(), asks: Vec::new(), source: BINANCE_BOOK_SOURCE.into(), simulated: false };
    for ((side, &price), &size) in sides.iter().zip(prices).zip(sizes) {
        anyhow::ensure!(price.is_finite() && price > 0.0 && size.is_finite() && size > 0.0, "Invalid Rayforce book level");
        match side.as_str() {
            "B" => book.bids.push((price, size)),
            "A" => book.asks.push((price, size)),
            _ => anyhow::bail!("Invalid Rayforce book side {side}"),
        }
    }
    book.bids.sort_by(|a, b| b.0.total_cmp(&a.0));
    book.asks.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(book)
}

fn decode_news(table: &Value) -> anyhow::Result<Vec<NewsItem>> {
    let titles = texts(column(table, "title")?, "title")?;
    let publishers = texts(column(table, "publisher")?, "publisher")?;
    let links = texts(column(table, "link")?, "link")?;
    let symbols = texts(column(table, "symbols")?, "symbols")?;
    let coins = texts(column(table, "coins")?, "coins")?;
    let Value::I64s(published) = column(table, "published")? else {
        anyhow::bail!("Rayforce news publication times must be integers");
    };
    anyhow::ensure!(
        [publishers.len(), links.len(), symbols.len(), coins.len(), published.len()].iter().all(|&len| len == titles.len()),
        "Rayforce news columns differ in length"
    );
    Ok(titles.into_iter().zip(publishers).zip(links).zip(published).zip(symbols).zip(coins)
        .map(|(((((title, publisher), link), &ts), symbols), coins)| NewsItem {
            title,
            publisher,
            link,
            ts,
            tickers: symbols.split(',').chain(coins.split(',')).filter(|ticker| !ticker.is_empty())
                .map(str::to_owned).collect(),
        }).collect())
}

/// The resolution argument: a timespan, or the calendar buckets `'week` and `'month`, which the
/// service rolls up from days.
fn resolution(tf: Timeframe) -> Value {
    match tf {
        Timeframe::W1 => quoted("week"),
        Timeframe::MN1 => quoted("month"),
        fixed => Value::Timespan(fixed.seconds() * 1_000_000_000),
    }
}

/// A symbol argument. The server evaluates the request, so a bare symbol would be a name.
fn quoted(name: &str) -> Value {
    Value::List(vec![Value::Sym(Sym::intern("quote")), Value::Sym(Sym::intern(name))])
}

/// A reply that is an error value (the front raised one: an upstream is away, a request was refused) is an error
/// that carries the front's own message, not a table to be read.
fn answered(response: Value) -> anyhow::Result<Value> {
    match response {
        Value::Error { code, message } => anyhow::bail!("the front answered {code}: {message}"),
        other => Ok(other),
    }
}

fn connect(host: &str, port: u16) -> anyhow::Result<Conn> {
    Conn::connect_with(host, port, &ConnectOptions { timeout: TIMEOUT, ..ConnectOptions::default() })
        .context("Rayforce connect")
}

/// One `front_history` request: build it, connect, send, decode. `end` is the exclusive upper
/// bound of the window, so paging older history passes the oldest bar already held.
///
/// The cutoff is converted first: a timestamp the wire cannot carry is a programming error, and
/// saying so beats dialling a server to find out.
fn request(
    host: &str,
    port: u16,
    listing: &ListingRef,
    tf: Timeframe,
    end: Option<i64>,
    limit: usize,
    adjusted: bool,
) -> anyhow::Result<Vec<Bar>> {
    let end = match end {
        Some(ts) => {
            let unix_nanos = ts
                .checked_mul(1_000_000_000)
                .ok_or_else(|| anyhow::anyhow!("chart timestamp is outside the Rayforce range"))?;
            let nanos = temporal::from_unix_nanos(unix_nanos)
                .map_err(|error| anyhow::anyhow!("chart timestamp is outside the Rayforce range: {error}"))?;
            Value::Timestamp(nanos)
        }
        None => Value::Null,
    };
    let request = Value::List(vec![
        Value::Sym(Sym::intern("front_history")),
        listing.value(),
        resolution(tf),
        end,
        Value::I64(i64::try_from(limit.clamp(1, 5000)).expect("clamped to 5000")),
    ]);
    let response = answered(
        connect(host, port)?
            .send_sync_timeout(&request, TIMEOUT)
            .with_context(|| format!("Rayforce history for {}", listing.label()))?,
    )?;
    decode(&response, adjusted)
}

/// Read the full catalogue, using the cursor API when the legacy first page fills up.
fn listing_rows(host: &str, port: u16) -> anyhow::Result<Vec<Listing>> {
    let request = Value::List(vec![Value::Sym(Sym::intern("front_listings")), Value::Null, Value::I64(LISTINGS_LIMIT)]);
    let response = answered(connect(host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce listings")?)?;
    let mut listings = decode_listings(&response)?;
    let page_limit = LISTINGS_LIMIT as usize;
    if listings.len() < page_limit {
        return Ok(listings);
    }
    let describe_request = Value::List(vec![Value::Sym(Sym::intern("front_describe"))]);
    let response = answered(connect(host, port)?.send_sync_timeout(&describe_request, TIMEOUT).context("Rayforce listing capabilities")?)?;
    let functions = texts(dict_get(&response, "functions")?, "functions")?;
    if !functions.iter().any(|name| name == "front_listings_page") {
        return Ok(listings);
    }
    loop {
        let cursor = &listings.last().expect("full first page").id;
        let request = Value::List(vec![
            Value::Sym(Sym::intern("front_listings_page")),
            Value::Null,
            Value::I64(LISTINGS_LIMIT),
            Value::Str(cursor.clone()),
        ]);
        let response = answered(connect(host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce listing page")?)?;
        let page = decode_listings(&response)?;
        anyhow::ensure!(
            page.first().is_none_or(|first| first.id > *cursor)
                && page.windows(2).all(|pair| pair[0].id < pair[1].id),
            "Rayforce listing page did not advance"
        );
        let complete = page.len() < page_limit;
        listings.extend(page);
        if complete {
            return Ok(listings);
        }
    }
}

fn decode_listings(table: &Value) -> anyhow::Result<Vec<Listing>> {
    let ids = texts(column(table, "id")?, "id")?;
    let rows = ids.len();
    let text = |name: &str| -> anyhow::Result<Vec<String>> {
        let cells = texts(column(table, name)?, name)?;
        anyhow::ensure!(cells.len() == rows, "Rayforce listings: columns differ in length");
        Ok(cells)
    };
    let (venues, symbols, kinds) = (text("venue")?, text("symbol")?, text("kind")?);
    let (bases, quotes, margins, statuses) = (text("base")?, text("quote")?, text("margin")?, text("status")?);
    let optional = |name: &str| -> anyhow::Result<Vec<String>> {
        match table.column(name)? {
            Some(cells) => {
                let cells = texts(cells, name)?;
                anyhow::ensure!(cells.len() == rows, "Rayforce listings: columns differ in length");
                Ok(cells)
            }
            None => Ok(vec![String::new(); rows]),
        }
    };
    let (names, groups, keys) = (optional("name")?, optional("group")?, optional("key")?);
    let live = match column(table, "live")? {
        Value::Bools(cells) if cells.len() == rows => cells.clone(),
        other => anyhow::bail!("Rayforce live column is a {} of the wrong shape, not booleans", other.kind()),
    };
    // Older fronts may omit lifecycle dates and coverage.
    let listed = optional_seconds(table, "listing", rows)?;
    let expiry = optional_seconds(table, "expiry", rows)?;
    let delisted = optional_seconds(table, "delisting", rows)?;
    let first = optional_seconds(table, "first_bar", rows)?;
    let last = optional_seconds(table, "last_bar", rows)?;
    // What the front declares it serves: optional, a front that does not say leaves the client's old assumptions.
    let flag = |name: &str| -> anyhow::Result<Vec<Option<bool>>> {
        match table.column(name)? {
            Some(Value::Bools(cells)) if cells.len() == rows => Ok(cells.iter().map(|b| Some(*b)).collect()),
            Some(other) => anyhow::bail!("Rayforce {name} column is a {} of the wrong shape, not booleans", other.kind()),
            None => Ok(vec![None; rows]),
        }
    };
    let (intraday, quotes_flag) = (flag("intraday")?, flag("quotes")?);
    Ok((0..rows)
        .map(|i| Listing {
            id: ids[i].clone(),
            venue: venues[i].clone(),
            symbol: symbols[i].clone(),
            kind: kinds[i].clone(),
            base: bases[i].clone(),
            quote: quotes[i].clone(),
            margin: margins[i].clone(),
            status: statuses[i].clone(),
            live: live[i],
            name: names[i].clone(),
            group: groups[i].clone(),
            key: keys[i].clone(),
            listed_at: listed[i],
            expires_at: expiry[i],
            delisted_at: delisted[i],
            first_bar: first[i],
            last_bar: last[i],
            intraday: intraday[i],
            quotes: quotes_flag[i],
        })
        .collect())
}

/// One `front_closes` request: the newest `limit` closes of each listing.
fn closes(host: &str, port: u16, refs: &[ListingRef], tf: Timeframe, limit: usize) -> anyhow::Result<Vec<Closes>> {
    let request = Value::List(vec![
        Value::Sym(Sym::intern("front_closes")),
        Value::List(refs.iter().map(ListingRef::value).collect()),
        resolution(tf),
        Value::I64(i64::try_from(limit.clamp(1, 5000)).expect("clamped to 5000")),
    ]);
    let response = answered(connect(host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce closes")?)?;
    decode_closes(&response, refs)
}

/// The rows of a `front_closes` table, grouped by listing in the order asked: a listing with no
/// row has no points, and a row of a listing that was not asked for is an error.
fn decode_closes(table: &Value, refs: &[ListingRef]) -> anyhow::Result<Vec<Closes>> {
    let venues = texts(column(table, "venue")?, "venue")?;
    let symbols = texts(column(table, "symbol")?, "symbol")?;
    let ts = timestamps(table, "ts")?;
    let close = floats(table, "close")?;
    anyhow::ensure!(
        venues.len() == symbols.len() && venues.len() == ts.len() && venues.len() == close.len(),
        "Rayforce closes: columns differ in length"
    );
    let mut out: Vec<Closes> = refs.iter().map(|listing| Closes { listing: listing.clone(), points: Vec::new() }).collect();
    for row in 0..ts.len() {
        anyhow::ensure!(ts[row] != i64::MIN && close[row].is_finite(), "invalid Rayforce close");
        let at = out
            .iter()
            .position(|c| c.listing.venue == venues[row] && c.listing.symbol == symbols[row])
            .with_context(|| format!("Rayforce closes for {}/{}, which was not asked for", venues[row], symbols[row]))?;
        let seconds = temporal::to_unix_seconds(ts[row])
            .map_err(|error| anyhow::anyhow!("invalid Rayforce close timestamp: {error}"))?;
        out[at].points.push((seconds, close[row]));
    }
    for c in &mut out {
        c.points.sort_unstable_by_key(|point| point.0);
    }
    Ok(out)
}

/// What `History::quotes` could get: the quotes, and the front's message when the live part (the stocks') failed.
/// A yield's quote does not need the quotes service, so its failure does not take the yields' quotes with it.
#[derive(Debug, Default)]
pub struct Quoted {
    pub quotes: Vec<Quote>,
    pub failed: Option<String>,
}

/// The next pushed tick; never, without a stream.
async fn next_tick(feed: &mut Option<TickFeed>) -> Option<Tick> {
    match feed {
        Some(feed) => feed.recv().await,
        None => std::future::pending().await,
    }
}

/// Whether a trade at `ts` belongs after `bar`. Weeks and months are left to the polls.
fn past(bar: &Bar, tf: Timeframe, ts: i64) -> bool {
    tf <= Timeframe::D1 && ts >= bar.ts + tf.seconds()
}

/// Move `bar` by a trade of its interval; whether it changed. A trade of another interval, and any
/// trade for a week or a month, leaves it. The volume stays the poll's.
fn trade_into(bar: &mut Bar, tf: Timeframe, price: f64, ts: i64) -> bool {
    if tf > Timeframe::D1 || ts < bar.ts || past(bar, tf, ts) {
        return false;
    }
    let before = (bar.high, bar.low, bar.close);
    bar.close = price;
    bar.high = bar.high.max(price);
    bar.low = bar.low.min(price);
    before != (bar.high, bar.low, bar.close)
}

/// The kinds whose quote is live from the front: an ETF or a stock, as the reference-data service names them.
fn is_live_kind(kind: &str) -> bool {
    matches!(kind, "equity" | "etf")
}

/// One listing's live quote: the last trade, the previous session's close, and when the last trade was.
#[derive(Debug, Clone, PartialEq)]
struct LiveRow {
    listing: ListingRef,
    last: f64,
    prev_close: f64,
    /// Unix seconds, the trade's time at the venue.
    ts: i64,
    /// What the front says beyond it: bid and ask, the session, the volume, the source.
    detail: tr_data::QuoteDetail,
}

/// One `front_quotes` request: the live quote of each listing the front holds one for.
fn live_quotes(host: &str, port: u16, refs: &[ListingRef]) -> anyhow::Result<Vec<LiveRow>> {
    let request = Value::List(vec![
        Value::Sym(Sym::intern("front_quotes")),
        Value::List(refs.iter().map(ListingRef::value).collect()),
    ]);
    let response = answered(connect(host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce quotes")?)?;
    decode_live(&response, refs)
}

/// The rows of a `front_quotes` table. A listing with no row has no quote; a row with no last trade (null) or no
/// trade time is left out, as nothing can be said of it; a null previous close is the last itself (no change),
/// as for a quote of one close. A row of a listing that was not asked for is an error.
fn decode_live(table: &Value, refs: &[ListingRef]) -> anyhow::Result<Vec<LiveRow>> {
    let venues = texts(column(table, "venue")?, "venue")?;
    let symbols = texts(column(table, "symbol")?, "symbol")?;
    let last = floats(table, "last")?;
    let prev = floats(table, "prev_close")?;
    let ts = timestamps(table, "last_ts")?;
    anyhow::ensure!(
        venues.len() == symbols.len() && venues.len() == last.len() && venues.len() == prev.len() && venues.len() == ts.len(),
        "Rayforce quotes: columns differ in length"
    );
    // The rest is optional: a front that does not send a column leaves that part out.
    let rows = venues.len();
    let (bid, ask) = (optional_floats(table, "bid", rows)?, optional_floats(table, "ask", rows)?);
    let (open, high, low) =
        (optional_floats(table, "open", rows)?, optional_floats(table, "high", rows)?, optional_floats(table, "low", rows)?);
    let (bid_size, ask_size) = (optional_ints(table, "bid_size", rows)?, optional_ints(table, "ask_size", rows)?);
    let (volume, delay_s) = (optional_ints(table, "volume", rows)?, optional_ints(table, "delay_s", rows)?);
    let observed = optional_seconds(table, "observed", rows)?;
    let quoted = optional_seconds(table, "quote_ts", rows)?;
    let feed = match table.column("feed")? {
        Some(cells) => texts(cells, "feed")?,
        None => vec![String::new(); rows],
    };
    anyhow::ensure!(feed.len() == rows, "Rayforce quotes: columns differ in length");
    let mut out = Vec::new();
    for row in 0..venues.len() {
        let listing = refs
            .iter()
            .find(|l| l.venue == venues[row] && l.symbol == symbols[row])
            .with_context(|| format!("Rayforce quote for {}/{}, which was not asked for", venues[row], symbols[row]))?;
        if !last[row].is_finite() || ts[row] == i64::MIN {
            continue;
        }
        let seconds =
            temporal::to_unix_seconds(ts[row]).map_err(|error| anyhow::anyhow!("invalid Rayforce quote timestamp: {error}"))?;
        let prev_close = if prev[row].is_finite() { prev[row] } else { last[row] };
        let detail = tr_data::QuoteDetail {
            bid: bid[row],
            bid_size: bid_size[row],
            ask: ask[row],
            ask_size: ask_size[row],
            quoted: quoted[row],
            open: open[row],
            high: high[row],
            low: low[row],
            volume: volume[row],
            observed: observed[row],
            feed: feed[row].clone(),
            delay_s: delay_s[row],
        };
        out.push(LiveRow { listing: listing.clone(), last: last[row], prev_close, ts: seconds, detail });
    }
    Ok(out)
}

fn issuer_profile(host: &str, port: u16, listing: &ListingRef) -> anyhow::Result<Option<IssuerProfile>> {
    let request = Value::List(vec![Value::Sym(Sym::intern("front_issuer")), listing.value()]);
    let response = answered(
        connect(host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce issuer profile")?,
    )?;
    decode_issuer_profile(&response)
}

fn decode_issuer_profile(response: &Value) -> anyhow::Result<Option<IssuerProfile>> {
    if matches!(response, Value::Null) {
        return Ok(None);
    }
    let field = |key| match dict_get(response, key)? {
        Value::Str(text) => Ok(text.clone()),
        Value::Null => Ok(String::new()),
        // A null cell read from a CSV string column retains its atom type on the wire.
        Value::AtomFlags(flags, value) if flags & 1 != 0 && matches!(value.as_ref(), Value::Str(_)) => {
            Ok(String::new())
        }
        other => anyhow::bail!("issuer {key} is {}, expected text", other.kind()),
    };
    let Value::I64(cik) = dict_get(response, "cik")? else {
        anyhow::bail!("issuer CIK is not an integer");
    };
    anyhow::ensure!(*cik > 0, "invalid issuer CIK");
    Ok(Some(IssuerProfile {
        cik: *cik,
        name: field("name")?,
        industry: field("industry")?,
        website: field("website")?,
        business: field("business")?,
        filing_url: field("filing_url")?,
        filing_date: field("filing_date")?,
        refreshed_at: field("refreshed_at")?,
        annual: decode_financial_periods(dict_get(response, "annual").ok()).context("annual financials")?,
        quarterly: decode_financial_periods(dict_get(response, "quarterly").ok()).context("quarterly financials")?,
    }))
}

fn decode_financial_periods(value: Option<&Value>) -> anyhow::Result<Vec<FinancialPeriod>> {
    let Some(table) = value.filter(|value| !matches!(value, Value::Null)) else {
        return Ok(Vec::new());
    };
    let ends = texts(column(table, "period_end")?, "period_end")?;
    let rows = ends.len();
    let starts = texts(column(table, "period_start")?, "period_start")?;
    let currencies = texts(column(table, "currency")?, "currency")?;
    anyhow::ensure!(starts.len() == rows && currencies.len() == rows, "financial period columns differ in length");
    let revenue = optional_floats(table, "revenue", rows)?;
    let net_income = optional_floats(table, "net_income", rows)?;
    let diluted_eps = optional_floats(table, "diluted_eps", rows)?;
    let gross_profit = optional_floats(table, "gross_profit", rows)?;
    let operating_income = optional_floats(table, "operating_income", rows)?;
    let operating_cash_flow = optional_floats(table, "operating_cash_flow", rows)?;
    let capital_expenditures = optional_floats(table, "capital_expenditures", rows)?;
    let urls = |name| -> anyhow::Result<Vec<String>> {
        let Some(values) = table.column(name)? else { return Ok(vec![String::new(); rows]) };
        let mut values = texts(values, name)?;
        anyhow::ensure!(values.len() == rows, "{name} column differs in length");
        for value in &mut values {
            if !value.starts_with("https://www.sec.gov/Archives/edgar/data/") {
                value.clear();
            }
        }
        Ok(values)
    };
    let filing_urls = urls("filing_url")?;
    let revenue_urls = urls("revenue_ytd_url")?;
    let net_income_urls = urls("net_income_ytd_url")?;
    let gross_profit_urls = urls("gross_profit_ytd_url")?;
    let operating_income_urls = urls("operating_income_ytd_url")?;
    let operating_cash_flow_urls = urls("operating_cash_flow_ytd_url")?;
    let capital_expenditures_urls = urls("capital_expenditures_ytd_url")?;
    let mut periods: Vec<_> = (0..rows).map(|i| FinancialPeriod {
        period_start: starts[i].clone(),
        period_end: ends[i].clone(),
        currency: currencies[i].clone(),
        revenue: revenue[i],
        net_income: net_income[i],
        gross_profit: gross_profit[i],
        operating_income: operating_income[i],
        operating_cash_flow: operating_cash_flow[i],
        capital_expenditures: capital_expenditures[i],
        diluted_eps: diluted_eps[i],
        sources: (!filing_urls[i].is_empty()).then(|| Box::new(QuarterSources {
            filing_url: filing_urls[i].clone(),
            revenue_ytd_url: revenue_urls[i].clone(),
            net_income_ytd_url: net_income_urls[i].clone(),
            gross_profit_ytd_url: gross_profit_urls[i].clone(),
            operating_income_ytd_url: operating_income_urls[i].clone(),
            operating_cash_flow_ytd_url: operating_cash_flow_urls[i].clone(),
            capital_expenditures_ytd_url: capital_expenditures_urls[i].clone(),
        })),
    }).collect();
    periods.sort_unstable_by(|a, b| b.period_end.cmp(&a.period_end));
    Ok(periods)
}

/// `front_describe`.
fn describe(host: &str, port: u16) -> anyhow::Result<Describe> {
    let request = Value::List(vec![Value::Sym(Sym::intern("front_describe"))]);
    let response = answered(connect(host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce describe")?)?;
    decode_describe(&response)
}

fn decode_describe(response: &Value) -> anyhow::Result<Describe> {
    let service = match dict_get(response, "service")? {
        Value::Str(text) => text.clone(),
        other => anyhow::bail!("Rayforce service is a {}, not a string", other.kind()),
    };
    let functions = texts(dict_get(response, "functions")?, "functions")?;
    let table = dict_get(response, "upstreams")?;
    let names = texts(column(table, "name")?, "name")?;
    let addresses = texts(column(table, "address")?, "address")?;
    let states = texts(column(table, "state")?, "state")?;
    anyhow::ensure!(
        names.len() == addresses.len() && names.len() == states.len(),
        "Rayforce upstreams: columns differ in length"
    );
    let upstreams = names
        .into_iter()
        .zip(addresses)
        .zip(states)
        .map(|((name, address), state)| Upstream { name, address, state })
        .collect();
    Ok(Describe { service, functions, upstreams })
}

/// The cells of a string or symbol vector.
fn texts(value: &Value, what: &str) -> anyhow::Result<Vec<String>> {
    match value {
        Value::Strs(cells) => Ok(cells.clone()),
        Value::Syms(cells) => Ok(cells.iter().map(|sym| sym.name().to_string()).collect()),
        other => anyhow::bail!("Rayforce {what} is a {}, not strings", other.kind()),
    }
}

/// A float column, a null (NaN) cell as none; all none when the column is absent.
fn optional_floats(table: &Value, name: &str, rows: usize) -> anyhow::Result<Vec<Option<f64>>> {
    match table.column(name)? {
        None => Ok(vec![None; rows]),
        Some(Value::F64s(cells)) if cells.len() == rows => Ok(cells.iter().map(|v| v.is_finite().then_some(*v)).collect()),
        Some(other) => anyhow::bail!("Rayforce {name} column is a {} of the wrong shape, not floats", other.kind()),
    }
}

/// An integer column, a null (the smallest integer) cell as none; all none when the column is absent.
fn optional_ints(table: &Value, name: &str, rows: usize) -> anyhow::Result<Vec<Option<i64>>> {
    match table.column(name)? {
        None => Ok(vec![None; rows]),
        Some(Value::I64s(cells)) if cells.len() == rows => Ok(cells.iter().map(|v| (*v != i64::MIN).then_some(*v)).collect()),
        Some(other) => anyhow::bail!("Rayforce {name} column is a {} of the wrong shape, not integers", other.kind()),
    }
}

/// A timestamp column as Unix seconds, a null cell as none; all none when the column is absent.
fn optional_seconds(table: &Value, name: &str, rows: usize) -> anyhow::Result<Vec<Option<i64>>> {
    let Some(value) = table.column(name)? else {
        return Ok(vec![None; rows]);
    };
    let Value::Timestamps(cells) = value else {
        anyhow::bail!("Rayforce {name} column is a {}, not timestamps", value.kind());
    };
    anyhow::ensure!(cells.len() == rows, "Rayforce {name} column differs in length");
    cells
        .iter()
        .map(|&nanos| {
            if nanos == i64::MIN {
                return Ok(None);
            }
            temporal::to_unix_seconds(nanos)
                .map(Some)
                .map_err(|error| anyhow::anyhow!("invalid Rayforce {name}: {error}"))
        })
        .collect()
}

/// The bars of a reply. With `adjusted`, and an `adj_close` column (the front has one for stocks and ETFs), a bar's
/// close is its adjusted close and its open, high and low are scaled by the same factor (adjusted over unadjusted
/// close), the volume staying the unadjusted one.
fn decode(response: &Value, adjusted: bool) -> anyhow::Result<Vec<Bar>> {
    let bars = dict_get(response, "bars")?;
    let adj_close = if adjusted { bars.column("adj_close")?.map(|_| floats(bars, "adj_close")).transpose()? } else { None };
    let ts = timestamps(bars, "ts")?;
    let columns = PRICE_COLUMNS.map(|name| floats(bars, name)).into_iter().collect::<anyhow::Result<Vec<_>>>()?;
    anyhow::ensure!(columns.iter().all(|column| column.len() == ts.len()), "invalid Rayforce bar columns");
    let mut out = Vec::with_capacity(ts.len());
    for (row, &nanos) in ts.iter().enumerate() {
        anyhow::ensure!(
            nanos != i64::MIN && columns.iter().all(|column| column[row].is_finite()),
            "invalid Rayforce bar"
        );
        let ts = temporal::to_unix_seconds(nanos)
            .map_err(|error| anyhow::anyhow!("invalid Rayforce bar timestamp: {error}"))?;
        let factor = match &adj_close {
            Some(adj) => {
                anyhow::ensure!(adj.len() == columns[0].len() && adj[row].is_finite(), "invalid Rayforce adjusted close");
                if columns[3][row] > 0.0 { adj[row] / columns[3][row] } else { 1.0 }
            }
            None => 1.0,
        };
        out.push(Bar {
            ts,
            open: columns[0][row] * factor,
            high: columns[1][row] * factor,
            low: columns[2][row] * factor,
            close: columns[3][row] * factor,
            volume: columns[4][row],
        });
    }
    out.sort_unstable_by_key(|bar| bar.ts);
    Ok(out)
}

/// A key of a Rayforce dictionary: the reply carries `bars`, the table.
fn dict_get<'a>(value: &'a Value, key: &str) -> anyhow::Result<&'a Value> {
    let Value::Dict(keys, values) = value else {
        anyhow::bail!("Rayforce history reply is a {}, not a dictionary", value.kind());
    };
    let Value::Syms(names) = keys.as_ref() else {
        anyhow::bail!("Rayforce history reply has {} keys, not a symbol vector", keys.kind());
    };
    let Value::List(items) = values.as_ref() else {
        anyhow::bail!("Rayforce history reply has {} values, not a list", values.kind());
    };
    let index = names
        .iter()
        .position(|name| name.name().as_ref() == key)
        .ok_or_else(|| anyhow::anyhow!("missing history {key}"))?;
    items.get(index).ok_or_else(|| anyhow::anyhow!("missing history {key}"))
}

fn column<'a>(table: &'a Value, name: &str) -> anyhow::Result<&'a Value> {
    table.column(name)?.with_context(|| format!("missing history column {name}"))
}

fn timestamps<'a>(table: &'a Value, name: &str) -> anyhow::Result<&'a [i64]> {
    match column(table, name)? {
        Value::Timestamps(cells) => Ok(cells),
        other => anyhow::bail!("Rayforce {name} column is a {}, not timestamps", other.kind()),
    }
}

fn floats<'a>(table: &'a Value, name: &str) -> anyhow::Result<&'a [f64]> {
    match column(table, name)? {
        Value::F64s(cells) => Ok(cells),
        other => anyhow::bail!("Rayforce {name} column is a {}, not floats", other.kind()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use rayforce_ipc::wire::{self, MsgType};

    use super::*;

    /// A reply of two bars, as `front_history` answers it: a dict whose `bars` is a table of
    /// timestamps and prices.
    fn page() -> Value {
        let bars = Value::table([
            ("ts", Value::Timestamps(vec![843_048_000_500_000_000, 843_048_001_500_000_000])),
            ("open", Value::F64s(vec![83_500.0, 83_600.0])),
            ("high", Value::F64s(vec![83_700.0, 83_800.0])),
            ("low", Value::F64s(vec![83_400.0, 83_500.0])),
            ("close", Value::F64s(vec![83_600.0, 83_700.0])),
            ("volume", Value::F64s(vec![1.5, 2.5])),
        ])
        .expect("bars table");
        Value::Dict(
            Box::new(Value::Syms(vec![Sym::intern("listing"), Sym::intern("bars")])),
            Box::new(Value::List(vec![Value::Str("BFU/BTCUSDT".into()), bars])),
        )
    }

    /// The BFU perpetual of BTCUSDT, as a listing exactly.
    fn btc() -> ListingRef {
        ListingRef { venue: "BFU".into(), symbol: "BTCUSDT".into() }
    }

    fn syms(names: &[&str]) -> Value {
        Value::Syms(names.iter().map(|name| Sym::intern(name)).collect())
    }

    /// One listing as the front qualifies it, for building a `front_listings` reply.
    struct Q {
        id: &'static str,
        venue: &'static str,
        symbol: &'static str,
        kind: &'static str,
        base: &'static str,
        quote: &'static str,
        margin: &'static str,
        status: &'static str,
        live: bool,
        /// What the reference-data service adds for a listing it describes (empty for the rest).
        name: &'static str,
        group: &'static str,
        key: &'static str,
    }

    /// The qualified columns of a `front_listings` reply for these listings.
    fn qualified(rows: &[Q]) -> Vec<(&'static str, Value)> {
        let names = |f: fn(&Q) -> &'static str| Value::Syms(rows.iter().map(|row| Sym::intern(f(row))).collect());
        vec![
            ("id", Value::Strs(rows.iter().map(|r| r.id.to_string()).collect())),
            ("venue", names(|r| r.venue)),
            ("symbol", names(|r| r.symbol)),
            ("kind", names(|r| r.kind)),
            ("base", names(|r| r.base)),
            ("quote", names(|r| r.quote)),
            ("margin", names(|r| r.margin)),
            ("status", names(|r| r.status)),
            ("live", Value::Bools(rows.iter().map(|r| r.live).collect())),
            ("name", Value::Strs(rows.iter().map(|r| r.name.to_string()).collect())),
            ("group", names(|r| r.group)),
            ("key", names(|r| r.key)),
        ]
    }

    #[allow(clippy::too_many_arguments)]
    fn q(
        id: &'static str,
        venue: &'static str,
        symbol: &'static str,
        kind: &'static str,
        base: &'static str,
        quote: &'static str,
        margin: &'static str,
        status: &'static str,
        live: bool,
    ) -> Q {
        Q { id, venue, symbol, kind, base, quote, margin, status, live, name: "", group: "", key: "" }
    }

    /// A listing the reference-data service describes: its key label, display name and group.
    fn qk(
        id: &'static str,
        venue: &'static str,
        symbol: &'static str,
        kind: &'static str,
        key: &'static str,
        name: &'static str,
        group: &'static str,
    ) -> Q {
        Q { name, group, key, ..q(id, venue, symbol, kind, "", "", "", "active", true) }
    }

    /// A `front_listings` reply: a BFU perpetual, a spot listing, and one the front's IH does not
    /// know (kind unknown, not live), which has no key.
    fn listing_table() -> Value {
        Value::table(qualified(&[
            q("BFU/BTCUSDT", "BFU", "BTCUSDT", "perp", "BTC", "USDT", "USDT", "active", true),
            q("BIN/BTCUSDT", "BIN", "BTCUSDT", "spot", "BTC", "USDT", "", "active", true),
            q("BFU/NEWUSDT", "BFU", "NEWUSDT", "unknown", "", "", "", "unknown", false),
        ]))
        .expect("listings table")
    }

    /// A server that accepts one connection per reply, in turn, checks the handshake, answers
    /// one frame with the reply, and hands the requests back. Returns the port it listens on,
    /// which the listener itself picked: a port found free and released first can be taken by
    /// another test before it is bound again.
    fn serve_many(replies: Vec<Value>) -> (u16, std::thread::JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut handshake = [0_u8; 2];
                stream.read_exact(&mut handshake).expect("handshake");
                assert_eq!(handshake, [4, 0], "the client announces wire version 4 and no capabilities");
                stream.write_all(&[4, 0]).expect("handshake reply");

                let mut header = [0_u8; wire::HEADER_LEN];
                stream.read_exact(&mut header).expect("header");
                let mut at = 0;
                let header = wire::consume_header(&header, &mut at).expect("header");
                assert_eq!(header.msg_type, MsgType::Sync);
                let mut payload = vec![0_u8; header.payload_len];
                stream.read_exact(&mut payload).expect("payload");
                let mut at = 0;
                requests.push(wire::consume_payload(&payload, &mut at, &header).expect("request"));

                let mut frame = Vec::new();
                wire::fill_frame(&mut frame, MsgType::Response, &reply).expect("response");
                stream.write_all(&frame).expect("write response");
            }
            requests
        });
        (port, handle)
    }

    /// One connection, one reply: the request is handed back.
    fn serve_one(reply: Value) -> (u16, std::thread::JoinHandle<Value>) {
        let (port, handle) = serve_many(vec![reply]);
        let one = std::thread::spawn(move || handle.join().expect("server").remove(0));
        (port, one)
    }

    fn free_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    }

    /// A throwaway `rayforce -p <port>` running the stub script, killed when the test ends.
    struct Server {
        child: std::process::Child,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Start the real engine on the stub in `services/rayforce/front.stub.rfl`, or `None` when
    /// `rayforce` is not installed: a unit test should not fail a build on a missing server.
    fn stub_server(script: &str) -> Option<(Server, u16)> {
        let port = free_port();
        stub_server_on(script, port).map(|server| (server, port))
    }

    /// [`stub_server`] on a port the script was written for.
    fn stub_server_on(script: &str, port: u16) -> Option<Server> {
        let path = std::env::temp_dir().join(format!("tr-front-stub-{}-{port}.rfl", std::process::id()));
        std::fs::write(&path, script).expect("write the stub script");
        let child = std::process::Command::new("rayforce")
            .arg("-p")
            .arg(port.to_string())
            .arg(&path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let server = Server { child };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Some(server);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    #[test]
    fn listing_lookup_reads_past_a_full_first_page() {
        let n = LISTINGS_LIMIT as usize;
        let entries = (0..n).map(|_| q("EQ/A", "EQ", "A", "equity", "", "USD", "", "active", true))
            .collect::<Vec<_>>();
        let mut columns = qualified(&entries);
        let ids = columns.iter_mut().find(|(name, _)| *name == "id").expect("listing id column");
        ids.1 = Value::Strs((0..n).map(|i| format!("EQ/A{i:05}")).collect());
        let first = Value::table(columns).unwrap();
        let last = Value::table(qualified(&[q("EQ/Z", "EQ", "Z", "equity", "", "USD", "", "active", true)])).unwrap();
        let capabilities = Value::Dict(
            Box::new(syms(&["functions"])),
            Box::new(Value::List(vec![syms(&["front_listings_page"])])),
        );
        let (port, server) = serve_many(vec![first, capabilities, last]);

        let rows = listing_rows("127.0.0.1", port).unwrap();
        assert_eq!(rows.len(), n + 1);
        assert_eq!(rows.last().unwrap().id, "EQ/Z");
        let requests = server.join().unwrap();
        assert_eq!(requests[2], Value::List(vec![
            Value::Sym(Sym::intern("front_listings_page")),
            Value::Null, Value::I64(LISTINGS_LIMIT), Value::Str(format!("EQ/A{:05}", n - 1)),
        ]));
    }

    /// Against a real engine, running the stub of the front. The stub checks the arguments it is
    /// handed, so a decoded answer proves both ends: the requests are the shapes the front
    /// expects, and the replies are what the engine's own serializer writes.
    #[test]
    fn a_real_server_answers_the_format_the_service_defines() {
        const SCRIPT: &str = include_str!("../../services/rayforce/front.stub.rfl");
        let Some((_server, port)) = stub_server(SCRIPT) else {
            eprintln!("skipping the Rayforce integration test: rayforce is not on PATH");
            return;
        };
        let served = Served::from_rows(listing_rows("127.0.0.1", port).expect("listings"));
        let keys: HashMap<_, _> = served.keys.iter().map(|(key, &i)| (key.clone(), served.rows[i].reference())).collect();
        assert_eq!(
            keys,
            HashMap::from([
                ("BTCUSDT BFU Perp".to_string(), btc()),
                ("BTCUSDT BIN Curncy".to_string(), ListingRef { venue: "BIN".into(), symbol: "BTCUSDT".into() }),
            ]),
            "the keys are built from the kinds the front reports, and a display id is no key"
        );
        let rows = listing_rows("127.0.0.1", port).expect("rows");
        assert_eq!(rows[0].reference(), btc());
        assert_eq!(rows[0].id, "BFU/BTCUSDT");
        assert_eq!((rows[0].kind.as_str(), rows[0].margin.as_str(), rows[0].live), ("perp", "USDT", true));
        assert_eq!((rows[1].kind.as_str(), rows[1].margin.as_str()), ("spot", ""));
        let bars = request("127.0.0.1", port, &btc(), Timeframe::H1, None, 500, false).expect("fetch by listing");
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].ts, 1_789_732_800);
        assert_eq!(
            (bars[0].open, bars[0].high, bars[0].low, bars[0].close, bars[0].volume),
            (83_500.0, 83_700.0, 83_400.0, 83_600.0, 1.5)
        );
        assert_eq!(bars[1].ts, 1_789_732_801);
        assert_eq!(bars[1].close, 83_700.0);
    }

    /// Against a running front holding BFU BTCUSDT, named by `TERMINAL_FRONT_PORT`: it lists the
    /// listing, every timeframe answers ascending bars on its own boundaries, and scrolling back
    /// with the oldest bar held as `end` neither repeats nor skips one. Skipped without the
    /// variable.
    #[test]
    fn a_running_front_answers_every_timeframe() {
        let Some(port) = std::env::var("TERMINAL_FRONT_PORT").ok().and_then(|p| p.parse::<u16>().ok()) else {
            eprintln!("skipping: set TERMINAL_FRONT_PORT to a front holding BFU/BTCUSDT");
            return;
        };
        let rows = listing_rows("127.0.0.1", port).expect("listings");
        let row = rows.iter().find(|l| l.reference() == btc()).expect("the BFU BTCUSDT listing");
        assert_eq!(row.kind, "perp", "the kind is the front's, from IH");
        assert_eq!(row.alias().as_deref(), Some("BTCUSDT BFU Perp"));
        for tf in Timeframe::ALL {
            let bars = request("127.0.0.1", port, &btc(), tf, None, 5, false).unwrap_or_else(|e| panic!("{tf}: {e:#}"));
            assert_eq!(bars.len(), 5, "{tf}");
            assert!(bars.windows(2).all(|w| w[0].ts < w[1].ts), "{tf}: not ascending");
            assert!(bars.iter().all(|b| b.low <= b.open.min(b.close) && b.high >= b.open.max(b.close)), "{tf}");
            if tf.seconds() <= 86_400 {
                assert!(bars.iter().all(|b| b.ts % tf.seconds() == 0), "{tf}: bars off their boundary");
            }
        }
        // A listing the front does not know is refused, never answered with invented bars.
        let nosuch = ListingRef { venue: "NOSUCH".into(), symbol: "LISTING".into() };
        assert!(request("127.0.0.1", port, &nosuch, Timeframe::H1, None, 5, false).is_err());
        // Scrollback over hours: contiguous pages, since BTCUSDT trades every hour.
        let newest = request("127.0.0.1", port, &btc(), Timeframe::H1, None, 24, false).expect("newest");
        let older = request("127.0.0.1", port, &btc(), Timeframe::H1, Some(newest[0].ts), 24, false).expect("older");
        assert_eq!(older.len(), 24);
        assert_eq!(older[23].ts, newest[0].ts - 3600, "the page before starts where the newest begins");
    }

    #[tokio::test]
    async fn a_page_of_bars_is_decoded() {
        let (port, server) = serve_one(page());
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        let bars = history.fetch_listing(&btc(), Timeframe::H1, None, 500).await.expect("fetch");
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].ts, 1_789_732_800);
        assert_eq!(
            (bars[0].open, bars[0].high, bars[0].low, bars[0].close, bars[0].volume),
            (83_500.0, 83_700.0, 83_400.0, 83_600.0, 1.5)
        );
        assert_eq!(bars[1].ts, 1_789_732_801);
        assert_eq!(bars[1].close, 83_700.0);

        let request = server.join().expect("server");
        let Value::List(items) = request else { panic!("request is a {}", request.kind()) };
        assert_eq!(items[0], Value::Sym(Sym::intern("front_history")));
        assert_eq!(items[1], btc().value(), "the listing goes to the front as a dict");
        assert_eq!(items[2], Value::Timespan(3_600_000_000_000));
        assert_eq!(items[3], Value::Null);
        assert_eq!(items[4], Value::I64(500));
    }

    /// A listing goes to the front as a dict of two symbols, never as a "VENUE/SYMBOL" string to
    /// take apart.
    #[test]
    fn a_listing_is_sent_as_a_dict() {
        let Value::Dict(keys, values) = btc().value() else { panic!("a listing is a dict") };
        assert_eq!(*keys, Value::Syms(vec![Sym::intern("venue"), Sym::intern("symbol")]));
        assert_eq!(*values, Value::List(vec![Value::Sym(Sym::intern("BFU")), Value::Sym(Sym::intern("BTCUSDT"))]));
        let (port, server) = serve_one(page());
        request("127.0.0.1", port, &btc(), Timeframe::H1, None, 5, false).expect("fetch");
        let Value::List(items) = server.join().expect("server") else { panic!("not a list") };
        assert_eq!(items[1], btc().value());
    }

    #[test]
    fn issuer_profile_uses_the_exact_listing_and_accepts_missing_fields() {
        let listing = ListingRef { venue: "EQ".into(), symbol: "ABC.B".into() };
        let names = ["cik", "name", "industry", "website", "business", "filing_url", "filing_date", "refreshed_at"];
        let profile = Value::Dict(
            Box::new(Value::Syms(names.into_iter().map(Sym::intern).collect())),
            Box::new(Value::List(vec![
                Value::I64(1234),
                Value::Str("Example Corp".into()),
                Value::Str("Example industry".into()),
                Value::AtomFlags(1, Box::new(Value::Str(String::new()))),
                Value::Null,
                Value::Str("https://www.sec.gov/Archives/edgar/data/1234/annual.htm".into()),
                Value::Str("2026-07-30".into()),
                Value::Str("2026-11-29T16:00:00Z".into()),
            ])),
        );
        let (port, server) = serve_one(profile);
        let result = issuer_profile("127.0.0.1", port, &listing).expect("request").expect("profile");
        assert_eq!(result.cik, 1234);
        assert_eq!(result.name, "Example Corp");
        assert!(result.business.is_empty());
        assert!(result.website.is_empty());
        assert!(result.annual.is_empty());
        assert!(result.quarterly.is_empty());
        assert_eq!(result.filing_date, "2026-07-30");
        assert_eq!(result.filing_label(), Some("10-K"));
        let successor = IssuerProfile { cik: 5678, ..result };
        assert_eq!(successor.filing_label(), Some("Predecessor 10-K"));
        assert_eq!(
            server.join().expect("server"),
            Value::List(vec![Value::Sym(Sym::intern("front_issuer")), listing.value()]),
        );
        assert_eq!(decode_issuer_profile(&Value::Null).unwrap(), None);
    }

    #[test]
    fn financial_periods_are_newest_first_and_keep_missing_values() {
        let annual_url = "https://www.sec.gov/Archives/edgar/data/1234/annual.htm";
        let q3_url = "https://www.sec.gov/Archives/edgar/data/1234/q3.htm";
        let table = Value::table(vec![
            ("period_start", Value::Strs(vec!["2024-07-01".into(), "2025-07-01".into()])),
            ("period_end", Value::Strs(vec!["2025-06-30".into(), "2026-06-30".into()])),
            ("currency", Value::Strs(vec!["USD".into(), "USD".into()])),
            ("revenue", Value::F64s(vec![281_724_000_000.0, 331_839_000_000.0])),
            ("net_income", Value::F64s(vec![101_832_000_000.0, 133_749_000_000.0])),
            ("diluted_eps", Value::F64s(vec![f64::NAN, 17.95])),
            ("filing_url", Value::Strs(vec!["".into(), annual_url.into()])),
            ("revenue_ytd_url", Value::Strs(vec!["".into(), q3_url.into()])),
        ]).expect("table");
        let annual = decode_financial_periods(Some(&table)).unwrap();
        assert_eq!(annual[0].period_end, "2026-06-30");
        assert_eq!(annual[0].diluted_eps, Some(17.95));
        assert_eq!(annual[1].diluted_eps, None);
        let sources = annual[0].sources.as_deref().expect("quarterly filing sources");
        assert_eq!(sources.filing_url, annual_url);
        assert_eq!(sources.revenue_ytd_url, q3_url);
        assert!(sources.net_income_ytd_url.is_empty());
        assert!(annual[1].sources.is_none());
    }

    #[test]
    fn paging_sends_the_cutoff_as_a_rayforce_timestamp() {
        let (port, server) = serve_one(page());
        let bars = request("127.0.0.1", port, &btc(), Timeframe::D1, Some(1_789_732_800), 10, false).expect("fetch");
        assert_eq!(bars.len(), 2);
        let request = server.join().expect("server");
        let Value::List(items) = request else { panic!("not a list") };
        assert_eq!(items[1], btc().value());
        assert_eq!(items[2], Value::Timespan(86_400_000_000_000));
        // 2026-09-18T12:00:00Z is 843048000000000000 nanoseconds after 2000-01-01.
        assert_eq!(items[3], Value::Timestamp(843_048_000_000_000_000));
        assert_eq!(items[4], Value::I64(10));
    }

    #[test]
    fn calendar_timeframes_ask_for_buckets_not_widths() {
        assert_eq!(resolution(Timeframe::W1), quoted("week"));
        assert_eq!(resolution(Timeframe::MN1), quoted("month"));
        assert_eq!(resolution(Timeframe::M1), Value::Timespan(60_000_000_000));
    }

    #[test]
    fn an_unrepresentable_cutoff_is_refused_before_connecting() {
        let error = request("127.0.0.1", 1, &btc(), Timeframe::H1, Some(i64::MAX), 10, false).unwrap_err();
        assert!(error.to_string().contains("outside the Rayforce range"), "{error}");
    }

    #[test]
    fn a_reply_without_bars_is_reported() {
        let error = decode(
            &Value::Dict(Box::new(Value::Syms(vec![Sym::intern("other")])), Box::new(Value::List(vec![Value::Bool(true)]))),
            false,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "missing history bars");
    }

    #[test]
    fn adjusted_bars_scale_the_candle_by_the_adjusted_close_and_leave_the_volume() {
        let bars = Value::table([
            ("ts", Value::Timestamps(vec![843_048_000_000_000_000, 843_134_400_000_000_000])),
            ("open", Value::F64s(vec![100.0, 200.0])),
            ("high", Value::F64s(vec![110.0, 220.0])),
            ("low", Value::F64s(vec![90.0, 180.0])),
            ("close", Value::F64s(vec![100.0, 200.0])),
            ("volume", Value::F64s(vec![7.0, 8.0])),
            ("adj_close", Value::F64s(vec![50.0, 200.0])),
        ])
        .expect("table");
        let response = Value::Dict(Box::new(Value::Syms(vec![Sym::intern("bars")])), Box::new(Value::List(vec![bars])));
        let raw = decode(&response, false).expect("raw");
        assert_eq!((raw[0].open, raw[0].high, raw[0].low, raw[0].close, raw[0].volume), (100.0, 110.0, 90.0, 100.0, 7.0));
        let adjusted = decode(&response, true).expect("adjusted");
        assert_eq!(
            (adjusted[0].open, adjusted[0].high, adjusted[0].low, adjusted[0].close, adjusted[0].volume),
            (50.0, 55.0, 45.0, 50.0, 7.0),
            "halved with the close, the volume as traded"
        );
        assert_eq!(adjusted[1].close, 200.0, "a bar with nothing to adjust is as it was");
    }

    #[test]
    fn a_malformed_bar_is_refused() {
        let bars = Value::table([
            ("ts", Value::Timestamps(vec![843_048_000_500_000_000, i64::MIN])),
            ("open", Value::F64s(vec![1.0, 2.0])),
            ("high", Value::F64s(vec![1.0, 2.0])),
            ("low", Value::F64s(vec![1.0, 2.0])),
            ("close", Value::F64s(vec![1.0, 2.0])),
            ("volume", Value::F64s(vec![1.0, 2.0])),
        ])
        .expect("table");
        let response = Value::Dict(Box::new(Value::Syms(vec![Sym::intern("bars")])), Box::new(Value::List(vec![bars])));
        let error = decode(&response, false).unwrap_err();
        assert_eq!(error.to_string(), "invalid Rayforce bar");
    }

    #[test]
    fn the_address_is_a_host_and_a_port() {
        let history = History::at("10.0.0.6:5017").expect("address");
        assert_eq!((history.host.as_str(), history.port), ("10.0.0.6", 5017));
        for bad in ["nonsense", "127.0.0.1:0", "127.0.0.1:99999", ":5017", "127.0.0.1:"] {
            assert!(History::at(bad).is_err(), "{bad}");
        }
    }

    /// The front's listings are what a chart is checked against: a key is built from a listing's
    /// kind, one the front does not know has none, and a key it does not list is not served, from
    /// the cache, without asking again within the minute.
    #[tokio::test]
    async fn the_served_keys_are_built_from_the_fronts_listings() {
        let (port, server) = serve_one(listing_table());
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        assert!(history.serves("BTCUSDT BFU Perp").await);
        assert!(history.serves("BTCUSDT BIN Curncy").await, "a spot listing's label is Curncy");
        assert!(!history.serves("BFU/BTCUSDT").await, "a display id is no key: the front takes a dict");
        assert!(!history.serves("NEWUSDT BFU Perp").await, "a listing the front does not know has no key");
        assert!(!history.serves("AAPL US Equity").await);
        assert!(!history.serves("").await, "an empty key is no key");
        // One connection served all six: the listener is gone after the first.
        let request = server.join().expect("server");
        let Value::List(items) = request else { panic!("not a list") };
        assert_eq!(items[0], Value::Sym(Sym::intern("front_listings")));
        assert_eq!(items[1], Value::Null);
        assert_eq!(items[2], Value::I64(5000));
    }

    fn closes_of(venue: &str, symbol: &str, points: &[(i64, f64)]) -> Closes {
        Closes { listing: ListingRef { venue: venue.into(), symbol: symbol.into() }, points: points.to_vec() }
    }

    /// A quote is the last close, the one before it, the last bar's time and the last eight closes.
    #[test]
    fn a_quote_is_made_of_the_newest_closes() {
        let points: Vec<(i64, f64)> = (0..10).map(|i| (1_000 + i * 86_400, 4.0 + i as f64 / 100.0)).collect();
        let quote = quote_of("US10Y Govt", &closes_of("UST", "US10Y", &points)).expect("a quote");
        assert_eq!(quote.source.as_deref(), Some("Rayforce daily closes"));
        assert_eq!(quote.symbol, "US10Y Govt");
        assert_eq!((quote.last, quote.prev_close, quote.ts), (4.09, 4.08, 1_000 + 9 * 86_400));
        assert_eq!(quote.spark, (2..10).map(|i| 4.0 + i as f64 / 100.0).collect::<Vec<_>>(), "the last eight");
        let one = quote_of("K", &closes_of("UST", "US2Y", &[(5, 4.5)])).expect("a quote");
        assert_eq!((one.last, one.prev_close), (4.5, 4.5), "one close is its own previous close");
        assert_eq!(quote_of("K", &closes_of("UST", "US2Y", &[])), None, "no bars, no quote");
    }

    /// The curve groups the tenors' closes by day, and finds the days a month and a year before.
    #[test]
    fn the_curve_is_the_tenors_closes_grouped_by_day() {
        const DAY: i64 = 86_400;
        let now = 1_000 * DAY;
        let (month, year) = (now - 31 * DAY, now - 366 * DAY);
        let series = vec![
            ("US2Y".to_string(), 2.0, closes_of("UST", "US2Y", &[(year, 3.0), (month, 3.5), (now, 4.0)])),
            ("US10Y".to_string(), 10.0, closes_of("UST", "US10Y", &[(year, 3.2), (month, 3.7), (now, 4.2)])),
            ("US30Y".to_string(), 30.0, closes_of("UST", "US30Y", &[(now, 4.6)])),
        ];
        let curves = curves_of(&series).expect("curves");
        assert_eq!(curves.current.ts, now);
        assert_eq!(curves.current.points.iter().map(|p| p.ticker.as_str()).collect::<Vec<_>>(), ["US2Y", "US10Y", "US30Y"]);
        assert_eq!(curves.current.get("US10Y"), Some(4.2));
        let month_ago = curves.month_ago.expect("a month ago");
        assert_eq!((month_ago.ts, month_ago.get("US2Y"), month_ago.get("US30Y")), (month, Some(3.5), None));
        assert_eq!(curves.year_ago.expect("a year ago").ts, year);
        assert_eq!(curves_of(&[]), None);
    }

    /// The closes table is grouped by the listings asked for, in that order; a listing with no row has
    /// no points; a row nobody asked for, a null time and a ragged table are refused.
    #[test]
    fn a_closes_table_is_grouped_by_listing() {
        let at = |s: i64| temporal::from_unix_nanos(s * 1_000_000_000).expect("in range");
        let table = |venues: &[&str], symbols: &[&str], ts: Vec<i64>, close: Vec<f64>| {
            Value::table([
                ("venue", syms(venues)),
                ("symbol", syms(symbols)),
                ("ts", Value::Timestamps(ts)),
                ("close", Value::F64s(close)),
            ])
            .expect("table")
        };
        let ust = |symbol: &str| ListingRef { venue: "UST".into(), symbol: symbol.into() };
        let refs = [ust("US10Y"), ust("US2Y"), ust("NONE")];
        let ok = table(&["UST"; 3], &["US10Y", "US10Y", "US2Y"], vec![at(200), at(100), at(100)], vec![4.2, 4.1, 3.9]);
        let got = decode_closes(&ok, &refs).expect("decoded");
        assert_eq!(got.iter().map(|c| c.points.len()).collect::<Vec<_>>(), [2, 1, 0]);
        assert_eq!(got[0].points, vec![(100, 4.1), (200, 4.2)], "in time order");
        assert_eq!(got[2].listing, ust("NONE"), "in the order asked, empty when the front sent nothing");
        let stray = table(&["UST"], &["US99Y"], vec![at(1)], vec![1.0]);
        assert!(decode_closes(&stray, &refs).unwrap_err().to_string().contains("not asked for"));
        let null_time = table(&["UST"], &["US10Y"], vec![i64::MIN], vec![1.0]);
        assert!(decode_closes(&null_time, &refs).is_err());
        let nan = table(&["UST"], &["US10Y"], vec![at(1)], vec![f64::NAN]);
        assert!(decode_closes(&nan, &refs).is_err());
        let empty = table(&[], &[], vec![], vec![]);
        assert_eq!(decode_closes(&empty, &refs).expect("empty").len(), 3);
    }

    /// What `front_quotes` sends beyond the last trade reaches the quote: bid and ask with sizes, the session, the
    /// volume, the feed. A null cell is none, never a made-up value; a front that sends only the old columns still
    /// decodes (every part none).
    #[test]
    fn the_detail_of_a_live_quote_is_decoded_with_nulls_as_none() {
        let refs = vec![ListingRef { venue: "EQ".into(), symbol: "AAPL".into() }, ListingRef { venue: "YH".into(), symbol: "SPX".into() }];
        let at = |s: i64| s * 1_000_000_000 - 946_684_800 * 1_000_000_000;
        let table = Value::table(vec![
            ("venue", Value::Syms(vec![Sym::intern("EQ"), Sym::intern("YH")])),
            ("symbol", Value::Syms(vec![Sym::intern("AAPL"), Sym::intern("SPX")])),
            ("last", Value::F64s(vec![358.68, 7297.49])),
            ("prev_close", Value::F64s(vec![355.58, 7182.78])),
            ("last_ts", Value::Timestamps(vec![at(1_795_000_000), at(1_795_000_100)])),
            ("quote_ts", Value::Timestamps(vec![at(1_794_999_000), i64::MIN])),
            ("bid", Value::F64s(vec![358.5, f64::NAN])),
            ("bid_size", Value::I64s(vec![2, i64::MIN])),
            ("ask", Value::F64s(vec![358.7, f64::NAN])),
            ("open", Value::F64s(vec![358.37, 7262.61])),
            ("volume", Value::I64s(vec![770_828, i64::MIN])),
            ("observed", Value::Timestamps(vec![at(1_795_000_200), i64::MIN])),
            ("feed", Value::Syms(vec![Sym::intern("iex"), Sym::intern("yahoo")])),
            ("delay_s", Value::I64s(vec![0, 900])),
        ])
        .expect("table");
        let rows = decode_live(&table, &refs).expect("decodes");
        let (a, s) = (&rows[0].detail, &rows[1].detail);
        assert_eq!((a.bid, a.bid_size, a.ask, a.ask_size), (Some(358.5), Some(2), Some(358.7), None), "ask_size column absent");
        assert_eq!((a.open, a.high, a.volume, a.feed.as_str(), a.delay_s), (Some(358.37), None, Some(770_828), "iex", Some(0)));
        assert_eq!(a.observed, Some(1_795_000_200));
        assert_eq!((a.quoted, s.quoted), (Some(1_794_999_000), None));
        assert_eq!((s.bid, s.bid_size, s.volume, s.observed), (None, None, None, None), "nulls are none");
        assert_eq!((s.open, s.feed.as_str(), s.delay_s), (Some(7262.61), "yahoo", Some(900)));
        // Only the old columns: still decodes, nothing in the detail.
        let old = Value::table(vec![
            ("venue", Value::Syms(vec![Sym::intern("EQ")])),
            ("symbol", Value::Syms(vec![Sym::intern("AAPL")])),
            ("last", Value::F64s(vec![358.68])),
            ("prev_close", Value::F64s(vec![355.58])),
            ("last_ts", Value::Timestamps(vec![at(1_795_000_000)])),
        ])
        .expect("table");
        assert_eq!(decode_live(&old, &refs).expect("decodes")[0].detail, tr_data::QuoteDetail::default());
    }

    /// A front that declares what it serves of a listing is believed: an index it says has intraday bars and a live
    /// quote is asked for both, a currency pair it does not declare so is still daily only and quoted by a provider.
    #[tokio::test]
    async fn what_the_front_declares_decides_intraday_and_live_quotes() {
        let mut columns = qualified(&[
            q("BFU/BTCUSDT", "BFU", "BTCUSDT", "perp", "BTC", "USDT", "USDT", "active", true),
            qk("UST/US10Y", "UST", "US10Y", "yield", "Govt", "US Treasury 10 Year", "Rates"),
            qk("YH/SPX", "YH", "SPX", "index", "Index", "S&P 500 Index", "Americas"),
            qk("YH/EURUSD", "YH", "EURUSD", "spot", "Curncy", "Euro / US Dollar", "Fx"),
            qk("EQ/AAPL", "EQ", "AAPL", "equity", "US Equity", "Apple Inc", "Stocks"),
        ]);
        columns.push(("intraday", Value::Bools(vec![true, false, true, false, true])));
        columns.push(("quotes", Value::Bools(vec![false, false, true, false, true])));
        let (port, server) = serve_one(Value::table(columns).expect("listings table"));
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        assert!(history.serves_at("SPX Index", Timeframe::M5).await, "declared intraday");
        assert!(history.serves_at("AAPL US Equity", Timeframe::M5).await, "declared intraday");
        assert!(history.serves_at("EURUSD Curncy", Timeframe::D1).await);
        assert!(!history.serves_at("EURUSD Curncy", Timeframe::M5).await, "not declared: daily only");
        assert!(!history.serves_at("US10Y Govt", Timeframe::H1).await);
        assert!(history.serves_at("BTCUSDT BFU Perp", Timeframe::M5).await);
        assert!(history.quotes_from_front("SPX Index").await, "declared quoted");
        assert!(history.quote_has_fallback("SPX Index").await, "a provider covers an index");
        assert!(history.quotes_from_front("AAPL US Equity").await);
        assert!(!history.quotes_from_front("EURUSD Curncy").await, "not declared: a provider's");
        assert!(history.quotes_from_front("US10Y Govt").await, "a yield's last close is its quote");
        assert!(!history.quote_has_fallback("US10Y Govt").await);
        server.join().expect("server");
    }

    /// What the reference-data service describes (a yield, an index, a future, FX) has daily bars in the front
    /// and no intraday ones yet, so its intraday charts are not the front's; a perpetual is the front's at
    /// every timeframe. Only a yield's quote is the front's: its last close is the quote, where the rest's is
    /// live.
    #[tokio::test]
    async fn what_the_reference_data_describes_is_not_the_fronts_intraday() {
        let table = Value::table(qualified(&[
            q("BFU/BTCUSDT", "BFU", "BTCUSDT", "perp", "BTC", "USDT", "USDT", "active", true),
            qk("UST/US10Y", "UST", "US10Y", "yield", "Govt", "US Treasury 10 Year", "Rates"),
            qk("YH/SPX", "YH", "SPX", "index", "Index", "S&P 500 Index", "Americas"),
            qk("YH/EURUSD", "YH", "EURUSD", "spot", "Curncy", "Euro / US Dollar", "Fx"),
            qk("YH/CL1", "YH", "CL1", "continuous", "Comdty", "WTI Crude Oil Future", "Commodities"),
        ]))
        .expect("listings table");
        let (port, server) = serve_one(table);
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        for key in ["US10Y Govt", "SPX Index", "EURUSD Curncy", "CL1 Comdty"] {
            assert!(history.serves_at(key, Timeframe::D1).await, "{key} at D1");
            assert!(history.serves_at(key, Timeframe::W1).await, "{key} at W1");
            assert!(!history.serves_at(key, Timeframe::M5).await, "no intraday bars for {key}");
        }
        assert!(history.serves_at("BTCUSDT BFU Perp", Timeframe::M5).await);
        assert!(!history.serves_at("US2Y Govt", Timeframe::D1).await, "not listed");
        assert!(history.quotes_from_front("US10Y Govt").await);
        for key in ["SPX Index", "EURUSD Curncy", "CL1 Comdty", "BTCUSDT BFU Perp", "US2Y Govt"] {
            assert!(!history.quotes_from_front(key).await, "the quote of {key} is not the front's");
        }
        server.join().expect("server");
    }

    /// A listing the reference-data service describes is named by its own key label, with no venue (the
    /// catalog's keys: US10Y Govt, SPX Index, EURUSD Curncy, CL1 Comdty), shown by the name it gives and
    /// classed by the key; the crypto listings, which have none, keep the venue and the kind.
    #[test]
    fn a_described_listing_is_named_by_its_own_key() {
        let row = |venue: &str, symbol: &str, kind: &str, key: &str, name: &str| Listing {
            id: format!("{venue}/{symbol}"),
            venue: venue.into(),
            symbol: symbol.into(),
            kind: kind.into(),
            base: String::new(),
            quote: String::new(),
            margin: String::new(),
            status: "active".into(),
            live: true,
            name: name.into(),
            group: "g".into(),
            key: key.into(),
            listed_at: None,
            expires_at: None,
            delisted_at: None,
            first_bar: Some(631_238_400),
            last_bar: Some(1_795_000_000),
            intraday: None,
            quotes: None,
        };
        let rows = vec![
            row("UST", "US10Y", "yield", "Govt", "US Treasury 10 Year"),
            row("YH", "SPX", "index", "Index", "S&P 500 Index"),
            row("YH", "EURUSD", "spot", "Curncy", "Euro / US Dollar"),
            row("YH", "CL1", "continuous", "Comdty", "WTI Crude Oil Future"),
            row("BIN", "BTCUSDT", "spot", "", ""),
        ];
        let served = Served::from_rows(rows.clone());
        let aliases: Vec<Option<String>> = rows.iter().map(Listing::alias).collect();
        assert_eq!(
            aliases,
            ["US10Y Govt", "SPX Index", "EURUSD Curncy", "CL1 Comdty", "BTCUSDT BIN Curncy"].map(|k| Some(k.to_string())),
            "the crypto spot keeps its venue"
        );
        assert_eq!(served.listing("US10Y Govt").map(Listing::reference), Some(rows[0].reference()), "the key finds the {{UST US10Y}} dict");
        let hit = |query: &str| served.hits(query, 8).into_iter().next().expect("a hit");
        let (us, spx, eur, cl, btc) = (hit("us10"), hit("s&p"), hit("euro"), hit("wti"), hit("btcusdt"));
        assert_eq!((us.key.as_str(), us.name.as_str(), us.class), ("US10Y Govt", "US Treasury 10 Year", AssetClass::Govt));
        assert_eq!((spx.key.as_str(), spx.class), ("SPX Index", AssetClass::Index));
        assert_eq!((eur.key.as_str(), eur.class), ("EURUSD Curncy", AssetClass::Fx));
        assert_eq!((cl.key.as_str(), cl.class), ("CL1 Comdty", AssetClass::Cmdty));
        assert_eq!((btc.key.as_str(), btc.class), ("BTCUSDT BIN Curncy", AssetClass::Crypto), "no key: the kind decides");
        assert_eq!(us.exchange.as_deref(), Some("UST"));
    }

    /// A front that predates the name, group and key columns still lists: they are optional, and the
    /// listings are named as before.
    #[test]
    fn a_front_without_the_description_columns_still_lists() {
        let table = Value::table(
            qualified(&[q("BFU/BTCUSDT", "BFU", "BTCUSDT", "perp", "BTC", "USDT", "USDT", "active", true)])
                .into_iter()
                .filter(|(name, _)| !matches!(*name, "name" | "group" | "key"))
                .collect::<Vec<_>>(),
        )
        .expect("table");
        let rows = decode_listings(&table).expect("decoded");
        assert_eq!((rows[0].name.as_str(), rows[0].key.as_str()), ("", ""));
        assert_eq!(rows[0].alias().as_deref(), Some("BTCUSDT BFU Perp"));
    }

    /// A bare symbol is the listings that carry it: one opens, several are asked about, and a
    /// listing of a kind with no key (one the front does not know) is never offered.
    #[test]
    fn a_symbol_names_the_listings_that_carry_it() {
        let served = Served::from_rows(decode_listings(&listing_table()).expect("rows"));
        assert_eq!(
            served.candidates("BTCUSDT"),
            vec!["BTCUSDT BFU Perp".to_string(), "BTCUSDT BIN Curncy".to_string()]
        );
        assert_eq!(served.candidates("btcusdt").len(), 2, "in any case");
        let perp = served.listing("BTCUSDT BFU Perp").expect("perp");
        let spot = served.listing("BTCUSDT BIN Curncy").expect("spot");
        assert_eq!((&*perp.venue, &*perp.kind, &*perp.margin), ("BFU", "perp", "USDT"));
        assert_eq!((&*spot.venue, &*spot.kind, &*spot.margin), ("BIN", "spot", ""));
        assert!(served.listing("BTCUSDT").is_none());
        assert!(served.candidates("NEWUSDT").is_empty(), "unknown kind, no key");
        assert!(served.candidates("ZZZ").is_empty());
    }

    /// The dropdown's rows say what each listing is, in words, beside its venue; a listing that is
    /// not live is marked; nothing without a key is offered.
    #[test]
    fn suggestions_describe_the_listings() {
        let served = Served::from_rows(decode_listings(&listing_table()).expect("rows"));
        let hits = served.hits("btc", 8);
        assert_eq!(hits.iter().map(|h| h.key.as_str()).collect::<Vec<_>>(), ["BTCUSDT BFU Perp", "BTCUSDT BIN Curncy"]);
        assert_eq!(hits[0].name, "BTC/USDT perpetual · USDT-margined");
        assert_eq!((hits[0].class, hits[0].exchange.as_deref()), (AssetClass::Swap, Some("BFU")));
        assert_eq!(hits[1].name, "BTC/USDT spot");
        assert_eq!((hits[1].class, hits[1].exchange.as_deref()), (AssetClass::Crypto, Some("BIN")));
        assert_eq!(served.hits("bin/btc", 8).len(), 1, "the display id is searchable too");
        assert_eq!(served.hits("btc", 1).len(), 1, "the limit cuts");
        assert!(served.hits("", 8).is_empty());
        assert!(served.hits("new", 8).is_empty(), "NEWUSDT has no key to offer");

        let mut expired = decode_listings(&listing_table()).expect("rows");
        expired[0].kind = "future".into();
        expired[0].live = false;
        let hits = Served::from_rows(expired).hits("btc", 8);
        assert_eq!(hits[1].key, "BTCUSDT BFU Fut", "not live goes last");
        assert_eq!(hits[1].name, "BTC/USDT future · USDT-margined · not live");
        assert_eq!(hits[1].class, AssetClass::Future);
    }

    /// A chart's key is looked up among the front's listings, and the listing it names goes to the
    /// front as a dict: the key is never sent, and never taken apart.
    #[tokio::test]
    async fn a_key_is_looked_up_and_the_listing_is_what_is_sent() {
        let (port, server) = serve_many(vec![listing_table(), page()]);
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        let bars = history.fetch("BTCUSDT BFU Perp", Timeframe::H1, None, 500).await.expect("fetch");
        assert_eq!(bars.len(), 2);
        let requests = server.join().expect("server");
        let Value::List(listing_request) = &requests[0] else { panic!("not a list") };
        assert_eq!(listing_request[0], Value::Sym(Sym::intern("front_listings")));
        let Value::List(history_request) = &requests[1] else { panic!("not a list") };
        assert_eq!(history_request[0], Value::Sym(Sym::intern("front_history")));
        assert_eq!(history_request[1], btc().value(), "the dict of the listing the key names");
    }

    /// A key the front does not list is an error naming it, with no request for bars.
    #[tokio::test]
    async fn a_key_the_front_does_not_list_is_refused() {
        let (port, server) = serve_one(listing_table());
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        let error = history.fetch("AAPL US Equity", Timeframe::H1, None, 500).await.unwrap_err();
        assert!(error.to_string().contains("does not serve AAPL US Equity"), "{error}");
        server.join().expect("server");
    }

    /// A listing's key is its symbol, its venue and the label of its kind.
    #[test]
    fn a_key_is_built_from_the_kind() {
        let listing = |kind: &str| Listing {
            id: "BFU/BTCUSDT".into(),
            venue: "BFU".into(),
            symbol: "BTCUSDT".into(),
            kind: kind.into(),
            base: "BTC".into(),
            quote: "USDT".into(),
            margin: String::new(),
            status: "active".into(),
            live: true,
            name: String::new(),
            group: String::new(),
            key: String::new(),
            listed_at: None,
            expires_at: None,
            delisted_at: None,
            first_bar: None,
            last_bar: None,
            intraday: None,
            quotes: None,
        };
        assert_eq!(listing("spot").alias().as_deref(), Some("BTCUSDT BFU Curncy"));
        assert_eq!(listing("perp").alias().as_deref(), Some("BTCUSDT BFU Perp"));
        assert_eq!(listing("future").alias().as_deref(), Some("BTCUSDT BFU Fut"));
        for kind in ["option", "index", "unknown", ""] {
            assert_eq!(listing(kind).alias(), None, "{kind:?} has no key");
        }
    }

    #[test]
    fn listing_rows_carry_their_fields_and_coverage_when_the_front_reports_it() {
        let mut columns = qualified(&[
            q("BFU/BTCUSDT", "BFU", "BTCUSDT", "perp", "BTC", "USDT", "USDT", "active", true),
            q("BFU/BTCUSDT_202609", "BFU", "BTCUSDT_202609", "future", "BTC", "USDT", "USDT", "active", false),
        ]);
        columns.push(("listing", Value::Timestamps(vec![0, 0])));
        columns.push(("expiry", Value::Timestamps(vec![i64::MIN, 843_048_000_000_000_000])));
        columns.push(("delisting", Value::Timestamps(vec![i64::MIN, 843_048_060_000_000_000])));
        columns.push(("first_bar", Value::Timestamps(vec![0, i64::MIN])));
        columns.push(("last_bar", Value::Timestamps(vec![843_048_000_000_000_000, 843_048_060_000_000_000])));
        let rows = decode_listings(&Value::table(columns).expect("table")).expect("rows");
        assert_eq!(
            rows,
            vec![
                Listing {
                    id: "BFU/BTCUSDT".into(),
                    venue: "BFU".into(),
                    symbol: "BTCUSDT".into(),
                    kind: "perp".into(),
                    base: "BTC".into(),
                    quote: "USDT".into(),
                    margin: "USDT".into(),
                    status: "active".into(),
                    live: true,
                    name: String::new(),
                    group: String::new(),
                    key: String::new(),
                    listed_at: Some(946_684_800),
                    expires_at: None,
                    delisted_at: None,
                    first_bar: Some(946_684_800),
                    last_bar: Some(1_789_732_800),
                    intraday: None,
                    quotes: None,
                },
                Listing {
                    id: "BFU/BTCUSDT_202609".into(),
                    venue: "BFU".into(),
                    symbol: "BTCUSDT_202609".into(),
                    kind: "future".into(),
                    base: "BTC".into(),
                    quote: "USDT".into(),
                    margin: "USDT".into(),
                    status: "active".into(),
                    live: false,
                    name: String::new(),
                    group: String::new(),
                    key: String::new(),
                    listed_at: Some(946_684_800),
                    expires_at: Some(1_789_732_800),
                    delisted_at: Some(1_789_732_860),
                    first_bar: None,
                    last_bar: Some(1_789_732_860),
                    intraday: None,
                    quotes: None,
                },
            ]
        );
    }

    #[test]
    fn a_front_that_reports_no_coverage_still_lists() {
        let rows = decode_listings(&listing_table()).expect("rows");
        assert_eq!(rows.len(), 3);
        assert_eq!((rows[0].first_bar, rows[0].last_bar), (None, None));
        assert_eq!((rows[0].listed_at, rows[0].expires_at, rows[0].delisted_at), (None, None, None));
        assert_eq!(rows[2].kind, "unknown");
    }

    #[test]
    fn a_reply_that_is_not_a_listing_table_is_refused() {
        // Without the qualified columns (an older front that answers aliases): not listings.
        let old = Value::table([
            ("id", Value::Strs(vec!["BFU/BTCUSDT".into()])),
            ("venue", syms(&["BFU"])),
            ("symbol", syms(&["BTCUSDT"])),
            ("alias", Value::Strs(vec!["BTCUSDT BFU Perp".into()])),
        ])
        .expect("table");
        assert!(decode_listings(&old).is_err(), "the kind column is required");
        assert!(decode_listings(&Value::Null).is_err());
        let mut columns =
            qualified(&[q("BFU/BTCUSDT", "BFU", "BTCUSDT", "perp", "BTC", "USDT", "USDT", "active", true)]);
        columns.retain(|(name, _)| *name != "live");
        assert!(decode_listings(&Value::table(columns).expect("table")).is_err(), "the live column is required");
    }

    #[test]
    fn describe_is_decoded() {
        let upstreams = Value::table([
            ("name", Value::Syms(vec![Sym::intern("bars")])),
            ("address", Value::Strs(vec!["127.0.0.1:5016".into()])),
            ("state", Value::Syms(vec![Sym::intern("up")])),
        ])
        .expect("table");
        let response = Value::Dict(
            Box::new(Value::Syms(vec![Sym::intern("service"), Sym::intern("functions"), Sym::intern("upstreams")])),
            Box::new(Value::List(vec![
                Value::Str("front".into()),
                Value::Syms(vec![Sym::intern("front_describe"), Sym::intern("front_listings")]),
                upstreams,
            ])),
        );
        assert_eq!(
            decode_describe(&response).expect("describe"),
            Describe {
                service: "front".into(),
                functions: vec!["front_describe".into(), "front_listings".into()],
                upstreams: vec![Upstream { name: "bars".into(), address: "127.0.0.1:5016".into(), state: "up".into() }],
            }
        );
        assert!(decode_describe(&page()).is_err(), "a history reply is not a describe");
    }

    #[tokio::test]
    async fn a_front_never_reached_serves_nothing() {
        let history = History::at(&format!("127.0.0.1:{}", free_port())).expect("address");
        assert!(!history.serves("BTCUSDT BFU Perp").await);
    }

    /// A front that goes away keeps its served keys, so its charts say it is unreachable instead
    /// of showing another source's bars under the same name.
    #[tokio::test]
    async fn a_front_that_goes_away_keeps_the_keys_it_served() {
        let (port, server) = serve_one(listing_table());
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        assert!(history.serves("BTCUSDT BFU Perp").await);
        server.join().expect("server");
        // Age the cache past its time to live, as a minute without a chart would.
        {
            let mut cache = history.served.lock().expect("served lock");
            let (_, served) = cache.clone().expect("served");
            *cache = Some((Instant::now() - KEYS_TTL - Duration::from_secs(1), served));
        }
        assert!(history.serves("BTCUSDT BFU Perp").await, "the stale answer stands when the front is away");
        assert!(!history.serves("AAPL US Equity").await);
    }
    /// The live-quotes table: a row with no last trade (null) or no trade time is left out, a null previous
    /// close is the last (no change), a row nobody asked for and a ragged table are refused.
    #[test]
    fn a_live_quotes_table_has_the_last_trade_and_the_previous_close() {
        let at = |s: i64| temporal::from_unix_nanos(s * 1_000_000_000).expect("in range");
        let table = |symbols: &[&str], last: Vec<f64>, prev: Vec<f64>, ts: Vec<i64>| {
            Value::table([
                ("venue", syms(&vec!["EQ"; symbols.len()])),
                ("symbol", syms(symbols)),
                ("last", Value::F64s(last)),
                ("prev_close", Value::F64s(prev)),
                ("last_ts", Value::Timestamps(ts)),
            ])
            .expect("table")
        };
        let eq = |symbol: &str| ListingRef { venue: "EQ".into(), symbol: symbol.into() };
        let refs = [eq("AAPL"), eq("SPY"), eq("MSFT"), eq("BRK.B")];
        let ok = table(
            &["AAPL", "SPY", "MSFT", "BRK.B"],
            vec![358.68, f64::NAN, 493.85, 581.22],
            vec![355.58, 716.74, f64::NAN, 579.13],
            vec![at(1000), at(1000), at(2000), i64::MIN],
        );
        let got = decode_live(&ok, &refs).expect("decoded");
        assert_eq!(got.iter().map(|r| r.listing.symbol.as_str()).collect::<Vec<_>>(), ["AAPL", "MSFT"]);
        assert_eq!((got[0].last, got[0].prev_close, got[0].ts), (358.68, 355.58, 1000));
        assert_eq!((got[1].last, got[1].prev_close), (493.85, 493.85), "no previous close: no change");
        let stray = table(&["ZZZ"], vec![1.0], vec![1.0], vec![at(1)]);
        assert!(decode_live(&stray, &refs).unwrap_err().to_string().contains("not asked for"));
        let ragged = Value::table([
            ("venue", syms(&["EQ"])),
            ("symbol", syms(&["AAPL"])),
            ("last", Value::F64s(vec![1.0, 2.0])),
            ("prev_close", Value::F64s(vec![1.0])),
            ("last_ts", Value::Timestamps(vec![at(1)])),
        ]);
        assert!(ragged.is_err() || decode_live(&ragged.expect("table"), &refs).is_err());
        assert_eq!(decode_live(&table(&[], vec![], vec![], vec![]), &refs).expect("empty").len(), 0);
    }

    /// Front-routed EQ and Treasury quotes stay with the front.
    #[tokio::test]
    async fn equity_venue_quotes_do_not_fall_back_to_the_provider() {
        let table = Value::table(qualified(&[
            qk("EQ/AAPL", "EQ", "AAPL", "equity", "US Equity", "Apple Inc", "Stocks"),
            qk("EQ/SPY", "EQ", "SPY", "etf", "US Equity", "SPDR S&P 500 ETF Trust", "Etfs"),
            qk("UST/US10Y", "UST", "US10Y", "yield", "Govt", "US Treasury 10 Year", "Rates"),
            qk("YH/SPX", "YH", "SPX", "index", "Index", "S&P 500 Index", "Americas"),
        ]))
        .expect("listings table");
        let (port, server) = serve_one(table);
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        for key in ["AAPL US Equity", "SPY US Equity", "US10Y Govt"] {
            assert!(history.quotes_from_front(key).await, "the quote of {key} is the front's");
        }
        assert!(!history.quotes_from_front("SPX Index").await);
        assert!(!history.quote_has_fallback("AAPL US Equity").await);
        assert!(!history.quote_has_fallback("SPY US Equity").await);
        assert!(!history.quote_has_fallback("US10Y Govt").await, "the providers have no Treasury source");
        server.join().expect("server");
    }

    /// `History::quotes` for stocks: one `front_quotes` call for the listings asked, the daily closes only for the
    /// sparkline, and in the order asked; a stock with no last trade has no quote, and a key the front does not
    /// serve is left out.
    #[tokio::test]
    async fn live_quotes_come_from_front_quotes_with_a_sparkline_from_the_daily_closes() {
        let at = |s: i64| temporal::from_unix_nanos(s * 1_000_000_000).expect("in range");
        let listings = Value::table(qualified(&[
            qk("EQ/AAPL", "EQ", "AAPL", "equity", "US Equity", "Apple Inc", "Stocks"),
            qk("EQ/SPY", "EQ", "SPY", "etf", "US Equity", "SPDR S&P 500 ETF Trust", "Etfs"),
        ]))
        .expect("listings table");
        let live = Value::table([
            ("venue", syms(&["EQ", "EQ"])),
            ("symbol", syms(&["AAPL", "SPY"])),
            ("last", Value::F64s(vec![358.68, f64::NAN])),
            ("prev_close", Value::F64s(vec![355.58, 716.74])),
            ("last_ts", Value::Timestamps(vec![at(1_795_000_000), i64::MIN])),
        ])
        .expect("live table");
        let closes = Value::table([
            ("venue", syms(&["EQ", "EQ", "EQ"])),
            ("symbol", syms(&["AAPL", "AAPL", "AAPL"])),
            ("ts", Value::Timestamps(vec![at(100), at(200), at(300)])),
            ("close", Value::F64s(vec![1.0, 2.0, 3.0])),
        ])
        .expect("closes table");
        let (port, server) = serve_many(vec![listings, live, closes]);
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        let keys: Vec<String> = ["SPY US Equity", "AAPL US Equity", "NOPE US Equity"].map(String::from).to_vec();
        let got = history.quotes(&keys).await.expect("quotes").quotes;
        assert_eq!(got.len(), 1, "SPY has no last trade, NOPE is not served");
        assert_eq!(got[0].symbol, "AAPL US Equity");
        assert_eq!((got[0].last, got[0].prev_close, got[0].ts), (358.68, 355.58, 1_795_000_000));
        assert_eq!(got[0].spark, vec![1.0, 2.0, 3.0]);
        let requests = server.join().expect("server");
        let Value::List(call) = &requests[1] else { panic!("the second request is a call: {:?}", requests[1]) };
        assert_eq!(call[0], Value::Sym(Sym::intern("front_quotes")));
        let Value::List(asked) = &call[1] else { panic!("listings asked") };
        assert_eq!(asked.len(), 2, "the two served listings, not the unserved key");
    }
    /// A crypto venue's listing has the headlines of its base asset, which the front qualifies; a stock or an
    /// unqualified listing is not one.
    #[test]
    fn headlines_of_a_crypto_listing_are_asked_by_listing() {
        let served = Served::from_rows(decode_listings(&listing_table()).expect("rows"));
        let base = |key: &str| crypto_listing(served.listing(key)).map(|listing| listing.base.clone());
        assert_eq!(base("BTCUSDT BFU Perp").as_deref(), Some("BTC"));
        assert_eq!(base("BTCUSDT BIN Curncy").as_deref(), Some("BTC"));
        assert_eq!(base("AAPL US Equity"), None);
        assert_eq!(coin_name("BTC"), "Bitcoin");
        assert_eq!(coin_name("ORCL"), "");
    }

    /// The front pushes nothing, so a chart follows it by asking: the newest bars come through the feed, and when a
    /// short page does not reach back to what the chart holds, a long one is asked for.
    #[tokio::test]
    async fn a_followed_chart_gets_newer_bars_and_fills_a_gap() {
        let at = |s: i64| temporal::from_unix_nanos(s * 1_000_000_000).expect("in range");
        let bars = |opens: &[i64]| {
            let prices: Vec<f64> = opens.iter().map(|&s| s as f64).collect();
            let table = Value::table([
                ("ts", Value::Timestamps(opens.iter().map(|&s| at(s)).collect())),
                ("open", Value::F64s(prices.clone())),
                ("high", Value::F64s(prices.clone())),
                ("low", Value::F64s(prices.clone())),
                ("close", Value::F64s(prices.clone())),
                ("volume", Value::F64s(prices)),
            ])
            .expect("bars table");
            Value::Dict(
                Box::new(Value::Syms(vec![Sym::intern("listing"), Sym::intern("bars")])),
                Box::new(Value::List(vec![Value::Str("BIN/BTCUSDT".into()), table])),
            )
        };
        let listings = listing_table();
        // The short page starts after the chart's latest bar (60): the long one is asked for.
        let (port, server) =
            serve_many(vec![listings, bars(&[180, 240, 300]), bars(&[0, 60, 120, 180, 240, 300])]);
        let history = Arc::new(History::at(&format!("127.0.0.1:{port}")).expect("address"));
        assert!(history.serves("BTCUSDT BIN Curncy").await);
        let mut feed = history.follow_every("BTCUSDT BIN Curncy".into(), Timeframe::M1, 60, Duration::from_millis(10), None);
        for expected in [60, 120, 180, 240, 300] {
            assert_eq!(feed.recv().await.expect("a bar").ts, expected);
        }
        drop(feed);
        assert_eq!(server.join().expect("server").len(), 3);
    }

    /// A stand-in for the front and its quotes service in one process: it advertises itself as the stream, answers a
    /// subscription with one tick and publishes another every 100 ms.
    fn stream_stub(port: u16) -> String {
        format!(
            "(set front_describe (fn [] (dict ['service 'functions 'upstreams] (list \"front\" ['front_stream] \
              (table [name address state] (list (as 'SYM []) (as 'STR []) (as 'SYM [])))))))\n\
             (set front_stream (fn [] (dict ['address] (list \"127.0.0.1:{port}\"))))\n\
             (set tick (fn [px at] (table [venue symbol last last_ts bid ask quote_ts observed] \
              (list ['BIN] ['BTCUSDT] (concat (as 'F64 []) px) (concat (as 'TIMESTAMP []) at) [0Nf] [101.5] \
                    (as 'TIMESTAMP [0Np]) (concat (as 'TIMESTAMP []) at)))))\n\
             (set quote_stream_sub (fn [refs] (do (.mc.sub \"quote.heartbeat\") (.mc.sub \"quote.BIN.BTCUSDT\") \
              (tick 100.0 2026.01.01D00:00:00.000000000))))\n\
             (.time.timer.set 100 0 (fn [t] (do (.mc.pub \"quote.heartbeat\" 'up) \
              (.mc.pub \"quote.BIN.BTCUSDT\" (tick 101.0 2026.01.01D00:00:01.000000000)))))\n"
        )
    }

    #[tokio::test]
    async fn pushed_ticks_follow_the_snapshot_of_a_subscription() {
        let port = free_port();
        let Some(_server) = stub_server_on(&stream_stub(port), port) else {
            eprintln!("skipping: rayforce is not on PATH");
            return;
        };
        let history = Arc::new(History::at(&format!("127.0.0.1:{port}")).expect("address"));
        let rows = decode_listings(&listing_table()).expect("listings");
        *history.served.lock().expect("served lock") = Some((Instant::now(), Arc::new(Served::from_rows(rows))));
        // The listing table's BIN spot row, made live from the front.
        {
            let mut served = history.served.lock().expect("served lock");
            let (_, table) = served.as_mut().expect("served");
            Arc::get_mut(table).expect("sole").live.insert("BTCUSDT BIN Curncy".into());
        }
        let keys = ["BTCUSDT BIN Curncy".to_string()];
        let mut feed = history.stream(&keys).await.expect("a stream");
        let first = tokio::time::timeout(Duration::from_secs(5), feed.recv()).await.expect("in time").expect("held");
        let start = 1_767_225_600;
        assert_eq!(
            (first.symbol.as_str(), first.last, first.bid, first.ask, first.quoted),
            ("BTCUSDT BIN Curncy", Some((100.0, start)), None, Some(101.5), None)
        );
        let next = tokio::time::timeout(Duration::from_secs(5), feed.recv()).await.expect("in time").expect("pushed");
        assert_eq!(next.last, Some((101.0, start + 1)));
        assert!(history.stream(&["AAPL US Equity".to_string()]).await.is_none(), "not a listing it holds");
    }

    #[test]
    fn a_tick_replaces_only_what_it_is_newer_than() {
        let polled = Quote {
            source: Some("Rayforce front".into()),
            symbol: "BTCUSDT BIN Curncy".into(),
            last: 90.0,
            prev_close: 80.0,
            ts: 100,
            spark: vec![1.0],
            detail: None,
        };
        let tick = Tick { symbol: polled.symbol.clone(), last: Some((95.0, 101)), bid: Some(94.0), ask: Some(96.0), quoted: Some(101), observed: Some(102) };
        let mut quote = polled.clone();
        tick.apply(&mut quote);
        assert_eq!((quote.last, quote.ts, quote.prev_close), (95.0, 101, 80.0));
        assert_eq!(quote.spark, [1.0]);
        let detail = quote.detail.clone().expect("detail");
        assert_eq!((detail.bid, detail.ask, detail.observed), (Some(94.0), Some(96.0), Some(102)));
        // A poll that has moved on is not taken back.
        let mut later = Quote { ts: 200, last: 99.0, ..polled };
        tick.apply(&mut later);
        assert_eq!((later.last, later.ts), (99.0, 200));
    }

    #[test]
    fn a_pushed_trade_moves_only_the_bar_it_belongs_to() {
        let mut bar = Bar { ts: 60, open: 10.0, high: 11.0, low: 9.0, close: 10.0, volume: 5.0 };
        assert!(trade_into(&mut bar, Timeframe::M1, 12.0, 61));
        assert_eq!((bar.open, bar.high, bar.low, bar.close, bar.volume), (10.0, 12.0, 9.0, 12.0, 5.0));
        assert!(!trade_into(&mut bar, Timeframe::M1, 1.0, 59), "an older interval");
        assert!(!trade_into(&mut bar, Timeframe::M1, 1.0, 120), "the next interval");
        assert!(past(&bar, Timeframe::M1, 120));
        assert!(!trade_into(&mut bar, Timeframe::W1, 1.0, 61));
        assert_eq!(bar.close, 12.0);
    }

    /// An error value from the front (an upstream is away, a request refused) is an error with the front's own
    /// message, not a table to be read.
    #[test]
    fn an_error_reply_carries_the_fronts_message() {
        let error = answered(Value::Error { code: "error".into(), message: "the quotes service is not reachable at 10.0.0.1:5020".into() })
            .unwrap_err()
            .to_string();
        assert!(error.contains("the front answered error") && error.contains("not reachable at 10.0.0.1:5020"), "{error}");
        let table = Value::table([("venue", syms(&["UST"]))]).expect("table");
        assert!(answered(table).is_ok(), "a table is an answer");
    }

    /// The quotes service being away costs the stocks' quotes, not the yields': the yield's quote (daily closes)
    /// is still answered, and the front's message comes beside it.
    #[tokio::test]
    async fn a_failing_live_part_does_not_take_a_yields_quote_with_it() {
        let at = |s: i64| temporal::from_unix_nanos(s * 1_000_000_000).expect("in range");
        let listings = Value::table(qualified(&[
            qk("EQ/AAPL", "EQ", "AAPL", "equity", "US Equity", "Apple Inc", "Stocks"),
            qk("UST/US10Y", "UST", "US10Y", "yield", "Govt", "US Treasury 10 Year", "Rates"),
        ]))
        .expect("listings table");
        let closes = Value::table([
            ("venue", syms(&["UST", "UST"])),
            ("symbol", syms(&["US10Y", "US10Y"])),
            ("ts", Value::Timestamps(vec![at(100), at(200)])),
            ("close", Value::F64s(vec![4.85, 4.94])),
        ])
        .expect("closes table");
        let away = Value::Error { code: "error".into(), message: "the quotes service is not reachable at 127.0.0.1:5020".into() };
        let (port, server) = serve_many(vec![listings, closes, away]);
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        let keys: Vec<String> = ["AAPL US Equity", "US10Y Govt"].map(String::from).to_vec();
        let got = history.quotes(&keys).await.expect("quotes");
        assert_eq!(got.quotes.iter().map(|q| q.symbol.as_str()).collect::<Vec<_>>(), ["US10Y Govt"]);
        assert_eq!((got.quotes[0].last, got.quotes[0].prev_close), (4.94, 4.85));
        let failed = got.failed.expect("the live part failed");
        assert!(failed.contains("not reachable at 127.0.0.1:5020"), "{failed}");
        server.join().expect("server");
    }
}
