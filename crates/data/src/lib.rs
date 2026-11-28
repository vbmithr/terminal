//! Market data behind a pluggable [`MarketData`] trait, addressed by Bloomberg-style
//! market keys (`AAPL US Equity`, `BTCUSD Curncy`, `US10Y Govt`, `CL1 Comdty`, `SPX Index`).
//!
//! Provider selection ([`from_env`]):
//! - `TR_PROVIDER=sample` forces deterministic sample data (fully offline, with simulated
//!   live ticks).
//! - Otherwise [`markets::Markets`] routes each asset class to a free source: Binance public
//!   REST (Coinbase as fallback) for crypto, the Rayforce front (not a built-in
//!   provider) for US Treasury yields, Yahoo Finance for FX, indices, futures, ETFs and stocks.
//!   (Alpaca's stock data comes through the Rayforce front, not from a built-in provider.)
//!
//! The router is wrapped in [`Fallback`]. A source that fails is an error the interface shows:
//! bars, quotes and the yield curve are never replaced by generated ones, since they carry no
//! mark of being generated. Option chains and order books, which do carry one
//! (`simulated`), may be simulated where no real one exists.
//!
//! The browser build (`wasm32`) can only reach sources that allow cross-origin requests:
//! [`for_browser`] serves crypto market data through [`web::WebMarkets`] and, by an explicit
//! choice ([`Fallback::with_sample_bars`]), sample data for the rest.
//!
//! Live ticks will come over IPC from the Rayforce service, not from these HTTP sources: only
//! the offline sample provider simulates them ([`MarketData::live`]).

#[cfg(not(target_arch = "wasm32"))]
pub mod crypto;
#[cfg(not(target_arch = "wasm32"))]
pub mod markets;
pub mod rss;
pub mod rt;
pub mod sample;
#[cfg(not(target_arch = "wasm32"))]
pub mod web;
#[cfg(not(target_arch = "wasm32"))]
pub mod yahoo;

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tr_core::{AssetClass, Bar, Security, Timeframe, catalog};

/// Latest quote for a symbol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Quote {
    pub symbol: String,
    pub last: f64,
    pub prev_close: f64,
    pub ts: i64,
    /// Recent daily closes (oldest first) for sparklines; may be empty.
    #[serde(default)]
    pub spark: Vec<f64>,
    /// What a live source says beyond the last trade; `None` for a quote that is only a last and a previous close
    /// (the providers', a yield's).
    #[serde(default)]
    pub detail: Option<QuoteDetail>,
}

/// What the Rayforce front says of a live quote beyond its last trade: the best bid and ask with their sizes, the
/// session so far, the source's volume, when the service last heard of the listing, and what the source is. Every part
/// is optional: a part the source did not report is `None`, never a made-up value (Yahoo has no bid or ask, an index no
/// volume to speak of).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuoteDetail {
    pub bid: Option<f64>,
    pub bid_size: Option<i64>,
    pub ask: Option<f64>,
    pub ask_size: Option<i64>,
    /// Unix seconds: when the bid and ask were quoted. They are the book's at that time, not now's: after the close
    /// the free feed's are stale, which this makes visible.
    pub quoted: Option<i64>,
    pub open: Option<f64>,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub volume: Option<i64>,
    /// Unix seconds: when the service last heard of the listing (not when it last traded).
    pub observed: Option<i64>,
    /// The source's feed (`iex`, `yahoo`), empty when not said.
    pub feed: String,
    /// By how many seconds the source lags real time, as configured; `None` when not said.
    pub delay_s: Option<i64>,
}

impl QuoteDetail {
    /// The detail as lines of text for a tooltip or the command line, with `decimals` places for prices and `now`
    /// (Unix seconds) to say how long ago the service heard of the listing. A part that is absent leaves no line
    /// and no placeholder; a bid with no ask is shown as it is.
    pub fn lines(&self, decimals: usize, now: i64) -> Vec<String> {
        let price = |p: f64| format!("{p:.decimals$}");
        let side = |label: &str, p: Option<f64>, size: Option<i64>| {
            p.map(|p| match size {
                Some(n) => format!("{label} {} × {}", price(p), grouped(n)),
                None => format!("{label} {}", price(p)),
            })
        };
        let mut out = Vec::new();
        let book: Vec<String> = [side("Bid", self.bid, self.bid_size), side("Ask", self.ask, self.ask_size)]
            .into_iter()
            .flatten()
            .collect();
        if !book.is_empty() {
            let when = self.quoted.map(|q| format!("   ({})", ago((now - q).max(0))));
            out.push(format!("{}{}", book.join("   "), when.unwrap_or_default()));
        }
        let session: Vec<String> = [("Open", self.open), ("High", self.high), ("Low", self.low)]
            .into_iter()
            .filter_map(|(label, v)| v.map(|v| format!("{label} {}", price(v))))
            .collect();
        if !session.is_empty() {
            out.push(session.join("   "));
        }
        // A zero volume is a source with none to report (FX, an index): not a session that traded nothing.
        if let Some(v) = self.volume.filter(|v| *v > 0) {
            // The free IEX feed's volume is IEX's own, a few per cent of the market's: say so, never present it as the market's.
            let note = if self.feed.eq_ignore_ascii_case("iex") { " (IEX only, a few % of the market)" } else { "" };
            out.push(format!("Volume {}{note}", grouped(v)));
        }
        let mut source = Vec::new();
        if !self.feed.is_empty() {
            source.push(format!("feed {}", self.feed));
        }
        if let Some(delay) = self.delay_s.filter(|d| *d > 0) {
            source.push(format!("delayed {delay} s"));
        }
        if let Some(seen) = self.observed {
            source.push(format!("heard {}", ago((now - seen).max(0))));
        }
        if !source.is_empty() {
            out.push(source.join(" · "));
        }
        out
    }
}

/// An integer with thousands separators (`770,828`).
fn grouped(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// `3 s ago`, `5 min ago`, `2 h ago`.
fn ago(seconds: i64) -> String {
    match seconds {
        0..=89 => format!("{seconds} s ago"),
        90..=5399 => format!("{} min ago", (seconds + 30) / 60),
        _ => format!("{} h ago", (seconds + 1800) / 3600),
    }
}

/// A symbol-search result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub key: String,
    pub name: String,
    pub class: AssetClass,
    pub exchange: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub ticker: String,
    pub tenor_years: f64,
    pub yield_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct YieldCurve {
    /// Observation date (Unix seconds, midnight UTC).
    pub ts: i64,
    pub points: Vec<CurvePoint>,
}

impl YieldCurve {
    pub fn get(&self, ticker: &str) -> Option<f64> {
        self.points.iter().find(|p| p.ticker == ticker).map(|p| p.yield_pct)
    }
}

/// The US Treasury curve now, about a month ago and about a year ago.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct YieldCurves {
    pub current: YieldCurve,
    pub month_ago: Option<YieldCurve>,
    pub year_ago: Option<YieldCurve>,
}

/// A news headline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewsItem {
    pub title: String,
    pub publisher: String,
    pub link: String,
    /// Publication time (Unix seconds).
    pub ts: i64,
    /// Related tickers as reported by the source.
    #[serde(default)]
    pub tickers: Vec<String>,
}

/// One side's price level: (price, size).
pub type Level = (f64, f64);

/// Top of the order book: bids descending, asks ascending.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderBook {
    pub symbol: String,
    pub bids: Vec<Level>,
    pub asks: Vec<Level>,
    /// Venue the book came from (e.g. "Binance").
    pub source: String,
    /// True when the book is synthetic (sample mode or no public book for this market).
    pub simulated: bool,
}

impl OrderBook {
    pub fn mid(&self) -> Option<f64> {
        Some((self.bids.first()?.0 + self.asks.first()?.0) / 2.0)
    }

    pub fn spread(&self) -> Option<f64> {
        Some(self.asks.first()?.0 - self.bids.first()?.0)
    }

    /// Bucket levels to multiples of `tick` (bids round down, asks up), summing sizes.
    pub fn grouped(&self, tick: f64) -> OrderBook {
        if tick <= 0.0 {
            return self.clone();
        }
        let group = |levels: &[Level], up: bool| {
            let mut out: Vec<Level> = Vec::new();
            for &(p, q) in levels {
                let b = if up { (p / tick).ceil() } else { (p / tick).floor() } * tick;
                match out.last_mut() {
                    Some(last) if (last.0 - b).abs() < tick * 1e-6 => last.1 += q,
                    _ => out.push((b, q)),
                }
            }
            out
        };
        OrderBook { bids: group(&self.bids, false), asks: group(&self.asks, true), ..self.clone() }
    }
}

/// One listed option.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionContract {
    pub contract: String,
    pub strike: f64,
    pub last: Option<f64>,
    pub change: Option<f64>,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    pub volume: Option<u64>,
    pub open_interest: Option<u64>,
    /// Annualised implied volatility (0.25 = 25%).
    pub iv: Option<f64>,
    pub in_the_money: bool,
}

impl OptionContract {
    pub fn mid(&self) -> Option<f64> {
        match (self.bid, self.ask) {
            (Some(b), Some(a)) if b > 0.0 && a > 0.0 => Some((a + b) / 2.0),
            _ => self.last,
        }
    }
}

/// Calls and puts for one expiration, plus the other listed expirations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionChain {
    pub underlying: String,
    pub spot: f64,
    /// Continuous dividend yield used for greeks.
    pub dividend_yield: f64,
    /// All listed expirations (Unix seconds, ascending).
    pub expirations: Vec<i64>,
    /// The expiration shown.
    pub expiration: i64,
    pub calls: Vec<OptionContract>,
    pub puts: Vec<OptionContract>,
    /// Quote time (Unix seconds).
    pub ts: i64,
    pub source: String,
    /// Synthetic chain (offline sample mode or no source).
    pub simulated: bool,
}

/// Live bar updates for one symbol and timeframe: each message is the latest state of
/// the current (possibly still forming) bar, or, after an outage, an older bar that fills the
/// gap ([`tr_core::Series::apply_live`] slots it in). The feed stops when the receiver is
/// dropped.
pub type LiveFeed = mpsc::Receiver<Bar>;

/// Pick curve snapshots from per-date rows: latest, nearest at or before -30d and -365d.
pub fn pick_curves(mut rows: Vec<YieldCurve>) -> Option<YieldCurves> {
    rows.retain(|r| !r.points.is_empty());
    rows.sort_by_key(|r| r.ts);
    let current = rows.last()?.clone();
    let at = |days: i64| rows.iter().rev().find(|r| r.ts <= current.ts - days * 86_400).cloned();
    Some(YieldCurves { month_ago: at(30), year_ago: at(365), current })
}

impl Quote {
    /// The lines of the quote's detail (bid and ask, the session, the volume, the source), empty when it has none.
    pub fn detail_lines(&self, decimals: usize, now: i64) -> Vec<String> {
        self.detail.as_ref().map(|d| d.lines(decimals, now)).unwrap_or_default()
    }

    pub fn change(&self) -> f64 {
        self.last - self.prev_close
    }

    pub fn change_pct(&self) -> f64 {
        if self.prev_close == 0.0 { 0.0 } else { self.change() / self.prev_close * 100.0 }
    }
}

/// A source of historical bars and quotes.
#[async_trait]
pub trait MarketData: Send + Sync {
    /// Short provider name shown in the status bar.
    fn name(&self) -> &str;

    /// Up to `limit` bars at `tf` ending at or before `end` (Unix seconds; `None` = now),
    /// ascending by time. Paging older history means calling again with `end` set to the
    /// oldest bar already held.
    async fn history(&self, symbol: &str, tf: Timeframe, end: Option<i64>, limit: usize) -> Result<Vec<Bar>>;

    /// Latest quotes for `symbols`. The default derives them from daily history.
    async fn quotes(&self, symbols: &[String]) -> Result<Vec<Quote>> {
        let mut out = Vec::with_capacity(symbols.len());
        for s in symbols {
            let bars = self.history(s, Timeframe::D1, None, 2).await?;
            if let Some(last) = bars.last() {
                let prev = if bars.len() > 1 { bars[bars.len() - 2].close } else { last.open };
                out.push(Quote { symbol: s.clone(), last: last.close, prev_close: prev, ts: last.ts, spark: vec![], detail: None });
            }
        }
        Ok(out)
    }

    /// Stream live updates of the current bar, if the source simulates them. The network
    /// sources return `None`: the app will take live ticks from the Rayforce IPC feed instead.
    fn live(&self, _symbol: &str, _tf: Timeframe) -> Option<LiveFeed> {
        None
    }

    /// Search securities beyond the built-in catalog (network sources).
    async fn search(&self, _query: &str) -> Result<Vec<SearchHit>> {
        Ok(Vec::new())
    }

    /// Recent headlines for a market key, or general market news for `None`.
    async fn news(&self, _symbol: Option<&str>) -> Result<Vec<NewsItem>> {
        Ok(Vec::new())
    }

    /// Option chain for one expiration (`None` = nearest).
    async fn options(&self, symbol: &str, _expiration: Option<i64>) -> Result<OptionChain> {
        anyhow::bail!("no options data for {symbol}")
    }

    /// Top `depth` levels of the order book, where a public book exists.
    async fn order_book(&self, symbol: &str, _depth: usize) -> Result<OrderBook> {
        anyhow::bail!("no public order book for {symbol}")
    }

    /// The US Treasury curve. The default assembles it from each tenor's daily history.
    async fn yield_curves(&self) -> Result<YieldCurves> {
        let tenors = catalog::treasury_curve();
        let mut by_tenor = Vec::new();
        for l in &tenors {
            by_tenor.push((l, self.history(&l.key(), Timeframe::D1, None, 400).await?));
        }
        let mut dates: Vec<i64> = by_tenor.iter().flat_map(|(_, b)| b.iter().map(|x| x.ts)).collect();
        dates.sort_unstable();
        dates.dedup();
        let rows = dates
            .into_iter()
            .map(|ts| YieldCurve {
                ts,
                points: by_tenor
                    .iter()
                    .filter_map(|(l, bars)| {
                        let b = bars.iter().rev().find(|b| b.ts <= ts)?;
                        Some(CurvePoint { ticker: l.ticker.into(), tenor_years: l.tenor_years?, yield_pct: b.close })
                    })
                    .collect(),
            })
            .collect();
        pick_curves(rows).ok_or_else(|| anyhow::anyhow!("no Treasury curve data"))
    }
}

pub type Provider = Arc<dyn MarketData>;

/// Serves from `primary`. Where the answer carries its own mark of being simulated (an option
/// chain, an order book), a failing source may be replaced by a simulation. Bars, quotes and the
/// yield curve carry none, so by default a failing source is an error, never generated data:
/// `DOGEEE` is not a market and must not draw as one.
pub struct Fallback<P> {
    primary: P,
    sample: sample::SampleProvider,
    name: String,
    /// Whether bars, quotes and the yield curve may be replaced by generated ones. Only the
    /// browser build, where most sources are blocked, says yes.
    sample_bars: bool,
}

impl<P: MarketData> Fallback<P> {
    pub fn new(primary: P) -> Self {
        let name = primary.name().to_string();
        Self { primary, sample: sample::SampleProvider::default(), name, sample_bars: false }
    }

    /// Also replace failing bars, quotes and yield curves by generated ones, which nothing on
    /// the chart marks as generated.
    pub fn with_sample_bars(mut self) -> Self {
        self.sample_bars = true;
        self
    }
}

#[async_trait]
impl<P: MarketData> MarketData for Fallback<P> {
    fn name(&self) -> &str {
        &self.name
    }

    async fn history(&self, symbol: &str, tf: Timeframe, end: Option<i64>, limit: usize) -> Result<Vec<Bar>> {
        match self.primary.history(symbol, tf, end, limit).await {
            Ok(b) => Ok(b),
            // Paging older history: never splice sample bars onto real ones. Perps never get them.
            Err(e) if !self.sample_bars || end.is_some() || is_perp(symbol) => Err(e),
            Err(e) => {
                tracing::warn!("{} history {symbol} {tf} failed, using sample data: {e:#}", self.name);
                self.sample.history(symbol, tf, end, limit).await
            }
        }
    }

    async fn quotes(&self, symbols: &[String]) -> Result<Vec<Quote>> {
        match self.primary.quotes(symbols).await {
            // With sample bars allowed: if the primary produced nothing at all (offline), serve
            // sample quotes rather than an empty panel; partial results are never mixed with
            // synthetic prices. Perps are never filled in.
            Ok(mut q) => {
                let missing: Vec<String> =
                    symbols.iter().filter(|s| !is_perp(s) && !q.iter().any(|x| &x.symbol == *s)).cloned().collect();
                if self.sample_bars && !missing.is_empty() && q.is_empty() {
                    q.extend(self.sample.quotes(&missing).await.unwrap_or_default());
                }
                Ok(q)
            }
            Err(e) if !self.sample_bars => Err(e),
            Err(e) => {
                tracing::warn!("{} quotes failed, using sample data: {e:#}", self.name);
                let listed: Vec<String> = symbols.iter().filter(|s| !is_perp(s)).cloned().collect();
                self.sample.quotes(&listed).await
            }
        }
    }

    async fn search(&self, query: &str) -> Result<Vec<SearchHit>> {
        self.primary.search(query).await
    }

    async fn news(&self, symbol: Option<&str>) -> Result<Vec<NewsItem>> {
        self.primary.news(symbol).await
    }

    async fn options(&self, symbol: &str, expiration: Option<i64>) -> Result<OptionChain> {
        match self.primary.options(symbol, expiration).await {
            Ok(c) => Ok(c),
            Err(e) if is_perp(symbol) => Err(e),
            Err(e) => {
                tracing::warn!("{} options {symbol}: {e:#}; simulating", self.name);
                self.sample.options(symbol, expiration).await
            }
        }
    }

    /// Real books where the venue publishes one; otherwise a clearly flagged simulation.
    async fn order_book(&self, symbol: &str, depth: usize) -> Result<OrderBook> {
        match self.primary.order_book(symbol, depth).await {
            Ok(b) => Ok(b),
            Err(e) if is_perp(symbol) => Err(e),
            Err(e) => {
                tracing::debug!("{} order book {symbol}: {e:#}; simulating", self.name);
                self.sample.order_book(symbol, depth).await
            }
        }
    }

    async fn yield_curves(&self) -> Result<YieldCurves> {
        match self.primary.yield_curves().await {
            Ok(c) => Ok(c),
            Err(e) if !self.sample_bars => Err(e),
            Err(e) => {
                tracing::warn!("{} yield curve failed, using sample data: {e:#}", self.name);
                self.sample.yield_curves().await
            }
        }
    }
}

/// Resolve a market key or bare ticker.
pub fn security(symbol: &str) -> Security {
    Security::parse(symbol).unwrap_or_else(|| Security::equity(symbol))
}

/// Whether `symbol` is a HIP-3 perp (`xyz:AAPL`).
pub fn is_perp(symbol: &str) -> bool {
    tr_core::perps::is_perp(symbol)
}

/// Error for listings the built-in sources do not supply.
pub fn perp_unsupported(symbol: &str) -> anyhow::Error {
    anyhow::anyhow!("{symbol} is a HIP-3 perp with no configured market data source")
}

/// The built-in markets: the free sources. Shared by [`from_env`] and [`from_env_strict`].
#[cfg(not(target_arch = "wasm32"))]
fn markets_from_env() -> Result<markets::Markets> {
    // reqwest uses rustls; pin one crypto provider.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    markets::Markets::new()
}

/// Whether the environment asks for the sample provider (`TR_PROVIDER=sample`).
#[cfg(not(target_arch = "wasm32"))]
fn sample_requested() -> bool {
    std::env::var("TR_PROVIDER").is_ok_and(|p| p.eq_ignore_ascii_case("sample"))
}

/// Build the provider described in the crate docs from environment variables.
#[cfg(not(target_arch = "wasm32"))]
pub fn from_env() -> Provider {
    if sample_requested() {
        return Arc::new(sample::SampleProvider::default().with_live_ticks());
    }
    match markets_from_env() {
        Ok(m) => Arc::new(Fallback::new(m)),
        Err(_) => Arc::new(sample::SampleProvider::default().with_live_ticks()),
    }
}

/// The provider of [`from_env`] without its sample-data fallback: a symbol the sources do not
/// know, or a source that cannot be reached, is an error, never generated bars. For tools that
/// must not hide a failure. `TR_PROVIDER=sample` still asks for the sample provider, openly.
#[cfg(not(target_arch = "wasm32"))]
pub fn from_env_strict() -> Result<Provider> {
    if sample_requested() {
        return Ok(Arc::new(sample::SampleProvider::default().with_live_ticks()));
    }
    Ok(Arc::new(markets_from_env()?))
}

/// Use live crypto in the browser and sample data for other supported markets.
pub fn for_browser(offline: bool) -> Provider {
    if !offline {
        match web::WebMarkets::new() {
            Ok(markets) => return Arc::new(Fallback::new(markets).with_sample_bars()),
            Err(e) => tracing::warn!("crypto sources unavailable, using sample data: {e:#}"),
        }
    }
    Arc::new(sample::SampleProvider::default().with_live_ticks())
}

/// Keep at most `limit` bars ending at or before `end`.
pub(crate) fn clip(mut bars: Vec<Bar>, end: Option<i64>, limit: usize) -> Vec<Bar> {
    if let Some(end) = end {
        bars.retain(|b| b.ts < end);
    }
    if bars.len() > limit {
        bars.drain(..bars.len() - limit);
    }
    bars
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_quote_detail_says_what_is_there_and_nothing_else() {
        let full = QuoteDetail {
            bid: Some(358.5),
            bid_size: Some(2),
            ask: Some(358.7),
            ask_size: Some(1500),
            quoted: Some(1_000),
            open: Some(358.37),
            high: Some(359.49),
            low: Some(355.74),
            volume: Some(770_828),
            observed: Some(1_000),
            feed: "iex".into(),
            delay_s: Some(0),
        };
        assert_eq!(
            full.lines(2, 1_003),
            vec![
                "Bid 358.50 × 2   Ask 358.70 × 1,500   (3 s ago)",
                "Open 358.37   High 359.49   Low 355.74",
                "Volume 770,828 (IEX only, a few % of the market)",
                "feed iex · heard 3 s ago",
            ]
        );
        // An index from Yahoo: no bid, ask or sizes, a delay, a volume that is the source's own.
        let index = QuoteDetail {
            open: Some(7262.61),
            volume: Some(2_936_150_000),
            observed: Some(1_000),
            feed: "yahoo".into(),
            delay_s: Some(900),
            ..QuoteDetail::default()
        };
        assert_eq!(
            index.lines(2, 1_000 + 300),
            vec!["Open 7262.61", "Volume 2,936,150,000", "feed yahoo · delayed 900 s · heard 5 min ago"]
        );
        // A bid with no ask is shown as it is; nothing at all leaves no lines.
        let thin = QuoteDetail { bid: Some(1.0), ..QuoteDetail::default() };
        assert_eq!(thin.lines(2, 0), vec!["Bid 1.00"]);
        // A zero volume is none: FX and indices have no volume to report.
        let fx = QuoteDetail { volume: Some(0), open: Some(1.09), ..QuoteDetail::default() };
        assert_eq!(fx.lines(4, 0), vec!["Open 1.0900"]);
        assert!(QuoteDetail::default().lines(2, 0).is_empty());
        assert_eq!(grouped(-1_234_567), "-1,234,567");
        assert_eq!(grouped(12), "12");
    }

    use super::*;

    #[test]
    fn grouping_and_simulated_books() {
        let b = OrderBook {
            symbol: "X".into(),
            bids: vec![(100.4, 1.0), (100.1, 2.0), (99.7, 1.0)],
            asks: vec![(100.6, 1.0), (100.9, 3.0), (101.2, 1.0)],
            source: "t".into(),
            simulated: false,
        };
        let g = b.grouped(0.5);
        assert_eq!(g.bids, vec![(100.0, 3.0), (99.5, 1.0)]);
        assert_eq!(g.asks, vec![(101.0, 4.0), (101.5, 1.0)]);
        assert!((b.mid().unwrap() - 100.5).abs() < 1e-9);
        let s = sample::simulated_book("BTCUSD Curncy", 65_000.0, 20, 7);
        assert!(s.simulated && s.bids.len() > 10 && s.asks.len() > 10);
        assert!(s.bids[0].0 < 65_000.0 && s.asks[0].0 > 65_000.0);
        assert!(s.bids.windows(2).all(|w| w[0].0 > w[1].0));
        assert_eq!(s, sample::simulated_book("BTCUSD Curncy", 65_000.0, 20, 7));
        // Simulated option chains: sorted strikes around spot, sane prices, parity-ish.
        let now = 1_791_800_000;
        let c = sample::simulated_chain("AAPL US Equity", 230.0, None, now);
        assert!(c.simulated && c.expirations.len() >= 10 && c.expiration > now);
        assert!(c.expirations.windows(2).all(|w| w[0] < w[1]));
        assert!(c.calls.windows(2).all(|w| w[0].strike < w[1].strike));
        assert!(c.calls.iter().any(|k| k.strike < 230.0) && c.calls.iter().any(|k| k.strike > 230.0));
        let deep = c.calls.first().unwrap();
        assert!(deep.in_the_money && deep.mid().unwrap() > 230.0 - deep.strike - 1.0);
        let later = sample::simulated_chain("AAPL US Equity", 230.0, Some(c.expirations[5]), now);
        assert_eq!(later.expiration, c.expirations[5]);
    }

    struct Broken;

    #[async_trait]
    impl MarketData for Broken {
        fn name(&self) -> &str {
            "broken"
        }
        async fn history(&self, _: &str, _: Timeframe, _: Option<i64>, _: usize) -> Result<Vec<Bar>> {
            anyhow::bail!("offline")
        }
    }

    #[tokio::test]
    async fn the_browser_fallback_serves_sample_data() {
        let p = Fallback::new(Broken).with_sample_bars();
        let bars = p.history("AAPL", Timeframe::D1, None, 100).await.unwrap();
        assert_eq!(bars.len(), 100);
        let q = p.quotes(&["AAPL".into()]).await.unwrap();
        assert_eq!(q.len(), 1);
        // Paging must surface the error instead of mixing in synthetic bars.
        assert!(p.history("AAPL", Timeframe::D1, Some(bars[0].ts), 100).await.is_err());
        assert_eq!(p.name(), "broken");
    }

    /// A source that fails is an error, not generated bars: a mistyped ticker must not draw as a
    /// market. Only what carries its own mark of being simulated is simulated.
    #[tokio::test]
    async fn an_unreachable_source_is_an_error_not_generated_data() {
        let p = Fallback::new(Broken);
        let e = p.history("DOGEEE US Equity", Timeframe::D1, None, 100).await.unwrap_err();
        assert_eq!(format!("{e:#}"), "offline", "the source's own error reaches the interface");
        assert!(p.history("DOGEEE US Equity", Timeframe::D1, Some(1_700_000_000), 100).await.is_err());
        assert!(p.quotes(&["DOGEEE US Equity".into()]).await.is_err());
        assert!(p.yield_curves().await.is_err());
        // An option chain and an order book say they are simulated, so they may be.
        assert!(p.options("AAPL US Equity", None).await.unwrap().simulated);
        assert!(p.order_book("AAPL US Equity", 10).await.unwrap().simulated);
        assert_eq!(p.name(), "broken");
    }

    /// A HIP-3 perp without a configured provider has no sample substitute: no
    /// sample bars, quotes or books when a source fails, and none in offline sample mode.
    #[tokio::test]
    async fn perps_never_get_stand_in_data() {
        assert!(is_perp("xyz:AAPL") && is_perp("XYZ:aapl") && !is_perp("AAPL US Equity") && !is_perp("BTCUSD Curncy"));
        let p = Fallback::new(Broken).with_sample_bars();
        assert!(p.history("xyz:AAPL", Timeframe::D1, None, 10).await.is_err());
        assert!(p.order_book("xyz:AAPL", 10).await.is_err());
        let q = p.quotes(&["xyz:AAPL".into(), "AAPL US Equity".into()]).await.unwrap();
        assert_eq!(q.iter().map(|q| q.symbol.as_str()).collect::<Vec<_>>(), ["AAPL US Equity"]);
        let s = sample::SampleProvider::default().with_live_ticks();
        let e = s.history("xyz:AAPL", Timeframe::D1, None, 10).await.unwrap_err();
        assert!(format!("{e:#}").contains("no configured market data source"), "{e:#}");
        assert!(s.order_book("xyz:AAPL", 10).await.is_err() && s.live("xyz:AAPL", Timeframe::M1).is_none());
        let q = s.quotes(&["xyz:AAPL".into(), "AAPL US Equity".into()]).await.unwrap();
        assert_eq!(q.iter().map(|q| q.symbol.as_str()).collect::<Vec<_>>(), ["AAPL US Equity"]);
    }

    #[tokio::test]
    async fn default_yield_curve_from_history() {
        let c = sample::SampleProvider::at(1_790_000_000, 1_000).yield_curves().await.unwrap();
        assert_eq!(c.current.points.len(), 11);
        assert!(c.month_ago.is_some() && c.year_ago.is_some());
        assert!(c.current.get("US10Y").is_some_and(|y| y > 0.0 && y < 20.0));
    }

    #[test]
    fn curve_picking() {
        let row = |d: i64, y: f64| YieldCurve {
            ts: d * 86_400,
            points: vec![CurvePoint { ticker: "US10Y".into(), tenor_years: 10.0, yield_pct: y }],
        };
        let c = pick_curves(vec![row(400, 1.0), row(1, 9.0), row(370, 2.0), row(760, 3.0), row(800, 4.0)]).unwrap();
        assert_eq!(c.current.get("US10Y"), Some(4.0));
        assert_eq!(c.month_ago.unwrap().get("US10Y"), Some(3.0));
        assert_eq!(c.year_ago.unwrap().get("US10Y"), Some(1.0)); // latest at or before day 435
    }

    #[test]
    fn clip_respects_end_and_limit() {
        let bars: Vec<Bar> = (0..10).map(|i| Bar::new(i, 1.0, 1.0, 1.0, 1.0, 1.0)).collect();
        let c = clip(bars, Some(8), 3);
        assert_eq!(c.iter().map(|b| b.ts).collect::<Vec<_>>(), vec![5, 6, 7]);
    }

    #[test]
    fn quote_change() {
        let q = Quote { symbol: "X".into(), last: 110.0, prev_close: 100.0, ts: 0, spark: vec![], detail: None };
        assert_eq!(q.change(), 10.0);
        assert!((q.change_pct() - 10.0).abs() < 1e-9);
    }
}
