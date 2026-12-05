//! Securities across asset classes, addressed with Bloomberg-style market keys:
//! `AAPL US Equity`, `SPX Index`, `BTCUSD Curncy`, `EURUSD Curncy`, `US10Y Govt`, `CL1 Comdty`.
//! Hyperliquid HIP-3 perps keep the venue's own name, `xyz:AAPL` (see [`crate::perps`]).
//!
//! A crypto instrument on an exchange adds its venue in the market slot, as a pricing source
//! does in Bloomberg's: `BTCUSDT BIN Curncy` (spot), `BTCUSDT BFU Perp`, `BTCUSDT_260626 BFU Fut`.
//! The key names the kind of instrument, never what it tracks.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{catalog, perps};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AssetClass {
    Equity,
    Etf,
    Index,
    Fx,
    Crypto,
    Govt,
    Cmdty,
    /// A Hyperliquid HIP-3 perpetual (`xyz:AAPL`): its own instrument, never the listed one.
    Perp,
    /// A perpetual swap on an exchange venue (`BTCUSDT BFU Perp`). Until Hyperliquid's perps move
    /// to a venue of their own, this is a separate class from [`AssetClass::Perp`].
    Swap,
    /// A dated future on an exchange venue (`BTCUSDT_260626 BFU Fut`).
    Future,
}

/// The Bloomberg "yellow key" a security lives under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum YellowKey {
    Equity,
    Index,
    Curncy,
    Govt,
    Comdty,
    /// HIP-3 perps, which Bloomberg has no key for. Nothing typed parses to it: a perp is named
    /// by its venue key (`xyz:AAPL`), and `PERP` after a security is a function.
    Perp,
    /// A dated future on an exchange venue. Only read after a venue (`BTCUSDT_260626 BFU Fut`):
    /// without one, `FUT` stays the old spelling of the commodity key.
    Fut,
}

impl YellowKey {
    pub const ALL: [YellowKey; 7] = [
        YellowKey::Equity,
        YellowKey::Index,
        YellowKey::Curncy,
        YellowKey::Govt,
        YellowKey::Comdty,
        YellowKey::Perp,
        YellowKey::Fut,
    ];

    /// Accepts `<CRNCY>`, `CURNCY`, `crncy`, `CMDTY`, `COMDTY`, `GOVT`, `INDEX`, `EQUITY`, `EQ`, `ETF`.
    pub fn parse(s: &str) -> Option<Self> {
        let t = s.trim().trim_start_matches('<').trim_end_matches('>').to_ascii_uppercase();
        Some(match t.as_str() {
            "EQUITY" | "EQ" | "EQTY" | "ETF" => YellowKey::Equity,
            "INDEX" | "IDX" => YellowKey::Index,
            "CRNCY" | "CURNCY" | "CURRENCY" | "CCY" | "CRYPTO" | "FX" => YellowKey::Curncy,
            "GOVT" | "GOV" | "RATES" => YellowKey::Govt,
            "CMDTY" | "COMDTY" | "COMMODITY" | "FUT" => YellowKey::Comdty,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            YellowKey::Equity => "Equity",
            YellowKey::Index => "Index",
            YellowKey::Curncy => "Curncy",
            YellowKey::Govt => "Govt",
            YellowKey::Comdty => "Comdty",
            YellowKey::Perp => "Perp",
            YellowKey::Fut => "Fut",
        }
    }
}

impl AssetClass {
    pub fn yellow_key(self) -> YellowKey {
        match self {
            AssetClass::Equity | AssetClass::Etf => YellowKey::Equity,
            AssetClass::Index => YellowKey::Index,
            AssetClass::Fx | AssetClass::Crypto => YellowKey::Curncy,
            AssetClass::Govt => YellowKey::Govt,
            AssetClass::Cmdty => YellowKey::Comdty,
            AssetClass::Perp | AssetClass::Swap => YellowKey::Perp,
            AssetClass::Future => YellowKey::Fut,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AssetClass::Equity => "Equity",
            AssetClass::Etf => "ETF",
            AssetClass::Index => "Index",
            AssetClass::Fx => "FX",
            AssetClass::Crypto => "Crypto",
            AssetClass::Govt => "Govt",
            AssetClass::Cmdty => "Comdty",
            AssetClass::Perp => "Perp",
            AssetClass::Swap => "Perpetual",
            AssetClass::Future => "Future",
        }
    }

    /// Annualised volatility used for synthetic sample data.
    pub fn sample_vol(self) -> f64 {
        match self {
            AssetClass::Equity => 0.30,
            AssetClass::Etf | AssetClass::Index => 0.18,
            AssetClass::Fx => 0.08,
            AssetClass::Crypto | AssetClass::Swap | AssetClass::Future => 0.60,
            AssetClass::Govt => 0.20,
            AssetClass::Cmdty | AssetClass::Perp => 0.30,
        }
    }

    /// Exchanges trade crypto around the clock, and its derivatives and HIP-3 perps too (even while
    /// the market they reference is closed); everything else has sessions.
    pub fn trades_24_7(self) -> bool {
        matches!(self, AssetClass::Crypto | AssetClass::Perp | AssetClass::Swap | AssetClass::Future)
    }
}

const FIAT: [&str; 26] = [
    "USD", "EUR", "JPY", "GBP", "CHF", "AUD", "CAD", "NZD", "SEK", "NOK", "DKK", "CNH", "CNY", "HKD", "SGD", "MXN",
    "BRL", "ZAR", "TRY", "INR", "KRW", "PLN", "HUF", "CZK", "ILS", "THB",
];

pub fn is_fiat(code: &str) -> bool {
    FIAT.contains(&code)
}

/// A resolved security.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Security {
    pub ticker: String,
    pub class: AssetClass,
    /// The venue of an exchange instrument (`BFU`, `BIN`): the market slot of its key. Absent for
    /// everything else, and absent in every key saved before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub venue: Option<String>,
}

impl Security {
    pub fn new(ticker: impl Into<String>, class: AssetClass) -> Self {
        Self { ticker: ticker.into().to_ascii_uppercase(), class, venue: None }
    }

    /// An instrument on an exchange venue, from the label of its key (`Curncy`, `Perp`, `Fut`).
    pub fn on_venue(ticker: impl Into<String>, venue: impl Into<String>, kind: VenueKind) -> Self {
        Self {
            ticker: ticker.into().to_ascii_uppercase(),
            class: kind.class(),
            venue: Some(venue.into().to_ascii_uppercase()),
        }
    }

    pub fn equity(ticker: &str) -> Self {
        Self::new(ticker, AssetClass::Equity)
    }

    /// A HIP-3 perp from its venue key in any case (`XYZ:aapl` is `xyz:AAPL`).
    pub fn perp(key: &str) -> Option<Self> {
        Some(Self { ticker: perps::normalize(key)?, class: AssetClass::Perp, venue: None })
    }

    /// Canonical market key, e.g. `AAPL US Equity`, `BTCUSD Curncy`, `xyz:AAPL`.
    pub fn key(&self) -> String {
        if let Some(venue) = &self.venue {
            return format!("{} {venue} {}", self.ticker, self.class.yellow_key().label());
        }
        match self.class {
            AssetClass::Perp => self.ticker.clone(),
            AssetClass::Equity | AssetClass::Etf => format!("{} US Equity", self.ticker),
            c => format!("{} {}", self.ticker, c.yellow_key().label()),
        }
    }

    /// Resolve user input such as `BTCUSD <CRNCY>`, `aapl us equity`, `US10Y GOVT`, `CL1`.
    /// Returns the security and how many input tokens it consumed.
    pub fn resolve_tokens(tokens: &[&str]) -> Option<(Self, usize)> {
        let (&head, rest) = tokens.split_first()?;
        if let Some(perp) = Self::perp(head) {
            return Some((perp, 1));
        }
        if let Some(on_venue) = Self::venue_form(tokens) {
            return Some((on_venue, 3));
        }
        // `BTC/USD` is a pair; `BRK/B` is a share class.
        let up = head.trim().to_ascii_uppercase();
        let ticker = match up.split_once('/') {
            Some((a, b)) if a.len() >= 3 && b.len() >= 3 => format!("{a}{b}"),
            Some((a, b)) => format!("{a}.{b}"),
            None => up,
        };
        if !looks_like_ticker(&ticker) {
            return None;
        }
        // Optional market/country word (`US`) then a yellow key.
        let mut used = 1;
        let mut key = None;
        for t in rest.iter().take(2) {
            if let Some(k) = YellowKey::parse(t) {
                key = Some(k);
                used += 1;
                break;
            }
            if t.eq_ignore_ascii_case("US") {
                used += 1;
                continue;
            }
            break;
        }
        if key.is_none() && used > 1 {
            used = 1; // a stray `US` without a yellow key belongs to the next function
        }
        Some((Self::classify(&ticker, key), used))
    }

    /// `TICKER VENUE KEY`: an instrument on an exchange venue, read from three tokens. The venue is a
    /// word that is neither `US` (the country of equities) nor a key, and the key is `Curncy`,
    /// `Perp` or `Fut`, so `AAPL US Equity`, `AAPL Perp` (the `PERP` function) and `CL1 FUT` read as
    /// they always did. Whether the front lists the instrument is a question for the front, not
    /// for this pure parse.
    pub fn venue_form(tokens: &[&str]) -> Option<Self> {
        let [ticker, venue, key, ..] = tokens else {
            return None;
        };
        let kind = VenueKind::parse(key)?;
        if !looks_like_venue(venue) || !looks_like_venue_symbol(ticker) {
            return None;
        }
        Some(Self::on_venue(ticker.trim(), venue.trim(), kind))
    }

    /// Parse a full key or bare ticker (e.g. persisted settings).
    pub fn parse(input: &str) -> Option<Self> {
        let tokens: Vec<&str> = input.split_whitespace().collect();
        Self::resolve_tokens(&tokens).map(|(s, _)| s)
    }

    fn classify(ticker: &str, key: Option<YellowKey>) -> Self {
        let listed = catalog::lookup(ticker, key);
        if let Some(l) = listed {
            return Self::new(l.ticker, l.class);
        }
        let class = match key {
            Some(YellowKey::Index) => AssetClass::Index,
            Some(YellowKey::Govt) => AssetClass::Govt,
            Some(YellowKey::Comdty) | Some(YellowKey::Fut) => AssetClass::Cmdty,
            Some(YellowKey::Curncy) => {
                if ticker.len() == 6 && is_fiat(&ticker[..3]) && is_fiat(&ticker[3..]) {
                    AssetClass::Fx
                } else {
                    AssetClass::Crypto
                }
            }
            Some(YellowKey::Equity) | Some(YellowKey::Perp) => AssetClass::Equity,
            None if ticker.len() == 6 && is_fiat(&ticker[..3]) && is_fiat(&ticker[3..]) => AssetClass::Fx,
            None => AssetClass::Equity,
        };
        Self::new(ticker, class)
    }

    /// The label of the key this security lives under (`Curncy`, `Perp`, `Fut`, `Equity`, ...).
    pub fn yellow_key_label(&self) -> &'static str {
        self.class.yellow_key().label()
    }

    /// Display name from the catalog, if known.
    pub fn name(&self) -> Option<&'static str> {
        if self.class == AssetClass::Perp {
            return perps::link_for(&self.ticker).map(|l| l.name);
        }
        catalog::lookup(&self.ticker, Some(self.class.yellow_key())).filter(|l| l.class == self.class).map(|l| l.name)
    }

    /// Base/quote split for currency pairs (`BTCUSD` -> `BTC`, `USD`).
    pub fn pair(&self) -> Option<(&str, &str)> {
        if !matches!(self.class, AssetClass::Fx | AssetClass::Crypto) {
            return None;
        }
        for q in ["USDT", "USDC", "USD", "EUR", "GBP", "JPY", "BTC", "ETH"] {
            if let Some(base) = self.ticker.strip_suffix(q).filter(|b| !b.is_empty()) {
                return Some((base, q));
            }
        }
        None
    }

    /// Price decimals appropriate for the instrument and level.
    pub fn decimals(&self, price: f64) -> usize {
        match self.class {
            AssetClass::Govt => 3,
            AssetClass::Fx if self.ticker.ends_with("JPY") => 3,
            AssetClass::Fx => 4,
            // Hyperliquid quotes five significant figures, at most six decimals.
            AssetClass::Perp if price.is_finite() && price != 0.0 => {
                (4 - price.abs().log10().floor() as i64).clamp(0, 6) as usize
            }
            _ => match price.abs() {
                p if p >= 1000.0 => 2,
                p if p >= 1.0 => 2,
                p if p >= 0.01 => 4,
                _ => 6,
            },
        }
    }

    /// Whether congressional (STOCK Act) disclosures can reference this security.
    pub fn has_congress_trades(&self) -> bool {
        matches!(self.class, AssetClass::Equity | AssetClass::Etf)
    }
}

impl fmt::Display for Security {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.key())
    }
}

/// The kind of exchange instrument a venue-qualified key names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VenueKind {
    /// `Curncy`: a spot pair.
    Spot,
    /// `Perp`: a perpetual swap.
    Perp,
    /// `Fut`: a dated future.
    Fut,
}

impl VenueKind {
    /// The key after a venue, in any case: `Curncy` (and its other spellings), `Perp`, `Fut`.
    pub fn parse(label: &str) -> Option<Self> {
        let t = label.trim().trim_start_matches('<').trim_end_matches('>').to_ascii_uppercase();
        match t.as_str() {
            "PERP" => Some(Self::Perp),
            "FUT" => Some(Self::Fut),
            _ => matches!(YellowKey::parse(&t), Some(YellowKey::Curncy)).then_some(Self::Spot),
        }
    }

    pub fn class(self) -> AssetClass {
        match self {
            Self::Spot => AssetClass::Crypto,
            Self::Perp => AssetClass::Swap,
            Self::Fut => AssetClass::Future,
        }
    }
}

/// A venue code: letters and digits, starting with a letter, two to eight of them, and not `US`
/// (the country of equities) nor a yellow key.
fn looks_like_venue(s: &str) -> bool {
    let s = s.trim();
    (2..=8).contains(&s.len())
        && s.chars().all(|c| c.is_ascii_alphanumeric())
        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && !s.eq_ignore_ascii_case("US")
        && YellowKey::parse(s).is_none()
}

/// An exchange's own symbol: letters, digits and `_`, as `1000PEPEUSDT` and `BTCUSDT_260626` are
/// (a ticker may start with a digit here, unlike an equity's).
pub fn looks_like_venue_symbol(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.len() <= 24
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && s.chars().any(|c| c.is_ascii_alphabetic())
}

pub fn looks_like_ticker(s: &str) -> bool {
    let core = s.trim_start_matches('^');
    !core.is_empty()
        && core.len() <= 14
        && core.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '='))
        && core.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> Security {
        Security::parse(s).unwrap()
    }

    #[test]
    fn market_keys() {
        assert_eq!(r("BTCUSD <CRNCY>"), Security::new("BTCUSD", AssetClass::Crypto));
        assert_eq!(r("EURUSD <CRNCY>"), Security::new("EURUSD", AssetClass::Fx));
        assert_eq!(r("US10Y <GOVT>"), Security::new("US10Y", AssetClass::Govt));
        assert_eq!(r("CL1 <CMDTY>"), Security::new("CL1", AssetClass::Cmdty));
        assert_eq!(r("SPX <INDEX>"), Security::new("SPX", AssetClass::Index));
        assert_eq!(r("AAPL <EQUITY>"), Security::new("AAPL", AssetClass::Equity));
        assert_eq!(r("aapl us equity"), Security::new("AAPL", AssetClass::Equity));
        assert_eq!(r("CL1 Comdty").key(), "CL1 Comdty");
        assert_eq!(r("SPY").class, AssetClass::Etf);
    }

    #[test]
    fn bare_tickers_use_catalog_then_heuristics() {
        assert_eq!(r("BTCUSD <CRNCY>").class, AssetClass::Crypto);
        assert_eq!(r("EURUSD").class, AssetClass::Fx);
        assert_eq!(r("AUDNZD").class, AssetClass::Fx);
        assert_eq!(r("SPX").class, AssetClass::Index);
        assert_eq!(r("US10Y").class, AssetClass::Govt);
        assert_eq!(r("ZZZQ").class, AssetClass::Equity);
        assert_eq!(r("PEPEUSD CRNCY").class, AssetClass::Crypto);
        assert_eq!(r("eur/usd").ticker, "EURUSD");
        assert_eq!(r("brk/b").ticker, "BRK.B");
    }

    #[test]
    fn tokens_consumed() {
        let t = ["AAPL", "US", "EQUITY", "RSI"];
        assert_eq!(Security::resolve_tokens(&t).unwrap().1, 3);
        let t = ["AAPL", "RSI"];
        assert_eq!(Security::resolve_tokens(&t).unwrap().1, 1);
        let t = ["AAPL", "US", "CONG"];
        assert_eq!(Security::resolve_tokens(&t).unwrap().1, 1);
    }

    /// An instrument on a venue reads and writes the same key, whichever way it is typed.
    #[test]
    fn instruments_on_a_venue_round_trip() {
        for key in ["BTCUSDT BFU Perp", "BTCUSDT_260626 BFU Fut", "BTCUSDT BIN Curncy", "1000PEPEUSDT BFU Perp"] {
            let sec = Security::parse(key).unwrap_or_else(|| panic!("{key}"));
            assert!(sec.venue.is_some(), "{key}");
            assert_eq!(sec.key(), key);
        }
        let swap = Security::parse("btcusdt bfu perp").unwrap();
        assert_eq!((swap.class, swap.venue.as_deref()), (AssetClass::Swap, Some("BFU")));
        let future = Security::parse("BTCUSDT_260626 BFU FUT").unwrap();
        assert_eq!(future.class, AssetClass::Future);
        let spot = Security::parse("BTCUSDT BIN <CRNCY>").unwrap();
        assert_eq!(spot.class, AssetClass::Crypto, "a spot pair on a venue is crypto");
        assert_eq!(spot.yellow_key_label(), "Curncy");
        // The same symbol on two venues, or as two kinds, is two securities.
        assert_ne!(Security::parse("BTCUSDT BFU Perp"), Security::parse("BTCUSDT BIN Curncy"));
        // Without a venue nothing changed.
        assert_eq!(Security::parse("AAPL US Equity").unwrap().venue, None);
        assert_eq!(Security::parse("CL1 FUT").unwrap().class, AssetClass::Cmdty);
        assert_eq!(Security::parse("BTCUSD Curncy").unwrap().venue, None);
        // A venue with no key is not an instrument on it.
        assert_eq!(Security::venue_form(&["BTCUSDT", "BFU"]), None);
        assert_eq!(Security::venue_form(&["BTCUSDT", "BFU", "Equity"]), None);
        assert_eq!(Security::venue_form(&["AAPL", "US", "Curncy"]), None, "US is the country, not a venue");
    }

    /// What was saved before the venue existed still reads, and a security without one writes
    /// exactly what it always did.
    #[test]
    fn a_saved_security_without_a_venue_still_reads() {
        let old: Security = serde_json::from_str(r#"{"ticker":"AAPL","class":"Equity"}"#).unwrap();
        assert_eq!(old, Security::new("AAPL", AssetClass::Equity));
        assert_eq!(serde_json::to_string(&old).unwrap(), r#"{"ticker":"AAPL","class":"Equity"}"#);
        let on = Security::parse("BTCUSDT BFU Perp").unwrap();
        let json = serde_json::to_string(&on).unwrap();
        assert!(json.contains(r#""venue":"BFU""#), "{json}");
        assert_eq!(serde_json::from_str::<Security>(&json).unwrap(), on);
    }

    #[test]
    fn hip3_perps_are_their_own_instruments() {
        let p = r("xyz:AAPL");
        assert_eq!(p, Security { ticker: "xyz:AAPL".into(), class: AssetClass::Perp, venue: None });
        assert_eq!(r("XYZ:aapl"), p, "any case");
        assert_eq!(p.key(), "xyz:AAPL");
        assert_eq!(r("AAPL"), Security::new("AAPL", AssetClass::Equity), "AAPL stays the listed stock");
        assert_eq!(r("AAPL US Equity").key(), "AAPL US Equity");
        assert_eq!(Security::resolve_tokens(&["xyz:AAPL", "5"]).unwrap().1, 1);
        assert_eq!(p.name(), Some("Apple Inc perp"));
        assert_eq!(r("xyz:SKHX").name(), None, "unlinked perps have no catalog name");
        assert_eq!((p.class.label(), p.class.yellow_key().label()), ("Perp", "Perp"));
        assert!(p.class.trades_24_7() && !p.has_congress_trades() && p.pair().is_none());
        // Prices show the five significant figures Hyperliquid quotes.
        assert_eq!(r("xyz:EUR").decimals(1.1208), 4);
        assert_eq!(r("xyz:JPY").decimals(157.74), 2);
        assert_eq!(r("xyz:GOLD").decimals(3958.05), 1);
        assert_eq!(r("xyz:XYZ100").decimals(28390.5), 0);
        assert_eq!(r("para:ANSEM").decimals(0.041887), 6);
    }

    #[test]
    fn keys_and_helpers() {
        assert_eq!(Security::new("BTCUSD", AssetClass::Crypto).key(), "BTCUSD Curncy");
        assert_eq!(Security::new("US10Y", AssetClass::Govt).key(), "US10Y Govt");
        assert_eq!(Security::new("BTCUSDT", AssetClass::Crypto).pair(), Some(("BTC", "USDT")));
        assert_eq!(Security::new("USDJPY", AssetClass::Fx).decimals(150.0), 3);
        assert!(!Security::new("BTCUSD", AssetClass::Crypto).has_congress_trades());
        assert_eq!(r("EURUSD Curncy").name(), Some("Euro / US Dollar"));
    }
}
