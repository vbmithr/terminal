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

if annual.len > 0 {
    let columns = ["Fiscal year ended"];
    let column_hints = [""];
    let revenue = ["Revenue"];
    let income = ["Net income"];
    let eps = ["Diluted EPS"];
    for period in annual {
        columns.push(period.period_end);
        column_hints.push(period.period_start + " to " + period.period_end);
        revenue.push(if period.revenue == () { "—" } else { decimal(period.revenue / 1000000.0, 0) });
        income.push(if period.net_income == () { "—" } else { decimal(period.net_income / 1000000.0, 0) });
        eps.push(decimal(period.diluted_eps, 2));
    }
    let caption = annual[0].currency + " millions, except per-share figures";
    if issuer.filing_label != "" {
        caption = issuer.filing_label + " · " + caption;
    }
    sections.push(#{
        title: "Annual financials",
        caption: caption,
        columns: columns,
        column_hints: column_hints,
        rows: [revenue, income, eps]
    });
}
sections.push(#{ widget: "issuer_sources" });
sections.push(#{ widget: "functions" });
sections
