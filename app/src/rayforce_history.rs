//! Chart history over Rayforce IPC.
//!
//! The client is the pure-Rust one from `rayforce-rs-ipc`: a TCP connection and the wire format,
//! with no embedded engine, no C build, and no thread of its own to keep. One fetch is one
//! blocking request on the blocking pool, bounded by [`TIMEOUT`].

use std::time::Duration;

use anyhow::Context as _;
use rayforce_ipc::{Conn, ConnectOptions, Sym, Value, temporal};
use serde::Deserialize;
use tr_core::Bar;

/// How long one history request may take, connect and handshake included.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The RFL function `services/rayforce/history.rfl` installs.
const FUNCTION: &str = "bar_history_v1";

/// The column names a bar page carries, in the order the request's rows are read.
const PRICE_COLUMNS: [&str; 5] = ["open", "high", "low", "close", "volume"];

pub struct History {
    pub key: String,
    port: u16,
    series: String,
}

#[derive(Deserialize)]
struct Config {
    rayforce_history: Option<HistoryConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryConfig {
    port: u16,
    chart_key: String,
    series: String,
}

impl History {
    pub fn configured() -> anyhow::Result<Option<Self>> {
        let path = crate::worker::config_dir().join("terminal.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        let config: Config = toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        let Some(HistoryConfig { port, chart_key: key, series }) = config.rayforce_history else {
            return Ok(None);
        };
        anyhow::ensure!(port != 0, "rayforce_history.port must be nonzero");
        anyhow::ensure!(!key.trim().is_empty(), "rayforce_history.chart_key is empty");
        anyhow::ensure!(!series.trim().is_empty() && !series.contains('\0'), "invalid rayforce_history.series");
        Ok(Some(Self { key, port, series }))
    }

    pub async fn fetch(&self, end: Option<i64>, limit: usize) -> anyhow::Result<Vec<Bar>> {
        let (port, series) = (self.port, self.series.clone());
        // The client is blocking, so it runs on the blocking pool rather than on an async worker.
        tokio::task::spawn_blocking(move || request(port, &series, end, limit))
            .await
            .context("Rayforce history task")?
    }
}

/// One `bar_history_v1` request: build it, connect, send, decode.
///
/// The cutoff is converted first: a timestamp the wire cannot carry is a programming error, and
/// saying so beats dialling a server to find out.
fn request(port: u16, series: &str, end: Option<i64>, limit: usize) -> anyhow::Result<Vec<Bar>> {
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
        Value::Sym(Sym::intern(FUNCTION)),
        Value::List(vec![Value::Sym(Sym::intern("quote")), Value::Sym(Sym::intern(series))]),
        end,
        Value::I64(i64::try_from(limit.clamp(1, 5000)).expect("clamped to 5000")),
    ]);
    let mut conn =
        Conn::connect_with("127.0.0.1", port, &ConnectOptions { timeout: TIMEOUT, ..ConnectOptions::default() })
            .context("Rayforce history connect")?;
    let response = conn.send_sync_timeout(&request, TIMEOUT).context("Rayforce history request")?;
    decode(&response)
}

fn decode(response: &Value) -> anyhow::Result<Vec<Bar>> {
    let page = dict_get(response, "page")?;
    let bars = dict_get(page, "bars")?;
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

/// A key of a Rayforce dictionary: the reply carries `page`, whose `bars` is the table.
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

    /// A page of two bars, as `history.rfl` answers it: a dict with `page`, whose `bars` is a
    /// table of timestamps and prices.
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
            Box::new(Value::Syms(vec![Sym::intern("page"), Sym::intern("cache_hit")])),
            Box::new(Value::List(vec![
                Value::Dict(
                    Box::new(Value::Syms(vec![Sym::intern("bars"), Sym::intern("has_more")])),
                    Box::new(Value::List(vec![bars, Value::Bool(false)])),
                ),
                Value::Bool(false),
            ])),
        )
    }

    /// A server that accepts one connection, checks the handshake, answers one frame with
    /// [`page`], and hands the request back. Returns the port and the request it was sent.
    fn serve_one(port: u16) -> std::thread::JoinHandle<Value> {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind");
        std::thread::spawn(move || {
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
            wire::fill_frame(&mut frame, MsgType::Response, &page()).expect("response");
            stream.write_all(&frame).expect("write response");
            request
        })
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

    /// Start the real engine on the stub in `services/rayforce/history.stub.rfl`, or `None` when
    /// `rayforce` is not installed: a unit test should not fail a build on a missing server.
    fn stub_server(script: &str) -> Option<(Server, u16)> {
        let port = free_port();
        let path = std::env::temp_dir().join(format!("tr-history-stub-{}.rfl", std::process::id()));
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

    /// Against a real engine, running the script the service runs in miniature. The stub checks
    /// the arguments it is handed, so a decoded page proves both ends: the request is the shape
    /// `bar_history_v1` expects, and the reply is what the engine's own serializer writes.
    #[test]
    fn a_real_server_answers_the_format_the_service_defines() {
        const SCRIPT: &str = include_str!("../../services/rayforce/history.stub.rfl");
        let Some((_server, port)) = stub_server(SCRIPT) else {
            eprintln!("skipping the Rayforce integration test: rayforce is not on PATH");
            return;
        };
        let bars = request(port, "coinlake_bfu_btcusdt_1h", None, 500).expect("fetch");
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].ts, 1_789_732_800);
        assert_eq!(
            (bars[0].open, bars[0].high, bars[0].low, bars[0].close, bars[0].volume),
            (83_500.0, 83_700.0, 83_400.0, 83_600.0, 1.5)
        );
        assert_eq!(bars[1].ts, 1_789_732_801);
        assert_eq!(bars[1].close, 83_700.0);
    }

    #[tokio::test]
    async fn a_page_of_bars_is_decoded() {
        let port = free_port();
        let server = serve_one(port);
        let history = History { key: "BTCUSD Curncy".into(), port, series: "coinlake_bfu_btcusdt_1h".into() };
        let bars = history.fetch(None, 500).await.expect("fetch");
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
        assert_eq!(items[0], Value::Sym(Sym::intern("bar_history_v1")));
        assert_eq!(
            items[1],
            Value::List(vec![Value::Sym(Sym::intern("quote")), Value::Sym(Sym::intern("coinlake_bfu_btcusdt_1h"))])
        );
        assert_eq!(items[2], Value::Null);
        assert_eq!(items[3], Value::I64(500));
    }

    #[test]
    fn paging_sends_the_cutoff_as_a_rayforce_timestamp() {
        let port = free_port();
        let server = serve_one(port);
        let bars = request(port, "coinlake_bfu_btcusdt_1h", Some(1_789_732_800), 10).expect("fetch");
        assert_eq!(bars.len(), 2);
        let request = server.join().expect("server");
        let Value::List(items) = request else { panic!("not a list") };
        // 2026-09-18T12:00:00Z is 843048000000000000 nanoseconds after 2000-01-01.
        assert_eq!(items[2], Value::Timestamp(843_048_000_000_000_000));
        assert_eq!(items[3], Value::I64(10));
    }

    #[test]
    fn an_unrepresentable_cutoff_is_refused_before_connecting() {
        let error = request(1, "series", Some(i64::MAX), 10).unwrap_err();
        assert!(error.to_string().contains("outside the Rayforce range"), "{error}");
    }

    #[test]
    fn a_reply_without_a_page_is_reported() {
        let error = decode(&Value::Dict(
            Box::new(Value::Syms(vec![Sym::intern("other")])),
            Box::new(Value::List(vec![Value::Bool(true)])),
        ))
        .unwrap_err();
        assert_eq!(error.to_string(), "missing history page");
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
        let response = Value::Dict(
            Box::new(Value::Syms(vec![Sym::intern("page")])),
            Box::new(Value::List(vec![Value::Dict(
                Box::new(Value::Syms(vec![Sym::intern("bars")])),
                Box::new(Value::List(vec![bars])),
            )])),
        );
        let error = decode(&response).unwrap_err();
        assert_eq!(error.to_string(), "invalid Rayforce bar");
    }
}
