// Open with NVDA SCRIPT examples/return-distribution.rhai.
// The annualization factor assumes 252 trading sessions a year.
let returns = [];
for i in 1..daily.len {
    let before = daily[i - 1].close;
    let after = daily[i].close;
    if before > 0.0 && after > 0.0 {
        returns.push((after / before - 1.0) * 100.0);
    }
}
if returns.len < 2 {
    return [#{ label: "Daily returns unavailable", value: () }];
}
let volatility = std(returns) * sqrt(252.0);
let lower = prctile(returns, 5);
let median = prctile(returns, 50);
let upper = prctile(returns, 95);
[
    #{ label: "Annualized realized volatility", value: volatility, unit: "%" },
    #{ label: "5th-percentile daily return", value: lower, unit: "%" },
    #{ label: "Median daily return", value: median, unit: "%" },
    #{ label: "95th-percentile daily return", value: upper, unit: "%" }
]
