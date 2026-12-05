//! Top-level terminal: command line, docked panes, saved layouts, hotkeys and status bar.
//!
//! Submodules: `chrome` (toolbar, sidebar, status bar), `workspace` (dock rendering,
//! drag and drop, pop-out windows, link groups, saved layouts), `panels` (per-kind pane
//! content) and `settings_view` (preferences UI).

mod chrome;
mod dropdown;
mod hotkeys_view;
mod options_view;
mod palette_view;
mod panels;
mod settings_view;
mod theming;
mod workspace;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::input::{self, ActionRoute, ChartKey, Focus, Keyboard, Plain, Press};
use egui::{Color32, Event, Key, Rect, Ui, UiBuilder, pos2, vec2};
use serde::{Deserialize, Serialize};
use tr_chart::drawings::Tool;
use tr_congress::Trade;
use tr_congress::db::{Alert, PoliticianSummary};
use tr_data::{NewsItem, OrderBook, Quote, SearchHit, YieldCurves};

use crate::anim;
use crate::chart_view::ChartState;
use crate::command::{self, Command, Function};
use crate::congress_view::{Action, FeedFilter};
use crate::dock::{Node, PaneId};
use crate::layout::Layout;
use crate::layouts::{LayoutDoc, Link, PaneSettings, Store, WindowGeometry};
use crate::markets_view;
use crate::prefs::{self, Prefs};
use crate::theme;
use crate::worker::{Profile, Request, Response, Worker, config_dir, data_dir};

use chrome::{SIDEBAR_W, STATUS_H, SidebarCmd};
use settings_view::SettingsTab;

/// How often a visible order book pane asks for its book.
/// Extra wait asked of a repaint scheduled for the end of the debounce: egui takes about one frame (a
/// sixtieth of a second) off a requested delay, which would wake the window just before the pause
/// is over, and the search would then wait for the idle heartbeat.
const SEARCH_WAKE_MARGIN: Duration = Duration::from_millis(40);

/// Queue a network search for `query`, sent once the typing has paused for [`SEARCH_DEBOUNCE`]. The
/// pause is noticed in a frame, and an idle window repaints only on its slow heartbeat, so a repaint
/// is asked for at the moment the pause ends (and `periodic` asks again if a frame comes too early):
/// without it the request waited for the next heartbeat, up to half a second late.
///
/// The Rayforce front's own listings are asked for at once, on every keystroke: they come from its
/// cache in a moment, so only the provider's network search needs the pause. Answers can then arrive
/// out of order, so `latest` names the query that counts and the others are dropped.
fn queue_search(
    pending: &mut Option<(String, Instant)>,
    latest: &mut String,
    worker: &Worker,
    ctx: &egui::Context,
    query: String,
) {
    tracing::debug!(target: "search", %query, "queued");
    *latest = query.clone();
    worker.send(Request::SearchFront(query.clone()));
    *pending = Some((query, Instant::now()));
    ctx.request_repaint_after(SEARCH_DEBOUNCE + SEARCH_WAKE_MARGIN);
}

/// How long typing must pause before the network search for it is sent.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);

const BOOK_POLL: Duration = Duration::from_millis(400);

pub enum PaneKind {
    Chart(Box<ChartState>),
    Feed { filter: FeedFilter },
    Ticker { symbol: String, trades: Vec<Trade>, loading: bool },
    Profile { query: String, data: Option<Box<Profile>>, loading: bool },
    Politicians,
    Alerts,
    Watchlist,
    Help,
    Wei,
    Curve,
    Search { query: String },
    News(Box<NewsPane>),
    OrderBook(Box<BookPane>),
    Options(Box<OptionsPane>),
    Description {
        symbol: String,
        fetched: Option<Instant>,
        preview_requested: Option<Instant>,
        preview: Option<crate::worker::DailyPreview>,
        des_requested: Option<Instant>,
        des_reload: bool,
        des_reload_error: Option<String>,
        des_source: Option<Arc<crate::script::DesSource>>,
        des: Option<Box<Result<crate::script::DesPresentation, String>>>,
        news: Option<Box<NewsPane>>,
    },
    Script(Box<crate::script::ScriptPane>),
    Settings,
}

pub struct OptionsPane {
    pub symbol: String,
    /// Selected expiration (`None` = nearest).
    pub expiration: Option<i64>,
    pub chain: Option<Box<tr_data::OptionChain>>,
    /// Greeks per call and put, aligned with the chain's contracts.
    pub call_greeks: Vec<Option<tr_core::options::Greeks>>,
    pub put_greeks: Vec<Option<tr_core::options::Greeks>>,
    /// Risk-free rate used for the greeks.
    pub rate: f64,
    pub error: Option<String>,
    pub loading: bool,
    pub fetched: Option<Instant>,
    /// Strikes each side of the money (0 = all).
    pub strikes: usize,
    pub show_greeks: bool,
}

impl OptionsPane {
    pub fn new(symbol: &str, strikes: usize, show_greeks: bool) -> Self {
        Self {
            symbol: symbol.into(),
            expiration: None,
            chain: None,
            call_greeks: Vec::new(),
            put_greeks: Vec::new(),
            rate: 0.04,
            error: None,
            loading: true,
            fetched: None,
            strikes,
            show_greeks,
        }
    }

    /// Store a chain and derive greeks from each contract's implied volatility.
    pub fn set_chain(&mut self, chain: Box<tr_data::OptionChain>, rate: f64, now: i64) {
        // Expiry at the 16:00 New York close (≈ 20:00 UTC) of the expiration date.
        let t = ((chain.expiration + 20 * 3600 - now) as f64 / (365.0 * 86_400.0)).max(0.5 / 365.0);
        let g = |call: bool, c: &tr_data::OptionContract| {
            tr_core::options::black_scholes(call, chain.spot, c.strike, t, rate, chain.dividend_yield, c.iv?)
                .map(|(_, g)| g)
        };
        self.call_greeks = chain.calls.iter().map(|c| g(true, c)).collect();
        self.put_greeks = chain.puts.iter().map(|c| g(false, c)).collect();
        self.rate = rate;
        if self.expiration.is_none() || !chain.expirations.contains(&chain.expiration) {
            self.expiration = Some(chain.expiration);
        }
        self.chain = Some(chain);
        self.error = None;
        self.loading = false;
    }
}

pub struct NewsPane {
    /// `None` = general market headlines.
    pub symbol: Option<String>,
    pub items: Vec<NewsItem>,
    pub error: Option<String>,
    pub loading: bool,
    pub fetched: Option<Instant>,
}

impl NewsPane {
    pub fn new(symbol: Option<String>) -> Self {
        Self { symbol, items: Vec::new(), error: None, loading: true, fetched: None }
    }

    fn accept(&mut self, symbol: Option<String>, items: Result<Vec<NewsItem>, String>) {
        if self.symbol != symbol {
            return;
        }
        self.loading = false;
        match items {
            Ok(items) => {
                self.items = items;
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }
}

pub struct BookPane {
    pub symbol: String,
    pub depth: usize,
    /// Price bucket; 0 = raw levels.
    pub group: f64,
    pub book: Option<OrderBook>,
    pub error: Option<String>,
    pub fetched: Option<Instant>,
    /// A request is out. A REST book can take longer than [`BOOK_POLL`], and requests run
    /// concurrently, so the pane waits for the answer before it asks again.
    pub pending: bool,
    /// Numbers the pane's asks; only the answer to the latest one clears `pending`.
    pub asked: u64,
}

impl BookPane {
    pub fn new(symbol: &str, depth: usize, group: f64) -> Self {
        Self { symbol: symbol.into(), depth, group, book: None, error: None, fetched: None, pending: false, asked: 0 }
    }

    /// Time to ask for the book again: [`BOOK_POLL`] since the last ask, once it was answered (or
    /// went unanswered for 10 s).
    fn due(&self) -> bool {
        self.fetched.is_none_or(|t| t.elapsed() > BOOK_POLL && (!self.pending || t.elapsed() > Duration::from_secs(10)))
    }
}

impl PaneKind {
    /// Short tab title.
    fn description(symbol: String) -> Self {
        Self::Description {
            symbol,
            fetched: None,
            preview_requested: None,
            preview: None,
            des_requested: None,
            des_reload: false,
            des_reload_error: None,
            des_source: None,
            des: None,
            news: None,
        }
    }

    fn reload_des_script(&mut self) -> bool {
        let Self::Description { des_requested, des_reload, .. } = self else { return false };
        *des_requested = None;
        *des_reload = true;
        true
    }

    fn accept_des_layout(
        &mut self,
        symbol: &str,
        requested: Instant,
        reloaded: bool,
        source: Option<Arc<crate::script::DesSource>>,
        result: Result<crate::script::DesPresentation, String>,
    ) {
        let Self::Description {
            symbol: current, des_requested, des_source, des_reload_error, des, ..
        } = self else { return };
        if current != symbol || *des_requested != Some(requested) {
            return;
        }

        if reloaded {
            let error = match &result {
                Ok(layout) => layout.override_error.as_ref(),
                Err(error) => Some(error),
            };
            if let Some(error) = error
                && matches!(des.as_deref(), Some(Ok(layout)) if layout.override_error.is_none())
            {
                *des_reload_error = Some(error.clone());
                return;
            }
            *des_reload_error = None;
        }
        *des_source = source;
        *des = Some(Box::new(result));
    }

    fn tab_title(&self) -> String {
        // A perp's tab says so: `xyz:AAPL PERP`.
        let short = |s: &str| {
            let sec = tr_data::security(s);
            if sec.class == tr_core::AssetClass::Perp { format!("{} PERP", sec.ticker) } else { sec.ticker }
        };
        match self {
            PaneKind::Chart(c) => short(&c.symbol),
            PaneKind::Feed { .. } => "Congress".into(),
            PaneKind::Ticker { symbol, .. } => format!("{} Congress", short(symbol)),
            PaneKind::Profile { query, data, .. } => {
                data.as_ref().map_or_else(|| query.clone(), |p| p.politician.name.clone())
            }
            PaneKind::Politicians => "Politicians".into(),
            PaneKind::Alerts => "Alerts".into(),
            PaneKind::Watchlist => "Watchlist".into(),
            PaneKind::Help => "Help".into(),
            PaneKind::Wei => "World Markets".into(),
            PaneKind::Curve => "Yield Curve".into(),
            PaneKind::Search { query } if query.is_empty() => "Search".into(),
            PaneKind::Search { query } => format!("Search: {query}"),
            PaneKind::News(n) => match &n.symbol {
                Some(s) => format!("{} News", short(s)),
                None => "Top News".into(),
            },
            PaneKind::OrderBook(b) => format!("{} Depth", short(&b.symbol)),
            PaneKind::Description { symbol, .. } => symbol.clone(),
            PaneKind::Script(pane) => format!("{} · {}", pane.name, short(&pane.symbol)),
            PaneKind::Options(o) => format!("{} Options", short(&o.symbol)),
            PaneKind::Settings => "Settings".into(),
        }
    }

    /// The Bloomberg-style function code shown on the tab.
    fn code(&self) -> &'static str {
        match self {
            PaneKind::Chart(_) => "GP",
            PaneKind::Feed { .. } | PaneKind::Ticker { .. } => "CONG",
            PaneKind::Profile { .. } | PaneKind::Politicians => "POL",
            PaneKind::Alerts => "ALRT",
            PaneKind::Watchlist => "WL",
            PaneKind::Help => "HELP",
            PaneKind::Wei => "WEI",
            PaneKind::Curve => "GC",
            PaneKind::Search { .. } => "SECF",
            PaneKind::News(_) => "CN",
            PaneKind::OrderBook(_) => "OB",
            PaneKind::Options(_) => "OMON",
            PaneKind::Description { .. } => "DES",
            PaneKind::Script(_) => "SCRIPT",
            PaneKind::Settings => "PDF",
        }
    }

    /// The security this pane follows, for symbol-driven panels.
    fn symbol(&self) -> Option<&str> {
        match self {
            PaneKind::Chart(c) => Some(&c.symbol),
            PaneKind::Ticker { symbol, .. } => Some(symbol),
            PaneKind::News(n) => n.symbol.as_deref(),
            PaneKind::OrderBook(b) => Some(&b.symbol),
            PaneKind::Description { symbol, .. } => Some(symbol),
            PaneKind::Script(pane) => Some(&pane.symbol),
            PaneKind::Options(o) => Some(&o.symbol),
            _ => None,
        }
    }

    fn follows_symbol(&self) -> bool {
        matches!(
            self,
            PaneKind::Chart(_)
                | PaneKind::Ticker { .. }
                | PaneKind::News(_)
                | PaneKind::OrderBook(_)
                | PaneKind::Options(_)
                | PaneKind::Description { .. }
                | PaneKind::Script(_)
        )
    }

    fn settings(&self) -> PaneSettings {
        match self {
            PaneKind::Chart(c) => PaneSettings::Chart {
                symbol: c.symbol.clone(),
                tf: c.tf,
                chart_type: c.chart_type,
                log: c.log,
                indicators: c.indicators.clone(),
                drawings: c.drawings.clone(),
                compare: c.compare.clone(),
                show_volume: c.show_volume,
                show_congress: c.show_congress,
                magnet: c.magnet,
            },
            PaneKind::Feed { filter } => {
                PaneSettings::Feed { filter: (*filter != FeedFilter::default()).then(|| (*filter).into()) }
            }
            PaneKind::Ticker { symbol, .. } => PaneSettings::Ticker(symbol.clone()),
            PaneKind::Profile { query, .. } => PaneSettings::Profile(query.clone()),
            PaneKind::Politicians => PaneSettings::Politicians,
            PaneKind::Alerts => PaneSettings::Alerts,
            PaneKind::Watchlist => PaneSettings::Watchlist,
            PaneKind::Help => PaneSettings::Help,
            PaneKind::Wei => PaneSettings::Wei,
            PaneKind::Curve => PaneSettings::Curve,
            PaneKind::Search { query } => PaneSettings::Search(query.clone()),
            PaneKind::News(n) => PaneSettings::News { symbol: n.symbol.clone() },
            PaneKind::OrderBook(b) => {
                PaneSettings::OrderBook { symbol: b.symbol.clone(), depth: b.depth, group: b.group }
            }
            PaneKind::Settings => PaneSettings::Settings,
            PaneKind::Description { symbol, .. } => PaneSettings::Description(symbol.clone()),
            PaneKind::Script(pane) => PaneSettings::Script {
                symbol: pane.symbol.clone(), name: pane.name.clone(), source: pane.source.clone(),
            },
            PaneKind::Options(o) => {
                PaneSettings::Options { symbol: o.symbol.clone(), strikes: o.strikes, greeks: o.show_greeks }
            }
        }
    }

    fn from_settings(p: PaneSettings) -> PaneKind {
        match p {
            PaneSettings::Chart {
                symbol,
                tf,
                chart_type,
                log,
                indicators,
                drawings,
                compare,
                show_volume,
                show_congress,
                magnet,
            } => {
                let mut c = ChartState::new(0, &symbol, tf);
                c.chart_type = chart_type;
                c.log = log;
                c.indicators = indicators;
                c.drawings = drawings;
                c.compare = compare;
                c.show_volume = show_volume;
                c.show_congress = show_congress;
                c.magnet = magnet;
                PaneKind::Chart(Box::new(c))
            }
            PaneSettings::Feed { filter: f } => PaneKind::Feed { filter: f.map(Into::into).unwrap_or_default() },
            PaneSettings::Ticker(s) => PaneKind::Ticker { symbol: s, trades: Vec::new(), loading: true },
            PaneSettings::Profile(q) => PaneKind::Profile { query: q, data: None, loading: true },
            PaneSettings::Politicians => PaneKind::Politicians,
            PaneSettings::Alerts => PaneKind::Alerts,
            PaneSettings::Watchlist => PaneKind::Watchlist,
            PaneSettings::Help => PaneKind::Help,
            PaneSettings::Wei => PaneKind::Wei,
            PaneSettings::Curve => PaneKind::Curve,
            PaneSettings::Search(q) => PaneKind::Search { query: q },
            PaneSettings::News { symbol: s } => PaneKind::News(Box::new(NewsPane::new(s))),
            PaneSettings::OrderBook { symbol, depth, group } => {
                PaneKind::OrderBook(Box::new(BookPane::new(&symbol, depth, group)))
            }
            PaneSettings::Settings => PaneKind::Settings,
            PaneSettings::Description(symbol) => PaneKind::description(symbol),
            PaneSettings::Script { symbol, name, source } =>
                PaneKind::Script(Box::new(crate::script::ScriptPane::new(symbol, name, source))),
            PaneSettings::Options { symbol, strikes, greeks } => {
                PaneKind::Options(Box::new(OptionsPane::new(&symbol, strikes, greeks)))
            }
            PaneSettings::RetiredPortfolio(_) => PaneKind::Watchlist,
        }
    }
}

/// Where a symbol typed into the command line opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenIn {
    /// Focus a matching tab or open one beside the current tab (Enter).
    Match,
    /// Change the security in this pane and its link group (backtick picker).
    Retarget(PaneId),
    /// As a new chart in a tab beside the focused pane (Shift+Enter).
    NewTab,
}

pub struct Pane {
    pub id: PaneId,
    pub kind: PaneKind,
    pub link: Option<Link>,
    /// Set while popped out into its own window.
    pub window: Option<WindowGeometry>,
    /// The symbols this pane showed before the one it shows, for Alt+Left and Alt+Right.
    pub history: crate::symbol_history::SymbolHistory,
}

impl Pane {
    /// What the tab says: what the pane shows, never a name chosen for it (a name would outlive its content).
    fn display_title(&self) -> String {
        self.kind.tab_title()
    }
}

/// App-wide state persisted in `settings.toml` (layouts live in their own files).
#[derive(Serialize, Deserialize)]
struct Settings {
    #[serde(default)]
    watchlist: Vec<String>,
    #[serde(default = "default_true")]
    sidebar: bool,
    /// Name of the layout to restore on launch.
    #[serde(default)]
    active_layout: Option<String>,
}

fn default_true() -> bool {
    true
}

const DEFAULT_WATCHLIST: [&str; 11] = [
    "SPX Index",
    "AAPL US Equity",
    "NVDA US Equity",
    "SPY US Equity",
    "BTCUSD Curncy",
    "ETHUSD Curncy",
    "EURUSD Curncy",
    "USDJPY Curncy",
    "US10Y Govt",
    "CL1 Comdty",
    "GC1 Comdty",
];

/// How long an alert toast stays up.
const TOAST_SECS: u64 = 10;

/// A pane drag from its tab or header: pending until the pointer moves past a small
/// threshold (so clicks still select tabs), then active until release.
#[derive(Debug, Clone, Copy)]
pub struct Drag {
    pub pane: PaneId,
    pub origin: egui::Pos2,
    pub active: bool,
}

pub struct TerminalApp {
    worker: Worker,
    provider: String,
    panes: Vec<Pane>,
    closed_tabs: Vec<workspace::ClosedTab>,
    dock: Node,
    focus: PaneId,
    next_id: PaneId,
    last_opened: Option<PaneId>,
    /// Preset last applied, for the toolbar picker (cleared by manual rearranging).
    preset: Option<Layout>,
    drag: Option<Drag>,
    dock_motion: workspace::DockMotion,
    /// Tab being renamed inline: pane and edit buffer.

    store: Store,
    layout_name: String,
    layout_names: Vec<String>,
    last_saved: Option<LayoutDoc>,
    /// Layout being renamed in the sidebar: old name and edit buffer.
    renaming_layout: Option<(String, String)>,

    prefs: Prefs,
    des_watch: Option<crate::script_watch::ScriptWatch>,
    /// Built-in and custom themes, and the theme last applied to egui.
    themes: Vec<crate::themes::Theme>,
    theme_store: crate::themes::ThemeStore,
    applied_theme: Option<crate::themes::Theme>,
    /// Theme selected in the editor.
    editing_theme: String,
    /// Custom themes edited but not yet written (saved once editing pauses).
    dirty_themes: Vec<String>,
    themes_changed_at: Option<Instant>,
    renaming_theme: Option<(String, String)>,
    theme_io: String,
    /// The OS appearance, for System theme resolution in commands.
    system_theme: Option<egui::Theme>,
    /// The active layout carries its theme.
    layout_theme: bool,
    rebinding: Option<prefs::Action>,
    hotkey_filter: String,
    settings_tab: SettingsTab,
    io_path: String,

    curves: Option<Box<YieldCurves>>,
    last_wei: Option<Instant>,
    last_curve: Option<Instant>,
    wei_updated: Option<String>,
    /// Latest network search results and the query they answer.
    net_hits: (String, Vec<SearchHit>),
    /// Query typed in the command line awaiting a debounced network search.
    search_pending: Option<(String, Instant)>,
    /// The search most recently asked for: an answer for any other is a stale one and is dropped.
    search_latest: String,
    suggestion: Option<usize>,
    /// A command waiting for the sources to say they know its symbol, and that symbol's key. The
    /// last one typed is the only one that goes ahead.
    /// A command waiting for the sources to vouch for its symbol, with where it is to open.
    pending_nav: Option<(String, Command, OpenIn)>,
    /// Tab presses taken out of the window's events before egui could use them to walk widgets,
    /// waiting for this frame's hotkeys.
    taken_presses: Vec<Press>,
    /// Pointer picks in the command line's dropdown, decided outside the dropdown's own widgets:
    /// a click takes the text field's focus, which is what draws the rows, as it completes.
    dropdown_pick: dropdown::DropdownPick,
    /// Keys the sources have answered for this session, so they are not asked again.
    verified: HashSet<String>,

    cmd: String,
    cmd_history: Vec<String>,
    cmd_hist_pos: Option<usize>,
    focus_cmd: bool,

    status: String,
    toasts: Vec<(String, Instant)>,

    latest: Vec<Trade>,
    politicians: Vec<PoliticianSummary>,
    pol_search: String,
    alerts: Vec<Alert>,
    congress_status: String,
    /// When the last Congress ingest finished.
    congress_checked: Option<chrono::DateTime<chrono::Local>>,

    watchlist: Vec<String>,
    quotes: HashMap<String, Quote>,
    /// The keys whose quotes are asked to be pushed, and the last tick of each.
    streamed: Vec<String>,
    ticks: HashMap<String, crate::rayforce_history::Tick>,
    last_quotes: Option<Instant>,
    last_feed: Option<Instant>,
    last_save: Instant,
    started: Instant,
    smoke_done: bool,
    /// Frame-time readout (F12): smoothed CPU time of `ui()` and interval between frames.
    show_perf: bool,
    perf_cpu_ms: f64,
    perf_dt_ms: f64,
    last_frame: Option<Instant>,

    sidebar_open: bool,
    /// System accent colour (macOS) or the default blue.
    system_accent: Color32,
    last_accent_poll: Option<Instant>,
    window_styled: bool,
    updater_started: bool,
    /// The window is see-through behind the sidebar (macOS vibrancy).
    vibrancy: bool,
    /// Measured macOS title bar geometry (polled; changes with full screen).
    chrome: Option<tr_macos::Chrome>,
    last_chrome_poll: Option<Instant>,

    /// ⌘K command palette.
    palette: crate::palette::Palette,
}

/// Resolve a run of words (`BTCUSD CRNCY AAPL US EQUITY MSFT`) into market keys.
/// Lay fresh quotes over the ones shown. A perp that was
/// asked for and left out has no other source, so its old quote goes rather than pass for current.
fn merge_quotes(shown: &mut HashMap<String, Quote>, asked: &[String], quotes: Vec<Quote>) {
    let keys: Vec<String> = quotes.iter().map(|q| q.symbol.clone()).collect();
    for gone in asked.iter().filter(|k| tr_data::is_perp(k) && !keys.contains(k)) {
        shown.remove(gone);
    }
    for q in quotes {
        shown.insert(q.symbol.clone(), q);
    }
}

fn keys_from_words(words: &[String]) -> Vec<String> {
    let tokens: Vec<&str> = words.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        match tr_core::Security::resolve_tokens(&tokens[i..]) {
            Some((sec, used)) => {
                out.push(sec.key());
                i += used;
            }
            None => i += 1,
        }
    }
    out
}

fn settings_path() -> std::path::PathBuf {
    config_dir().join("settings.toml")
}

/// Open a URL or path with the system handler.
pub fn open_external(target: impl AsRef<std::ffi::OsStr>) -> std::io::Result<()> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener).arg(target).spawn().map(|_| ())
}

fn open_script_in_editor(path: &std::path::Path) -> std::io::Result<()> {
    let path = std::path::absolute(path)?;
    if !path.metadata()?.is_file() {
        return Err(std::io::Error::other("script must be a regular file"));
    }
    if let Some(editor) = ["VISUAL", "EDITOR"].into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|editor| !editor.trim().is_empty())
    {
        let args = shlex::split(&editor)
            .ok_or_else(|| std::io::Error::other("invalid quoting in VISUAL or EDITOR"))?;
        let (program, args) = args.split_first()
            .filter(|(program, _)| !program.is_empty())
            .ok_or_else(|| std::io::Error::other("VISUAL or EDITOR must name an executable"))?;
        return std::process::Command::new(program).args(args).arg(path).spawn().map(|_| ());
    }

    #[cfg(target_os = "linux")]
    {
        // Ask for the plain-text editor explicitly. MIME sniffing can classify Rhai as TypeScript.
        let query = std::process::Command::new("xdg-mime").args(["query", "default", "text/plain"]).output()?;
        let handler = String::from_utf8_lossy(&query.stdout);
        let handler = handler.trim();
        if !query.status.success() || handler.is_empty() {
            return Err(std::io::Error::other("no desktop text editor configured; set VISUAL or EDITOR"));
        }
        std::process::Command::new("gtk-launch").arg(handler).arg(path).spawn().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    return std::process::Command::new("open").arg("-t").arg(path).spawn().map(|_| ());
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    open_external(path)
}

fn prefs_path() -> std::path::PathBuf {
    config_dir().join("prefs.toml")
}

fn des_script_path(panels: &prefs::PanelDefaults) -> std::path::PathBuf {
    panels.des_script.as_deref().map_or_else(
        || crate::script::default_des_path(&config_dir()),
        workspace::expand_home,
    )
}

impl TerminalApp {
    pub fn new(ctx: &egui::Context, worker: Worker, provider: String) -> Self {
        let system_accent =
            tr_macos::accent_color().map_or(theme::DEFAULT_ACCENT, |[r, g, b]| Color32::from_rgb(r, g, b));
        let config = config_dir();
        if let Err(error) = crate::script::seed_des_script(&config) {
            tracing::warn!("creating default DES script: {error:#}");
        }
        let mut prefs = Prefs::load(&prefs_path());
        let theme_store = crate::themes::ThemeStore::new(config.join("themes"));
        let mut themes = theme_store.load_all();
        // Appearance overrides from older versions become a custom theme file.
        if let Some(mut t) = prefs.migrated_theme.take() {
            t.name = crate::themes::unique_name(&themes, &t.name);
            prefs.appearance.theme = t.name.clone();
            match theme_store.save(&t) {
                Ok(path) => t.source = Some(path),
                Err(e) => tracing::warn!("saving migrated theme: {e:#}"),
            }
            themes.push(t);
            let _ = prefs.save(&prefs_path());
        }
        if let Ok(v) = std::env::var("TR_THEME") {
            prefs.appearance.theme = match v.to_ascii_lowercase().as_str() {
                "light" => prefs.appearance.light_theme.clone(),
                "dark" => prefs.appearance.dark_theme.clone(),
                _ => crate::themes::find(&themes, &v).map_or(prefs.appearance.theme.clone(), |t| t.name.clone()),
            };
        }
        let script_path = des_script_path(&prefs.panels);
        let des_watch = crate::script_watch::ScriptWatch::new(&script_path, ctx.clone())
            .inspect_err(|error| tracing::warn!("watching {}: {error:#}", script_path.display()))
            .ok();
        let settings = crate::storage::read_config::<Settings>(&settings_path());
        let mut app = Self {
            worker,
            provider,
            panes: Vec::new(),
            closed_tabs: Vec::new(),
            dock: Node::default(),
            focus: 0,
            next_id: 1,
            last_opened: None,
            preset: None,
            drag: None,
            dock_motion: Default::default(),
            store: Store::new(config_dir().join("layouts")),
            layout_name: "Default".into(),
            layout_names: Vec::new(),
            last_saved: None,
            renaming_layout: None,
            editing_theme: prefs.appearance.theme.clone(),
            themes,
            theme_store,
            applied_theme: None,
            dirty_themes: Vec::new(),
            themes_changed_at: None,
            renaming_theme: None,
            theme_io: String::new(),
            system_theme: ctx.system_theme(),
            layout_theme: false,
            prefs,
            des_watch,
            rebinding: None,
            hotkey_filter: String::new(),
            settings_tab: SettingsTab::Appearance,
            io_path: String::new(),
            curves: None,
            last_wei: None,
            last_curve: None,
            wei_updated: None,
            net_hits: (String::new(), Vec::new()),
            search_pending: None,
            search_latest: String::new(),
            suggestion: None,
            pending_nav: None,
            taken_presses: Vec::new(),
            dropdown_pick: Default::default(),
            verified: HashSet::new(),
            cmd: String::new(),
            cmd_history: Vec::new(),
            cmd_hist_pos: None,
            focus_cmd: true,
            status: "Ready. Type a ticker and press Enter. F1 for help.".into(),
            toasts: Vec::new(),
            latest: Vec::new(),
            politicians: Vec::new(),
            pol_search: String::new(),
            alerts: Vec::new(),
            congress_status: String::new(),
            congress_checked: None,
            watchlist: DEFAULT_WATCHLIST.map(String::from).to_vec(),
            quotes: HashMap::new(),
            streamed: Vec::new(),
            ticks: HashMap::new(),
            last_quotes: None,
            last_feed: None,
            last_save: Instant::now(),
            started: Instant::now(),
            smoke_done: false,
            show_perf: std::env::var_os("TR_FPS").is_some(),
            perf_cpu_ms: 0.0,
            perf_dt_ms: 0.0,
            last_frame: None,
            sidebar_open: true,
            system_accent,
            last_accent_poll: None,
            window_styled: false,
            updater_started: false,
            vibrancy: false,
            chrome: None,
            last_chrome_poll: None,
            palette: crate::palette::Palette::load(&data_dir().join("palette.toml")),
        };
        let mut doc = None;
        if let Some(s) = &settings {
            if !s.watchlist.is_empty() {
                // Older settings stored bare tickers; normalise to market keys.
                app.watchlist = s.watchlist.iter().map(|w| tr_data::security(w).key()).collect();
                app.watchlist.dedup();
            }
            app.sidebar_open = s.sidebar;
            if let Some(name) = &s.active_layout {
                match app.store.load(name) {
                    Ok(d) => doc = Some(d),
                    Err(e) => tracing::warn!("restoring layout {name:?}: {e:#}"),
                }
            }
        }
        let doc = doc
            .or_else(|| app.store.list().first().and_then(|n| app.store.load(n).ok()))
            .unwrap_or_else(|| LayoutDoc::default_workspace("Default", &app.prefs.panels));
        app.apply_doc(doc);
        if !app.store.exists(&app.layout_name) {
            app.save_layout();
        }
        app.refresh_layout_names();
        app.worker.send(Request::Latest { limit: 2_000 });
        app.worker.send(Request::SearchPoliticians(String::new()));
        app.worker.send(Request::Alerts);
        app
    }

    /// Replace the status bar message.
    pub fn set_status(&mut self, status: String) {
        self.status = status;
    }

    fn save_settings(&self) {
        let s = Settings {
            watchlist: self.watchlist.clone(),
            sidebar: self.sidebar_open,
            active_layout: Some(self.layout_name.clone()),
        };
        if let Err(e) = crate::storage::write_config(&settings_path(), &s) {
            tracing::warn!("saving settings: {e}");
        }
    }

    fn save_prefs(&mut self) {
        if let Err(e) = self.prefs.save(&prefs_path()) {
            self.status = format!("Could not save preferences: {e}");
        }
    }

    fn run_actions(&mut self, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::OpenChart(s) => self.open_security(&s),
                Action::OpenTicker(s) => {
                    self.open_panel(PaneKind::Ticker { symbol: s, trades: Vec::new(), loading: true })
                }
                Action::OpenProfile(q) => self.open_panel(PaneKind::Profile { query: q, data: None, loading: true }),
                Action::AddToWatchlist(s) => {
                    let key = tr_data::security(&s).key();
                    if !self.watchlist.contains(&key) {
                        self.status = format!("Added {key} to the watchlist");
                        self.watchlist.push(key);
                        self.last_quotes = None;
                    }
                }
                Action::LinkedSymbol(link, s) => self.broadcast(link, &s, None),
                Action::Command(line) => match command::parse(&line) {
                    Some(cmd) => self.dispatch(cmd, OpenIn::Match),
                    None => tracing::warn!("internal command did not parse: {line}"),
                },
                Action::Track(q, on) => {
                    self.worker.send(Request::Track { query: q.clone(), on });
                    // Refresh any open profile so the star updates.
                    for p in &self.panes {
                        if let PaneKind::Profile { query, .. } = &p.kind {
                            self.worker.send(Request::Profile { pane: p.id, query: query.clone() });
                        }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    fn execute(&mut self, input: &str) {
        self.run(input, OpenIn::Match);
    }

    /// Run a command line or security picker selection with its requested destination.
    fn run(&mut self, input: &str, open_in: OpenIn) {
        let mut parsed = command::parse(input);
        // Resolve an unqualified ticker against the front before opening its view.
        let words: Vec<_> = input.split_whitespace().collect();
        let exchange_word = match (&parsed, words.as_slice()) {
            (Some(Command::SymbolFunction(_, f)), [ticker, ..])
                if f.is_security_view() && tr_core::Security::resolve_tokens(&words).is_some_and(|(_, used)| used == 1) =>
            {
                ticker
            }
            _ => input,
        };
        if let Some(ticker) = command::bare_exchange_symbol(exchange_word) {
            let keys = self.worker.front_candidates(&ticker);
            match keys.as_slice() {
                [] => {}
                [key] => {
                    parsed = Some(match parsed {
                        Some(Command::SymbolFunction(_, f)) if f.is_security_view() => {
                            Command::SymbolFunction(key.clone(), f)
                        }
                        _ => Command::Symbol(key.clone()),
                    });
                }
                several => {
                    self.status = format!("{ticker} is listed as {}: choose a listing", several.join(", "));
                    return;
                }
            }
        }
        let Some(cmd) = parsed else {
            self.status = format!("Unknown command: {input}  (HELP lists functions)");
            return;
        };
        self.cmd_history.push(input.trim().to_string());
        self.dispatch(cmd, open_in);
    }

    fn dispatch(&mut self, cmd: Command, open_in: OpenIn) {
        // A symbol the app cannot vouch for opens nothing until the sources say they know it: a
        // mistyped ticker must not take over a pane (or open one) to show an error.
        if let Some(key) = command::needs_check(&cmd, &self.verified).filter(|key| !self.worker.has_chart_history(key))
        {
            self.status = format!("Checking {key}…");
            self.worker.send(Request::CheckSymbol { symbol: key.clone() });
            self.pending_nav = Some((key, cmd, open_in));
            return;
        }
        match cmd {
            Command::Symbol(s) => match open_in {
                OpenIn::Match => self.open_chart_view(&s, false),
                OpenIn::NewTab => self.open_security_in_new_tab(&s),
                OpenIn::Retarget(pane) => self.retarget_security(pane, &s),
            },
            Command::SymbolFunction(s, f) if f.is_security_view() => {
                self.open_security_view(&s, f, open_in == OpenIn::NewTab);
            }
            Command::SymbolFunction(s, Function::Perp) => self.open_perp(Some(s)),
            Command::SymbolFunction(s, f @ (Function::NewPanel(_) | Function::Split { .. } | Function::Script(_))) => {
                self.apply_with_symbol(f, Some(s));
            }
            Command::SymbolFunction(s, f) => {
                self.open_security(&s);
                self.apply(f);
            }
            Command::Function(f) => self.apply(f),
        }
    }

    fn open_security_view(&mut self, symbol: &str, function: Function, force_new: bool) {
        let symbol = tr_data::security(symbol).key();
        let kind = match function {
            Function::Chart => {
                self.open_chart_view(&symbol, force_new);
                return;
            }
            Function::Description => PaneKind::description(symbol),
            Function::Congress => PaneKind::Ticker { symbol, trades: Vec::new(), loading: true },
            Function::News => PaneKind::News(Box::new(NewsPane::new(Some(symbol)))),
            Function::OrderBook(depth) => {
                let depth = depth.unwrap_or(self.prefs.panels.book_depth).clamp(5, 200);
                PaneKind::OrderBook(Box::new(BookPane::new(&symbol, depth, 0.0)))
            }
            Function::Options => PaneKind::Options(Box::new(OptionsPane::new(&symbol, 12, true))),
            _ => unreachable!("only security views are opened here"),
        };
        self.open_view_tab(kind, force_new);
    }

    fn apply(&mut self, f: Function) {
        self.apply_with_symbol(f, None);
    }

    fn apply_with_symbol(&mut self, f: Function, symbol: Option<String>) {
        match f {
            Function::Timeframe(tf) => self.with_chart(|c, w| c.set_timeframe(tf, w)),
            Function::ChartType(t) => self.with_chart(|c, _| c.chart_type = t),
            Function::Indicator(spec) => self.with_chart(|c, w| c.toggle_indicator(spec, w)),
            Function::IndicatorPicker(q) => self.palette.open_scoped(crate::palette::Kind::Indicator, &q),
            Function::ClearIndicators => self.with_chart(|c, _| c.clear_indicators()),
            Function::Compare(s) => self.with_chart(|c, w| c.set_compare(s, w)),
            Function::LogScale => self.with_chart(|c, _| c.log = !c.log),
            Function::Range(r) => self.with_chart(|c, w| c.set_range(r, w)),
            Function::Draw(t) => self.with_chart(|c, _| c.start_tool(t)),
            Function::ClearDrawings => self.with_chart(|c, _| c.drawings.clear()),
            Function::Magnet => self.with_chart(|c, _| c.magnet = !c.magnet),
            Function::Congress => self.open_panel(PaneKind::Feed { filter: FeedFilter::default() }),
            Function::Politician(q) if q.trim().is_empty() => self.open_panel(PaneKind::Politicians),
            Function::Politician(q) => self.open_panel(PaneKind::Profile { query: q, data: None, loading: true }),
            Function::Track(q) => self.worker.send(Request::Track { query: q, on: true }),
            Function::Untrack(q) => self.worker.send(Request::Track { query: q, on: false }),
            Function::Alerts => {
                self.worker.send(Request::Alerts);
                self.open_panel(PaneKind::Alerts);
            }
            Function::Refresh => self.worker.send(Request::RefreshCongress),
            Function::Watchlist => self.open_panel(PaneKind::Watchlist),
            Function::WatchAdd(words) => {
                for key in keys_from_words(&words) {
                    if !self.watchlist.contains(&key) {
                        self.watchlist.push(key);
                    }
                }
                self.last_quotes = None;
            }
            Function::WatchRemove(words) => {
                let keys = keys_from_words(&words);
                self.watchlist.retain(|s| !keys.contains(s));
            }
            Function::Layout(arg) => self.layout_command(&arg),
            Function::Layouts => {
                self.settings_tab = SettingsTab::Layouts;
                self.open_panel(PaneKind::Settings);
                self.status = format!("Layouts: {}", self.layout_names.join(" · "));
            }
            Function::NewPanel(spec) => {
                let kind = self.panel_from_spec(&spec, symbol.as_deref());
                match kind {
                    Some(kind) => {
                        let target = self.focused_visible();
                        let id = self.new_pane(kind);
                        self.dock_pane(id, target, crate::dock::Zone::Right);
                    }
                    None => self.status = format!("Unknown panel {spec:?}; try CHART, NEWS, BOOK, WEI, GC, CONG, WL"),
                }
            }
            Function::Split { down, panel } => match self.panel_from_spec(&panel, symbol.as_deref()) {
                Some(kind) => {
                    let target = self.focused_visible();
                    let id = self.new_pane(kind);
                    let zone = if down { crate::dock::Zone::Bottom } else { crate::dock::Zone::Right };
                    self.dock_pane(id, target, zone);
                }
                None => self.status = format!("Unknown panel {panel:?}"),
            },
            Function::ClosePane => self.close_pane(self.focus),
            Function::ReopenTab => self.reopen_closed_tab(),
            Function::PopOut => self.pop_out(self.focus),
            Function::Link(link) => {
                let focus = self.focus;
                self.set_link(focus, link);
            }
            Function::News => match self.focused_symbol() {
                Some(symbol) => self.open_security_view(&symbol, Function::News, false),
                None => self.open_view_tab(PaneKind::News(Box::new(NewsPane::new(None))), false),
            },
            Function::OrderBook(depth) => {
                let sym = self.focused_symbol().unwrap_or_else(|| "BTCUSD Curncy".into());
                self.open_security_view(&sym, Function::OrderBook(depth), false);
            }
            Function::Settings => self.open_panel(PaneKind::Settings),
            Function::Update => {
                if !tr_macos::updater::check_for_updates() {
                    let url = format!("{}/latest", tr_macos::updater::RELEASES);
                    self.status = match open_external(&url) {
                        Ok(()) => "Opened the latest release on GitHub".into(),
                        Err(e) => format!("Could not open {url}: {e}"),
                    };
                }
            }
            Function::Chart => {
                let symbol = symbol.or_else(|| self.focused_symbol()).unwrap_or_else(|| "AAPL US Equity".into());
                self.open_security_view(&symbol, Function::Chart, false);
            }
            Function::Script(path) => {
                if let Some(symbol) = symbol.or_else(|| self.focused_symbol()) {
                    self.worker.send(Request::OpenScript { symbol, path: workspace::expand_home(&path) });
                } else {
                    self.status = "Choose a security before opening a scripted pane".into();
                }
            }
            Function::Description => {
                if let Some(symbol) = symbol.or_else(|| self.focused_symbol()) {
                    self.open_security_view(&symbol, Function::Description, false);
                } else {
                    self.status = "Enter a security followed by DES, such as AAPL DES".into();
                }
            }
            Function::Options => {
                let sym = self.optionable_symbol();
                self.open_security_view(&sym, Function::Options, false);
            }
            Function::Sidebar(arg) => {
                let side = &mut self.prefs.appearance.sidebar_side;
                match arg.as_str() {
                    "LEFT" => *side = prefs::SidebarSide::Left,
                    "RIGHT" => *side = prefs::SidebarSide::Right,
                    "SWAP" | "FLIP" | "OTHER" => *side = side.other(),
                    "SHOW" | "ON" => self.sidebar_open = true,
                    "HIDE" | "OFF" => self.sidebar_open = false,
                    _ => self.sidebar_open = !self.sidebar_open,
                }
                self.save_prefs();
            }
            Function::Theme(t) => {
                let system = self.system_theme;
                self.theme_command(&t, system);
            }
            Function::Help => self.open_panel(PaneKind::Help),
            Function::Wei => {
                self.last_wei = None;
                self.open_panel(PaneKind::Wei);
            }
            Function::Curve => {
                self.worker.send(Request::YieldCurves);
                self.last_curve = Some(Instant::now());
                self.open_panel(PaneKind::Curve);
            }
            Function::Search(q) => {
                if !q.trim().is_empty() {
                    self.search_latest = q.clone();
                    self.worker.send(Request::Search(q.clone()));
                }
                self.open_panel(PaneKind::Search { query: q });
            }
            Function::Perp => {
                let key = symbol.or_else(|| self.focused_symbol());
                self.open_perp(key);
            }
        }
    }

    // ---- worker responses ----------------------------------------------------------------

    fn chart_mut(&mut self, pane: PaneId) -> Option<&mut ChartState> {
        match self.panes.iter_mut().find(|p| p.id == pane).map(|p| &mut p.kind) {
            Some(PaneKind::Chart(c)) => Some(c),
            _ => None,
        }
    }

    fn drain(&mut self) {
        while let Ok(r) = self.worker.rx.try_recv() {
            match r {
                Response::History { pane, generation, symbol, tf, bars, gpu, source, prepended, exhausted, full, live } => {
                    let worker = &self.worker;
                    if let Some(PaneKind::Chart(c)) = self.panes.iter_mut().find(|p| p.id == pane).map(|p| &mut p.kind)
                        && c.symbol == symbol
                        && c.tf == tf
                    {
                        c.on_history(generation, bars, gpu, source, prepended, exhausted, full, live, worker);
                    }
                }
                Response::HistoryError { pane, generation, error } => {
                    // Errors while paging just mean "no older history"; only report failed loads.
                    let empty = self.chart_mut(pane).map(|c| {
                        c.on_history_error(generation, error.clone());
                        c.is_empty()
                    });
                    if empty == Some(true) {
                        self.status = format!("data error: {error}");
                    }
                }
                Response::Indicators { pane, generation, built } => {
                    if let Some(c) = self.chart_mut(pane) {
                        c.on_indicators(generation, built);
                    }
                }
                Response::Compare { pane, generation, symbol, line } => {
                    if let Some(c) = self.chart_mut(pane) {
                        c.on_compare(generation, &symbol, line);
                    }
                }
                Response::Markers { pane, symbol, trades } => {
                    if let Some(c) = self.chart_mut(pane) {
                        c.on_markers(&symbol, trades);
                    }
                }
                Response::OpenScript { symbol, source } => match source {
                    Ok((name, source)) => {
                        let pane = crate::script::ScriptPane::new(symbol, name, source);
                        self.open_view_tab(PaneKind::Script(Box::new(pane)), false);
                    }
                    Err(error) => self.status = format!("Script: {error}"),
                },
                Response::RunScript { pane, symbol, result } => {
                    if let Some(p) = self.panes.iter_mut().find(|p| p.id == pane)
                        && let PaneKind::Script(script) = &mut p.kind
                        && script.symbol == symbol
                    {
                        script.output = Some(result);
                    }
                }
                Response::Des { pane, symbol, requested, reloaded, preview, source, result } => {
                    if let Some(p) = self.panes.iter_mut().find(|p| p.id == pane)
                        && let PaneKind::Description { symbol: key, preview: current, des_requested, .. } = &mut p.kind
                        && *key == symbol
                        && *des_requested == Some(requested)
                    {
                        *current = Some(preview);
                        p.kind.accept_des_layout(&symbol, requested, reloaded, source, result);
                    }
                }
                Response::Quotes { asked, quotes } => {
                    if quotes.len() > 20 {
                        self.wei_updated = Some(format!("updated {}", chrono::Local::now().format("%H:%M:%S")));
                    }
                    merge_quotes(&mut self.quotes, &asked, quotes);
                    // A poll's answer may be older than what has been pushed since it was asked.
                    for key in &asked {
                        if let (Some(tick), Some(quote)) = (self.ticks.get(key), self.quotes.get_mut(key)) {
                            tick.apply(quote);
                        }
                    }
                }
                Response::Tick(tick) => {
                    if self.streamed.contains(&tick.symbol) {
                        if let Some(quote) = self.quotes.get_mut(&tick.symbol) {
                            tick.apply(quote);
                        }
                        self.ticks.insert(tick.symbol.clone(), tick);
                    }
                }
                Response::Latest(t) => self.latest = t,
                Response::TickerTrades { pane, symbol, trades } => {
                    if let Some(p) = self.panes.iter_mut().find(|p| p.id == pane)
                        && let PaneKind::Ticker { symbol: s, trades: t, loading } = &mut p.kind
                        && *s == symbol
                    {
                        *t = trades;
                        *loading = false;
                    }
                }
                Response::Profile { pane, profile, query } => {
                    if let Some(p) = self.panes.iter_mut().find(|p| p.id == pane)
                        && let PaneKind::Profile { query: q, data, loading } = &mut p.kind
                        && *q == query
                    {
                        *data = profile;
                        *loading = false;
                    }
                }
                Response::Options { pane, symbol, chain } => {
                    // Greeks use the 3-month T-bill yield when the curve is loaded.
                    let rate = self.curves.as_ref().and_then(|c| c.current.get("US3M")).map_or(0.04, |y| y / 100.0);
                    if let Some(p) = self.panes.iter_mut().find(|p| p.id == pane)
                        && let PaneKind::Options(o) = &mut p.kind
                        && o.symbol == symbol
                    {
                        match chain {
                            Ok(c) => o.set_chain(c, rate, chrono::Utc::now().timestamp()),
                            Err(e) => {
                                o.error = Some(e);
                                o.loading = false;
                            }
                        }
                    }
                }
                Response::News { pane, symbol, items } => {
                    if let Some(p) = self.panes.iter_mut().find(|p| p.id == pane) {
                        match &mut p.kind {
                            PaneKind::News(news) | PaneKind::Description { news: Some(news), .. } => {
                                news.accept(symbol, items);
                            }
                            _ => {}
                        }
                    }
                }
                Response::OrderBook { pane, symbol, ask, book } => {
                    if let Some(p) = self.panes.iter_mut().find(|p| p.id == pane)
                        && let PaneKind::OrderBook(b) = &mut p.kind
                        && ask == b.asked && b.symbol == symbol
                    {
                        b.pending = false;
                        match book {
                            Ok(book) => {
                                b.book = Some(book);
                                b.error = None;
                            }
                            Err(e) => {
                                if b.book.as_ref().is_some_and(|book| book.source == crate::rayforce_history::BINANCE_BOOK_SOURCE) {
                                    b.book = None;
                                }
                                b.error = Some(e);
                            }
                        }
                    }
                }
                Response::Politicians(list) => self.politicians = list,
                Response::Alerts(a) => self.alerts = a,
                Response::NewAlerts(new) => {
                    for a in new {
                        tracing::info!("ALERT: {}", a.message);
                        self.toasts.push((a.message, Instant::now()));
                    }
                    self.worker.send(Request::Alerts);
                }
                Response::Status(s) => self.status = s,
                Response::Curves(c) => self.curves = Some(c),
                Response::SearchHits { query, hits } => self.accept_search_hits(query, hits),
                Response::SymbolChecked { symbol, error } => {
                    // Only the last symbol typed goes ahead; an older answer is dropped.
                    if let Some((_, cmd, open_in)) = self.pending_nav.take_if(|(key, ..)| *key == symbol) {
                        match error {
                            None => {
                                self.verified.insert(symbol);
                                self.dispatch(cmd, open_in);
                            }
                            Some(error) => self.status = format!("No data for {symbol}: {error}"),
                        }
                    }
                }
                Response::CongressRefreshed(summary) => {
                    self.congress_status = summary.to_string();
                    self.congress_checked = Some(chrono::Local::now());
                    self.status = format!("Congress disclosures updated: {summary}");
                    self.refresh_congress_views();
                }
            }
        }
    }

    /// Freshness line for the Congress feed: last check, newest filing, next check.
    fn congress_freshness(&self) -> String {
        if cfg!(not(feature = "congress")) {
            return crate::congress_view::UNAVAILABLE_NOTE.into();
        }
        let newest = self.latest.iter().map(|t| t.filed_date).max();
        let minutes = std::env::var("TR_CONGRESS_REFRESH_MIN")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(crate::worker::CONGRESS_REFRESH_MIN as i64);
        let mut parts = Vec::new();
        match self.congress_checked {
            Some(t) => {
                parts.push(format!("checked {}", t.format("%H:%M")));
                if minutes > 0 {
                    parts.push(format!("next {}", (t + chrono::Duration::minutes(minutes)).format("%H:%M")));
                }
            }
            None => parts.push("checking Senate eFD + House Clerk…".into()),
        }
        if let Some(d) = newest {
            parts.push(format!("newest filing {d}"));
        }
        if !self.congress_status.is_empty() {
            parts.push(self.congress_status.clone());
        }
        parts.join(" · ")
    }

    fn refresh_congress_views(&mut self) {
        self.worker.send(Request::Latest { limit: 2_000 });
        self.worker.send(Request::SearchPoliticians(String::new()));
        for p in &self.panes {
            match &p.kind {
                PaneKind::Ticker { symbol, .. } => {
                    self.worker.send(Request::TickerTrades { pane: p.id, symbol: symbol.clone() })
                }
                PaneKind::Chart(c) => self.worker.send(Request::Markers { pane: p.id, symbol: c.symbol.clone() }),
                _ => {}
            }
        }
        self.last_feed = Some(Instant::now());
    }

    // ---- input ---------------------------------------------------------------------------

    /// Global and chart hotkeys. Runs before the command line so it can claim keys; when
    /// the command line holds text, keys belong to it.
    /// Who has the keyboard this frame, from what the window says has the focus.
    fn keyboard(&self, ctx: &egui::Context) -> Keyboard {
        if self.rebinding.is_some() {
            return Keyboard::Capturing;
        }
        if self.palette.open {
            return Keyboard::Palette;
        }
        match self.focus_kind(ctx) {
            Focus::Nothing => Keyboard::Panes,
            Focus::CommandLineEmpty | Focus::CommandLineText => Keyboard::CommandLine,
            Focus::TextField => Keyboard::Field,
        }
    }

    /// What holds the keyboard. A widget that is no text field (a button egui moved the focus to
    /// while walking widgets) holds nothing the app must stay out of the way of.
    fn focus_kind(&self, ctx: &egui::Context) -> Focus {
        match ctx.memory(|m| m.focused()) {
            None => Focus::Nothing,
            Some(id) if id == egui::Id::new("command-line") => {
                if self.cmd.is_empty() {
                    Focus::CommandLineEmpty
                } else {
                    Focus::CommandLineText
                }
            }
            Some(id) if egui::TextEdit::load_state(ctx, id).is_some() => Focus::TextField,
            Some(_) => Focus::Nothing,
        }
    }

    /// The hits of a network search: kept when they answer the search asked for last, dropped when
    /// they answer an earlier one (the front's answer to "US" can arrive after "UST" was asked).
    fn accept_search_hits(&mut self, query: String, hits: Vec<SearchHit>) {
        let current = query == self.search_latest;
        tracing::debug!(target: "search", %query, hits = hits.len(), first = ?hits.first().map(|h| h.key.as_str()), current, "received");
        if current {
            self.net_hits = (query, hits);
        }
    }

    /// Before the frame: take Tab and Shift+Tab out of the window's events when the app owns them
    /// (see [`input::take_tab_presses`]), and give the keyboard back from a widget egui walked onto
    /// that is no text field, so that state cannot outlast the press that made it.
    fn take_tab(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let focus = self.focus_kind(ctx);
        let has_tab = raw.events.iter().any(|e| matches!(e, Event::Key { key: Key::Tab, .. }));
        if !has_tab || !focus.app_owns_tab() {
            return;
        }
        if let Some(id) = ctx.memory(|m| m.focused())
            && id != egui::Id::new("command-line")
        {
            ctx.memory_mut(|m| m.surrender_focus(id));
        }
        self.taken_presses.extend(input::take_tab_presses(&mut raw.events));
    }

    fn input_context(&self, keyboard: Keyboard) -> input::Context {
        input::Context { keyboard, cmd_has_text: !self.cmd.is_empty(), chart_focused: self.focused_is_chart() }
    }

    /// The key presses of this frame, in order. The modifier keys themselves are no presses.
    fn key_presses(ctx: &egui::Context) -> Vec<Press> {
        ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    Event::Key { key, pressed: true, repeat: false, modifiers, .. } if !prefs::is_modifier(*key) => {
                        Some(Press { key: *key, mods: *modifiers })
                    }
                    _ => None,
                })
                .collect()
        })
    }

    /// One frame of keys. What each press does is decided by [`input`], which touches no window;
    /// this builds what it needs to know, and carries out what it says.
    fn hotkeys(&mut self, ctx: &egui::Context) {
        let mut presses = std::mem::take(&mut self.taken_presses);
        presses.extend(Self::key_presses(ctx));
        let keyboard = self.keyboard(ctx);
        if keyboard == Keyboard::Capturing {
            self.capture_binding(ctx, presses.first().copied());
            return;
        }
        let change_security = prefs::Action::ChangeSecurity;
        let is_backtick_text = |event: &Event| {
            matches!(event, Event::Text(text) | Event::Ime(egui::ImeEvent::Commit(text)) if text == "`")
        };
        let mut swallow_text = false;
        for &p in &presses {
            // `RUST_LOG=terminal=trace` shows every chord that reaches the app and what it hit, to
            // tell a key the window system never delivered from one the app did not act on.
            tracing::trace!(key = ?p.key, m = ?p.mods, action = ?self.prefs.hotkeys.action_for(p.key, p.mods), "key press");
            let route =
                input::route_action(p, &self.input_context(keyboard), &self.prefs.hotkeys, |a| self.hotkey_applies(a));
            match route {
                ActionRoute::None => {}
                ActionRoute::TogglePalette => {
                    ctx.input_mut(|i| i.consume_key(p.mods, p.key));
                    self.palette.toggle();
                    return;
                }
                ActionRoute::Run { action, types_text } => {
                    ctx.input_mut(|i| {
                        i.consume_key(p.mods, p.key);
                        if action == change_security {
                            i.events.retain(|event| {
                                !is_backtick_text(event)
                                    && !(types_text && matches!(event, Event::Text(text)
                                        if text.eq_ignore_ascii_case(p.key.symbol_or_name())))
                            });
                        }
                    });
                    swallow_text |= types_text;
                    self.run_hotkey(action);
                    if action == change_security {
                        return;
                    }
                }
            }
        }
        if matches!(keyboard, Keyboard::Palette | Keyboard::Field) {
            return;
        }
        // A composed backtick may arrive as text without a matching key press.
        if self.prefs.hotkeys.action_for(Key::Backtick, egui::Modifiers::NONE) == Some(change_security)
            && self.hotkey_applies(change_security)
            && ctx.input(|i| i.events.iter().any(is_backtick_text))
        {
            ctx.input_mut(|i| i.events.retain(|event| !is_backtick_text(event)));
            self.run_hotkey(change_security);
            return;
        }
        if keyboard != Keyboard::CommandLine && !swallow_text {
            self.type_anywhere(ctx);
        }
        for &p in &presses {
            match input::route_plain(p, &self.input_context(keyboard)) {
                Plain::None => {}
                Plain::ClearCommandLine => {
                    ctx.input_mut(|i| i.consume_key(p.mods, p.key));
                    self.cmd.clear();
                    self.suggestion = None;
                }
                Plain::Chart(key) => {
                    ctx.input_mut(|i| i.consume_key(p.mods, p.key));
                    self.with_chart(|c, _| match key {
                        ChartKey::Cancel => {
                            c.cancel();
                        }
                        ChartKey::DeleteSelected => {
                            c.delete_selected();
                        }
                        ChartKey::Pan(bars) => c.pan_bars(bars),
                        ChartKey::Zoom(factor) => c.zoom(factor),
                    });
                }
            }
        }
    }

    /// Settings is capturing a new binding: the next key press is it, and Escape cancels.
    fn capture_binding(&mut self, ctx: &egui::Context, press: Option<Press>) {
        let (Some(action), Some(Press { key, mods })) = (self.rebinding, press) else { return };
        ctx.input_mut(|i| i.consume_key(mods, key));
        self.rebinding = None;
        if key != Key::Escape {
            let chord = prefs::Chord::from_event(key, mods);
            let displaced = self.prefs.hotkeys.bind(action, chord);
            self.status = match displaced {
                Some(d) => format!("{} bound to {} (removed from {})", action.label(), chord.display(), d.label()),
                None => format!("{} bound to {}", action.label(), chord.display()),
            };
            self.save_prefs();
        }
    }

    /// Type-anywhere: text typed while the command line has no focus goes into it, and gives it the
    /// focus. Modifiers are judged per key event: the Alt release can arrive in the same frame as
    /// Alt+T, so the frame-level modifier state is unreliable.
    fn type_anywhere(&mut self, ctx: &egui::Context) {
        let (typed, pasted) = ctx.input(|i| {
            let mut chord = false;
            let mut out = String::new();
            let mut pasted = false;
            for e in &i.events {
                match e {
                    Event::Key { pressed: true, modifiers, .. } => {
                        chord = modifiers.alt || modifiers.ctrl || modifiers.command
                    }
                    Event::Text(t) if !chord => out.push_str(&t.to_ascii_uppercase()),
                    Event::Paste(t) => {
                        out.push_str(&t.replace(['\r', '\n'], " "));
                        pasted = true;
                    }
                    _ => {}
                }
            }
            (out, pasted)
        });
        if typed.is_empty() {
            return;
        }
        let starts = pasted || !self.cmd.is_empty()
            || typed.chars().next().is_some_and(|c| c.is_ascii_alphanumeric() || c == '^' || c == '?');
        if starts {
            self.cmd.push_str(&typed);
            self.focus_cmd = true;
        }
    }

    fn hotkey_applies(&self, a: prefs::Action) -> bool {
        use prefs::Action as A;
        match a {
            A::DrawTrendline
            | A::DrawHorizontal
            | A::DrawVertical
            | A::DrawFib
            | A::ResetView
            | A::LogScale
            | A::Magnet => self.focused_is_chart(),
            // Only a pane that shows a security has symbols to go back and forward along.
            A::ChangeSecurity => self.idx(self.focus).is_some_and(|i| self.panes[i].kind.follows_symbol()),
            A::SymbolBack | A::SymbolForward => {
                self.idx(self.focus).is_some_and(|i| self.panes[i].kind.symbol().is_some())
            }
            // Otherwise ⇧P types a P into the command line.
            A::TogglePerp => self.focused_symbol().is_some_and(|s| self.switch_target(&s).is_some()),
            a => a.layout_slot().is_none_or(|i| i < self.layout_names.len()),
        }
    }

    fn run_hotkey(&mut self, a: prefs::Action) {
        use prefs::Action as A;
        match a {
            A::Help => self.apply(Function::Help),
            A::Congress => self.apply(Function::Congress),
            A::Politicians => self.apply(Function::Politician(String::new())),
            A::Alerts => self.apply(Function::Alerts),
            A::Watchlist => self.apply(Function::Watchlist),
            A::Refresh => self.apply(Function::Refresh),
            A::FrameTiming => self.show_perf = !self.show_perf,
            A::TogglePerp => self.apply(Function::Perp),
            A::NextPane => self.cycle_focus(1),
            A::PrevPane => self.cycle_focus(-1),
            A::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            A::NextTheme => self.cycle_theme(1),
            A::SwapSidebarSide => self.apply(Function::Sidebar("SWAP".into())),
            A::SplitRight => self.apply(Function::Split { down: false, panel: String::new() }),
            A::SplitDown => self.apply(Function::Split { down: true, panel: String::new() }),
            A::NewTab => {
                let target = self.focused_visible();
                let kind = self.panel_from_spec("", None).expect("chart");
                let id = self.new_pane(kind);
                self.dock_pane(id, target, crate::dock::Zone::Center);
            }
            A::ClosePane => self.close_pane(self.focus),
            A::ReopenTab => self.reopen_closed_tab(),
            A::PopOut => self.pop_out(self.focus),
            A::SaveLayout => {
                self.save_layout();
                self.status = format!("Saved layout {:?}", self.layout_name);
            }
            A::Settings => self.apply(Function::Settings),
            A::CommandPalette => self.palette.toggle(),
            A::DrawTrendline => self.with_chart(|c, _| c.start_tool(Tool::Trendline)),
            A::DrawHorizontal => self.with_chart(|c, _| c.start_tool(Tool::Horizontal)),
            A::DrawVertical => self.with_chart(|c, _| c.start_tool(Tool::Vertical)),
            A::DrawFib => self.with_chart(|c, _| c.start_tool(Tool::Fib)),
            A::ResetView => self.with_chart(|c, _| c.reset_view()),
            A::LogScale => self.with_chart(|c, _| c.log = !c.log),
            A::Magnet => self.with_chart(|c, _| c.magnet = !c.magnet),
            A::ChangeSecurity => self.open_security_picker(self.focus),
            A::SymbolBack => self.step_symbol(true),
            A::SymbolForward => self.step_symbol(false),
            A::NextTab => self.step_tab(1),
            A::PrevTab => self.step_tab(-1),
            A::MoveTabLeft => self.move_tab(-1),
            A::MoveTabRight => self.move_tab(1),
            A::FocusLeft => self.focus_toward(crate::dock::Heading::Left),
            A::FocusRight => self.focus_toward(crate::dock::Heading::Right),
            A::FocusUp => self.focus_toward(crate::dock::Heading::Up),
            A::FocusDown => self.focus_toward(crate::dock::Heading::Down),
            a => {
                if let Some(spec) = a.panel_spec() {
                    self.apply(Function::NewPanel(spec.into()));
                } else if let Some(name) = a.layout_slot().and_then(|i| self.layout_names.get(i)).cloned() {
                    self.switch_layout(&name);
                }
            }
        }
    }

    fn periodic(&mut self, ctx: &egui::Context) {
        if self.des_watch.as_ref().is_some_and(|watch| watch.take_reload(ctx)) {
            for pane in &mut self.panes {
                pane.kind.reload_des_script();
            }
        }
        let visible = self.visible_panes();
        let shown = |f: &dyn Fn(&PaneKind) -> bool| visible.iter().any(|&i| f(&self.panes[i].kind));
        let visible_wl = self.sidebar_open || shown(&|k| matches!(k, PaneKind::Watchlist));
        // The quotes on screen are pushed where the front streams them; the polls below go on.
        let mut streamed: Vec<String> = if visible_wl { self.watchlist.clone() } else { Vec::new() };
        streamed.extend(visible.iter().filter_map(|&i| match &self.panes[i].kind {
            PaneKind::Description { symbol, .. } => Some(symbol.clone()),
            _ => None,
        }));
        streamed.sort();
        streamed.dedup();
        if streamed != self.streamed {
            self.ticks.retain(|key, _| streamed.contains(key));
            self.worker.send(Request::Stream(streamed.clone()));
            self.streamed = streamed;
        }
        if visible_wl && self.last_quotes.is_none_or(|t| t.elapsed() > Duration::from_secs(20)) {
            self.worker.send(Request::Quotes(self.watchlist.clone()));
            self.last_quotes = Some(Instant::now());
        }
        if shown(&|k| matches!(k, PaneKind::Wei)) && self.last_wei.is_none_or(|t| t.elapsed() > Duration::from_secs(20))
        {
            self.worker.send(Request::Quotes(markets_view::overview_keys()));
            self.last_wei = Some(Instant::now());
        }
        if shown(&|k| matches!(k, PaneKind::Curve))
            && self.last_curve.is_none_or(|t| t.elapsed() > Duration::from_secs(600))
        {
            self.worker.send(Request::YieldCurves);
            self.last_curve = Some(Instant::now());
        }
        let news_interval = self.worker.news_poll_interval();
        // Poll news and order books while their panels are visible.
        for &i in &visible {
            let p = &mut self.panes[i];
            match &mut p.kind {
                PaneKind::News(n) if n.fetched.is_none_or(|t| t.elapsed() >= news_interval) => {
                    n.fetched = Some(Instant::now());
                    self.worker.send(Request::News { pane: p.id, symbol: n.symbol.clone() });
                }
                PaneKind::Script(script) if script.requested.is_none_or(|t| t.elapsed() > Duration::from_secs(300)) => {
                    script.requested = Some(Instant::now());
                    self.worker.send(Request::RunScript {
                        pane: p.id, symbol: script.symbol.clone(), source: script.source.clone(),
                    });
                }
                PaneKind::Description { symbol, fetched, preview_requested, preview, des_requested, des_reload, des_source, des, news, .. } => {
                    if fetched.is_none_or(|t| t.elapsed() > Duration::from_secs(20)) {
                        *fetched = Some(Instant::now());
                        self.worker.send(Request::Quotes(vec![symbol.clone()]));
                    }
                    let preview_due = preview_requested.is_none_or(|t| t.elapsed() > Duration::from_secs(300));
                    if preview_due || des_requested.is_none_or(|t| t.elapsed() > Duration::from_secs(300)) {
                        let requested = Instant::now();
                        *des_requested = Some(requested);
                        let cached_preview = if preview_due || preview.is_none() {
                            *preview_requested = Some(requested);
                            None
                        } else {
                            preview.clone()
                        };
                        self.worker.send(Request::Des {
                            pane: p.id,
                            symbol: symbol.clone(),
                            requested,
                            script: Some(des_script_path(&self.prefs.panels)),
                            reload: std::mem::take(des_reload),
                            cached: des_source.clone(),
                            preview: cached_preview,
                        });
                    }
                    if let Some(Ok(presentation)) = des.as_deref()
                        && presentation.sections.iter().any(|block| matches!(block, crate::script::DesBlock::News { .. }))
                    {
                        let news = news.get_or_insert_with(|| Box::new(NewsPane::new(Some(symbol.clone()))));
                        if news.fetched.is_none_or(|t| t.elapsed() >= news_interval) {
                            news.fetched = Some(Instant::now());
                            self.worker.send(Request::News { pane: p.id, symbol: news.symbol.clone() });
                        }
                    }
                }
                PaneKind::Options(o) if o.fetched.is_none_or(|t| t.elapsed() > Duration::from_secs(30)) => {
                    o.fetched = Some(Instant::now());
                    self.worker.send(Request::Options {
                        pane: p.id,
                        symbol: o.symbol.clone(),
                        expiration: o.expiration,
                    });
                }
                PaneKind::OrderBook(b) if b.due() => {
                    b.fetched = Some(Instant::now());
                    b.pending = true;
                    b.asked += 1;
                    self.worker.send(Request::OrderBook {
                        pane: p.id,
                        symbol: b.symbol.clone(),
                        depth: b.depth,
                        ask: b.asked,
                    });
                }
                _ => {}
            }
        }
        if let Some((q, at)) = &self.search_pending {
            let waited = at.elapsed();
            if waited > SEARCH_DEBOUNCE {
                // `waited` far above the debounce is a frame that came late; `frame_ms` is how long frames take.
                tracing::debug!(target: "search", query = %q, waited_ms = waited.as_millis() as u64, frame_ms = self.perf_dt_ms, "sent");
                self.worker.send(Request::Search(q.clone()));
                self.search_pending = None;
            } else {
                // Not yet due: be woken when it is, not by the idle heartbeat. The margin covers the
                // frame time egui takes off a requested delay.
                ctx.request_repaint_after(SEARCH_DEBOUNCE - waited + SEARCH_WAKE_MARGIN);
            }
        }
        if self.last_feed.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
            self.worker.send(Request::Latest { limit: 2_000 });
            self.last_feed = Some(Instant::now());
        }
        self.save_dirty_themes(false);
        let every = Duration::from_secs(10);
        if self.last_save.elapsed() > every {
            self.autosave();
            self.last_save = Instant::now();
        }
        self.toasts.retain(|(_, t)| t.elapsed() < Duration::from_secs(TOAST_SECS));
    }

    /// Save the active layout (only when it changed) and app settings.
    fn autosave(&mut self) {
        self.save_dirty_themes(true);
        let doc = self.current_doc();
        if self.last_saved.as_ref() != Some(&doc) {
            self.save_layout();
        }
        self.save_settings();
    }
}

/// Apply the native macOS window chrome (unified toolbar, inset traffic lights, sidebar
/// vibrancy). Returns whether the window is now translucent.
#[cfg(target_os = "macos")]
fn style_native_window(frame: &eframe::Frame, vibrancy: bool) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let vibrancy = vibrancy && std::env::var("TR_VIBRANCY").map_or(true, |v| v != "0");
    let Ok(handle) = frame.window_handle() else { return false };
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return false };
    // SAFETY: called on the main thread (eframe runs `ui` there) with a live NSView.
    let ok = unsafe { tr_macos::style_window(h.ns_view.as_ptr(), vibrancy) };
    tracing::info!("macOS window chrome applied: {ok} (vibrancy {vibrancy})");
    ok && vibrancy
}

#[cfg(not(target_os = "macos"))]
fn style_native_window(_frame: &eframe::Frame, _vibrancy: bool) -> bool {
    false
}

/// The main window's live title bar geometry (macOS).
#[cfg(target_os = "macos")]
fn native_chrome(frame: &eframe::Frame) -> Option<tr_macos::Chrome> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = frame.window_handle().ok()?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
    // SAFETY: main thread, live NSView owned by the window.
    unsafe { tr_macos::chrome_metrics(h.ns_view.as_ptr()) }
}

#[cfg(not(target_os = "macos"))]
fn native_chrome(_frame: &eframe::Frame) -> Option<tr_macos::Chrome> {
    None
}

impl eframe::App for TerminalApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.take_tab(ctx, raw_input);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if self.vibrancy { [0.0; 4] } else { visuals.window_fill.to_normalized_gamma_f32() }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let frame_start = Instant::now();
        if let Some(prev) = self.last_frame.replace(frame_start) {
            let dt = prev.elapsed().as_secs_f64() * 1e3;
            self.perf_dt_ms = if self.perf_dt_ms == 0.0 { dt } else { self.perf_dt_ms * 0.9 + dt * 0.1 };
        }
        let ctx = ui.ctx().clone();
        if !self.window_styled {
            self.window_styled = true;
            self.vibrancy = style_native_window(frame, self.prefs.appearance.vibrancy);
        } else if !self.updater_started {
            // From the second frame, so loading Sparkle doesn't delay the first.
            self.updater_started = true;
            tr_macos::updater::start();
        }
        if self.last_chrome_poll.is_none_or(|t| t.elapsed() > Duration::from_millis(750)) {
            let c = native_chrome(frame);
            if c != self.chrome {
                tracing::info!("window chrome: {c:?}");
                self.chrome = c;
            }
            self.last_chrome_poll = Some(Instant::now());
        }
        if self.last_accent_poll.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            if let Some([r, g, b]) = tr_macos::accent_color() {
                self.system_accent = Color32::from_rgb(r, g, b);
            }
            anim::set_reduced(tr_macos::reduce_motion());
            self.last_accent_poll = Some(Instant::now());
        }
        self.system_theme = ctx.system_theme();
        let ti = self.active_theme_index(&ctx);
        if self.applied_theme.as_ref() != Some(&self.themes[ti]) {
            theme::configure(&ctx, &self.themes[ti], self.system_accent);
            self.applied_theme = Some(self.themes[ti].clone());
        }
        theme::refresh(&ctx, &self.themes[ti], self.system_accent);
        self.drain();
        self.periodic(&ctx);

        let screen = ui.max_rect();
        let open = anim::spring_with(
            &ctx,
            egui::Id::new("sidebar-open"),
            if self.sidebar_open { 1.0 } else { 0.0 },
            0.32,
            0.9,
        );
        let sb_w = (SIDEBAR_W * open).round();
        let right_side = self.prefs.appearance.sidebar_side == prefs::SidebarSide::Right;
        let main = if right_side {
            Rect::from_min_max(screen.min, pos2(screen.right() - sb_w, screen.bottom()))
        } else {
            Rect::from_min_max(pos2(screen.left() + sb_w, screen.top()), screen.max)
        };
        ui.painter().rect_filled(main, 0.0, theme::window());
        let toolbar = Rect::from_min_size(main.min, vec2(main.width(), self.toolbar_h()));
        let status = Rect::from_min_max(pos2(main.left(), main.bottom() - STATUS_H), main.max);
        let gap = theme::dp(6.0);
        let area = Rect::from_min_max(
            pos2(main.left() + gap, toolbar.bottom() + gap),
            pos2(main.right() - gap, status.top() - gap * 0.5),
        );

        self.hotkeys(&ctx);
        self.command_palette(&ctx);
        let mut sidebar_cmds = Vec::new();
        if sb_w >= 1.0 {
            // The sidebar slides in from its edge.
            let x = if right_side { screen.right() - sb_w } else { screen.left() + sb_w - SIDEBAR_W };
            let full = Rect::from_min_size(pos2(x, screen.top()), vec2(SIDEBAR_W, screen.height()));
            let mut child = ui.new_child(UiBuilder::new().max_rect(full).id_salt("sidebar-root"));
            let visible = if right_side {
                Rect::from_min_max(pos2(screen.right() - sb_w, screen.top()), screen.max)
            } else {
                Rect::from_min_max(screen.min, pos2(screen.left() + sb_w, screen.bottom()))
            };
            child.set_clip_rect(visible);
            sidebar_cmds = self.sidebar(&mut child, full);
        }
        // The traffic lights sit at the window's left edge: clear them unless a left
        // sidebar already covers that corner.
        let inset = if right_side { self.traffic_inset() } else { (self.traffic_inset() - sb_w).max(0.0) };
        self.toolbar(ui, toolbar, inset);
        self.status_bar(ui, status);

        let mut actions = Vec::new();
        for c in sidebar_cmds {
            match c {
                SidebarCmd::Action(a) => actions.push(a),
                SidebarCmd::Function(f) => self.apply(f),
                SidebarCmd::Layout(op) => self.layout_op(op),
            }
        }
        actions.extend(self.render_dock(ui, area, gap));
        actions.extend(self.render_windows(&ctx));
        self.run_actions(actions);
        self.toasts(&ctx);

        // TR_SMOKE_SECS=N: render for N seconds, log frame stats and quit (CI smoke test).
        if let Some(secs) = std::env::var("TR_SMOKE_SECS").ok().and_then(|v| v.parse::<f64>().ok()) {
            ctx.request_repaint();
            if !self.smoke_done && self.started.elapsed().as_secs_f64() > secs {
                self.smoke_done = true;
                tracing::info!(
                    "smoke: {} frames in {:.1}s, ui cpu {:.2} ms/frame, panes {}, layout {:?}",
                    ctx.cumulative_frame_nr(),
                    self.started.elapsed().as_secs_f64(),
                    self.perf_cpu_ms,
                    self.panes.len(),
                    self.layout_name
                );
                self.autosave();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        let cpu = frame_start.elapsed().as_secs_f64() * 1e3;
        self.perf_cpu_ms = self.perf_cpu_ms * 0.9 + cpu * 0.1;
        if self.show_perf {
            // Measure continuously while the readout is visible.
            ctx.request_repaint();
        }
        // Keep the clock ticking and pick up worker results without spinning.
        ctx.request_repaint_after(Duration::from_millis(500));
        if self.started.elapsed() < Duration::from_secs(2) {
            ctx.request_repaint();
        }
    }

    fn on_exit(&mut self) {
        self.autosave();
    }
}

#[cfg(test)]
mod tests {

    /// The front's answer to an earlier search can arrive after a later one was asked: it is dropped, so
    /// the dropdown never shows rows of text that is no longer there; the front's quick answer and the
    /// provider's later one are the same search, and the later replaces the earlier.
    #[test]
    fn a_late_answer_to_an_earlier_search_is_dropped() {
        let mut app = test_app();
        let hit = |key: &str| SearchHit { key: key.into(), name: key.into(), class: tr_core::AssetClass::Govt, exchange: None };
        app.search_latest = "UST".into();
        app.accept_search_hits("US".into(), vec![hit("US2Y Govt")]);
        assert_eq!(app.net_hits, (String::new(), Vec::new()), "the answer to US is stale");
        app.accept_search_hits("UST".into(), vec![hit("US10Y Govt")]);
        assert_eq!((app.net_hits.0.as_str(), app.net_hits.1.len()), ("UST", 1));
        app.accept_search_hits("UST".into(), vec![hit("US10Y Govt"), hit("UST US Equity")]);
        assert_eq!(app.net_hits.1.len(), 2, "the provider's merged list replaces the front's");
        app.search_latest = "USTX".into();
        app.accept_search_hits("UST".into(), vec![hit("US10Y Govt")]);
        assert_eq!(app.net_hits.1.len(), 2, "typing on makes the earlier answers stale, whatever they hold");
    }

    /// A frame that comes before the pause is over (a keystroke's own, say) keeps the search pending and asks
    /// to be woken for the rest of it, rather than leaving it to the idle heartbeat; one that comes
    /// after sends it.
    #[test]
    fn a_frame_before_the_pause_is_over_schedules_the_rest_and_one_after_sends_it() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let delays = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = delays.clone();
        ctx.set_request_repaint_callback(move |info| seen.lock().expect("lock").push(info.delay));
        app.search_pending = Some(("UST".into(), Instant::now()));
        app.periodic(&ctx);
        assert!(app.search_pending.is_some(), "not yet due: still pending");
        {
            let delays = delays.lock().expect("lock");
            assert!(
                delays.iter().any(|d| *d > Duration::from_millis(200) && *d < Duration::from_millis(400)),
                "woken for the rest of the pause, not the 500 ms heartbeat: {delays:?}"
            );
        }
        app.search_pending = Some(("UST".into(), Instant::now() - SEARCH_DEBOUNCE - Duration::from_millis(1)));
        app.periodic(&ctx);
        assert!(app.search_pending.is_none(), "due: sent");
    }

    /// The pause that ends the typing is noticed in a frame, so a repaint is requested for it: the idle
    /// window's own heartbeat is half a second, which made a search up to that late.
    #[test]
    fn a_queued_search_asks_for_a_repaint_when_the_pause_ends() {
        let ctx = egui::Context::default();
        let delays = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = delays.clone();
        ctx.set_request_repaint_callback(move |info| seen.lock().expect("lock").push(info.delay));
        let app = test_app();
        let (mut pending, mut latest) = (None, String::new());
        queue_search(&mut pending, &mut latest, &app.worker, &ctx, "UST".into());
        assert_eq!(pending.as_ref().map(|(q, _)| q.as_str()), Some("UST"));
        assert_eq!(latest, "UST", "the query that counts is the one just asked for");
        let delays = delays.lock().expect("lock");
        assert!(
            delays.iter().any(|d| *d > SEARCH_DEBOUNCE && *d < Duration::from_millis(400)),
            "a repaint just after the debounce, not the 500 ms heartbeat: {delays:?}"
        );
    }
    use egui::Modifiers;

    use super::*;

    /// The real app over the sample provider and a throwaway data folder (tests never touch the
    /// user's), with its first chart focused.
    pub(super) fn test_app() -> TerminalApp {
        let ctx = egui::Context::default();
        let provider: tr_data::Provider = std::sync::Arc::new(tr_data::sample::SampleProvider::default());
        let worker = Worker::spawn(ctx.clone(), provider).expect("worker");
        let mut app = TerminalApp::new(&ctx, worker, "sample".into());
        let chart = app.panes.iter().find(|p| matches!(p.kind, PaneKind::Chart(_))).map(|p| p.id).expect("a chart");
        app.focus = chart;
        app
    }

    fn symbol_of(app: &TerminalApp, id: PaneId) -> Option<String> {
        app.idx(id).and_then(|i| app.panes[i].kind.symbol().map(str::to_string))
    }

    #[test]
    fn des_keeps_the_working_script_after_a_failed_reload() {
        use crate::script::{DesBlock, DesSource};

        let mut pane = PaneKind::description("NVDA".into());
        let good = Arc::new(DesSource::Override {
            source: r#"[#{ widget: "price_preview" }]"#.into(),
            path: "des.rhai".into(),
        });
        let bad = Arc::new(DesSource::Override { source: "let =".into(), path: "des.rhai".into() });
        let request = |pane: &mut PaneKind| {
            let PaneKind::Description { des_requested, .. } = pane else { unreachable!() };
            let now = Instant::now();
            *des_requested = Some(now);
            now
        };

        let evaluate = |source: &DesSource| source.evaluate("NVDA", Ok(None), None).map_err(|error| error.to_string());
        let first = request(&mut pane);
        pane.accept_des_layout("NVDA", first, false, Some(good.clone()), evaluate(&good));
        let broken = request(&mut pane);
        pane.accept_des_layout("NVDA", broken, true, Some(bad.clone()), evaluate(&bad));
        assert!(matches!(
            &pane,
            PaneKind::Description { des_source: Some(source), des_reload_error: Some(_), des: Some(layout), .. }
                if Arc::ptr_eq(source, &good)
                    && matches!(layout.as_ref(), Ok(layout) if matches!(layout.sections.as_slice(), [DesBlock::PricePreview]))
        ));

        let fixed = request(&mut pane);
        pane.accept_des_layout("NVDA", fixed, true, Some(good.clone()), evaluate(&good));
        pane.accept_des_layout("NVDA", broken, true, Some(bad.clone()), evaluate(&bad));
        assert!(matches!(
            pane,
            PaneKind::Description { des_source: Some(source), des_reload_error: None, .. }
                if Arc::ptr_eq(&source, &good)
        ));
    }

    #[test]
    fn retargeting_a_linked_description_updates_its_chart() {
        let mut app = test_app();
        let chart = app.focus;
        app.execute("AAPL DES");
        app.set_link(chart, Some(crate::layouts::Link::Blue));
        app.execute("LINK BLUE");
        app.run("MSFT", OpenIn::Retarget(app.focus));
        assert_eq!(app.focused_symbol().as_deref(), Some("MSFT US Equity"));
        assert_eq!(symbol_of(&app, chart).as_deref(), Some("MSFT US Equity"));
    }

    #[test]
    fn description_from_a_chart_opens_or_focuses_the_requested_listing() {
        let mut app = test_app();
        app.execute("AAPL");
        let chart = app.focus;
        app.execute("DES");
        let apple = app.focus;
        app.set_link(chart, Some(crate::layouts::Link::Blue));
        app.execute("LINK BLUE");

        app.focus = chart;
        app.execute("MSFT DES");
        let microsoft = app.focus;
        assert_ne!(microsoft, apple);
        assert_eq!(symbol_of(&app, chart).as_deref(), Some("AAPL US Equity"));
        assert_eq!(symbol_of(&app, apple).as_deref(), Some("AAPL US Equity"));
        assert_eq!(symbol_of(&app, microsoft).as_deref(), Some("MSFT US Equity"));
        assert_eq!(app.panes[app.idx(microsoft).unwrap()].link, None);

        let count = app.panes.len();
        app.focus = chart;
        app.execute("MSFT DES");
        assert_eq!(app.focus, microsoft);
        assert_eq!(app.panes.len(), count);
    }

    #[test]
    fn description_for_a_different_security_keeps_the_focused_description() {
        let mut app = test_app();
        app.execute("MSFT DES");
        let microsoft = app.focus;
        app.execute("NVDA US Equity DES");
        let nvidia = app.focus;

        assert_ne!(nvidia, microsoft);
        assert_eq!(symbol_of(&app, microsoft).as_deref(), Some("MSFT US Equity"));
        assert_eq!(symbol_of(&app, nvidia).as_deref(), Some("NVDA US Equity"));
        app.execute("MSFT DES");
        assert_eq!(app.focus, microsoft);
    }

    #[test]
    fn restoring_a_mismatched_link_group_uses_its_focused_security() {
        let mut app = test_app();
        let chart = app.focus;
        app.execute("AAPL DES");
        app.set_link(chart, Some(crate::layouts::Link::Blue));
        app.execute("LINK BLUE");
        let mut doc = app.current_doc();
        doc.panes.iter_mut().find(|pane| pane.id == app.focus).unwrap().settings =
            PaneSettings::Description("MSFT US Equity".into());

        app.apply_doc(doc);
        let symbols: Vec<_> = app.panes.iter()
            .filter(|pane| pane.link == Some(crate::layouts::Link::Blue))
            .filter_map(|pane| pane.kind.symbol())
            .collect();
        assert_eq!(symbols, ["MSFT US Equity", "MSFT US Equity"]);
    }

    #[test]
    fn gp_charts_the_active_or_explicit_security_from_a_non_chart_pane() {
        let mut app = test_app();
        app.execute("MSFT DES");
        app.execute("GP");
        assert!(app.focused_is_chart());
        assert_eq!(app.focused_symbol().as_deref(), Some("MSFT US Equity"));

        app.execute("DES");
        app.execute("AAPL US Equity GP");
        assert!(app.focused_is_chart());
        assert_eq!(app.focused_symbol().as_deref(), Some("AAPL US Equity"));
    }

    #[test]
    fn chart_commands_open_exact_tabs_and_keep_other_charts() {
        let mut app = test_app();
        app.execute("AAPL");
        let apple = app.focus;
        app.execute("MSFT");
        let microsoft = app.focus;
        assert_ne!(apple, microsoft);
        assert_eq!(symbol_of(&app, apple).as_deref(), Some("AAPL US Equity"));
        assert_eq!(symbol_of(&app, microsoft).as_deref(), Some("MSFT US Equity"));

        app.execute("AAPL GP");
        assert_eq!(app.focus, apple);
        app.run("AAPL GP", OpenIn::NewTab);
        assert_ne!(app.focus, apple);
        assert_eq!(symbol_of(&app, app.focus).as_deref(), Some("AAPL US Equity"));

        let picked = app.focus;
        let count = app.panes.len();
        app.run("MSFT", OpenIn::Retarget(picked));
        assert_eq!(app.focus, picked);
        assert_eq!(app.panes.len(), count);
        assert_eq!(symbol_of(&app, picked).as_deref(), Some("MSFT US Equity"));
    }

    #[test]
    fn backtick_picker_changes_the_description_even_with_an_existing_chart() {
        let mut app = test_app();
        app.execute("NVDA GP");
        let chart = app.focus;
        app.execute("MSFT DES");
        let description = app.focus;
        let count = app.panes.len();

        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let frame = |app: &mut TerminalApp, events| {
            let input = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                app.hotkeys(ui.ctx());
                app.command_palette(ui.ctx());
            });
            output.textures_delta.clear();
        };
        let key = |key| Event::Key {
            key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Modifiers::NONE,
        };

        app.cmd = "AAPL".into();
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("command-line")));
        for trigger in [
            vec![key(Key::Backtick), Event::Text("`".into())],
            vec![Event::Text("`".into())],
            vec![Event::Ime(egui::ImeEvent::Commit("`".into()))],
        ] {
            frame(&mut app, trigger);
            assert_eq!(app.palette.security_target, Some(description));
            assert!(app.palette.query.is_empty());
            frame(&mut app, vec![key(Key::Escape)]);
            assert!(!app.palette.open);
        }
        frame(&mut app, vec![Event::Text("`".into())]);
        frame(&mut app, vec![Event::Text("NVDA".into())]);
        assert_eq!(app.palette.query, "NVDA");
        frame(&mut app, vec![key(Key::Enter)]);

        assert!(!app.palette.open);
        assert_eq!(app.focus, description);
        assert_eq!(app.cmd, "AAPL", "the draft command is preserved");
        assert_eq!(app.panes.len(), count);
        assert_eq!(symbol_of(&app, description).as_deref(), Some("NVDA US Equity"));
        assert_eq!(symbol_of(&app, chart).as_deref(), Some("NVDA US Equity"));
    }

    #[test]
    fn description_uses_the_active_security_or_an_explicit_key() {
        let mut app = test_app();
        let active = symbol_of(&app, app.focus).expect("active security");
        app.execute("DES");
        let pane = &app.panes[app.idx(app.focus).expect("description pane")];
        assert!(matches!(&pane.kind, PaneKind::Description { symbol, .. } if *symbol == active));
        app.execute("MSFT US Equity DES");
        let pane = &app.panes[app.idx(app.focus).expect("description pane")];
        assert!(matches!(&pane.kind, PaneKind::Description { symbol, .. } if symbol == "MSFT US Equity"));
    }

    /// Shift+Enter opens the symbol as a new chart in a new tab, looking like the chart it was
    /// typed from, and leaves that chart showing what it showed.
    #[test]
    fn a_symbol_opened_beside_is_a_new_tab_and_the_old_chart_stays() {
        let mut app = test_app();
        let old = app.focus;
        let was = symbol_of(&app, old).expect("a symbol");
        let panes = app.panes.len();
        app.open_security_in_new_tab("btcusdt bfu perp");
        assert_eq!(app.panes.len(), panes + 1, "one pane more");
        let new = app.focus;
        assert_ne!(new, old, "the new tab has the focus");
        assert_eq!(symbol_of(&app, new).as_deref(), Some("BTCUSDT BFU Perp"));
        assert_eq!(symbol_of(&app, old), Some(was), "the chart it was typed from is untouched");
        assert!(app.dock.contains(new), "the new tab is docked");
        assert_eq!(app.panes[app.idx(new).unwrap()].link, None, "it is on its own, not in a link group");
        assert!(matches!(app.panes[app.idx(new).unwrap()].kind, PaneKind::Chart(_)));
        // An in-place security change still reuses the original chart.
        app.focus = old;
        app.open_security("MSFT");
        assert_eq!(symbol_of(&app, old).as_deref(), Some("MSFT US Equity"));
        assert_eq!(app.panes.len(), panes + 1, "no pane more");
    }

    /// Alt+Left and Alt+Right move a pane along the symbols it showed, a symbol typed after going
    /// back drops what was ahead, and a pane with no earlier symbol says so.
    #[test]
    fn a_pane_steps_back_and_forward_along_its_symbols() {
        let mut app = test_app();
        let pane = app.focus;
        let first = symbol_of(&app, pane).expect("a symbol");
        app.open_security("MSFT");
        app.open_security("NVDA");
        assert_eq!(symbol_of(&app, pane).as_deref(), Some("NVDA US Equity"));
        app.step_symbol(true);
        assert_eq!(symbol_of(&app, pane).as_deref(), Some("MSFT US Equity"));
        app.step_symbol(true);
        assert_eq!(symbol_of(&app, pane), Some(first.clone()));
        app.step_symbol(true);
        assert_eq!(symbol_of(&app, pane), Some(first), "nothing before the first");
        assert!(app.status.contains("no earlier symbol"), "{}", app.status);
        app.step_symbol(false);
        app.step_symbol(false);
        assert_eq!(symbol_of(&app, pane).as_deref(), Some("NVDA US Equity"));
        app.step_symbol(false);
        assert!(app.status.contains("no later symbol"), "{}", app.status);
        // Going back and typing something else drops NVDA from ahead.
        app.step_symbol(true);
        app.open_security("TSLA");
        app.step_symbol(false);
        assert_eq!(symbol_of(&app, pane).as_deref(), Some("TSLA US Equity"), "nothing ahead after a new symbol");
        app.step_symbol(true);
        assert_eq!(symbol_of(&app, pane).as_deref(), Some("MSFT US Equity"));
    }

    /// Run one frame of the app's hotkey handling over these key events, as the window would deliver
    /// them: the modifier change first, then the key.
    fn press(app: &mut TerminalApp, ctx: &egui::Context, key: Key, modifiers: Modifiers) {
        let input = egui::RawInput {
            events: vec![
                Event::ModifiersChanged(modifiers),
                Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers },
                Event::Key { key, physical_key: Some(key), pressed: false, repeat: false, modifiers },
                Event::ModifiersChanged(Modifiers::NONE),
            ],
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.hotkeys(ui.ctx()));
        output.textures_delta.clear();
    }

    /// The keys, not the method: Alt+Left and Alt+Right reach the app's hotkey handling and step
    /// the focused pane, with the command line focused as it is in use.
    #[test]
    fn alt_left_and_alt_right_step_the_focused_pane() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let pane = app.focus;
        let first = symbol_of(&app, pane).expect("a symbol");
        app.open_security("MSFT");
        app.open_security("NVDA");
        press(&mut app, &ctx, Key::ArrowLeft, Modifiers::ALT);
        assert_eq!(symbol_of(&app, pane).as_deref(), Some("MSFT US Equity"), "status: {}", app.status);
        press(&mut app, &ctx, Key::ArrowLeft, Modifiers::ALT);
        assert_eq!(symbol_of(&app, pane), Some(first));
        press(&mut app, &ctx, Key::ArrowRight, Modifiers::ALT);
        assert_eq!(symbol_of(&app, pane).as_deref(), Some("MSFT US Equity"));
    }

    /// The same with the command line focused, which is where the keyboard is after Enter: the
    /// hotkeys run first in the frame, then the field is drawn, as the window does it.
    #[test]
    fn alt_left_works_while_the_command_line_has_focus() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let pane = app.focus;
        app.open_security("MSFT");
        app.open_security("NVDA");
        let mut text = String::new();
        let id = egui::Id::new("command-line");
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut frame = |app: &mut TerminalApp, events: Vec<Event>, ask_focus: bool| {
            let input = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                app.hotkeys(ui.ctx());
                let field = egui::TextEdit::singleline(&mut text).id(id).show(ui);
                if ask_focus {
                    field.response.request_focus();
                }
            });
            out.textures_delta.clear();
        };
        frame(&mut app, vec![], true);
        frame(&mut app, vec![], false);
        assert_eq!(ctx.memory(|m| m.focused()), Some(id), "the command line has the focus");
        let alt = |pressed| {
            [
                Event::ModifiersChanged(Modifiers::ALT),
                Event::Key {
                    key: Key::ArrowLeft,
                    physical_key: Some(Key::ArrowLeft),
                    pressed,
                    repeat: false,
                    modifiers: Modifiers::ALT,
                },
            ]
        };
        frame(&mut app, alt(true).into(), false);
        frame(&mut app, alt(false).into(), false);
        assert_eq!(symbol_of(&app, pane).as_deref(), Some("MSFT US Equity"), "status: {}", app.status);
    }

    /// Text left in a command line nobody is typing into (a stray letter, a click on a pane) must
    /// not make Tab dead: it still moves between panes, and Escape clears the text.
    #[test]
    fn stray_text_in_an_unfocused_command_line_does_not_stop_tab() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let before = app.focus;
        app.cmd = "AAP".into();
        press(&mut app, &ctx, Key::Tab, Modifiers::NONE);
        assert_ne!(app.focus, before, "Tab still moves between panes");
        assert_eq!(app.cmd, "AAP", "and leaves the text alone");
        press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
        assert_eq!(app.cmd, "", "Escape clears the stray text");
        let here = app.focus;
        press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
        assert_eq!(app.focus, here, "with nothing to clear, Escape changes nothing here");
    }

    /// While the command line is focused, Tab is for its text and does not move the panes.
    #[test]
    fn tab_in_a_focused_command_line_with_text_is_not_a_pane_move() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let id = egui::Id::new("command-line");
        let mut text = String::new();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut frame = |app: &mut TerminalApp, events: Vec<Event>, ask: bool| {
            let input = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                app.hotkeys(ui.ctx());
                let field = egui::TextEdit::singleline(&mut text).id(id).lock_focus(true).show(ui);
                if ask {
                    field.response.request_focus();
                }
            });
            out.textures_delta.clear();
        };
        frame(&mut app, vec![], true);
        frame(&mut app, vec![], false);
        assert_eq!(ctx.memory(|m| m.focused()), Some(id));
        app.cmd = "AAP".into();
        let before = app.focus;
        let tab = |pressed| Event::Key {
            key: Key::Tab,
            physical_key: Some(Key::Tab),
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&mut app, vec![tab(true)], false);
        frame(&mut app, vec![tab(false)], false);
        assert_eq!(app.focus, before, "Tab belongs to the text being typed");
    }

    /// The window as it really is for Tab: egui moves the keyboard into the first widget it finds
    /// (a search box in a pane, before the command line in widget order) every time nothing has
    /// the focus, so the app takes Tab first. Tab keeps moving between panes however it was left.
    #[test]
    fn tab_stays_the_apps_when_egui_would_walk_widgets() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let (mut search, mut line) = (String::new(), String::new());
        let (search_id, line_id) = (egui::Id::new("pane-search"), egui::Id::new("command-line"));
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut frame = |app: &mut TerminalApp, events: Vec<Event>, focus: Option<egui::Id>| {
            let mut raw = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
            eframe::App::raw_input_hook(app, &ctx, &mut raw);
            let mut out = ctx.run_ui(raw, |ui| {
                app.hotkeys(ui.ctx());
                // In widget order: a pane's search box, a button, then the command line.
                let a = egui::TextEdit::singleline(&mut search).id(search_id).show(ui).response;
                let b = ui.button("a button");
                let c = egui::TextEdit::singleline(&mut line).id(line_id).lock_focus(true).show(ui).response;
                match focus {
                    Some(id) if id == search_id => a.request_focus(),
                    Some(id) if id == line_id => c.request_focus(),
                    Some(_) => b.request_focus(),
                    None => {}
                }
            });
            out.textures_delta.clear();
            ctx.memory(|m| m.focused())
        };
        let tab = |shift: bool| {
            let m = if shift { Modifiers::SHIFT } else { Modifiers::NONE };
            [
                Event::Key { key: Key::Tab, physical_key: Some(Key::Tab), pressed: true, repeat: false, modifiers: m },
                Event::Key { key: Key::Tab, physical_key: Some(Key::Tab), pressed: false, repeat: false, modifiers: m },
            ]
        };
        let order = app.dock.panes();
        frame(&mut app, vec![], None);
        frame(&mut app, vec![], None);
        assert_eq!(ctx.memory(|m| m.focused()), None, "nothing has the keyboard");

        // Nothing focused: every Tab moves a pane, and egui never gets to walk into the widgets.
        app.focus = order[0];
        for n in 1..=6 {
            let focused = frame(&mut app, tab(false).into(), None);
            assert_eq!(app.focus, order[n % order.len()], "tab {n}");
            assert_eq!(focused, None, "egui did not take the keyboard into a widget (tab {n})");
        }
        // The other way too.
        let before = app.focus;
        let focused = frame(&mut app, tab(true).into(), None);
        assert_ne!(app.focus, before);
        assert_eq!(focused, None);

        // A widget egui had walked onto that is no text field: Tab gives the keyboard back and moves.
        let button = egui::Id::new("a button");
        frame(&mut app, vec![], Some(button));
        let before = app.focus;
        frame(&mut app, tab(false).into(), None);
        assert_ne!(app.focus, before, "a stray focus on a button does not stop Tab");

        // The command line, empty and focused: Tab moves a pane.
        frame(&mut app, vec![], Some(line_id));
        let before = app.focus;
        frame(&mut app, tab(false).into(), None);
        assert_ne!(app.focus, before);

        // A text field being edited keeps Tab, as in any form, and the panes stay put.
        frame(&mut app, vec![], Some(search_id));
        assert_eq!(ctx.memory(|m| m.focused()), Some(search_id));
        let before = app.focus;
        frame(&mut app, tab(false).into(), None);
        assert_eq!(app.focus, before, "Tab belongs to the field");

        // The command line with text keeps Tab for its dropdown.
        frame(&mut app, vec![], Some(line_id));
        app.cmd = "AAP".into();
        let before = app.focus;
        frame(&mut app, tab(false).into(), None);
        assert_eq!(app.focus, before, "Tab is the line's dropdown");
    }

    /// Tab visits every pane, not only the one showing in each group: the hidden tabs too, group by
    /// group in layout order, each shown as it is reached, round the ends and back with Shift+Tab.
    /// The layout is a user's real one: a chart group of two tabs over a group of five and a single.
    #[test]
    fn tab_visits_every_pane_including_hidden_tabs() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let make = |app: &mut TerminalApp| app.new_pane(PaneKind::Watchlist);
        let ids: Vec<PaneId> = (0..8).map(|_| make(&mut app)).collect();
        let [c1, c2, p1, p2, p3, p4, p5, side] = ids[..] else { panic!("eight panes") };
        use crate::dock::{Dir, Node};
        app.dock = Node::split(
            Dir::Column,
            vec![
                Node::Tabs { panes: vec![c1, c2], active: 0 },
                Node::split(
                    Dir::Row,
                    vec![
                        Node::Tabs { panes: vec![p1, p2, p3, p4, p5], active: 4 },
                        Node::Tabs { panes: vec![side], active: 0 },
                    ],
                ),
            ],
        );
        app.focus = c1;
        let mut visited = vec![app.focus];
        for _ in 0..8 {
            press(&mut app, &ctx, Key::Tab, Modifiers::NONE);
            visited.push(app.focus);
            assert!(app.dock.visible().contains(&app.focus), "the pane it lands on is the one showing");
        }
        assert_eq!(visited, vec![c1, c2, p1, p2, p3, p4, p5, side, c1], "every pane once, then round");
        // And back the other way.
        press(&mut app, &ctx, Key::Tab, Modifiers::SHIFT);
        assert_eq!(app.focus, side);
        press(&mut app, &ctx, Key::Tab, Modifiers::SHIFT);
        assert_eq!(app.focus, p5);
        press(&mut app, &ctx, Key::Tab, Modifiers::SHIFT);
        assert_eq!(app.focus, p4, "a hidden tab, shown on arrival");
        assert!(app.dock.visible().contains(&p4));
    }

    /// Ctrl+PageDown and Ctrl+PageUp go from tab to tab in the focused group, round the ends; a
    /// group of one tab says so.
    #[test]
    fn page_down_and_page_up_move_between_the_tabs_of_a_group() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let first = app.focus;
        press(&mut app, &ctx, Key::PageDown, Modifiers::COMMAND);
        assert_eq!(app.focus, first, "one tab: nowhere to go");
        assert!(app.status.contains("only one tab"), "{}", app.status);
        app.open_security_in_new_tab("MSFT");
        let second = app.focus;
        assert_ne!(second, first);
        assert!(app.dock.find(first) == app.dock.find(second), "the new tab is in the same group");
        press(&mut app, &ctx, Key::PageUp, Modifiers::COMMAND);
        assert_eq!(app.focus, first, "back to the first tab");
        assert_eq!(app.dock.visible().into_iter().filter(|&p| p == first).count(), 1, "and it is the one showing");
        press(&mut app, &ctx, Key::PageDown, Modifiers::COMMAND);
        assert_eq!(app.focus, second);
        press(&mut app, &ctx, Key::PageDown, Modifiers::COMMAND);
        assert_eq!(app.focus, first, "wraps round");
    }

    /// Ctrl+Alt+Arrows go from pane to pane by direction, and say so at an edge.
    #[test]
    fn ctrl_alt_arrows_move_between_panes_by_direction() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let left = app.focus;
        // A dock of our own: the default workspace has more groups than this test is about.
        app.dock = crate::dock::Node::leaf(left);
        let right = app.new_pane(PaneKind::Watchlist);
        app.dock_pane(right, Some(left), crate::dock::Zone::Right);
        let below = app.new_pane(PaneKind::Alerts);
        app.dock_pane(below, Some(right), crate::dock::Zone::Bottom);
        let keys = Modifiers::COMMAND | Modifiers::ALT;
        app.focus = left;
        press(&mut app, &ctx, Key::ArrowRight, keys);
        assert_eq!(app.focus, right);
        press(&mut app, &ctx, Key::ArrowDown, keys);
        assert_eq!(app.focus, below);
        press(&mut app, &ctx, Key::ArrowDown, keys);
        assert_eq!(app.focus, below, "nothing below it");
        assert!(app.status.contains("No pane below"), "{}", app.status);
        press(&mut app, &ctx, Key::ArrowLeft, keys);
        assert_eq!(app.focus, left);
        press(&mut app, &ctx, Key::ArrowLeft, keys);
        assert!(app.status.contains("No pane to the left"), "{}", app.status);
        press(&mut app, &ctx, Key::ArrowUp, keys);
        assert!(app.status.contains("No pane above"), "{}", app.status);
    }

    /// A pane that shows no security has no symbol history, and says so instead of failing.
    #[test]
    fn a_pane_without_a_security_has_no_symbol_history() {
        let mut app = test_app();
        let watch = app.new_pane(PaneKind::Watchlist);
        app.dock_pane(watch, Some(app.focus), crate::dock::Zone::Right);
        assert_eq!(app.focus, watch);
        app.step_symbol(true);
        assert!(app.status.contains("has a symbol history"), "{}", app.status);
    }

    /// Shift+Enter says where the symbol it was typed with opens, and the sources' check of that
    /// symbol keeps the answer with it: a catalog symbol opens at once in a new tab, one the
    /// sources must vouch for first waits with its request and then opens in a tab too. Nothing is
    /// left over for the next command, because nothing is stored besides the symbol's own entry.
    #[test]
    fn shift_enter_carries_through_the_check() {
        let mut app = test_app();
        let old = app.focus;
        let panes = app.panes.len();
        app.run("MSFT", OpenIn::NewTab);
        assert_eq!(app.panes.len(), panes + 1, "a catalog symbol opens beside at once");

        // A symbol the app cannot vouch for waits for the sources, with its request.
        app.focus = old;
        app.run("XXXXX", OpenIn::NewTab);
        assert_eq!(app.panes.len(), panes + 1, "nothing opens before the sources answer");
        let (key, cmd, open_in) = app.pending_nav.take().expect("the symbol is being checked");
        assert_eq!(open_in, OpenIn::NewTab, "the request waits with the symbol");
        app.verified.insert(key.clone());
        app.dispatch(cmd, open_in);
        assert_eq!(app.panes.len(), panes + 2, "now it opens, in a tab");
        assert_eq!(symbol_of(&app, app.focus).as_deref(), Some(key.as_str()));

        // A security picker request can still retarget. A later command carries its own request.
        app.focus = old;
        app.run("NVDA", OpenIn::Retarget(old));
        assert_eq!(app.panes.len(), panes + 2);
        assert_eq!(symbol_of(&app, old).as_deref(), Some("NVDA US Equity"));
        app.run("YYYYY", OpenIn::Match);
        assert_eq!(app.pending_nav.take().map(|(.., open_in)| open_in), Some(OpenIn::Match));

        // A function typed with Shift+Enter opens no tab: only a symbol has somewhere to open.
        app.run("5", OpenIn::NewTab);
        assert_eq!(app.panes.len(), panes + 2);
    }

    #[test]
    fn a_book_pane_asks_again_once_answered() {
        let ago = |ms| Instant::now().checked_sub(Duration::from_millis(ms));
        let pane = |fetched, pending| BookPane { fetched, pending, ..BookPane::new("BTCUSD Curncy", 20, 0.0) };
        assert!(pane(None, false).due());
        assert!(!pane(ago(0), false).due());
        assert!(pane(ago(450), false).due(), "a poll on every 500 ms repaint tick");
        assert!(!pane(ago(450), true).due(), "one request out at a time");
        assert!(pane(ago(11_000), true).due(), "a lost answer doesn't stop the pane");
    }

    /// When a provider can't quote a perp, the watchlist drops its old price instead of showing
    /// it as current. Listed instruments keep theirs, as before.
    #[test]
    fn perps_left_out_of_an_answer_lose_their_old_quote() {
        let q = |s: &str, last: f64| Quote { source: None, symbol: s.into(), last, prev_close: last, ts: 0, spark: vec![], detail: None };
        let mut shown: HashMap<String, Quote> =
            [q("xyz:AAPL", 336.0), q("xyz:GOLD", 3958.0), q("AAPL US Equity", 336.5)]
                .map(|x| (x.symbol.clone(), x))
                .into();
        let asked: Vec<String> = ["xyz:AAPL", "xyz:GOLD", "AAPL US Equity"].map(String::from).to_vec();
        merge_quotes(&mut shown, &asked, vec![q("xyz:GOLD", 3960.0)]);
        assert!(!shown.contains_key("xyz:AAPL"), "the perp the provider didn't quote");
        assert_eq!(shown["xyz:GOLD"].last, 3960.0);
        assert_eq!(shown["AAPL US Equity"].last, 336.5, "a listed instrument keeps its last quote");
        merge_quotes(&mut shown, &["xyz:SP500".into()], vec![]);
        assert!(shown.contains_key("xyz:GOLD"), "a perp nobody asked about this time stays");
    }

    #[test]
    fn pane_settings_round_trip_through_kinds() {
        let d = prefs::PanelDefaults::default();
        for s in [
            crate::layouts::chart_settings("BTCUSD Curncy", &d),
            PaneSettings::Feed {
                filter: Some(crate::layouts::FeedSettings { buys: Some(true), ..Default::default() }),
            },
            PaneSettings::News { symbol: Some("AAPL US Equity".into()) },
            PaneSettings::News { symbol: None },
            PaneSettings::OrderBook { symbol: "ETHUSD Curncy".into(), depth: 50, group: 1.0 },
            PaneSettings::Search("gold".into()),
            PaneSettings::Settings,
            PaneSettings::Wei,
        ] {
            assert_eq!(PaneKind::from_settings(s.clone()).settings(), s);
        }
    }
}
