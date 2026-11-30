// annual is newest first. A missing fact is ().
fn percent(current, baseline) {
    if current == () || baseline == () || baseline <= 0.0 { return (); }
    current / baseline * 100.0
}

fn growth(current, previous) {
    let relative = percent(current, previous);
    if relative == () { return (); }
    relative - 100.0
}

if annual.len < 2 { return []; }
let current = annual[0];
let prior = annual[1];

[
    #{ label: "Revenue growth", value: growth(current.revenue, prior.revenue), unit: "%" },
    #{ label: "Net margin", value: percent(current.net_income, current.revenue), unit: "%" },
    #{ label: "Diluted EPS growth", value: growth(current.diluted_eps, prior.diluted_eps), unit: "%" }
]
