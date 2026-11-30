//! Hand-authored workspace presets compile to the ordinary saved-layout format.

use std::collections::HashMap;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use tr_core::Security;

use super::{FORMAT_VERSION, LayoutDoc, Link, PaneSettings, SavedPane, chart_settings};
use crate::command::IndicatorSpec;
use crate::dock::{Dir, Node, PaneId};
use crate::prefs::PanelDefaults;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preset {
    preset_version: u32,
    name: String,
    columns: Vec<Vec<String>>,
    focus: Option<String>,
    #[serde(default)]
    links: HashMap<String, LinkPreset>,
    panes: Vec<PanePreset>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkPreset {
    security: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PanePreset {
    id: String,
    function: String,
    security: Option<String>,
    link: Option<String>,
    interval: Option<String>,
    indicators: Option<Vec<String>>,
}

pub(super) fn from_toml(table: toml::Table, defaults: &PanelDefaults) -> Result<LayoutDoc> {
    let preset: Preset = table.try_into().context("reading layout preset")?;
    ensure!(preset.preset_version == 1, "unsupported layout preset version {}", preset.preset_version);
    let name = preset.name.trim();
    ensure!(!name.is_empty(), "layout preset needs a name");
    ensure!(!preset.panes.is_empty(), "layout preset needs at least one pane");

    let mut links = HashMap::new();
    for (label, spec) in preset.links {
        let color = link_color(&label)?;
        let key = security_key(&spec.security).with_context(|| format!("link {label:?}"))?;
        ensure!(links.insert(color, key).is_none(), "link color {label:?} is declared twice");
    }

    let mut ids = HashMap::new();
    let mut panes = Vec::new();
    for pane in preset.panes {
        let id = panes.len() as PaneId + 1;
        ensure!(!pane.id.trim().is_empty(), "pane id cannot be empty");
        ensure!(ids.insert(pane.id.clone(), id).is_none(), "duplicate pane id {:?}", pane.id);
        panes.push(pane.into_saved(id, &links, defaults)?);
    }

    let focus = preset
        .focus
        .map(|name| ids.get(&name).copied().with_context(|| format!("unknown focus pane {name:?}")))
        .transpose()?;
    ensure!(!preset.columns.is_empty(), "layout preset needs at least one column");
    let mut columns = Vec::new();
    for column in preset.columns {
        ensure!(!column.is_empty(), "layout preset columns cannot be empty");
        let mut rows = Vec::new();
        for name in column {
            let id = ids.remove(&name).with_context(|| format!("pane {name:?} is unknown or placed twice"))?;
            rows.push(Node::leaf(id));
        }
        columns.push(stack(Dir::Column, rows));
    }
    if let Some(name) = ids.keys().min() {
        bail!("pane {name:?} is missing from columns");
    }

    Ok(LayoutDoc {
        version: FORMAT_VERSION,
        name: name.into(),
        dock: stack(Dir::Row, columns),
        panes,
        focus,
        sidebar_side: None,
        theme: None,
    })
}

fn stack(dir: Dir, mut nodes: Vec<Node>) -> Node {
    if nodes.len() == 1 { nodes.remove(0) } else { Node::split(dir, nodes) }
}

fn link_color(label: &str) -> Result<Link> {
    Link::ALL
        .into_iter()
        .find(|color| color.label().eq_ignore_ascii_case(label))
        .with_context(|| format!("unknown link color {label:?}"))
}

fn security_key(input: &str) -> Result<String> {
    let words: Vec<_> = input.split_whitespace().collect();
    Security::resolve_tokens(&words)
        .filter(|(_, used)| *used == words.len())
        .map(|(security, _)| security.key())
        .with_context(|| format!("invalid security {input:?}"))
}

impl PanePreset {
    fn into_saved(self, id: PaneId, links: &HashMap<Link, String>, defaults: &PanelDefaults) -> Result<SavedPane> {
        let label = &self.id;
        let link = self.link.as_deref().map(link_color).transpose().with_context(|| format!("pane {label:?}"))?;
        let symbol = match (link, &self.security) {
            (Some(_), Some(_)) => bail!("pane {label:?} must get its security from its link or its own security field"),
            (Some(color), None) => Some(
                links
                    .get(&color)
                    .cloned()
                    .with_context(|| format!("pane {label:?} uses undeclared link {:?}", color.label()))?,
            ),
            (None, Some(security)) => Some(security_key(security).with_context(|| format!("pane {label:?}"))?),
            (None, None) => None,
        };
        let require_security = || symbol.clone().with_context(|| format!("pane {label:?} requires a security or link"));
        let function = self.function.to_ascii_uppercase();
        ensure!(
            function == "GP" || (self.interval.is_none() && self.indicators.is_none()),
            "pane {label:?}: interval and indicators apply to GP",
        );
        let settings = match function.as_str() {
            "GP" => {
                let mut settings = chart_settings(&require_security()?, defaults);
                if let PaneSettings::Chart { tf, indicators, .. } = &mut settings {
                    if let Some(interval) = self.interval {
                        *tf =
                            interval.parse().map_err(anyhow::Error::msg).with_context(|| format!("pane {label:?}"))?;
                    }
                    if let Some(specs) = self.indicators {
                        *indicators = specs
                            .iter()
                            .map(|spec| {
                                let words: Vec<_> = spec.split_whitespace().collect();
                                words
                                    .split_first()
                                    .and_then(|(code, args)| IndicatorSpec::parse(code, args))
                                    .with_context(|| format!("pane {label:?}: invalid indicator {spec:?}"))
                            })
                            .collect::<Result<_>>()?;
                    }
                }
                settings
            }
            "DES" => PaneSettings::Description(require_security()?),
            "CN" => PaneSettings::News { symbol },
            "CONG" => match symbol {
                Some(symbol) => PaneSettings::Ticker(symbol),
                None => PaneSettings::Feed { filter: None },
            },
            "OB" => PaneSettings::OrderBook { symbol: require_security()?, depth: defaults.book_depth, group: 0.0 },
            "OMON" => PaneSettings::Options { symbol: require_security()?, strikes: 12, greeks: true },
            "WL" | "WEI" | "GC" => {
                ensure!(symbol.is_none(), "pane {label:?}: {function} does not take a security or link");
                match function.as_str() {
                    "WL" => PaneSettings::Watchlist,
                    "WEI" => PaneSettings::Wei,
                    _ => PaneSettings::Curve,
                }
            }
            _ => bail!("pane {label:?}: unsupported function {:?}", self.function),
        };
        Ok(SavedPane { id, settings, link, window: None })
    }
}
