// The bundled DES layout. Reorder or remove blocks to customize it.
let sections = [
    #{ widget: "security" },
    #{ widget: "quote", fields: ["price", "snapshot", "details"] },
    #{ widget: "price_preview" },
    #{
        widget: "listing",
        title: "Listing details",
        fields: [
            ["venue", "Venue"], ["kind", "Kind"], ["base", "Base asset"],
            ["quote", "Quote currency"], ["margin", "Margin asset"],
            ["status", "Venue status"], ["state", "Listing state"],
            ["listed", "Listed"], ["expiry", "Expiry"], ["delisted", "Delisted"],
            ["first_bar", "First stored bar"], ["last_bar", "Latest stored bar"]
        ]
    }
];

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

fn financial_section(title, date_label, periods, filing, show_yoy) {
    let columns = [date_label];
    let column_hints = [""];
    let revenue = ["Revenue"];
    let income = ["Net income"];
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
        revenue.push(millions(period.revenue, revenue_calculated));
        income.push(millions(period.net_income, income_calculated));
        eps.push(decimal(period.diluted_eps, 2));
        if show_yoy {
            let change = quarter_yoy(period);
            yoy.push(change);
        }
        column_hints.push(period_hint(period, show_yoy));
    }
    let caption = if mixed { "Currency as shown" } else { currency };
    caption += " millions, except per-share figures";
    if show_yoy { caption += " and percentages"; }
    if filing != "" {
        caption = filing + " · " + caption;
    }
    let rows = if show_yoy { [revenue, yoy, income, eps] } else { [revenue, income, eps] };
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
sections.push(#{ widget: "functions" });
sections
