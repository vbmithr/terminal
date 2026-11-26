//! Chart history over Rayforce IPC, from the front process.
//!
//! The front (`front.rfl` in dm's `ocaml/src/rftp`) is the one address Terminal is configured
//! with: `data.rayforce` in `prefs.toml`. It lists what it serves (`front_listings`) and answers
//! history for a listing (`front_history`). A chart's market key goes to it as it is, and the
//! front resolves the alias to a listing, so Terminal holds no venue, symbol or series: spot and
//! perpetual stay distinct because the front's listings are, not because Terminal tells them
//! apart.
//!
//! The client is the pure-Rust one from `rayforce-rs-ipc`: a TCP connection and the wire format,
//! with no embedded engine, no C build, and no thread of its own to keep. One request is one
//! blocking connection on the blocking pool, bounded by [`TIMEOUT`].

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use rayforce_ipc::{Conn, ConnectOptions, Sym, Value, temporal};
use tr_core::{Bar, Timeframe};

/// How long one request may take, connect and handshake included.
const TIMEOUT: Duration = Duration::from_secs(5);

/// How long the set of served keys is trusted before the front is asked again.
const KEYS_TTL: Duration = Duration::from_secs(60);

/// The most listings one `front_listings` call answers.
const LISTINGS_LIMIT: i64 = 5000;

/// The column names a bar page carries, in the order the request's rows are read.
const PRICE_COLUMNS: [&str; 5] = ["open", "high", "low", "close", "volume"];

/// A listing exactly: the venue (which says the product too) and the venue's own symbol. It is
/// sent to the front as a dict, never as a string the front would have to take apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingRef {
    pub venue: String,
    pub symbol: String,
}

/// What a history request names: a listing exactly, or an alias, the name the front gives a
/// listing for a client whose keys are strings (a chart's market key). The front looks an alias
/// up and never parses it.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Alias(String),
    Listing(ListingRef),
}

impl Target {
    /// The reference as the front takes it: an alias string, or a `{venue symbol}` dict.
    fn value(&self) -> Value {
        match self {
            Target::Alias(alias) => Value::Str(alias.clone()),
            Target::Listing(l) => Value::Dict(
                Box::new(Value::Syms(vec![Sym::intern("venue"), Sym::intern("symbol")])),
                Box::new(Value::List(vec![Value::Sym(Sym::intern(&l.venue)), Value::Sym(Sym::intern(&l.symbol))])),
            ),
        }
    }

    fn label(&self) -> String {
        match self {
            Target::Alias(alias) => alias.clone(),
            Target::Listing(l) => format!("{}/{}", l.venue, l.symbol),
        }
    }
}

/// One row of `front_listings`: a listing, a display id, the alias the front gives it ("" for
/// none), and its first and last bar as Unix seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    /// For display and search only (`BFU/BTCUSDT`): never sent back to the front.
    pub id: String,
    pub venue: String,
    pub symbol: String,
    pub alias: String,
    pub first_bar: Option<i64>,
    pub last_bar: Option<i64>,
}

impl Listing {
    pub fn reference(&self) -> ListingRef {
        ListingRef { venue: self.venue.clone(), symbol: self.symbol.clone() }
    }
}

/// What `front_describe` answers: the service, its functions, and each upstream's state.
#[derive(Debug, Clone, PartialEq)]
pub struct Describe {
    pub service: String,
    pub functions: Vec<String>,
    pub upstreams: Vec<Upstream>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Upstream {
    pub name: String,
    pub address: String,
    pub state: String,
}

pub struct History {
    host: String,
    port: u16,
    /// The market keys (aliases) the front served when last asked, and when.
    keys: Mutex<Option<(Instant, Arc<HashSet<String>>)>>,
}

impl History {
    /// The front named by `data.rayforce` in `prefs.toml`, or none when the preferences name no
    /// front (the built-in providers then serve every chart).
    pub fn configured() -> anyhow::Result<Option<Self>> {
        let path = crate::worker::config_dir().join("prefs.toml");
        match crate::prefs::Prefs::load(&path).data.rayforce {
            Some(address) => Self::at(&address).map(Some),
            None => Ok(None),
        }
    }

    fn at(address: &str) -> anyhow::Result<Self> {
        let (host, port) =
            address.rsplit_once(':').with_context(|| format!("data.rayforce {address:?} is not host:port"))?;
        let port: u16 = port
            .parse()
            .ok()
            .filter(|port| *port != 0)
            .with_context(|| format!("data.rayforce {address:?} has no valid port"))?;
        anyhow::ensure!(!host.trim().is_empty(), "data.rayforce {address:?} has no host");
        Ok(Self { host: host.to_string(), port, keys: Mutex::new(None) })
    }

    /// Whether the front served `key` when last asked: the cached answer, never a request, for
    /// the interface thread to decide with. False until the front has been asked once.
    pub fn knows(&self, key: &str) -> bool {
        self.keys.lock().expect("keys lock").as_ref().is_some_and(|(_, keys)| keys.contains(key))
    }

    /// Whether the front serves `key`, an alias it gives one of its listings (`BTCUSDT BFU Perp`).
    ///
    /// The answer is the front's own list, asked again once a minute. A front that cannot be
    /// asked keeps what it last said: a key it served stays its, and its charts then report the
    /// failure rather than quietly showing another source's bars. A front never reached serves
    /// nothing, so the built-in providers answer until it is.
    pub async fn serves(&self, key: &str) -> bool {
        let cached = self.keys.lock().expect("keys lock").clone();
        if let Some((at, keys)) = &cached {
            if at.elapsed() < KEYS_TTL {
                return keys.contains(key);
            }
        }
        let (host, port) = (self.host.clone(), self.port);
        let asked = tokio::task::spawn_blocking(move || listings(&host, port)).await;
        match asked.map_err(anyhow::Error::from).and_then(|result| result) {
            Ok(keys) => {
                let keys = Arc::new(keys);
                let serves = keys.contains(key);
                *self.keys.lock().expect("keys lock") = Some((Instant::now(), keys));
                serves
            }
            Err(error) => {
                tracing::warn!("Rayforce front {}:{} did not list its listings: {error:#}", self.host, self.port);
                cached.is_some_and(|(_, keys)| keys.contains(key))
            }
        }
    }

    /// A page of bars for a chart's market key, an alias the front knows.
    pub async fn fetch(&self, key: &str, tf: Timeframe, end: Option<i64>, limit: usize) -> anyhow::Result<Vec<Bar>> {
        self.fetch_target(Target::Alias(key.to_string()), tf, end, limit).await
    }

    /// A page of bars for a listing exactly.
    pub async fn fetch_listing(
        &self,
        listing: &ListingRef,
        tf: Timeframe,
        end: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<Vec<Bar>> {
        self.fetch_target(Target::Listing(listing.clone()), tf, end, limit).await
    }

    async fn fetch_target(
        &self,
        target: Target,
        tf: Timeframe,
        end: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<Vec<Bar>> {
        let (host, port) = (self.host.clone(), self.port);
        // The client is blocking, so it runs on the blocking pool rather than on an async worker.
        tokio::task::spawn_blocking(move || request(&host, port, &target, tf, end, limit))
            .await
            .context("Rayforce history task")?
    }
}

impl History {
    /// The front's address, `host:port`.
    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// What the front lists now, with coverage: one row per listing.
    pub async fn listing_rows(&self) -> anyhow::Result<Vec<Listing>> {
        let (host, port) = (self.host.clone(), self.port);
        tokio::task::spawn_blocking(move || listing_rows(&host, port)).await.context("Rayforce listings task")?
    }

    /// What the front says it is, and whether each of its upstreams answers.
    pub async fn describe(&self) -> anyhow::Result<Describe> {
        let (host, port) = (self.host.clone(), self.port);
        tokio::task::spawn_blocking(move || describe(&host, port)).await.context("Rayforce describe task")?
    }
}

/// The resolution argument: a timespan, or the calendar buckets `'week` and `'month`, which the
/// service rolls up from days.
fn resolution(tf: Timeframe) -> Value {
    match tf {
        Timeframe::W1 => quoted("week"),
        Timeframe::MN1 => quoted("month"),
        fixed => Value::Timespan(fixed.seconds() * 1_000_000_000),
    }
}

/// A symbol argument. The server evaluates the request, so a bare symbol would be a name.
fn quoted(name: &str) -> Value {
    Value::List(vec![Value::Sym(Sym::intern("quote")), Value::Sym(Sym::intern(name))])
}

fn connect(host: &str, port: u16) -> anyhow::Result<Conn> {
    Conn::connect_with(host, port, &ConnectOptions { timeout: TIMEOUT, ..ConnectOptions::default() })
        .context("Rayforce connect")
}

/// One `front_history` request: build it, connect, send, decode. `end` is the exclusive upper
/// bound of the window, so paging older history passes the oldest bar already held.
///
/// The cutoff is converted first: a timestamp the wire cannot carry is a programming error, and
/// saying so beats dialling a server to find out.
fn request(
    host: &str,
    port: u16,
    target: &Target,
    tf: Timeframe,
    end: Option<i64>,
    limit: usize,
) -> anyhow::Result<Vec<Bar>> {
    let end = match end {
        Some(ts) => {
            let unix_nanos = ts
                .checked_mul(1_000_000_000)
                .ok_or_else(|| anyhow::anyhow!("chart timestamp is outside the Rayforce range"))?;
            let nanos = temporal::from_unix_nanos(unix_nanos)
                .map_err(|error| anyhow::anyhow!("chart timestamp is outside the Rayforce range: {error}"))?;
            Value::Timestamp(nanos)
        }
        None => Value::Null,
    };
    let request = Value::List(vec![
        Value::Sym(Sym::intern("front_history")),
        target.value(),
        resolution(tf),
        end,
        Value::I64(i64::try_from(limit.clamp(1, 5000)).expect("clamped to 5000")),
    ]);
    let response = connect(host, port)?
        .send_sync_timeout(&request, TIMEOUT)
        .with_context(|| format!("Rayforce history for {}", target.label()))?;
    decode(&response)
}

/// The market keys the front serves: the aliases it gives its listings. (A listing's display id
/// is no key: the front takes a listing as a dict, and an alias as a name it looks up.)
fn listings(host: &str, port: u16) -> anyhow::Result<HashSet<String>> {
    Ok(listing_rows(host, port)?.into_iter().map(|row| row.alias).filter(|alias| !alias.is_empty()).collect())
}

/// `front_listings` for every listing it has.
fn listing_rows(host: &str, port: u16) -> anyhow::Result<Vec<Listing>> {
    let request = Value::List(vec![Value::Sym(Sym::intern("front_listings")), Value::Null, Value::I64(LISTINGS_LIMIT)]);
    let response = connect(host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce listings")?;
    decode_listings(&response)
}

fn decode_listings(table: &Value) -> anyhow::Result<Vec<Listing>> {
    let ids = texts(column(table, "id")?, "id")?;
    let venues = texts(column(table, "venue")?, "venue")?;
    let symbols = texts(column(table, "symbol")?, "symbol")?;
    let aliases = texts(column(table, "alias")?, "alias")?;
    anyhow::ensure!(
        ids.len() == aliases.len() && ids.len() == venues.len() && ids.len() == symbols.len(),
        "Rayforce listings: columns differ in length"
    );
    // Coverage is optional: a front that does not report it still lists.
    let first = optional_seconds(table, "first_bar", ids.len())?;
    let last = optional_seconds(table, "last_bar", ids.len())?;
    Ok(ids
        .into_iter()
        .zip(venues)
        .zip(symbols)
        .zip(aliases)
        .enumerate()
        .map(|(i, (((id, venue), symbol), alias))| Listing {
            id,
            venue,
            symbol,
            alias,
            first_bar: first[i],
            last_bar: last[i],
        })
        .collect())
}

/// `front_describe`.
fn describe(host: &str, port: u16) -> anyhow::Result<Describe> {
    let request = Value::List(vec![Value::Sym(Sym::intern("front_describe"))]);
    let response = connect(host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce describe")?;
    decode_describe(&response)
}

fn decode_describe(response: &Value) -> anyhow::Result<Describe> {
    let service = match dict_get(response, "service")? {
        Value::Str(text) => text.clone(),
        other => anyhow::bail!("Rayforce service is a {}, not a string", other.kind()),
    };
    let functions = texts(dict_get(response, "functions")?, "functions")?;
    let table = dict_get(response, "upstreams")?;
    let names = texts(column(table, "name")?, "name")?;
    let addresses = texts(column(table, "address")?, "address")?;
    let states = texts(column(table, "state")?, "state")?;
    anyhow::ensure!(
        names.len() == addresses.len() && names.len() == states.len(),
        "Rayforce upstreams: columns differ in length"
    );
    let upstreams = names
        .into_iter()
        .zip(addresses)
        .zip(states)
        .map(|((name, address), state)| Upstream { name, address, state })
        .collect();
    Ok(Describe { service, functions, upstreams })
}

/// The cells of a string or symbol vector.
fn texts(value: &Value, what: &str) -> anyhow::Result<Vec<String>> {
    match value {
        Value::Strs(cells) => Ok(cells.clone()),
        Value::Syms(cells) => Ok(cells.iter().map(|sym| sym.name().to_string()).collect()),
        other => anyhow::bail!("Rayforce {what} is a {}, not strings", other.kind()),
    }
}

/// A timestamp column as Unix seconds, a null cell as none; all none when the column is absent.
fn optional_seconds(table: &Value, name: &str, rows: usize) -> anyhow::Result<Vec<Option<i64>>> {
    let Some(value) = table.column(name)? else {
        return Ok(vec![None; rows]);
    };
    let Value::Timestamps(cells) = value else {
        anyhow::bail!("Rayforce {name} column is a {}, not timestamps", value.kind());
    };
    anyhow::ensure!(cells.len() == rows, "Rayforce {name} column differs in length");
    cells
        .iter()
        .map(|&nanos| {
            if nanos == i64::MIN {
                return Ok(None);
            }
            temporal::to_unix_seconds(nanos)
                .map(Some)
                .map_err(|error| anyhow::anyhow!("invalid Rayforce {name}: {error}"))
        })
        .collect()
}

fn decode(response: &Value) -> anyhow::Result<Vec<Bar>> {
    let bars = dict_get(response, "bars")?;
    let ts = timestamps(bars, "ts")?;
    let columns = PRICE_COLUMNS.map(|name| floats(bars, name)).into_iter().collect::<anyhow::Result<Vec<_>>>()?;
    anyhow::ensure!(columns.iter().all(|column| column.len() == ts.len()), "invalid Rayforce bar columns");
    let mut out = Vec::with_capacity(ts.len());
    for (row, &nanos) in ts.iter().enumerate() {
        anyhow::ensure!(
            nanos != i64::MIN && columns.iter().all(|column| column[row].is_finite()),
            "invalid Rayforce bar"
        );
        let ts = temporal::to_unix_seconds(nanos)
            .map_err(|error| anyhow::anyhow!("invalid Rayforce bar timestamp: {error}"))?;
        out.push(Bar {
            ts,
            open: columns[0][row],
            high: columns[1][row],
            low: columns[2][row],
            close: columns[3][row],
            volume: columns[4][row],
        });
    }
    out.sort_unstable_by_key(|bar| bar.ts);
    Ok(out)
}

/// A key of a Rayforce dictionary: the reply carries `bars`, the table.
fn dict_get<'a>(value: &'a Value, key: &str) -> anyhow::Result<&'a Value> {
    let Value::Dict(keys, values) = value else {
        anyhow::bail!("Rayforce history reply is a {}, not a dictionary", value.kind());
    };
    let Value::Syms(names) = keys.as_ref() else {
        anyhow::bail!("Rayforce history reply has {} keys, not a symbol vector", keys.kind());
    };
    let Value::List(items) = values.as_ref() else {
        anyhow::bail!("Rayforce history reply has {} values, not a list", values.kind());
    };
    let index = names
        .iter()
        .position(|name| name.name().as_ref() == key)
        .ok_or_else(|| anyhow::anyhow!("missing history {key}"))?;
    items.get(index).ok_or_else(|| anyhow::anyhow!("missing history {key}"))
}

fn column<'a>(table: &'a Value, name: &str) -> anyhow::Result<&'a Value> {
    table.column(name)?.with_context(|| format!("missing history column {name}"))
}

fn timestamps<'a>(table: &'a Value, name: &str) -> anyhow::Result<&'a [i64]> {
    match column(table, name)? {
        Value::Timestamps(cells) => Ok(cells),
        other => anyhow::bail!("Rayforce {name} column is a {}, not timestamps", other.kind()),
    }
}

fn floats<'a>(table: &'a Value, name: &str) -> anyhow::Result<&'a [f64]> {
    match column(table, name)? {
        Value::F64s(cells) => Ok(cells),
        other => anyhow::bail!("Rayforce {name} column is a {}, not floats", other.kind()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use rayforce_ipc::wire::{self, MsgType};

    use super::*;

    /// A reply of two bars, as `front_history` answers it: a dict whose `bars` is a table of
    /// timestamps and prices.
    fn page() -> Value {
        let bars = Value::table([
            ("ts", Value::Timestamps(vec![843_048_000_500_000_000, 843_048_001_500_000_000])),
            ("open", Value::F64s(vec![83_500.0, 83_600.0])),
            ("high", Value::F64s(vec![83_700.0, 83_800.0])),
            ("low", Value::F64s(vec![83_400.0, 83_500.0])),
            ("close", Value::F64s(vec![83_600.0, 83_700.0])),
            ("volume", Value::F64s(vec![1.5, 2.5])),
        ])
        .expect("bars table");
        Value::Dict(
            Box::new(Value::Syms(vec![Sym::intern("listing"), Sym::intern("bars")])),
            Box::new(Value::List(vec![Value::Str("BFU/BTCUSDT".into()), bars])),
        )
    }

    /// The BFU perpetual of BTCUSDT, as a listing exactly.
    fn btc() -> Target {
        Target::Listing(ListingRef { venue: "BFU".into(), symbol: "BTCUSDT".into() })
    }

    /// A `front_listings` reply: a BFU perpetual with an alias and a spot listing without one.
    fn listing_table() -> Value {
        Value::table([
            ("id", Value::Strs(vec!["BFU/BTCUSDT".into(), "BIN/BTCUSDT".into()])),
            ("venue", Value::Syms(vec![Sym::intern("BFU"), Sym::intern("BIN")])),
            ("symbol", Value::Syms(vec![Sym::intern("BTCUSDT"), Sym::intern("BTCUSDT")])),
            ("alias", Value::Strs(vec!["BTCUSDT BFU Perp".into(), String::new()])),
        ])
        .expect("listings table")
    }

    /// A server that accepts one connection, checks the handshake, answers one frame with
    /// `reply`, and hands the request back. Returns the port it listens on, which the listener
    /// itself picked: a port found free and released first can be taken by another test before
    /// it is bound again.
    fn serve_one(reply: Value) -> (u16, std::thread::JoinHandle<Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut handshake = [0_u8; 2];
            stream.read_exact(&mut handshake).expect("handshake");
            assert_eq!(handshake, [4, 0], "the client announces wire version 4 and no capabilities");
            stream.write_all(&[4, 0]).expect("handshake reply");

            let mut header = [0_u8; wire::HEADER_LEN];
            stream.read_exact(&mut header).expect("header");
            let mut at = 0;
            let header = wire::consume_header(&header, &mut at).expect("header");
            assert_eq!(header.msg_type, MsgType::Sync);
            let mut payload = vec![0_u8; header.payload_len];
            stream.read_exact(&mut payload).expect("payload");
            let mut at = 0;
            let request = wire::consume_payload(&payload, &mut at, &header).expect("request");

            let mut frame = Vec::new();
            wire::fill_frame(&mut frame, MsgType::Response, &reply).expect("response");
            stream.write_all(&frame).expect("write response");
            request
        });
        (port, handle)
    }

    fn free_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    }

    /// A throwaway `rayforce -p <port>` running the stub script, killed when the test ends.
    struct Server {
        child: std::process::Child,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Start the real engine on the stub in `services/rayforce/front.stub.rfl`, or `None` when
    /// `rayforce` is not installed: a unit test should not fail a build on a missing server.
    fn stub_server(script: &str) -> Option<(Server, u16)> {
        let port = free_port();
        let path = std::env::temp_dir().join(format!("tr-front-stub-{}.rfl", std::process::id()));
        std::fs::write(&path, script).expect("write the stub script");
        let child = std::process::Command::new("rayforce")
            .arg("-p")
            .arg(port.to_string())
            .arg(&path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let server = Server { child };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Some((server, port));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    /// Against a real engine, running the stub of the front. The stub checks the arguments it is
    /// handed, so a decoded answer proves both ends: the requests are the shapes the front
    /// expects, and the replies are what the engine's own serializer writes.
    #[test]
    fn a_real_server_answers_the_format_the_service_defines() {
        const SCRIPT: &str = include_str!("../../services/rayforce/front.stub.rfl");
        let Some((_server, port)) = stub_server(SCRIPT) else {
            eprintln!("skipping the Rayforce integration test: rayforce is not on PATH");
            return;
        };
        let keys = listings("127.0.0.1", port).expect("listings");
        assert_eq!(keys, HashSet::from(["BTCUSDT BFU Perp".to_string()]), "a display id is no key");
        let rows = listing_rows("127.0.0.1", port).expect("rows");
        assert_eq!(rows[0].reference(), ListingRef { venue: "BFU".into(), symbol: "BTCUSDT".into() });
        assert_eq!(rows[0].id, "BFU/BTCUSDT");
        let alias = Target::Alias("BTCUSDT BFU Perp".into());
        let by_alias = request("127.0.0.1", port, &alias, Timeframe::H1, None, 500).expect("fetch by alias");
        let by_dict = request("127.0.0.1", port, &btc(), Timeframe::H1, None, 500).expect("fetch by listing");
        assert_eq!(by_alias, by_dict, "the alias and the listing it names answer the same bars");
        let bars = by_dict;
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].ts, 1_789_732_800);
        assert_eq!(
            (bars[0].open, bars[0].high, bars[0].low, bars[0].close, bars[0].volume),
            (83_500.0, 83_700.0, 83_400.0, 83_600.0, 1.5)
        );
        assert_eq!(bars[1].ts, 1_789_732_801);
        assert_eq!(bars[1].close, 83_700.0);
    }

    /// Against a running front holding BFU BTCUSDT, named by `TERMINAL_FRONT_PORT`: it lists the
    /// listing, every timeframe answers ascending bars on its own boundaries, and scrolling back
    /// with the oldest bar held as `end` neither repeats nor skips one. Skipped without the
    /// variable.
    #[test]
    fn a_running_front_answers_every_timeframe() {
        let Some(port) = std::env::var("TERMINAL_FRONT_PORT").ok().and_then(|p| p.parse::<u16>().ok()) else {
            eprintln!("skipping: set TERMINAL_FRONT_PORT to a front holding BFU/BTCUSDT");
            return;
        };
        let rows = listing_rows("127.0.0.1", port).expect("listings");
        assert!(rows.iter().any(|l| l.reference() == ListingRef { venue: "BFU".into(), symbol: "BTCUSDT".into() }));
        for tf in Timeframe::ALL {
            let bars = request("127.0.0.1", port, &btc(), tf, None, 5).unwrap_or_else(|e| panic!("{tf}: {e:#}"));
            assert_eq!(bars.len(), 5, "{tf}");
            assert!(bars.windows(2).all(|w| w[0].ts < w[1].ts), "{tf}: not ascending");
            assert!(bars.iter().all(|b| b.low <= b.open.min(b.close) && b.high >= b.open.max(b.close)), "{tf}");
            if tf.seconds() <= 86_400 {
                assert!(bars.iter().all(|b| b.ts % tf.seconds() == 0), "{tf}: bars off their boundary");
            }
        }
        // A listing the front does not know is refused, never answered with invented bars.
        let nosuch = Target::Listing(ListingRef { venue: "NOSUCH".into(), symbol: "LISTING".into() });
        assert!(request("127.0.0.1", port, &nosuch, Timeframe::H1, None, 5).is_err());
        // A string is never taken apart into a listing: it must be an alias the front knows.
        let slashed = Target::Alias("BFU/BTCUSDT".into());
        assert!(request("127.0.0.1", port, &slashed, Timeframe::H1, None, 5).is_err());
        // Scrollback over hours: contiguous pages, since BTCUSDT trades every hour.
        let newest = request("127.0.0.1", port, &btc(), Timeframe::H1, None, 24).expect("newest");
        let older = request("127.0.0.1", port, &btc(), Timeframe::H1, Some(newest[0].ts), 24).expect("older");
        assert_eq!(older.len(), 24);
        assert_eq!(older[23].ts, newest[0].ts - 3600, "the page before starts where the newest begins");
    }

    #[tokio::test]
    async fn a_page_of_bars_is_decoded() {
        let (port, server) = serve_one(page());
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        let bars = history.fetch("BTCUSDT BFU Perp", Timeframe::H1, None, 500).await.expect("fetch");
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].ts, 1_789_732_800);
        assert_eq!(
            (bars[0].open, bars[0].high, bars[0].low, bars[0].close, bars[0].volume),
            (83_500.0, 83_700.0, 83_400.0, 83_600.0, 1.5)
        );
        assert_eq!(bars[1].ts, 1_789_732_801);
        assert_eq!(bars[1].close, 83_700.0);

        let request = server.join().expect("server");
        let Value::List(items) = request else { panic!("request is a {}", request.kind()) };
        assert_eq!(items[0], Value::Sym(Sym::intern("front_history")));
        assert_eq!(items[1], Value::Str("BTCUSDT BFU Perp".into()), "the chart's own key goes to the front");
        assert_eq!(items[2], Value::Timespan(3_600_000_000_000));
        assert_eq!(items[3], Value::Null);
        assert_eq!(items[4], Value::I64(500));
    }

    /// A listing goes to the front as a dict of two symbols, never as a "VENUE/SYMBOL" string to
    /// take apart; an alias goes as the string it is.
    #[test]
    fn a_listing_is_sent_as_a_dict_and_an_alias_as_a_string() {
        let Value::Dict(keys, values) = btc().value() else { panic!("a listing is a dict") };
        assert_eq!(*keys, Value::Syms(vec![Sym::intern("venue"), Sym::intern("symbol")]));
        assert_eq!(*values, Value::List(vec![Value::Sym(Sym::intern("BFU")), Value::Sym(Sym::intern("BTCUSDT"))]));
        assert_eq!(Target::Alias("BTCUSDT BFU Perp".into()).value(), Value::Str("BTCUSDT BFU Perp".into()));
        let (port, server) = serve_one(page());
        request("127.0.0.1", port, &btc(), Timeframe::H1, None, 5).expect("fetch");
        let Value::List(items) = server.join().expect("server") else { panic!("not a list") };
        assert_eq!(items[1], btc().value());
    }

    #[test]
    fn paging_sends_the_cutoff_as_a_rayforce_timestamp() {
        let (port, server) = serve_one(page());
        let bars = request("127.0.0.1", port, &btc(), Timeframe::D1, Some(1_789_732_800), 10).expect("fetch");
        assert_eq!(bars.len(), 2);
        let request = server.join().expect("server");
        let Value::List(items) = request else { panic!("not a list") };
        assert_eq!(items[1], btc().value());
        assert_eq!(items[2], Value::Timespan(86_400_000_000_000));
        // 2026-09-18T12:00:00Z is 843048000000000000 nanoseconds after 2000-01-01.
        assert_eq!(items[3], Value::Timestamp(843_048_000_000_000_000));
        assert_eq!(items[4], Value::I64(10));
    }

    #[test]
    fn calendar_timeframes_ask_for_buckets_not_widths() {
        assert_eq!(resolution(Timeframe::W1), quoted("week"));
        assert_eq!(resolution(Timeframe::MN1), quoted("month"));
        assert_eq!(resolution(Timeframe::M1), Value::Timespan(60_000_000_000));
    }

    #[test]
    fn an_unrepresentable_cutoff_is_refused_before_connecting() {
        let error = request("127.0.0.1", 1, &btc(), Timeframe::H1, Some(i64::MAX), 10).unwrap_err();
        assert!(error.to_string().contains("outside the Rayforce range"), "{error}");
    }

    #[test]
    fn a_reply_without_bars_is_reported() {
        let error = decode(&Value::Dict(
            Box::new(Value::Syms(vec![Sym::intern("other")])),
            Box::new(Value::List(vec![Value::Bool(true)])),
        ))
        .unwrap_err();
        assert_eq!(error.to_string(), "missing history bars");
    }

    #[test]
    fn a_malformed_bar_is_refused() {
        let bars = Value::table([
            ("ts", Value::Timestamps(vec![843_048_000_500_000_000, i64::MIN])),
            ("open", Value::F64s(vec![1.0, 2.0])),
            ("high", Value::F64s(vec![1.0, 2.0])),
            ("low", Value::F64s(vec![1.0, 2.0])),
            ("close", Value::F64s(vec![1.0, 2.0])),
            ("volume", Value::F64s(vec![1.0, 2.0])),
        ])
        .expect("table");
        let response = Value::Dict(Box::new(Value::Syms(vec![Sym::intern("bars")])), Box::new(Value::List(vec![bars])));
        let error = decode(&response).unwrap_err();
        assert_eq!(error.to_string(), "invalid Rayforce bar");
    }

    #[test]
    fn the_address_is_a_host_and_a_port() {
        let history = History::at("10.0.0.6:5017").expect("address");
        assert_eq!((history.host.as_str(), history.port), ("10.0.0.6", 5017));
        for bad in ["nonsense", "127.0.0.1:0", "127.0.0.1:99999", ":5017", "127.0.0.1:"] {
            assert!(History::at(bad).is_err(), "{bad}");
        }
    }

    /// The front's listings are what a chart is checked against: ids and aliases, none of the
    /// empty aliases, and a key it does not list is not served, from the cache, without asking
    /// again within the minute.
    #[tokio::test]
    async fn the_served_keys_are_the_fronts_listings() {
        let (port, server) = serve_one(listing_table());
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        assert!(history.serves("BTCUSDT BFU Perp").await);
        assert!(!history.serves("BIN/BTCUSDT").await, "a display id is no key: the front takes a dict or an alias");
        assert!(!history.serves("AAPL US Equity").await);
        assert!(!history.serves("").await, "an empty alias is no key");
        // One connection served all four: the listener is gone after the first.
        let request = server.join().expect("server");
        let Value::List(items) = request else { panic!("not a list") };
        assert_eq!(items[0], Value::Sym(Sym::intern("front_listings")));
        assert_eq!(items[1], Value::Null);
        assert_eq!(items[2], Value::I64(5000));
    }

    #[test]
    fn listing_rows_carry_coverage_when_the_front_reports_it() {
        let table = Value::table([
            ("id", Value::Strs(vec!["BFU/BTCUSDT".into(), "BFU/NEWUSDT".into()])),
            ("venue", Value::Syms(vec![Sym::intern("BFU"), Sym::intern("BFU")])),
            ("symbol", Value::Syms(vec![Sym::intern("BTCUSDT"), Sym::intern("NEWUSDT")])),
            ("alias", Value::Strs(vec!["BTCUSDT BFU Perp".into(), String::new()])),
            ("first_bar", Value::Timestamps(vec![0, i64::MIN])),
            ("last_bar", Value::Timestamps(vec![843_048_000_000_000_000, 843_048_060_000_000_000])),
        ])
        .expect("table");
        let rows = decode_listings(&table).expect("rows");
        assert_eq!(
            rows,
            vec![
                Listing {
                    id: "BFU/BTCUSDT".into(),
                    venue: "BFU".into(),
                    symbol: "BTCUSDT".into(),
                    alias: "BTCUSDT BFU Perp".into(),
                    first_bar: Some(946_684_800),
                    last_bar: Some(1_789_732_800),
                },
                Listing {
                    id: "BFU/NEWUSDT".into(),
                    venue: "BFU".into(),
                    symbol: "NEWUSDT".into(),
                    alias: String::new(),
                    first_bar: None,
                    last_bar: Some(1_789_732_860)
                },
            ]
        );
    }

    #[test]
    fn a_front_that_reports_no_coverage_still_lists() {
        let rows = decode_listings(&listing_table()).expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].first_bar, rows[0].last_bar), (None, None));
        assert_eq!(rows[1].alias, "");
    }

    #[test]
    fn a_reply_that_is_not_a_listing_table_is_refused() {
        let no_alias = Value::table([
            ("id", Value::Strs(vec!["BFU/BTCUSDT".into()])),
            ("venue", Value::Syms(vec![Sym::intern("BFU")])),
            ("symbol", Value::Syms(vec![Sym::intern("BTCUSDT")])),
        ])
        .expect("table");
        assert!(decode_listings(&no_alias).is_err(), "the alias column is required");
        assert!(decode_listings(&Value::Null).is_err());
    }

    #[test]
    fn describe_is_decoded() {
        let upstreams = Value::table([
            ("name", Value::Syms(vec![Sym::intern("bars")])),
            ("address", Value::Strs(vec!["127.0.0.1:5016".into()])),
            ("state", Value::Syms(vec![Sym::intern("up")])),
        ])
        .expect("table");
        let response = Value::Dict(
            Box::new(Value::Syms(vec![Sym::intern("service"), Sym::intern("functions"), Sym::intern("upstreams")])),
            Box::new(Value::List(vec![
                Value::Str("front".into()),
                Value::Syms(vec![Sym::intern("front_describe"), Sym::intern("front_listings")]),
                upstreams,
            ])),
        );
        assert_eq!(
            decode_describe(&response).expect("describe"),
            Describe {
                service: "front".into(),
                functions: vec!["front_describe".into(), "front_listings".into()],
                upstreams: vec![Upstream { name: "bars".into(), address: "127.0.0.1:5016".into(), state: "up".into() }],
            }
        );
        assert!(decode_describe(&page()).is_err(), "a history reply is not a describe");
    }

    #[tokio::test]
    async fn a_front_never_reached_serves_nothing() {
        let history = History::at(&format!("127.0.0.1:{}", free_port())).expect("address");
        assert!(!history.serves("BTCUSDT BFU Perp").await);
    }

    /// A front that goes away keeps its served keys, so its charts say it is unreachable instead
    /// of showing another source's bars under the same name.
    #[tokio::test]
    async fn a_front_that_goes_away_keeps_the_keys_it_served() {
        let (port, server) = serve_one(listing_table());
        let history = History::at(&format!("127.0.0.1:{port}")).expect("address");
        assert!(history.serves("BTCUSDT BFU Perp").await);
        server.join().expect("server");
        // Age the cache past its time to live, as a minute without a chart would.
        let mut keys = history.keys.lock().expect("keys lock");
        let (_, served) = keys.clone().expect("keys");
        *keys = Some((Instant::now() - KEYS_TTL - Duration::from_secs(1), served));
        drop(keys);
        assert!(history.serves("BTCUSDT BFU Perp").await, "the stale answer stands when the front is away");
        assert!(!history.serves("AAPL US Equity").await);
    }
}
