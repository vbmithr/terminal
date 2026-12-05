//! Pane content for every panel kind.

use egui::{Align2, Color32, Rect, RichText, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use tr_data::OrderBook;

use super::{PaneKind, TerminalApp};
use crate::congress_view::{self, Action};
use crate::markets_view;
use crate::rayforce_history::{IssuerProfile, Listing};
use crate::script::{DesBlock, DesPresentation, DesSection};
use crate::theme::{self, amber, dp, mono, muted, text, ui_font};
use crate::widgets;
use crate::worker::{DailyPreview, PricePreview, Request};

fn description(
    ui: &mut Ui,
    symbol: &str,
    listing: Option<(Listing, std::time::Duration)>,
    quote: Option<&tr_data::Quote>,
    des: Option<&Result<DesPresentation, String>>,
    reload_error: Option<&str>,
    preview: Option<&DailyPreview>,
    news: Option<&super::NewsPane>,
) -> Vec<Action> {
    let security = tr_data::security(symbol);
    let mut actions = Vec::new();
    egui::ScrollArea::vertical().show(ui, |ui| {
        let presentation = match des {
            Some(Ok(presentation)) => presentation,
            Some(Err(error)) => {
                ui.label(RichText::new("DES layout unavailable").color(theme::down())).on_hover_text(error);
                return;
            }
            None => {
                ui.label(RichText::new("Loading DES layout…").color(muted()));
                return;
            }
        };
        if let Some(error) = reload_error {
            ui.label(RichText::new("DES script reload failed · showing last working layout").color(theme::down()))
                .on_hover_text(error);
        } else if let Some(error) = &presentation.override_error {
            ui.label(RichText::new("Custom DES script failed · showing bundled DES").color(theme::down()))
                .on_hover_text(error);
        }
        for (index, block) in presentation.sections.iter().enumerate() {
            ui.push_id(index, |ui| match block {
                DesBlock::Section(section) => des_section(ui, section),
                DesBlock::Security => {
                    let name = listing.as_ref().map(|(listing, _)| listing.name.as_str()).filter(|name| !name.is_empty());
                    if let Some(name) = name.or_else(|| security.name()) {
                        ui.heading(name);
                    }
                    ui.label(RichText::new(symbol).color(amber()));
                }
                DesBlock::Quote(fields) => des_quote(ui, quote, fields),
                DesBlock::PricePreview => match preview {
                    Some(Ok(preview)) => {
                        if preview_chart(ui, &security, preview) {
                            actions.push(Action::Command(format!("{symbol} GP")));
                        }
                    }
                    Some(Err(error)) => {
                        ui.label(RichText::new("Daily price preview unavailable").color(muted())).on_hover_text(error);
                    }
                    None => {
                        ui.label(RichText::new("Loading daily history…").color(muted()));
                    }
                },
                DesBlock::Listing { title, fields } => {
                    if let Some((listing, age)) = &listing {
                        des_listing(ui, listing, *age, title, fields);
                    }
                }
                DesBlock::IssuerSources => match &presentation.profile {
                    Ok(Some(profile)) => des_sources(ui, profile),
                    Ok(None) => {}
                    Err(error) => {
                        ui.label(RichText::new("Issuer profile unavailable").color(muted())).on_hover_text(error);
                    }
                },
                DesBlock::QuarterlySources => {
                    if let Ok(Some(profile)) = &presentation.profile {
                        des_quarterly_sources(ui, profile);
                    }
                }
                DesBlock::News { title, limit } => {
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(title).strong());
                        if ui.small_button("Open CN").clicked() {
                            actions.push(Action::Command(format!("{symbol} CN")));
                        }
                    });
                    match news {
                        None => { ui.label(RichText::new("Loading headlines…").color(muted())); }
                        Some(news) if news.items.is_empty() => {
                            let status = if news.loading { "Loading headlines…" } else { "No headlines" };
                            if let Some(error) = &news.error {
                                ui.label(RichText::new("News unavailable").color(muted())).on_hover_text(error);
                            } else {
                                ui.label(RichText::new(status).color(muted()));
                            }
                        }
                        Some(news) => news_rows(ui, &news.items[..news.items.len().min(*limit)]),
                    }
                }
                DesBlock::Functions => {
                    ui.menu_button("Functions", |ui| {
                        if ui.button("Chart").clicked() {
                            actions.push(Action::Command(format!("{symbol} GP")));
                            ui.close();
                        }
                        if ui.button("News").clicked() {
                            actions.push(Action::Command(format!("{symbol} CN")));
                            ui.close();
                        }
                        if matches!(security.class, tr_core::AssetClass::Equity | tr_core::AssetClass::Etf | tr_core::AssetClass::Index)
                            && ui.button("Options").clicked()
                        {
                            actions.push(Action::Command(format!("{symbol} OMON")));
                            ui.close();
                        }
                    });
                }
            });
        }
    });
    actions
}

fn des_quote(ui: &mut Ui, quote: Option<&tr_data::Quote>, fields: &[String]) {
    let Some(quote) = quote else {
        ui.label(RichText::new("No market snapshot available").color(muted()));
        return;
    };
    for field in fields {
        match field.as_str() {
            "price" => {
                ui.heading(format!("{}   {:+.2}%", quote.last, quote.change_pct()));
            }
            "snapshot" => {
                let source = quote.source.as_deref().unwrap_or("Unknown source");
                let snapshot = if let Some(ts) = chrono::DateTime::from_timestamp(quote.ts, 0).filter(|_| quote.ts > 0) {
                    format!("{source} · Snapshot {}", ts.format("%Y-%m-%d %H:%M:%S UTC"))
                } else {
                    format!("{source} · Snapshot time unavailable")
                };
                ui.label(RichText::new(snapshot).color(muted()));
            }
            "details" => {
                for line in quote.detail_lines(4, chrono::Utc::now().timestamp()) {
                    ui.label(line);
                }
            }
            _ => {}
        }
    }
}

fn des_listing(ui: &mut Ui, listing: &Listing, age: std::time::Duration, title: &str, fields: &[(String, String)]) {
    ui.separator();
    ui.label(RichText::new(title).strong());
    ui.label(RichText::new(format!("Rayforce front · Listing table fetched {}s ago", age.as_secs())).color(muted()));
    egui::Grid::new("listing-details").show(ui, |ui| {
        for (key, label) in fields {
            let value = match key.as_str() {
                "venue" => listing.venue.as_str(),
                "kind" => match listing.kind.as_str() {
                    "perp" => "Perpetual",
                    "future" => "Dated future",
                    "spot" => "Spot",
                    other => other,
                },
                "base" => &listing.base,
                "quote" => &listing.quote,
                "margin" => &listing.margin,
                "status" => &listing.status,
                "state" => if listing.live { "Live" } else { "Not live" },
                timestamp => {
                    let ts = match timestamp {
                        "listed" => listing.listed_at,
                        "expiry" => listing.expires_at,
                        "delisted" => listing.delisted_at,
                        "first_bar" => listing.first_bar,
                        "last_bar" => listing.last_bar,
                        _ => None,
                    };
                    if let Some(time) = ts.and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0)) {
                        ui.label(RichText::new(label).color(muted()));
                        ui.label(time.format("%Y-%m-%d %H:%M:%S UTC").to_string());
                        ui.end_row();
                    }
                    continue;
                }
            };
            if !value.is_empty() {
                ui.label(RichText::new(label).color(muted()));
                ui.label(value);
                ui.end_row();
            }
        }
    });
}

fn des_section(ui: &mut Ui, section: &DesSection) {
    ui.separator();
    ui.label(RichText::new(&section.title).strong());
    for line in &section.lines {
        ui.label(line);
    }
    if !section.caption.is_empty() {
        ui.label(RichText::new(&section.caption).color(muted()));
    }
    if !section.columns.is_empty() {
        egui::ScrollArea::horizontal().id_salt("des-table-scroll").show(ui, |ui| {
            egui::Grid::new("des-table").show(ui, |ui| {
                for (column, title) in section.columns.iter().enumerate() {
                    let header = ui.label(RichText::new(title).strong());
                    if let Some(hint) = section.column_hints.get(column).filter(|hint| !hint.is_empty()) {
                        header.on_hover_text(hint);
                    }
                }
                ui.end_row();
                for row in &section.rows {
                    for cell in row {
                        ui.label(cell);
                    }
                    ui.end_row();
                }
            });
        });
    }
}

fn des_sources(ui: &mut Ui, profile: &IssuerProfile) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("SEC EDGAR · CIK {}", profile.cik)).color(muted()));
        if let Some(label) = profile.filing_label() {
            ui.hyperlink_to(format!("{label} filed {}", profile.filing_date), &profile.filing_url);
        }
        if profile.website.starts_with("https://") || profile.website.starts_with("http://") {
            ui.hyperlink_to("Issuer website", &profile.website);
        }
    });
    if !profile.refreshed_at.is_empty() {
        ui.label(RichText::new(format!("Profile refreshed {}", profile.refreshed_at)).color(muted()));
    }
}

fn des_quarterly_sources(ui: &mut Ui, profile: &IssuerProfile) {
    for period in &profile.quarterly {
        let Some(sources) = &period.sources else { continue };
        for (metric, ytd_url) in [
            ("Revenue", &sources.revenue_ytd_url),
            ("Gross profit", &sources.gross_profit_ytd_url),
            ("Operating income", &sources.operating_income_ytd_url),
            ("Net income", &sources.net_income_ytd_url),
            ("Operating cash flow", &sources.operating_cash_flow_ytd_url),
            ("Capital expenditures", &sources.capital_expenditures_ytd_url),
        ] {
            if ytd_url.is_empty() {
                continue;
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(format!("{} · {metric} calculated from", period.period_end)).color(muted()));
                ui.hyperlink_to("Current filing", &sources.filing_url);
                if *ytd_url != sources.filing_url {
                    ui.hyperlink_to("Earlier period filing", ytd_url);
                }
            });
        }
    }
}

fn preview_chart(ui: &mut Ui, security: &tr_core::Security, preview: &PricePreview) -> bool {
    let first = &preview.bars[0];
    let last = preview.bars.last().expect("a preview has at least two bars");
    let (close_low, close_high) = preview.bars.iter().fold(
        (first.close, first.close),
        |(low, high), bar| (low.min(bar.close), high.max(bar.close)),
    );
    let yield_series = security.class == tr_core::AssetClass::Govt;
    let price = |value: f64| {
        let decimals = security.decimals(value);
        let suffix = if yield_series { "%" } else { "" };
        format!("{value:.decimals$}{suffix}")
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(if yield_series { "Daily yield" } else { "Daily price" }).strong());
        ui.label(RichText::new(&preview.source).color(muted()));
    });

    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), dp(112.0)), Sense::click());
    let painter = ui.painter_at(rect);
    let font = mono(10.0);
    let low_text = painter.layout_no_wrap(price(close_low), font.clone(), muted());
    let high_text = painter.layout_no_wrap(price(close_high), font.clone(), muted());
    let axis_width = low_text.size().x.max(high_text.size().x) + dp(6.0);
    let plot = Rect::from_min_max(
        rect.min + vec2(dp(2.0), dp(8.0)),
        pos2((rect.right() - axis_width).max(rect.left() + dp(2.0)), rect.bottom() - dp(18.0)),
    );
    if plot.width() > 0.0 {
        painter.hline(plot.x_range(), plot.top(), Stroke::new(1.0, theme::border()));
        painter.hline(plot.x_range(), plot.bottom(), Stroke::new(1.0, theme::border()));
        painter.text(pos2(rect.right(), plot.top()), Align2::RIGHT_CENTER, price(close_high), font.clone(), muted());
        if close_low < close_high {
            painter.text(pos2(rect.right(), plot.bottom()), Align2::RIGHT_CENTER, price(close_low), font.clone(), muted());
        }
        let duration = (last.ts - first.ts).max(1) as f64;
        let points = preview.bars.iter().map(|bar| {
            let x = ((bar.ts - first.ts) as f64 / duration) as f32;
            let y = if close_high > close_low { ((bar.close - close_low) / (close_high - close_low)) as f32 } else { 0.5 };
            pos2(plot.left() + plot.width() * x, plot.bottom() - plot.height() * y)
        }).collect();
        painter.add(egui::Shape::line(points, Stroke::new(1.4, amber())));
        if let Some(date) = chrono::DateTime::from_timestamp(last.ts, 0) {
            painter.text(
                pos2(plot.right(), plot.bottom() + dp(4.0)),
                Align2::RIGHT_TOP,
                date.format("%Y-%m-%d").to_string(),
                font.clone(),
                muted(),
            );
        }
        if plot.width() >= dp(130.0)
            && let Some(date) = chrono::DateTime::from_timestamp(first.ts, 0)
        {
            painter.text(
                pos2(plot.left(), plot.bottom() + dp(4.0)),
                Align2::LEFT_TOP,
                date.format("%Y-%m-%d").to_string(),
                font,
                muted(),
            );
        }
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Open full chart (GP)").clicked()
}

impl TerminalApp {
    /// Draw pane `i` into `rect`. Returns its actions and whether it was clicked.
    pub(super) fn render_content(&mut self, ui: &mut Ui, i: usize, rect: Rect, focused: bool) -> (Vec<Action>, bool) {
        let mut actions = Vec::new();
        let id = self.panes[i].id;
        let dragging = self.drag.is_some_and(|d| d.active);
        let switch_to = self.panes[i].kind.symbol().and_then(|s| self.switch_target(s));
        let perps: Vec<String> = match self.panes[i].kind {
            PaneKind::Search { .. } => self.perp_candidates().into_iter().map(String::from).collect(),
            _ => Vec::new(),
        };
        if let PaneKind::Chart(c) = &mut self.panes[i].kind {
            c.hover_enabled = !dragging;
            c.switch_to = switch_to;
            let clicked = c.show(ui, rect, focused, &self.worker);
            actions.append(&mut c.actions);
            return (actions, clicked);
        }
        let freshness = self.congress_freshness();
        let inner = rect.shrink2(vec2(dp(8.0), dp(4.0)));
        let mut child = ui.new_child(UiBuilder::new().max_rect(inner).id_salt(("pane", id)));
        child.set_clip_rect(inner.intersect(ui.clip_rect()));
        let ui = &mut child;
        match &mut self.panes[i].kind {
            PaneKind::Feed { filter } => actions.extend(congress_view::feed(ui, &self.latest, filter, &freshness)),
            PaneKind::Ticker { symbol, trades, loading } => {
                if *loading {
                    ui.label(RichText::new("Loading…").color(muted()));
                } else {
                    actions.extend(congress_view::ticker_trades(ui, symbol, trades));
                }
            }
            PaneKind::Profile { query, data, loading } => {
                actions.extend(congress_view::profile(ui, query, data.as_deref(), *loading))
            }
            PaneKind::Politicians => {
                actions.extend(congress_view::politicians(ui, &self.politicians, &mut self.pol_search))
            }
            PaneKind::Alerts => {
                let (a, seen) = congress_view::alerts(ui, &self.alerts);
                actions.extend(a);
                if seen {
                    self.worker.send(Request::MarkAlertsSeen);
                }
            }
            PaneKind::Wei => actions.extend(markets_view::wei(ui, &self.quotes, self.wei_updated.as_deref())),
            PaneKind::Curve => actions.extend(markets_view::curve(ui, self.curves.as_deref())),
            PaneKind::Search { query } => {
                let hits = if self.net_hits.0 == *query { self.net_hits.1.as_slice() } else { &[] };
                let perps: Vec<&str> = perps.iter().map(String::as_str).collect();
                let (a, changed) = markets_view::search(ui, query, hits, &perps);
                actions.extend(a);
                if changed && query.trim().len() >= 2 {
                    super::queue_search(&mut self.search_pending, &mut self.search_latest, &self.worker, ui.ctx(), query.clone());
                }
            }
            PaneKind::News(n) => {
                if let Some(refresh) = news(ui, n) {
                    n.fetched = None;
                    n.loading = refresh;
                }
            }
            PaneKind::Script(pane) => {
                ui.label(RichText::new(&pane.symbol).color(amber()));
                match pane.output.as_ref() {
                    Some(Ok(output)) if !output.metrics.is_empty() => {
                        if !output.fiscal_years.is_empty() {
                            ui.label(RichText::new(format!("Fiscal years ended {}", output.fiscal_years.join(" / "))).color(muted()));
                        }
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            egui::Grid::new("script-metrics").show(ui, |ui| {
                                for metric in &output.metrics {
                                    ui.label(&metric.label);
                                    ui.label(metric.value.map_or_else(|| "—".into(), |v| format!("{v:.1}{}", metric.unit)));
                                    ui.end_row();
                                }
                            });
                        });
                    }
                    Some(Ok(_)) => { ui.label(RichText::new("No metrics returned").color(muted())); }
                    Some(Err(error)) => { ui.label(RichText::new(error).color(theme::down())); }
                    None => { ui.label(RichText::new("Loading script data…").color(muted())); }
                }
            }
            PaneKind::Description { symbol, des, des_reload_error, preview, news, .. } => {
                actions.extend(description(
                    ui, symbol, self.worker.cached_listing(symbol), self.snapshots.get(symbol), des.as_deref(),
                    des_reload_error.as_deref(), preview.as_ref(), news.as_deref(),
                ));
            }
            PaneKind::Options(o) => {
                let (a, refetch) = super::options_view::options_chain(ui, o);
                actions.extend(a);
                if refetch {
                    o.fetched = None;
                }
            }
            PaneKind::OrderBook(b) => {
                if let Some(a) = order_book(ui, b, switch_to) {
                    actions.push(a);
                }
            }

            PaneKind::Watchlist | PaneKind::Settings | PaneKind::Help | PaneKind::Chart(_) => {}
        }
        match self.panes[i].kind {
            PaneKind::Watchlist => actions.extend(self.watchlist(ui)),
            PaneKind::Help => self.help_panel(ui),
            PaneKind::Settings => {
                let cmds = self.settings_panel(ui);
                self.run_settings_cmds(cmds);
            }
            _ => {}
        }
        (actions, false)
    }

    fn watchlist(&mut self, ui: &mut Ui) -> Vec<Action> {
        let mut out = Vec::new();
        let row_h = dp(22.0);
        let w = ui.available_width();
        let (hdr, _) = ui.allocate_exact_size(vec2(w, row_h), Sense::hover());
        let p = ui.painter();
        p.rect_filled(hdr, theme::CONTROL_RADIUS, theme::header());
        let cols = [0.0, 0.34, 0.58, 0.79, 1.0];
        let col = |r: Rect, k: usize| r.left() + 8.0 + (r.width() - 16.0) * cols[k];
        p.text(pos2(col(hdr, 0), hdr.center().y), Align2::LEFT_CENTER, "Security", ui_font(11.5), muted());
        for (k, h) in [(2, "Last"), (3, "Change"), (4, "%")] {
            p.text(pos2(col(hdr, k), hdr.center().y), Align2::RIGHT_CENTER, h, ui_font(11.5), muted());
        }
        let mut remove = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for s in &self.watchlist {
                let sec = tr_data::security(s);
                let (r, resp) = ui.allocate_exact_size(vec2(w, row_h), Sense::click());
                widgets::hover_wash(ui, r, &resp, false);
                let p = ui.painter();
                let tick = p.layout_no_wrap(sec.ticker.clone(), mono(12.5), amber());
                let label_x = col(r, 0) + tick.size().x.max(66.0) + 8.0;
                p.galley(pos2(col(r, 0), r.center().y - tick.size().y / 2.0), tick, amber());
                let (label, lc) = match sec.class {
                    tr_core::AssetClass::Perp => (tr_core::perps::badge(s), theme::perp()),
                    c => (c.yellow_key().label().to_string(), muted()),
                };
                p.text(pos2(label_x, r.center().y), Align2::LEFT_CENTER, label, ui_font(11.0), lc);
                match self.quotes.get(s) {
                    Some(q) => {
                        let c = if q.change() >= 0.0 { theme::up() } else { theme::down() };
                        let d = sec.decimals(q.last);
                        p.text(
                            pos2(col(r, 2), r.center().y),
                            Align2::RIGHT_CENTER,
                            format!("{:.d$}", q.last),
                            mono(12.5),
                            text(),
                        );
                        p.text(
                            pos2(col(r, 3), r.center().y),
                            Align2::RIGHT_CENTER,
                            markets_view::change_text(&sec, q),
                            mono(12.5),
                            c,
                        );
                        p.text(
                            pos2(col(r, 4), r.center().y),
                            Align2::RIGHT_CENTER,
                            format!("{:+.2}%", q.change_pct()),
                            mono(12.5),
                            c,
                        );
                    }
                    None => {
                        p.text(pos2(col(r, 4), r.center().y), Align2::RIGHT_CENTER, "…", mono(12.5), muted());
                    }
                }
                let resp = match self.quotes.get(s) {
                    Some(q) if q.detail.is_some() => resp.on_hover_text(markets_view::quote_tooltip(&sec, q)),
                    _ => resp,
                };
                if resp.clicked() {
                    out.push(Action::OpenChart(s.clone()));
                }
                resp.context_menu(|ui| {
                    if ui.button("Open Chart").clicked() {
                        out.push(Action::OpenChart(s.clone()));
                        ui.close();
                    }
                    if sec.has_congress_trades() && ui.button("Who in Congress Traded This").clicked() {
                        out.push(Action::OpenTicker(sec.ticker.clone()));
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Remove from Watchlist").clicked() {
                        remove = Some(s.clone());
                        ui.close();
                    }
                });
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new("WL ADD <KEY> to add · right-click a row for options").font(ui_font(11.0)).color(muted()),
            );
        });
        if let Some(s) = remove {
            self.watchlist.retain(|x| *x != s);
        }
        out
    }
}

/// Headlines list. Returns `Some(_)` when a refresh was requested.
fn news(ui: &mut Ui, n: &mut super::NewsPane) -> Option<bool> {
    let mut refresh = None;
    ui.horizontal_wrapped(|ui| {
        let title = match &n.symbol {
            Some(s) => format!("{} headlines", tr_data::security(s).key()),
            None => "Top market headlines".into(),
        };
        ui.label(RichText::new(title).font(ui_font(12.5)).color(text()));
        if n.loading {
            ui.add(egui::Spinner::new().size(12.0));
        }
        if n.symbol.is_some() && ui.small_button("Top News").on_hover_text("General market headlines").clicked() {
            n.symbol = None;
            n.items.clear();
            refresh = Some(true);
        }
        if ui.small_button("Refresh").clicked() {
            refresh = Some(true);
        }
    });
    ui.add_space(2.0);
    if let Some(e) = &n.error {
        ui.label(RichText::new(format!("Could not load news: {e}")).font(ui_font(12.0)).color(theme::down()));
    } else if n.items.is_empty() && !n.loading {
        ui.label(RichText::new("No headlines available.").font(ui_font(12.0)).color(muted()));
    }
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| news_rows(ui, &n.items));
    refresh
}

fn news_rows(ui: &mut Ui, items: &[tr_data::NewsItem]) {
    let now = chrono::Utc::now().timestamp();
    let w = ui.available_width();
    for item in items {
        let age = (now - item.ts).max(0);
        let when = if age < 3600 {
            format!("{}m", age / 60)
        } else if age < 86_400 {
            format!("{}h", age / 3600)
        } else {
            chrono::DateTime::from_timestamp(item.ts, 0).map(|d| d.format("%b %d").to_string()).unwrap_or_default()
        };
        let title = ui.painter().layout(item.title.clone(), ui_font(13.0), text(), (w - 70.0).max(80.0));
        let h = title.size().y + dp(20.0);
        let (r, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
        widgets::hover_wash(ui, r, &resp, false);
        let p = ui.painter();
        p.text(pos2(r.left() + 6.0, r.top() + 4.0), Align2::LEFT_TOP, &when, mono(11.0), amber());
        let tpos = pos2(r.left() + 60.0, r.top() + 3.0);
        let th = title.size().y;
        p.galley(tpos, title, text());
        p.text(pos2(tpos.x, tpos.y + th + 2.0), Align2::LEFT_TOP, &item.publisher, ui_font(11.0), muted());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(&item.link));
        }
        resp.on_hover_text(&item.link).context_menu(|ui| {
            if ui.button("Open in Browser").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(&item.link));
                ui.close();
            }
            if ui.button("Copy Link").clicked() {
                ui.ctx().copy_text(item.link.clone());
                ui.close();
            }
        });
        p.hline(r.x_range(), r.bottom(), Stroke::new(1.0, theme::border()));
    }
}

/// Bucket sizes offered for a book around `mid`: raw plus three decades of the price scale.
pub fn group_steps(mid: f64) -> [f64; 4] {
    let base = 10f64.powi((mid.abs().max(1e-9).log10().floor() as i32) - 4);
    [0.0, base, base * 10.0, base * 100.0]
}

fn fmt_size(q: f64) -> String {
    if q >= 1e6 {
        format!("{:.2}M", q / 1e6)
    } else if q >= 1e3 {
        format!("{:.2}K", q / 1e3)
    } else if q >= 1.0 {
        format!("{q:.3}")
    } else {
        format!("{q:.5}")
    }
}

/// Price ladder: asks above, bids below, depth bars by cumulative size. `perp` is the live
/// HIP-3 perp linked to the pane's security, whose book it can show instead of a simulated one.
fn order_book(ui: &mut Ui, b: &mut super::BookPane, perp: Option<&'static str>) -> Option<Action> {
    let mut action = None;
    let key = tr_data::security(&b.symbol);
    let book: Option<OrderBook> = b.book.as_ref().map(|x| x.grouped(b.group));
    let mut show_perp = false;
    ui.horizontal_wrapped(|ui| {
        let r = ui.label(RichText::new(&key.ticker).font(mono(13.0)).color(amber())).interact(Sense::click());
        if r.clicked() {
            action = Some(Action::OpenChart(b.symbol.clone()));
        }
        r.on_hover_text("Open chart");
        if key.class == tr_core::AssetClass::Perp {
            let tip = match tr_core::perps::link_for(&b.symbol) {
                Some(l) => format!(
                    "The perp's own book on Hyperliquid. It references {}; it is not that market's book.",
                    l.reference
                ),
                None => "The perp's own book on Hyperliquid.".into(),
            };
            ui.label(RichText::new(tr_core::perps::badge(&b.symbol)).font(ui_font(11.5)).color(theme::perp()))
                .on_hover_text(tip);
        }
        if let Some(bk) = &book {
            ui.label(RichText::new(&bk.source).font(ui_font(11.5)).color(muted()));
            if bk.simulated {
                ui.label(
                    RichText::new(" SIMULATED ").font(ui_font(10.5)).color(Color32::BLACK).background_color(amber()),
                )
                .on_hover_text("No free public order book for this market (or offline); levels are synthetic.");
            }
        }
    });
    // A listed instrument with no public book, but a live perp on the same underlying.
    if let Some(perp) = perp.filter(|p| tr_core::perps::is_perp(p) && book.as_ref().is_none_or(|bk| bk.simulated)) {
        ui.horizontal_wrapped(|ui| {
            let label = format!("Show the {perp} perp's book");
            let tip = format!(
                "Load the book of {perp} ({}) here. It is the perp's order book on Hyperliquid, not {}'s.",
                tr_core::perps::badge(perp),
                key.key()
            );
            show_perp = ui.small_button(RichText::new(label).color(theme::perp())).on_hover_text(tip).clicked();
        });
    }
    if show_perp && let Some(perp) = perp {
        b.symbol = perp.to_string();
        b.book = None;
        b.error = None;
        b.fetched = None;
        b.pending = false;
        return action;
    }
    ui.horizontal_wrapped(|ui| {
        let depths = [10usize, 20, 50];
        let dl = ["10", "20", "50"];
        if let Some(i) =
            widgets::segmented(ui, ("book-depth", &b.symbol), &dl, depths.iter().position(|&x| x == b.depth), 20.0)
        {
            b.depth = depths[i];
            b.fetched = None;
        }
        let mid = b.book.as_ref().and_then(OrderBook::mid).unwrap_or(1.0);
        let steps = group_steps(mid);
        let d = key.decimals(mid);
        let labels: Vec<String> =
            steps.iter().map(|s| if *s == 0.0 { "Raw".into() } else { format!("{:.*}", d.min(8), s) }).collect();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let sel = steps.iter().position(|s| (*s - b.group).abs() < 1e-12);
        if let Some(i) = widgets::segmented(ui, ("book-group", &b.symbol), &refs, sel, 20.0) {
            b.group = steps[i];
        }
    });
    if let Some(e) = &b.error {
        ui.label(RichText::new(e).font(ui_font(12.0)).color(theme::down()));
    }
    let Some(book) = book else {
        ui.add(egui::Spinner::new());
        return action;
    };
    let rect = ui.available_rect_before_wrap();
    let d = key.decimals(book.mid().unwrap_or(1.0));
    let row = dp(18.0);
    let rows_each = (((rect.height() - row * 2.0) / row / 2.0).floor() as usize).max(1);
    let asks: Vec<_> = book.asks.iter().take(rows_each).copied().collect();
    let bids: Vec<_> = book.bids.iter().take(rows_each).copied().collect();
    let cum = |v: &[(f64, f64)]| {
        v.iter()
            .scan(0.0, |acc, &(p, q)| {
                *acc += q;
                Some((p, q, *acc))
            })
            .collect::<Vec<_>>()
    };
    let (asks, bids) = (cum(&asks), cum(&bids));
    let max_cum = asks.last().map_or(0.0, |x| x.2).max(bids.last().map_or(0.0, |x| x.2)).max(1e-12);
    let p = ui.painter_at(rect);
    let w = rect.width();
    // Columns sized from the widest price so narrow panes stay legible.
    let price_w =
        p.layout_no_wrap(format!("{:.*}", d, book.asks.last().map_or(1.0, |l| l.0)), mono(12.0), text()).size().x;
    let show_total = w > price_w + 170.0;
    let x_price = rect.left() + (price_w + 8.0).max(w * 0.3);
    let x_total = rect.right() - 6.0;
    let x_size = if show_total { (x_price + x_total) / 2.0 } else { x_total };
    let mut y = rect.top();
    for (label, x) in [("Price", x_price), ("Size", x_size), ("Total", x_total)] {
        if label != "Total" || show_total {
            p.text(pos2(x, y + row / 2.0), Align2::RIGHT_CENTER, label, ui_font(11.0), muted());
        }
    }
    y += row;
    let draw = |y: f64, level: (f64, f64, f64), up: bool| {
        let y = y as f32;
        let c = if up { theme::up() } else { theme::down() };
        let frac = (level.2 / max_cum) as f32;
        let bar = Rect::from_min_max(pos2(rect.right() - w * frac, y + 1.0), pos2(rect.right(), y + row - 1.0));
        p.rect_filled(bar, 2.0, c.gamma_multiply(0.14));
        p.text(pos2(x_price, y + row / 2.0), Align2::RIGHT_CENTER, format!("{:.*}", d, level.0), mono(12.0), c);
        p.text(pos2(x_size, y + row / 2.0), Align2::RIGHT_CENTER, fmt_size(level.1), mono(12.0), text());
        if show_total {
            p.text(pos2(x_total, y + row / 2.0), Align2::RIGHT_CENTER, fmt_size(level.2), mono(12.0), muted());
        }
    };
    // Asks: best ask nearest the spread row.
    for (k, level) in asks.iter().enumerate().rev() {
        let at = y as f64 + (asks.len() - 1 - k) as f64 * row as f64;
        draw(at, *level, false);
    }
    y += asks.len() as f32 * row;
    let spread_r = Rect::from_min_size(pos2(rect.left(), y), vec2(w, row));
    p.rect_filled(spread_r, 3.0, theme::header());
    if let (Some(mid), Some(spread)) = (book.mid(), book.spread()) {
        p.text(pos2(x_price, spread_r.center().y), Align2::RIGHT_CENTER, format!("{:.*}", d, mid), mono(12.5), text());
        let spread_text = if show_total {
            format!("spread {:.*} ({:.1} bp)", d, spread, spread / mid * 1e4)
        } else {
            format!("{:.1} bp", spread / mid * 1e4)
        };
        p.text(pos2(x_total, spread_r.center().y), Align2::RIGHT_CENTER, spread_text, ui_font(11.0), muted());
    }
    y += row;
    for (k, level) in bids.iter().enumerate() {
        draw((y + k as f32 * row) as f64, *level, true);
    }
    ui.allocate_rect(rect, Sense::hover());
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_steps_scale_with_price() {
        assert_eq!(group_steps(82_000.0), [0.0, 1.0, 10.0, 100.0]);
        let fx = group_steps(1.09);
        assert!((fx[1] - 1e-4).abs() < 1e-12);
        assert_eq!(fmt_size(1_500.0), "1.50K");
        assert_eq!(fmt_size(0.5), "0.50000");
    }
}
