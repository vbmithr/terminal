//! Bounded, read-only Rhai panes. The host resolves data before evaluating a script.

use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use rhai::{Array, Dynamic, Engine, EvalAltResult, ImmutableString, Map, Position, Scope};

use crate::rayforce_history::{FinancialPeriod, IssuerProfile};
use crate::worker::PricePreview;

const SOURCE_LIMIT: usize = 16 * 1024;
const METRIC_LIMIT: usize = 20;

#[derive(Debug)]
pub struct Metric {
    pub label: String,
    pub value: Option<f64>,
    pub unit: String,
}

#[derive(Debug)]
pub struct ScriptOutput {
    pub metrics: Vec<Metric>,
    pub fiscal_years: Vec<String>,
}

pub struct ScriptPane {
    pub symbol: String,
    pub name: String,
    pub source: String,
    pub requested: Option<Instant>,
    pub output: Option<Result<ScriptOutput, String>>,
}

impl ScriptPane {
    pub fn new(symbol: String, name: String, source: String) -> Self {
        Self { symbol, name, source, requested: None, output: None }
    }
}

pub fn read_source(path: &Path) -> Result<(String, String)> {
    ensure!(path.metadata()?.is_file(), "script must be a regular file");
    let mut source = String::new();
    std::fs::File::open(path)?.take(SOURCE_LIMIT as u64 + 1).read_to_string(&mut source)?;
    ensure!(source.len() <= SOURCE_LIMIT, "script exceeds 16 KiB");
    let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Script").to_owned();
    Ok((name, source))
}

pub fn evaluate(
    source: &str,
    symbol: &str,
    profile: Result<Option<&IssuerProfile>, &str>,
    daily: Option<&PricePreview>,
) -> Result<ScriptOutput> {
    ensure!(source.len() <= SOURCE_LIMIT, "script exceeds 16 KiB");
    let periods = profile.ok().flatten().map(|p| p.annual.as_slice()).unwrap_or_default();
    let mut scope = panel_scope(symbol, profile, daily);
    let result = run(&engine(), &mut scope, source)?;
    ensure!(result.len() <= METRIC_LIMIT, "script returned more than {METRIC_LIMIT} metrics");
    let mut metrics = Vec::new();
    for row in result {
        let mut row = row.try_cast::<Map>().context("each metric must be a map")?;
        let label =
            row.remove("label").and_then(Dynamic::try_cast::<ImmutableString>).context("metric needs a text label")?;
        let unit = match row.remove("unit") {
            Some(unit) => unit.try_cast::<ImmutableString>().context("metric unit must be text")?,
            None => ImmutableString::new(),
        };
        let value = match row.remove("value").context("metric needs a value")? {
            v if v.is_unit() => None,
            v => {
                let value = v
                    .as_float()
                    .or_else(|_| v.as_int().map(|n| n as f64))
                    .map_err(|_| anyhow::anyhow!("metric value must be a number or ()"))?;
                ensure!(value.is_finite(), "metric value must be finite");
                Some(value)
            }
        };
        ensure!(row.is_empty(), "metric contains an unknown field");
        metrics.push(Metric { label: label.to_string(), value, unit: unit.to_string() });
    }
    Ok(ScriptOutput { metrics, fiscal_years: periods.iter().map(|p| p.period_end.clone()).collect() })
}

const STAT_SAMPLE_LIMIT: usize = PricePreview::LIMIT;

fn stat_error(message: impl Into<String>) -> Box<EvalAltResult> {
    EvalAltResult::ErrorArithmetic(message.into(), Position::NONE).into()
}

fn validate_sample(sample: &Array, minimum: usize) -> Result<(), Box<EvalAltResult>> {
    if !(minimum..=STAT_SAMPLE_LIMIT).contains(&sample.len()) {
        return Err(stat_error(format!("expected {minimum}–{STAT_SAMPLE_LIMIT} observations")));
    }
    if sample.iter().any(|value| !value.is_int() && !value.as_float().is_ok_and(f64::is_finite)) {
        return Err(stat_error("observations must be finite numbers"));
    }
    Ok(())
}

fn sample_std(mut sample: Array) -> Result<f64, Box<EvalAltResult>> {
    validate_sample(&sample, 2)?;
    let value = rhai_sci::stats::std(&mut sample)?
        .as_float()
        .map_err(|_| stat_error("standard deviation did not return a number"))?;
    if !value.is_finite() {
        return Err(stat_error("standard deviation is outside the numeric range"));
    }
    Ok(value)
}

fn percentile(mut sample: Array, percentile: Dynamic) -> Result<f64, Box<EvalAltResult>> {
    validate_sample(&sample, 1)?;
    let p = percentile
        .as_float()
        .or_else(|_| percentile.as_int().map(|n| n as f64))
        .map_err(|_| stat_error("percentile must be a number from 0 to 100"))?;
    if !(0.0..=100.0).contains(&p) {
        return Err(stat_error("percentile must be a number from 0 to 100"));
    }
    let value = rhai_sci::stats::prctile(&mut sample, Dynamic::from_float(p))?;
    if !value.is_finite() {
        return Err(stat_error("percentile is outside the numeric range"));
    }
    Ok(value)
}

fn engine() -> Engine {
    let mut engine = Engine::new();
    engine
        .set_max_operations(20_000)
        .set_max_call_levels(16)
        .set_max_expr_depths(32, 16)
        .set_max_string_size(4_096)
        .set_max_array_size(512)
        // Rhai counts nested entries when a script passes the full daily input to a helper.
        .set_max_map_size(4_096)
        .on_print(|_| {})
        .on_debug(|_, _, _| {})
        .register_fn("std", sample_std)
        .register_fn("prctile", percentile);

    engine
}

fn run(engine: &Engine, scope: &mut Scope<'_>, source: &str) -> Result<Array> {
    engine.eval_with_scope::<Array>(scope, source).map_err(|error| anyhow::anyhow!("{error}"))
}

fn period_map(period: &FinancialPeriod) -> Map {
    let number = |value: Option<f64>| value.map_or(Dynamic::UNIT, Dynamic::from_float);
    Map::from_iter([
        ("period_start".into(), Dynamic::from(period.period_start.clone())),
        ("period_end".into(), Dynamic::from(period.period_end.clone())),
        ("currency".into(), Dynamic::from(period.currency.clone())),
        ("revenue".into(), number(period.revenue)),
        ("net_income".into(), number(period.net_income)),
        ("gross_profit".into(), number(period.gross_profit)),
        ("operating_income".into(), number(period.operating_income)),
        ("operating_cash_flow".into(), number(period.operating_cash_flow)),
        ("capital_expenditures".into(), number(period.capital_expenditures)),
        ("free_cash_flow".into(), number(period.free_cash_flow())),
        ("diluted_eps".into(), number(period.diluted_eps)),
    ])
}

/// Match an issuer's fiscal periods using both boundaries to allow for 52/53-week calendars.
fn prior_year_quarter<'a>(period: &FinancialPeriod, quarters: &'a [FinancialPeriod]) -> Option<&'a FinancialPeriod> {
    let date = |text| chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok();
    let near_year_before = |current: chrono::NaiveDate, earlier| {
        date(earlier).is_some_and(|earlier| (350..=380).contains(&(current - earlier).num_days()))
    };
    let start = date(&period.period_start)?;
    let end = date(&period.period_end)?;
    let mut matches = quarters.iter().filter(|other| {
        period.currency == other.currency
            && near_year_before(start, &other.period_start)
            && near_year_before(end, &other.period_end)
    });
    let matched = matches.next()?;
    matches.next().is_none().then_some(matched)
}

fn panel_scope(
    symbol: &str,
    issuer: Result<Option<&IssuerProfile>, &str>,
    daily: Option<&PricePreview>,
) -> Scope<'static> {
    let profile = issuer.ok().flatten();
    let annual = profile.map(|p| p.annual.as_slice()).unwrap_or_default();
    let quarterly = profile.map(|p| p.quarterly.as_slice()).unwrap_or_default();
    let mut scope = Scope::new();
    scope.push_constant("symbol", symbol.to_owned());
    scope.push_constant("annual", annual.iter().map(|p| Dynamic::from_map(period_map(p))).collect::<Array>());
    scope.push_constant(
        "quarterly",
        quarterly
            .iter()
            .map(|period| {
                let mut fields = period_map(period);
                let prior =
                    prior_year_quarter(period, quarterly).map_or(Dynamic::UNIT, |p| Dynamic::from_map(period_map(p)));
                fields.insert("prior_year".into(), prior);
                fields.insert(
                    "revenue_calculated".into(),
                    Dynamic::from_bool(period.sources.as_ref().is_some_and(|s| !s.revenue_ytd_url.is_empty())),
                );
                fields.insert(
                    "net_income_calculated".into(),
                    Dynamic::from_bool(period.sources.as_ref().is_some_and(|s| !s.net_income_ytd_url.is_empty())),
                );
                fields.insert(
                    "gross_profit_calculated".into(),
                    Dynamic::from_bool(period.sources.as_ref().is_some_and(|s| !s.gross_profit_ytd_url.is_empty())),
                );
                fields.insert(
                    "operating_income_calculated".into(),
                    Dynamic::from_bool(period.sources.as_ref().is_some_and(|s| !s.operating_income_ytd_url.is_empty())),
                );
                fields.insert(
                    "operating_cash_flow_calculated".into(),
                    Dynamic::from_bool(
                        period.sources.as_ref().is_some_and(|s| !s.operating_cash_flow_ytd_url.is_empty()),
                    ),
                );
                fields.insert(
                    "capital_expenditures_calculated".into(),
                    Dynamic::from_bool(
                        period.sources.as_ref().is_some_and(|s| !s.capital_expenditures_ytd_url.is_empty()),
                    ),
                );
                Dynamic::from_map(fields)
            })
            .collect::<Array>(),
    );
    scope.push_constant("issuer_unavailable", issuer.is_err());
    let bars = daily.map_or(&[][..], |daily| daily.bars.as_slice());
    let number = |value: f64| if value.is_finite() { Dynamic::from_float(value) } else { Dynamic::UNIT };
    let daily_bars = bars[bars.len().saturating_sub(PricePreview::LIMIT)..]
        .iter()
        .map(|bar| {
            let date = chrono::DateTime::from_timestamp(bar.ts, 0)
                .map(|date| date.date_naive().to_string())
                .unwrap_or_default();
            Dynamic::from_map(Map::from_iter([
                ("ts".into(), Dynamic::from_int(bar.ts)),
                ("date".into(), Dynamic::from(date)),
                ("open".into(), number(bar.open)),
                ("high".into(), number(bar.high)),
                ("low".into(), number(bar.low)),
                ("close".into(), number(bar.close)),
                ("volume".into(), number(bar.volume)),
            ]))
        })
        .collect::<Array>();
    scope.push_constant("daily", daily_bars);
    scope.push_constant("daily_covers_year", daily.is_some_and(|daily| daily.covers_year));
    scope.push_constant("daily_source", daily.map_or(Dynamic::UNIT, |daily| Dynamic::from(daily.source.clone())));
    scope
}

const DEFAULT_DES: &str = include_str!("../../examples/des.rhai");

pub fn default_des_path(config: &Path) -> PathBuf {
    config.join("scripts").join("des.rhai")
}

pub fn seed_des_script(config: &Path) -> std::io::Result<()> {
    use std::fs;
    use std::io::{ErrorKind, Write};

    let path = default_des_path(config);
    match fs::symlink_metadata(&path) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    fs::create_dir_all(config.join("scripts"))?;

    // Publish the complete script without replacing a file another instance or the user created.
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temporary =
        path.with_extension(format!("rhai.{}.{}.seed", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
    let result = file.write_all(DEFAULT_DES.as_bytes());
    drop(file);
    let result = result.and_then(|()| match fs::hard_link(&temporary, &path) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        result => result,
    });
    let _ = fs::remove_file(temporary);
    result
}

#[derive(Debug)]
pub struct DesPresentation {
    pub profile: Result<Option<IssuerProfile>, String>,
    pub sections: Vec<DesBlock>,
    pub override_error: Option<String>,
}

#[derive(Debug)]
pub enum DesBlock {
    Section(Box<DesSection>),
    Security,
    Quote(Vec<String>),
    Listing { title: String, fields: Vec<(String, String)> },
    PricePreview,
    News { title: String, limit: usize },
    IssuerSources,
    QuarterlySources,
    Functions,
}

#[derive(Debug)]
pub struct DesSection {
    pub title: String,
    pub lines: Vec<String>,
    pub caption: String,
    pub columns: Vec<String>,
    pub column_hints: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

pub enum DesSource {
    Bundled,
    Override { source: String, path: PathBuf },
    ReadError(String),
}

impl DesSource {
    pub fn read(path: Option<PathBuf>) -> Self {
        match path {
            None => Self::Bundled,
            Some(path) => match read_source(&path) {
                Ok((_, source)) => Self::Override { source, path },
                Err(error) => Self::ReadError(format!("{}: {error:#}", path.display())),
            },
        }
    }

    pub fn evaluate(
        &self,
        symbol: &str,
        profile: Result<Option<IssuerProfile>, String>,
        daily: Option<&PricePreview>,
    ) -> Result<DesPresentation> {
        let override_error = match self {
            Self::Bundled => None,
            Self::ReadError(error) => Some(error.clone()),
            Self::Override { source, path } => match describe(source, symbol, &profile, daily) {
                Ok(sections) => return Ok(DesPresentation { profile, sections, override_error: None }),
                Err(error) => Some(format!("{}: {error:#}", path.display())),
            },
        };
        let sections = describe(DEFAULT_DES, symbol, &profile, daily).context("bundled DES script failed")?;
        Ok(DesPresentation { profile, sections, override_error })
    }
}

fn describe(
    source: &str,
    symbol: &str,
    profile: &Result<Option<IssuerProfile>, String>,
    daily: Option<&PricePreview>,
) -> Result<Vec<DesBlock>> {
    let mut engine = engine();
    engine.register_fn("decimal", |value: Dynamic, places: i64| {
        let places = places.clamp(0, 8) as usize;
        value
            .as_float()
            .or_else(|_| value.as_int().map(|n| n as f64))
            .ok()
            .filter(|value| value.is_finite())
            .map_or_else(|| "—".into(), |value| format!("{value:.places$}"))
    });
    let security = tr_data::security(symbol);
    let asset_class = security.class.label();
    engine.register_fn("price_text", move |value: f64| {
        let places = security.decimals(value);
        format!("{value:.places$}")
    });
    let profile = profile.as_ref().map(Option::as_ref).map_err(String::as_str);
    let mut scope = panel_scope(symbol, profile, daily);
    let cached = profile.ok().flatten();
    scope.push_constant("asset_class", asset_class);
    let issuer = cached
        .map(|profile| {
            Dynamic::from_map(Map::from_iter([
                ("name".into(), Dynamic::from(profile.name.clone())),
                ("industry".into(), Dynamic::from(profile.industry.clone())),
                ("business".into(), Dynamic::from(profile.business.clone())),
                ("filing_label".into(), Dynamic::from(profile.filing_label().unwrap_or_default().to_owned())),
                ("filing_date".into(), Dynamic::from(profile.filing_date.clone())),
                ("refreshed_at".into(), Dynamic::from(profile.refreshed_at.clone())),
                ("cik".into(), Dynamic::from(profile.cik)),
            ]))
        })
        .unwrap_or(Dynamic::UNIT);
    scope.push_constant("issuer", issuer);
    let blocks = run(&engine, &mut scope, source)?;
    ensure!(blocks.len() <= 12, "DES script returned more than 12 blocks");
    blocks.into_iter().map(des_block).collect()
}

fn des_block(value: Dynamic) -> Result<DesBlock> {
    let mut block = value.try_cast::<Map>().context("each DES block must be a map")?;
    let Some(widget) = block.remove("widget") else {
        return des_section(block).map(|section| DesBlock::Section(Box::new(section)));
    };
    let widget = des_text(widget)?;
    let result = match widget.as_str() {
        "security" => DesBlock::Security,
        "quote" => {
            let fields = des_text_array(block.remove("fields").context("quote widget needs fields")?)?;
            ensure!(
                fields.iter().all(|field| matches!(field.as_str(), "price" | "snapshot" | "details")),
                "unknown DES quote field"
            );
            DesBlock::Quote(fields)
        }
        "listing" => {
            let title = des_text(block.remove("title").context("listing widget needs a title")?)?;
            let fields = block
                .remove("fields")
                .and_then(Dynamic::try_cast::<Array>)
                .context("listing widget needs a fields array")?;
            let fields = fields
                .into_iter()
                .map(|field| {
                    let [key, label]: [String; 2] = des_text_array(field)?
                        .try_into()
                        .map_err(|_| anyhow::anyhow!("listing field must contain a key and label"))?;
                    ensure!(
                        matches!(
                            key.as_str(),
                            "venue"
                                | "kind"
                                | "base"
                                | "quote"
                                | "margin"
                                | "status"
                                | "state"
                                | "listed"
                                | "expiry"
                                | "delisted"
                                | "first_bar"
                                | "last_bar"
                        ),
                        "unknown DES listing field {key}"
                    );
                    Ok((key, label))
                })
                .collect::<Result<_>>()?;
            DesBlock::Listing { title, fields }
        }
        "price_preview" => DesBlock::PricePreview,
        "news" => {
            let title = block.remove("title").map(des_text).transpose()?.unwrap_or_else(|| "News".into());
            let limit = block.remove("limit").map(|value| {
                let limit = value.as_int().map_err(|_| anyhow::anyhow!("news limit must be an integer"))?;
                ensure!((1..=25).contains(&limit), "news limit must be from 1 to 25");
                Ok::<_, anyhow::Error>(limit as usize)
            }).transpose()?.unwrap_or(5);
            DesBlock::News { title, limit }
        }
        "issuer_sources" => DesBlock::IssuerSources,
        "quarterly_sources" => DesBlock::QuarterlySources,
        "functions" => DesBlock::Functions,
        _ => anyhow::bail!("unknown DES widget {widget}"),
    };
    ensure!(block.is_empty(), "DES widget contains an unknown field");
    Ok(result)
}

fn des_section(mut section: Map) -> Result<DesSection> {
    let title = section.remove("title").context("DES section needs a title").and_then(des_text)?;
    let caption = section.remove("caption").map(des_text).transpose()?.unwrap_or_default();
    let lines = section.remove("lines").map(des_text_array).transpose()?.unwrap_or_default();
    let columns = section.remove("columns").map(des_text_array).transpose()?.unwrap_or_default();
    let column_hints = section.remove("column_hints").map(des_text_array).transpose()?.unwrap_or_default();
    let rows = section.remove("rows").map_or_else(
        || Ok(Vec::new()),
        |rows| {
            rows.try_cast::<Array>()
                .context("DES table rows must be an array")?
                .into_iter()
                .map(des_text_array)
                .collect::<Result<Vec<_>>>()
        },
    )?;
    ensure!(section.is_empty(), "DES section contains an unknown field");
    ensure!(columns.len() <= 16 && rows.len() <= 32, "DES table exceeds 16 columns or 32 rows");
    ensure!(
        rows.is_empty() || (!columns.is_empty() && rows.iter().all(|row| row.len() == columns.len())),
        "DES table rows must match its columns"
    );
    ensure!(column_hints.is_empty() || column_hints.len() == columns.len(), "DES column hints must match its columns");
    Ok(DesSection { title, lines, caption, columns, column_hints, rows })
}

fn des_text(value: Dynamic) -> Result<String> {
    value.try_cast::<ImmutableString>().map(|value| value.to_string()).context("DES text fields must be strings")
}

fn des_text_array(value: Dynamic) -> Result<Vec<String>> {
    value.try_cast::<Array>().context("DES text list must be an array")?.into_iter().map(des_text).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_des_is_editable_and_survives_startup() {
        let config = crate::worker::config_dir().join("seeded-des-test");
        seed_des_script(&config).unwrap();
        let path = default_des_path(&config);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_DES);
        let custom = r#"[#{ widget: "security" }]"#;
        std::fs::write(&path, custom).unwrap();

        seed_des_script(&config).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), custom);
        let des = DesSource::read(Some(path)).evaluate("EXAMPLE", Ok(None), None).unwrap();
        assert!(matches!(des.sections.as_slice(), [DesBlock::Security]));
        std::fs::remove_dir_all(config).unwrap();
    }

    #[test]
    fn des_renders_cached_facts() {
        let profile = IssuerProfile {
            cik: 1,
            name: "Example".into(),
            industry: "Semiconductors".into(),
            website: String::new(),
            business: "Makes chips.".into(),
            filing_url: "https://www.sec.gov/Archives/edgar/data/1/example.htm".into(),
            filing_date: "2026-01-15".into(),
            refreshed_at: String::new(),
            annual: vec![
                FinancialPeriod {
                    period_start: "2025-01-01".into(),
                    period_end: "2025-12-31".into(),
                    currency: "USD".into(),
                    revenue: Some(125_000_000.0),
                    net_income: None,
                    gross_profit: Some(80_000_000.0),
                    operating_income: Some(40_000_000.0),
                    operating_cash_flow: Some(45_000_000.0),
                    capital_expenditures: Some(5_000_000.0),
                    diluted_eps: Some(1.5),
                    sources: None,
                },
                FinancialPeriod {
                    period_start: "2024-01-01".into(),
                    period_end: "2024-12-31".into(),
                    currency: "USD".into(),
                    revenue: Some(100_000_000.0),
                    net_income: Some(16_000_000.0),
                    gross_profit: None,
                    operating_income: None,
                    operating_cash_flow: None,
                    capital_expenditures: None,
                    diluted_eps: Some(1.0),
                    sources: None,
                },
            ],
            quarterly: [
                ("2026-07-01", "2026-09-30", 120_000_000.0),
                ("2026-04-01", "2026-06-30", 100_000_000.0),
                ("2026-01-01", "2026-03-31", 0.0),
                ("2025-10-01", "2025-12-31", 100_000_000.0),
                ("2025-07-01", "2025-09-30", 100_000_000.0),
                ("2025-04-01", "2025-06-30", 100_000_000.0),
                ("2025-01-01", "2025-03-31", 100_000_000.0),
                ("2024-10-01", "2024-12-31", 100_000_000.0),
            ]
            .into_iter()
            .map(|(start, end, revenue)| FinancialPeriod {
                period_start: start.into(),
                period_end: end.into(),
                currency: "USD".into(),
                revenue: Some(revenue),
                net_income: match end {
                    "2026-09-30" => Some(-12_000_000.0),
                    "2026-03-31" => Some(1_000_000.0),
                    _ => None,
                },
                gross_profit: (end == "2026-09-30").then_some(84_000_000.0),
                operating_income: (end == "2026-09-30").then_some(-6_000_000.0),
                operating_cash_flow: (end == "2026-09-30").then_some(20_000_000.0),
                capital_expenditures: (end == "2026-09-30").then_some(8_000_000.0),
                diluted_eps: None,
                sources: (end == "2026-09-30").then(|| {
                    Box::new(crate::rayforce_history::QuarterSources {
                        filing_url: "https://www.sec.gov/Archives/edgar/data/1/annual.htm".into(),
                        revenue_ytd_url: "https://www.sec.gov/Archives/edgar/data/1/q3.htm".into(),
                        net_income_ytd_url: String::new(),
                        gross_profit_ytd_url: "https://www.sec.gov/Archives/edgar/data/1/q3.htm".into(),
                        operating_income_ytd_url: String::new(),
                        operating_cash_flow_ytd_url: "https://www.sec.gov/Archives/edgar/data/1/q3.htm".into(),
                        capital_expenditures_ytd_url: String::new(),
                    })
                }),
            })
            .collect(),
        };
        let profile = Ok(Some(profile));
        let sections = describe(DEFAULT_DES, "EXAMPLE", &profile, None).unwrap();
        let [
            DesBlock::Security,
            DesBlock::Quote(_),
            DesBlock::PricePreview,
            DesBlock::Listing { .. },
            DesBlock::Section(issuer),
            DesBlock::Section(annual),
            DesBlock::Section(quarterly),
            DesBlock::QuarterlySources,
            DesBlock::IssuerSources,
            DesBlock::News { limit: 5, .. },
            DesBlock::Functions,
        ] = sections.as_slice()
        else {
            panic!("unexpected bundled DES layout: {sections:?}");
        };
        assert_eq!(
            issuer.lines,
            ["Example", "SEC industry · Semiconductors", "Business · 10-K excerpt", "Makes chips."]
        );
        assert_eq!(annual.columns, ["Fiscal year ended", "2025-12-31", "2024-12-31"]);
        assert_eq!(
            annual.rows,
            [
                ["Revenue", "125", "100"],
                ["Gross profit", "80", "—"],
                ["Gross margin", "64.0%", "—"],
                ["Operating income", "40", "—"],
                ["Operating margin", "32.0%", "—"],
                ["Net income", "—", "16"],
                ["Net margin", "—", "16.0%"],
                ["Operating cash flow", "45", "—"],
                ["Capital expenditures", "5", "—"],
                ["Free cash flow", "40", "—"],
                ["Diluted EPS", "1.50", "1.00"]
            ]
        );
        assert_eq!(quarterly.columns.len(), 9);
        assert_eq!(&quarterly.rows[0][..2], ["Revenue", "120 (Calculated)"]);
        assert_eq!(&quarterly.rows[1][..2], ["Revenue YoY", "20.0%"]);
        assert_eq!(quarterly.rows[1][5], "—");
        assert_eq!(&quarterly.rows[2][..2], ["Gross profit", "84 (Calculated)"]);
        assert_eq!(&quarterly.rows[3][..2], ["Gross margin", "70.0% (Calculated)"]);
        assert_eq!(&quarterly.rows[5][..2], ["Operating margin", "-5.0% (Calculated)"]);
        assert_eq!(&quarterly.rows[7][..4], ["Net margin", "-10.0%", "—", "—"]);
        assert_eq!(&quarterly.rows[8][..2], ["Operating cash flow", "20 (Calculated)"]);
        assert_eq!(&quarterly.rows[9][..2], ["Capital expenditures", "8"]);
        assert_eq!(&quarterly.rows[10][..3], ["Free cash flow", "12 (Calculated)", "—"]);
        assert!(quarterly.column_hints[1].contains("Prior year ended 2025-09-30"));
        let bad = r#"[#{ title: "Bad table", columns: ["A"], rows: [["A", "B"]] }]"#;
        assert!(describe(bad, "EXAMPLE", &profile, None).is_err());
    }

    #[test]
    fn des_places_live_widgets_without_an_issuer_and_falls_back_on_override_error() {
        let custom = r#"
            if issuer == () && annual.is_empty() {
                [#{ widget: "price_preview" }, #{ title: symbol, lines: [asset_class] },
                 #{ widget: "quote", fields: ["snapshot", "price"] },
                 #{ widget: "news", title: "Headlines", limit: 3 }]
            } else {
                []
            }
        "#;
        let sections = describe(custom, "BTCUSD Curncy", &Ok(None), None).unwrap();
        let [DesBlock::PricePreview, DesBlock::Section(section), DesBlock::Quote(fields), DesBlock::News { title, limit }] =
            sections.as_slice()
        else {
            panic!("unexpected custom DES layout: {sections:?}");
        };
        assert_eq!(section.title, "BTCUSD Curncy");
        assert_eq!(fields, &["snapshot", "price"]);
        assert_eq!((title.as_str(), *limit), ("Headlines", 3));
        let bad_news = r#"[#{ widget: "news", limit: 26 }]"#;
        assert!(describe(bad_news, "BTCUSD Curncy", &Ok(None), None).is_err());
        let bad = r#"[#{ widget: "listing", title: "Listing", fields: [["unknown", "Label"]] }]"#;
        assert!(describe(bad, "BTCUSD Curncy", &Ok(None), None).is_err());

        let missing = Path::new("examples").join("missing-des-override.rhai");
        let fallback = DesSource::read(Some(missing)).evaluate("EXAMPLE", Err("lookup failed".into()), None).unwrap();
        assert!(fallback.override_error.is_some());
        assert!(fallback.profile.is_err());
        assert!(matches!(
            fallback.sections.as_slice(),
            [
                DesBlock::Security,
                DesBlock::Quote(_),
                DesBlock::PricePreview,
                DesBlock::Listing { .. },
                DesBlock::IssuerSources,
                DesBlock::News { limit: 5, .. },
                DesBlock::Functions
            ]
        ));
    }

    #[test]
    fn scientific_statistics_validate_numeric_inputs() {
        let source = r#"[
            #{ label: "Standard deviation", value: std([1, 2.0, 3]) },
            #{ label: "Percentile", value: prctile([20.0, 0, 10.0], 25) }
        ]"#;
        let output = evaluate(source, "EXAMPLE", Ok(None), None).unwrap();
        assert_eq!(output.metrics[0].value, Some(1.0));
        assert_eq!(output.metrics[1].value, Some(5.0));
        assert!(sample_std(vec![Dynamic::from_int(1)]).is_err());
        assert!(sample_std(vec![Dynamic::from_float(f64::NAN), Dynamic::from_int(1)]).is_err());
        assert!(percentile(vec![Dynamic::from_int(1); STAT_SAMPLE_LIMIT + 1], Dynamic::from_int(5)).is_err());
        assert!(percentile(vec![Dynamic::from_int(1)], Dynamic::from_int(101)).is_err());
        let source = r#"
            let deviation = std([1, 2, 3]);
            let p = prctile([0, 10, 20], 25);
            [#{ title: deviation.to_string(), caption: p.to_string() }]
        "#;
        let blocks = describe(source, "EXAMPLE", &Ok(None), None).unwrap();
        assert!(matches!(blocks.as_slice(), [DesBlock::Section(section)] if
            section.title == "1.0" && section.caption == "5.0"));
    }

    #[test]
    fn price_scripts_can_use_a_full_daily_window_without_issuer_data() {
        let start = 1_700_000_000;
        let daily = PricePreview {
            bars: (0..365)
                .map(|day| {
                    let close = 100.0 + day as f64;
                    tr_core::Bar::new(start + day * 86_400, close, close + 2.0, close - 2.0, close, 1000.0)
                })
                .collect(),
            source: "Test source".into(),
            covers_year: true,
        };
        let example = include_str!("../../examples/price-range.rhai");
        let output = evaluate(example, "EXAMPLE", Err("issuer unavailable"), Some(&daily)).unwrap();
        assert_eq!(output.metrics[0].label, "52 weeks high");
        assert_eq!(output.metrics[0].value, Some(466.0));
        assert_eq!(output.metrics[1].value, Some(98.0));
        assert!((output.metrics[2].value.unwrap() - 364.0).abs() < 1e-10);
        assert!(output.metrics[3].label.ends_with("Test source"));
        assert_eq!(evaluate(example, "EXAMPLE", Ok(None), None).unwrap().metrics[0].value, None);

        let distribution = include_str!("../../examples/return-distribution.rhai");
        let output = evaluate(distribution, "NVDA US Equity", Ok(None), Some(&daily)).unwrap();
        let metrics: Vec<_> = output.metrics.iter().map(|metric| metric.value.unwrap()).collect();
        assert_eq!(metrics.len(), 4);
        assert!(metrics[0] > 0.0 && metrics[1] < metrics[2] && metrics[2] < metrics[3]);

        let summary = |source, symbol, bars: &PricePreview| {
            let blocks = describe(source, symbol, &Ok(None), Some(bars)).unwrap();
            let DesBlock::Section(stats) = &blocks[3] else { panic!("expected price statistics beside chart") };
            (stats.title.clone(), stats.caption.clone())
        };
        let (title, text) = summary(DEFAULT_DES, "NVDA US Equity", &daily);
        assert_eq!(title, "52-week statistics");
        assert_eq!(text, "Low 98.00 · High 466.00 · Price return 364.0% · Annualized volatility (30 sessions) 0.07%");
        let shorter = DEFAULT_DES.replace("let price_window_days = 364", "let price_window_days = 30");
        let (title, text) = summary(&shorter, "NVDA US Equity", &daily);
        assert_eq!(title, "30-day statistics");
        assert_eq!(text, "Low 432.00 · High 466.00 · Price return 6.9% · Annualized volatility (30 sessions) 0.07%");

        let (_, text) = summary(DEFAULT_DES, "BTCUSD Curncy", &daily);
        assert!(text.ends_with("Annualized volatility (30 sessions) 0.08%"));

        let partial =
            PricePreview { bars: daily.bars[..30].to_vec(), source: daily.source.clone(), covers_year: false };
        let (_, text) = summary(DEFAULT_DES, "NVDA US Equity", &partial);
        assert!(!text.contains("volatility"));

        let yields = PricePreview {
            bars: vec![
                tr_core::Bar::new(start, 4.0, 4.1, 3.9, 4.0, 0.0),
                tr_core::Bar::new(start + 86_400, 4.0, 4.3, 4.0, 4.25, 0.0),
            ],
            source: "Test source".into(),
            covers_year: false,
        };
        let (title, text) = summary(DEFAULT_DES, "US10Y Govt", &yields);
        assert_eq!(title, "Available-period statistics");
        assert_eq!(text, "Low 3.900% · High 4.300% · Yield change 25.0 bps");

        let des = r#"
            fn layout(bars) {
                let first = bars[0];
                let last = bars[bars.len - 1];
                [#{ title: first.date, lines: [last.date] }]
            }
            layout(daily)
        "#;
        let blocks = describe(des, "EXAMPLE", &Ok(None), Some(&daily)).unwrap();
        assert!(matches!(blocks.as_slice(), [DesBlock::Section(section)] if section.title == "2023-11-14"));
    }

    #[test]
    fn sample_preserves_missing_facts_and_computes_growth() {
        let make_year = |revenue, net_income, diluted_eps| FinancialPeriod {
            period_start: "2025-01-01".into(),
            period_end: "2025-12-31".into(),
            currency: "USD".into(),
            revenue,
            net_income,
            gross_profit: None,
            operating_income: None,
            operating_cash_flow: None,
            capital_expenditures: None,
            diluted_eps,
            sources: None,
        };
        let profile = IssuerProfile {
            cik: 1,
            name: "Example".into(),
            industry: String::new(),
            website: String::new(),
            business: String::new(),
            filing_url: String::new(),
            filing_date: String::new(),
            refreshed_at: String::new(),
            annual: vec![make_year(Some(125.0), Some(25.0), None), make_year(Some(100.0), Some(20.0), Some(1.0))],
            quarterly: Vec::new(),
        };
        let output =
            evaluate(include_str!("../../examples/financial-trends.rhai"), "EXAMPLE", Ok(Some(&profile)), None)
                .unwrap();
        assert_eq!(output.metrics.iter().map(|m| m.value).collect::<Vec<_>>(), [Some(25.0), Some(20.0), None]);
        assert!(
            evaluate("loop {}", "EXAMPLE", Ok(None), None).unwrap_err().to_string().contains("Too many operations")
        );
    }
}
