use std::time::Duration;

use anyhow::Context as _;
use rayforce::{Runtime, TcpClient, Value};
use serde::Deserialize;
use tokio::sync::{mpsc, oneshot};
use tr_core::Bar;

const RAY_EPOCH: i64 = 946_684_800;

type Reply = oneshot::Sender<anyhow::Result<Vec<Bar>>>;

pub struct History {
    pub key: String,
    tx: mpsc::Sender<(Option<i64>, usize, Reply)>,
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
        let (tx, mut rx) = mpsc::channel::<(Option<i64>, usize, Reply)>(16);
        std::thread::Builder::new().name("rayforce-history".into()).spawn(move || {
            if let Err(error) = Runtime::scope(move |runtime| {
                runtime.eval("(.ipc.transport 'tcp)")?;
                while let Some((end, limit, reply)) = rx.blocking_recv() {
                    let _ = reply.send(fetch(port, &series, end, limit));
                }
                Ok(())
            }) {
                tracing::error!("Rayforce runtime: {error}");
            }
        })?;
        Ok(Some(Self { key, tx }))
    }

    pub async fn fetch(&self, end: Option<i64>, limit: usize) -> anyhow::Result<Vec<Bar>> {
        let (reply, rx) = oneshot::channel();
        self.tx.try_send((end, limit, reply)).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => anyhow::anyhow!("Rayforce history queue is full"),
            mpsc::error::TrySendError::Closed(_) => anyhow::anyhow!("Rayforce history worker is unavailable"),
        })?;
        rx.await?
    }
}

fn fetch(port: u16, series: &str, end: Option<i64>, limit: usize) -> anyhow::Result<Vec<Bar>> {
    let end = match end {
        Some(ts) => {
            let ns = ts
                .checked_sub(RAY_EPOCH)
                .and_then(|s| s.checked_mul(1_000_000_000))
                .ok_or_else(|| anyhow::anyhow!("chart timestamp is outside the Rayforce range"))?;
            Value::timestamp_nanos(ns)
        }
        None => Value::null(),
    };
    let client = TcpClient::connect("127.0.0.1", port, "", "")?;
    let request = Value::list(&[
        Value::sym("bar_history_v1"),
        Value::list(&[Value::sym("quote"), Value::sym(series)]),
        end,
        Value::i64(limit.clamp(1, 5000) as i64),
    ]);
    let response = client.send_timeout(&request, Duration::from_secs(5))?;
    let page = response.dict_get(&Value::sym("page"))?.context("missing history page")?;
    let table = page.dict_get(&Value::sym("bars"))?.context("missing history bars")?.as_table()?;
    let ts = table.column("ts")?;
    let ts = ts.timestamp_nanos_slice()?;
    let columns = ["open", "high", "low", "close", "volume"]
        .map(|name| table.column(name))
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let columns = columns.iter().map(|column| column.as_slice::<f64>()).collect::<Result<Vec<_>, _>>()?;
    anyhow::ensure!(columns.iter().all(|c| c.len() == ts.len()), "invalid Rayforce bar columns");
    let mut bars = Vec::with_capacity(ts.len());
    for (i, &ns) in ts.iter().enumerate() {
        anyhow::ensure!(ns != i64::MIN && columns.iter().all(|c| c[i].is_finite()), "invalid Rayforce bar");
        bars.push(Bar {
            ts: RAY_EPOCH + ns.div_euclid(1_000_000_000),
            open: columns[0][i],
            high: columns[1][i],
            low: columns[2][i],
            close: columns[3][i],
            volume: columns[4][i],
        });
    }
    bars.sort_unstable_by_key(|bar| bar.ts);
    Ok(bars)
}
