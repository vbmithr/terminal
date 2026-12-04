//! Network tests against Yahoo; run with `cargo test -p tr-data -- --ignored`.
use tr_core::Timeframe;
use tr_data::MarketData;
use tr_data::yahoo::YahooProvider;

#[tokio::test]
#[ignore = "network"]
async fn yahoo_history_and_paging() {
    let y = YahooProvider::new().unwrap();
    for tf in [Timeframe::M5, Timeframe::H4, Timeframe::D1, Timeframe::W1, Timeframe::MN1] {
        let recent = y.history("AAPL", tf, None, 200).await.unwrap();
        assert!(recent.len() >= 100, "{tf}: {}", recent.len());
        assert!(recent.windows(2).all(|w| w[0].ts < w[1].ts), "{tf}");
        let older = y.history("AAPL", tf, Some(recent[0].ts), 200).await.unwrap();
        assert!(older.last().unwrap().ts < recent[0].ts, "{tf}");
    }
    let q = y.quotes(&["AAPL".into(), "MSFT".into()]).await.unwrap();
    assert_eq!(q.len(), 2);
}

mod markets {
    use tr_core::Timeframe;
    use tr_data::MarketData;
    use tr_data::markets::Markets;

    fn m() -> Markets {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        Markets::new().unwrap()
    }

    #[tokio::test]
    #[ignore = "network"]
    async fn yahoo_routed_history() {
        let m = m();
        for (key, tf) in [
            ("EURUSD Curncy", Timeframe::D1),
            ("US10Y Govt", Timeframe::M5),
            ("CL1 Comdty", Timeframe::D1),
            ("GC1 Comdty", Timeframe::H1),
            ("SPX Index", Timeframe::D1),
            ("NKY Index", Timeframe::D1),
            ("SPY US Equity", Timeframe::D1),
            ("AAPL US Equity", Timeframe::M15),
        ] {
            let bars = m.history(key, tf, None, 1_500).await.unwrap_or_else(|e| panic!("{key} {tf}: {e:#}"));
            assert!(bars.len() > 50, "{key} {tf}: {}", bars.len());
            assert!(bars.windows(2).all(|w| w[0].ts < w[1].ts), "{key} {tf}");
            let older = m.history(key, tf, Some(bars[0].ts), 200).await;
            if let Ok(o) = older {
                assert!(o.last().is_none_or(|b| b.ts < bars[0].ts), "{key} {tf} paging");
            }
        }
    }

    #[tokio::test]
    #[ignore = "network"]
    async fn mixed_quotes_and_search() {
        let m = m();
        let keys: Vec<String> =
            ["EURUSD Curncy", "CL1 Comdty", "SPX Index", "AAPL US Equity"]
                .map(String::from)
                .to_vec();
        let q = m.quotes(&keys).await.unwrap();
        for k in &keys {
            let x = q.iter().find(|x| &x.symbol == k).unwrap_or_else(|| panic!("no quote for {k}"));
            assert!(x.last > 0.0 && x.prev_close > 0.0, "{k}");
        }
        let hits = m.search("bitcoin").await.unwrap();
        assert!(hits.iter().any(|h| h.key == "BTCUSD Curncy"), "{hits:?}");
    }

    #[tokio::test]
    #[ignore = "network"]
    async fn yahoo_news() {
        let m = m();
        for key in [Some("AAPL US Equity"), None] {
            let n = m.news(key).await.unwrap();
            assert!(!n.is_empty(), "news for {key:?}");
        }
    }

    #[tokio::test]
    async fn uncovered_crypto_does_not_use_a_builtin_feed() {
        let markets = m();
        let key = "BTCUSD Curncy";
        assert!(markets.history(key, Timeframe::H1, None, 20).await.unwrap_err().to_string().contains("Rayforce"));
        assert!(markets.quotes(&[key.into()]).await.unwrap().is_empty());
        let provider = tr_data::Fallback::new(markets);
        assert!(provider.order_book(key, 20).await.unwrap_err().to_string().contains("Rayforce"));
    }

    #[tokio::test]
    #[ignore = "network"]
    async fn option_chains() {
        let m = m();
        let c = m.options("AAPL US Equity", None).await.unwrap();
        assert!(!c.simulated && c.spot > 1.0 && c.expirations.len() > 5);
        assert!(!c.calls.is_empty() && !c.puts.is_empty());
        let later = m.options("AAPL US Equity", Some(c.expirations[3])).await.unwrap();
        assert_eq!(later.expiration, c.expirations[3]);
        let spx = m.options("SPX Index", None).await.unwrap();
        assert!(spx.calls.len() > 20, "index options");
        assert!(m.options("BTCUSD Curncy", None).await.is_err());
    }
}
