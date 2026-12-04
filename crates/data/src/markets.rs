//! Routes built-in market data requests.
//!
//! | class | history | quotes |
//! |---|---|---|
//! | Crypto | Rayforce front | Rayforce front |
//! | Govt | the Rayforce front (daily and wider); Yahoo `^TNX` etc. intraday | the Rayforce front |
//! | Equity/ETF | Yahoo | Yahoo spark |
//! | FX/Index/Comdty | Yahoo (`EURUSD=X`, `^GSPC`, `CL=F`) | Yahoo spark |
//! | HIP-3 perps (`xyz:AAPL`) | — | — |
//!
//! No source streams: live ticks will arrive over IPC from the Rayforce service.
//! HIP-3 perps have no built-in provider.

use anyhow::{Result, bail};
use async_trait::async_trait;
use tr_core::{AssetClass, Bar, Security, Timeframe, catalog};

use crate::yahoo::{YahooProvider, yahoo_symbol};
use crate::{MarketData, NewsItem, OptionChain, Quote, SearchHit, YieldCurves, perp_unsupported, security};

pub struct Markets {
    yahoo: YahooProvider,
}

impl Markets {
    pub fn new() -> Result<Self> {
        Ok(Self { yahoo: YahooProvider::new()? })
    }
}

#[async_trait]
impl MarketData for Markets {
    fn name(&self) -> &str {
        "yahoo"
    }

    async fn history(&self, symbol: &str, tf: Timeframe, end: Option<i64>, limit: usize) -> Result<Vec<Bar>> {
        self.sourced_history(symbol, tf, end, limit).await.map(|(bars, _)| bars)
    }

    async fn sourced_history(
        &self, symbol: &str, tf: Timeframe, end: Option<i64>, limit: usize,
    ) -> Result<(Vec<Bar>, String)> {
        let sec = security(symbol);
        let bars = match sec.class {
            AssetClass::Perp => Err(perp_unsupported(symbol)),
            AssetClass::Govt if tf.is_intraday() => match catalog::by_security(&sec).and_then(|l| l.yahoo) {
                Some(y) => self.yahoo.history(y, tf, end, limit).await,
                None => bail!("intraday yields are not available for {}; use D, W or M", sec.ticker),
            },
            // The front supplies crypto candles and daily or wider Treasury yields.
            AssetClass::Crypto | AssetClass::Govt => bail!(
                "{} is served by the Rayforce front (data.rayforce in prefs.toml), which is not configured or does not list it",
                sec.key()
            ),
            _ => self.yahoo.history(&yahoo_symbol(&sec), tf, end, limit).await,
        }?;
        Ok((bars, "Yahoo Finance".into()))
    }

    async fn quotes(&self, symbols: &[String]) -> Result<Vec<Quote>> {
        let listings: Vec<_> = symbols
            .iter()
            .filter_map(|key| {
                let sec = security(key);
                match sec.class {
                    AssetClass::Crypto | AssetClass::Perp | AssetClass::Govt => None,
                    _ => Some((key, yahoo_symbol(&sec))),
                }
            })
            .collect();
        if listings.is_empty() {
            return Ok(Vec::new());
        }
        let yahoo_symbols: Vec<_> = listings.iter().map(|(_, symbol)| symbol.clone()).collect();
        let quotes = self.yahoo.quotes(&yahoo_symbols).await?;
        Ok(listings
            .into_iter()
            .filter_map(|(key, symbol)| {
                quotes.iter().find(|q| q.symbol == symbol).map(|q| Quote { symbol: key.clone(), ..q.clone() })
            })
            .collect())
    }

    async fn search(&self, query: &str) -> Result<Vec<SearchHit>> {
        self.yahoo.search(query).await
    }

    async fn news(&self, symbol: Option<&str>) -> Result<Vec<NewsItem>> {
        let q = match symbol.map(security) {
            Some(sec) => match sec.class {
                // Yahoo has no crypto headlines, and there is no other built-in source: none.
                AssetClass::Crypto => return Ok(Vec::new()),
                // A linked perp shares its underlying's headlines.
                AssetClass::Perp => match tr_core::perps::link_for(&sec.ticker) {
                    Some(l) => yahoo_symbol(&security(l.underlying)),
                    None => return Ok(Vec::new()),
                },
                AssetClass::Govt => catalog::by_security(&sec).and_then(|l| l.yahoo).unwrap_or("^TNX").to_string(),
                _ => yahoo_symbol(&sec),
            },
            None => "stock market".into(),
        };
        self.yahoo.news(&q).await
    }

    /// Listed options on US equities, ETFs and indices (Yahoo).
    async fn options(&self, symbol: &str, expiration: Option<i64>) -> Result<OptionChain> {
        let sec = security(symbol);
        match sec.class {
            AssetClass::Equity | AssetClass::Etf | AssetClass::Index => {
                let y = yahoo_symbol(&sec);
                // Yahoo lists S&P 500 index options under ^SPX, not the ^GSPC quote symbol.
                let y = if y == "^GSPC" { "^SPX".to_string() } else { y };
                self.yahoo.options(&y, expiration).await
            }
            _ => bail!("listed options are available for US equities, ETFs and indices, not {}", sec.key()),
        }
    }

    async fn order_book(&self, symbol: &str, _depth: usize) -> Result<crate::OrderBook> {
        let sec = security(symbol);
        if sec.class == AssetClass::Crypto {
            bail!("The Rayforce front does not serve a live order book for {}", sec.key());
        }
        bail!("no free public order book for {}", sec.key())
    }

    async fn yield_curves(&self) -> Result<YieldCurves> {
        bail!("the Treasury curve comes from the Rayforce front (data.rayforce in prefs.toml), which is not configured")
    }
}

/// Market key for a security (convenience for callers holding a [`Security`]).
pub fn key(sec: &Security) -> String {
    sec.key()
}
