// Open with NVDA SCRIPT examples/price-range.rhai.
fn price_metrics(bars, covers_year, source) {
    if bars.len < 2 {
        return [#{ label: "Daily price history unavailable", value: () }];
    }
    let first = bars[0];
    let last = bars[bars.len - 1];
    let high = first.high;
    let low = first.low;
    for bar in bars {
        high = max(high, bar.high);
        low = min(low, bar.low);
    }
    let period = if covers_year { "52 weeks" } else { "Available period" };
    let change = ();
    if first.close > 0.0 {
        change = (last.close / first.close - 1.0) * 100.0;
    }
    [
        #{ label: period + " high", value: high },
        #{ label: period + " low", value: low },
        #{ label: period + " price return", value: change, unit: "%" },
        #{ label: first.date + " to " + last.date + " · " + source, value: () }
    ]
}

price_metrics(daily, daily_covers_year, daily_source)
