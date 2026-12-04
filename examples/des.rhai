// The bundled DES layout. Reorder or remove blocks to customize it.
fn daily_volatility(bars, sessions) {
    if bars.len <= sessions { return (); }
    let returns = [];
    let start = bars.len - sessions;
    for i in start..bars.len {
        let before = bars[i - 1].close;
        let after = bars[i].close;
        if before <= 0.0 || after <= 0.0 { return (); }
        returns.push((after / before - 1.0) * 100.0);
    }
    std(returns)
}

fn price_statistics(bars, days, security_class) {
    let is_yield = security_class == "Govt";
    if bars.len < 2 { return (); }
    let last = bars[bars.len - 1];
    let cutoff = last.ts - days * 86400;
    let first = last;
    let high = last.high;
    let low = last.low;
    for bar in bars {
        if bar.ts >= cutoff {
            if bar.ts < first.ts { first = bar; }
            high = max(high, bar.high);
            low = min(low, bar.low);
        }
    }
    if first.ts == last.ts { return (); }

    let title = "Available-period statistics";
    if first.ts <= cutoff + 7 * 86400 {
        title = if days == 364 { "52-week statistics" } else { days.to_string() + "-day statistics" };
    }
    let low_text = price_text(low);
    let high_text = price_text(high);
    let change = "Price return —";
    if is_yield {
        low_text += "%";
        high_text += "%";
        let bps = (last.close - first.close) * 100.0;
        change = "Yield change " + decimal(bps, 1) + " bps";
    } else if first.close > 0.0 {
        let percent = (last.close / first.close - 1.0) * 100.0;
        change = "Price return " + decimal(percent, 1) + "%";
    }
    let summary = "Low " + low_text + " · High " + high_text + " · " + change;
    if !is_yield {
        let volatility = daily_volatility(bars, 30);
        if volatility != () {
            let every_day = security_class == "Crypto" || security_class == "Perp" || security_class == "Perpetual";
            let sessions_per_year = if every_day { 365.0 } else { 252.0 };
            let annualized = volatility * sqrt(sessions_per_year);
            summary += " · Annualized volatility (30 sessions) " + decimal(annualized, 2) + "%";
        }
    }
    #{ title: title, caption: summary }
}

// Set a shorter window here to calculate statistics over fewer calendar days.
let price_window_days = 364;
let sections = [
    #{ widget: "security" },
    #{ widget: "quote", fields: ["price", "snapshot", "details"] },
    #{ widget: "price_preview" }
];
let stats = price_statistics(daily, price_window_days, asset_class);
if stats != () { sections.push(stats); }
sections.push(#{
    widget: "listing",
    title: "Listing details",
    fields: [
        ["venue", "Venue"], ["kind", "Kind"], ["base", "Base asset"],
        ["quote", "Quote currency"], ["margin", "Margin asset"],
        ["status", "Venue status"], ["state", "Listing state"],
        ["listed", "Listed"], ["expiry", "Expiry"], ["delisted", "Delisted"],
        ["first_bar", "First stored bar"], ["last_bar", "Latest stored bar"]
    ]
});

if issuer != () {
    let lines = [issuer.name];
    if issuer.industry != "" {
        lines.push("SEC industry · " + issuer.industry);
    }
    if issuer.business != "" {
        lines.push("Business · 10-K excerpt");
        lines.push(issuer.business);
    }
    sections.push(#{ title: "Issuer", lines: lines });
}

fn millions(value, calculated) {
    if value == () { return "—"; }
    let text = decimal(value / 1000000.0, 0);
    if calculated { text += " (Calculated)"; }
    text
}

fn revenue_yoy(current, prior) {
    if current == () || prior == () || prior <= 0.0 {
        return "—";
    }
    let change = (current / prior - 1.0) * 100.0;
    decimal(change, 1) + "%"
}

fn quarter_yoy(period) {
    let prior = period.prior_year;
    if prior == () { "—" } else { revenue_yoy(period.revenue, prior.revenue) }
}

fn period_hint(period, show_yoy) {
    let hint = period.period_start + " to " + period.period_end;
    if show_yoy && period.prior_year != () {
        hint += " · Prior year ended " + period.prior_year.period_end;
    }
    hint
}

fn margin_percent(revenue, income, calculated) {
    if revenue == () || income == () || revenue <= 0.0 {
        return "—";
    }
    let percent = (income / revenue) * 100.0;
    let text = decimal(percent, 1) + "%";
    if calculated { text += " (Calculated)"; }
    text
}

fn financial_section(title, date_label, periods, filing, show_yoy) {
    let columns = [date_label];
    let column_hints = [""];
    let revenue = ["Revenue"];
    let gross = ["Gross profit"];
    let gross_margin = ["Gross margin"];
    let operating = ["Operating income"];
    let operating_margin = ["Operating margin"];
    let income = ["Net income"];
    let margin = ["Net margin"];
    let operating_cash = ["Operating cash flow"];
    let capex = ["Capital expenditures"];
    let free_cash = ["Free cash flow"];
    let eps = ["Diluted EPS"];
    let yoy = ["Revenue YoY"];
    let currency = periods[0].currency;
    let mixed = false;
    for period in periods {
        if period.currency != currency { mixed = true; }
    }
    for period in periods {
        let heading = period.period_end;
        if mixed {
            heading += " (" + period.currency + ")";
        }
        columns.push(heading);
        let revenue_calculated = show_yoy && period.revenue_calculated;
        let income_calculated = show_yoy && period.net_income_calculated;
        let gross_calculated = show_yoy && period.gross_profit_calculated;
        let operating_calculated = show_yoy && period.operating_income_calculated;
        revenue.push(millions(period.revenue, revenue_calculated));
        gross.push(millions(period.gross_profit, gross_calculated));
        operating.push(millions(period.operating_income, operating_calculated));
        let gross_ratio_calculated = gross_calculated || revenue_calculated;
        let operating_ratio_calculated = operating_calculated || revenue_calculated;
        let gross_value = margin_percent(period.revenue, period.gross_profit, gross_ratio_calculated);
        let operating_value = margin_percent(period.revenue, period.operating_income, operating_ratio_calculated);
        gross_margin.push(gross_value);
        operating_margin.push(operating_value);
        income.push(millions(period.net_income, income_calculated));
        let margin_value = margin_percent(period.revenue, period.net_income, false);
        margin.push(margin_value);
        let operating_cash_calculated = show_yoy && period.operating_cash_flow_calculated;
        let capex_calculated = show_yoy && period.capital_expenditures_calculated;
        operating_cash.push(millions(period.operating_cash_flow, operating_cash_calculated));
        capex.push(millions(period.capital_expenditures, capex_calculated));
        let free_cash_calculated = operating_cash_calculated || capex_calculated;
        free_cash.push(millions(period.free_cash_flow, free_cash_calculated));
        eps.push(decimal(period.diluted_eps, 2));
        if show_yoy {
            let change = quarter_yoy(period);
            yoy.push(change);
        }
        column_hints.push(period_hint(period, show_yoy));
    }
    let caption = if mixed { "Currency as shown" } else { currency };
    caption += " millions, except per-share figures and percentages";
    if filing != "" {
        caption = filing + " · " + caption;
    }
    let rows = [revenue];
    if show_yoy { rows.push(yoy); }
    rows += [gross, gross_margin, operating, operating_margin, income, margin, operating_cash, capex, free_cash, eps];
    #{
        title: title,
        caption: caption,
        columns: columns,
        column_hints: column_hints,
        rows: rows
    }
}

if annual.len > 0 {
    sections.push(financial_section("Annual financials", "Fiscal year ended", annual, issuer.filing_label, false));
}
if quarterly.len > 0 {
    sections.push(financial_section("Quarterly financials", "Fiscal quarter ended", quarterly, "SEC EDGAR", true));
    sections.push(#{ widget: "quarterly_sources" });
}
sections.push(#{ widget: "issuer_sources" });
sections.push(#{ widget: "news", title: "Recent news", limit: 5 });
sections.push(#{ widget: "functions" });
sections
