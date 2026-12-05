//! Quotes pushed as they change. The front advertises where to subscribe (`front_stream`); the
//! quotes service there answers `quote_stream_sub` with what it holds of the listings and then
//! publishes each change, with a heartbeat. What is pushed is laid over the polled quotes and
//! bars, which go on being asked for: a stream that is silent or away costs freshness only.

use super::*;

/// How long one wait for a publication lasts before the reader looks whether it is still wanted.
const WAIT: Duration = Duration::from_millis(500);
/// The service says it is there every second: this long without a word and the link is dead.
const SILENCE: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(2);
/// The most listings the service takes on one connection.
const MAX_REFS: usize = 500;
const HEARTBEAT: &str = "quote.heartbeat";

/// One listing's newest trade and top of book, as the feed handler last had them.
#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    /// The market key.
    pub symbol: String,
    /// Price and venue time (Unix seconds) of the last trade.
    pub last: Option<(f64, i64)>,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    /// Unix seconds: the venue's time of the bid and ask.
    pub quoted: Option<i64>,
    /// Unix seconds: when the newest of it was received.
    pub observed: Option<i64>,
}

/// Ticks as they come. The subscription lasts until the receiver is dropped.
pub type TickFeed = tokio::sync::mpsc::Receiver<Tick>;

impl Tick {
    /// Lay the tick over a polled quote, each part only where it is no older than what is shown.
    /// The previous close and the sparkline stay the poll's. Pushed ticks carry no sizes, so new
    /// prices take the old sizes away.
    pub fn apply(&self, quote: &mut Quote) {
        if let Some((price, ts)) = self.last
            && ts >= quote.ts
        {
            quote.last = price;
            quote.ts = ts;
            quote.source = Some("Rayforce stream".into());
        }
        let detail = quote.detail.get_or_insert_with(Default::default);
        let newer = self.quoted.or(self.observed) >= detail.quoted;
        if newer && (self.bid.is_some() || self.ask.is_some()) {
            (detail.bid, detail.ask) = (self.bid, self.ask);
            (detail.bid_size, detail.ask_size) = (None, None);
            detail.quoted = self.quoted;
        }
        detail.observed = detail.observed.max(self.observed);
    }
}

/// What a subscription asks for, and the market key of each listing.
struct Wanted {
    refs: Vec<ListingRef>,
    keys: HashMap<(String, String), String>,
}

impl History {
    /// Subscribe to the live listings among `keys`. `None` when the front advertises no stream,
    /// cannot be asked, or none of the keys is a live listing of its own.
    pub async fn stream(self: &Arc<Self>, keys: &[String]) -> Option<TickFeed> {
        match self.supports("front_stream").await {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => {
                tracing::debug!("asking the front about its stream: {error:#}");
                return None;
            }
        }
        let served = self.served().await?;
        let mut wanted = Wanted { refs: Vec::new(), keys: HashMap::new() };
        for key in keys.iter().filter(|key| served.live.contains(*key)) {
            let Some(listing) = served.listing(key) else { continue };
            let reference = listing.reference();
            let id = (reference.venue.clone(), reference.symbol.clone());
            if wanted.refs.len() < MAX_REFS && wanted.keys.insert(id, key.clone()).is_none() {
                wanted.refs.push(reference);
            }
        }
        if wanted.refs.is_empty() {
            return None;
        }
        let (tx, rx) = tokio::sync::mpsc::channel(256);
        let (host, port) = (self.host.clone(), self.port);
        // The client is blocking and the subscription long-lived: a thread of its own.
        std::thread::spawn(move || run(&host, port, &wanted, &tx));
        Some(rx)
    }
}

/// Hold the subscription until nobody listens, subscribing again when it is lost.
fn run(host: &str, port: u16, wanted: &Wanted, tx: &tokio::sync::mpsc::Sender<Tick>) {
    while !tx.is_closed() {
        if let Err(error) = session(host, port, wanted, tx) {
            tracing::debug!("Rayforce quote stream: {error:#}");
        }
        let lost = Instant::now();
        while !tx.is_closed() && lost.elapsed() < RETRY {
            std::thread::sleep(WAIT.min(RETRY));
        }
    }
}

/// Where the front says to subscribe.
fn stream_address(host: &str, port: u16) -> anyhow::Result<(String, u16)> {
    let request = Value::List(vec![Value::Sym(Sym::intern("front_stream"))]);
    let reply = answered(connect(host, port)?.send_sync_timeout(&request, TIMEOUT).context("Rayforce stream")?)?;
    let Value::Str(address) = dict_get(&reply, "address")? else {
        anyhow::bail!("the front's stream address is not a string");
    };
    let (host, port) =
        address.rsplit_once(':').with_context(|| format!("the front's stream address {address:?} is not host:port"))?;
    Ok((host.to_string(), port.parse().with_context(|| format!("stream port {port:?}"))?))
}

/// One connection: subscribe, then pass on what is published. `Ok` when nobody listens any more.
fn session(host: &str, port: u16, wanted: &Wanted, tx: &tokio::sync::mpsc::Sender<Tick>) -> anyhow::Result<()> {
    let (host, port) = stream_address(host, port)?;
    let mut conn = connect(&host, port)?;
    let request = Value::List(vec![
        Value::Sym(Sym::intern("quote_stream_sub")),
        Value::List(wanted.refs.iter().map(ListingRef::value).collect()),
    ]);
    // Publications may arrive ahead of the answer; they are newer than it.
    let mut early = Vec::new();
    let held = answered(
        conn.send_sync_timeout_with(&request, TIMEOUT, |message| early.push(message)).context("Rayforce subscribe")?,
    )?;
    let mut ticks = decode_ticks(&held, wanted)?;
    for message in &early {
        ticks.extend(published(message, wanted)?);
    }
    let mut heard = Instant::now();
    loop {
        for tick in ticks.drain(..) {
            if tx.blocking_send(tick).is_err() {
                return Ok(());
            }
        }
        if tx.is_closed() {
            return Ok(());
        }
        if let Some(message) = conn.recv_push(WAIT, TIMEOUT).context("Rayforce publication")? {
            heard = Instant::now();
            ticks = published(&message, wanted)?;
        }
        anyhow::ensure!(heard.elapsed() < SILENCE, "nothing heard for {} s", SILENCE.as_secs());
    }
}

/// The ticks of one publication, `(upd topic seq (quote payload))`; a heartbeat has none.
fn published(message: &Value, wanted: &Wanted) -> anyhow::Result<Vec<Tick>> {
    let Value::List(parts) = message else {
        anyhow::bail!("a publication is a {}, not a call", message.kind());
    };
    let [_, Value::Str(topic), _, payload] = parts.as_slice() else {
        anyhow::bail!("a publication is not (upd topic seq payload)");
    };
    if topic == HEARTBEAT {
        return Ok(Vec::new());
    }
    match payload {
        Value::List(quoted) if quoted.len() == 2 => decode_ticks(&quoted[1], wanted),
        payload => decode_ticks(payload, wanted),
    }
}

/// The rows of a tick table. A row of a listing that was not asked for is an error.
fn decode_ticks(table: &Value, wanted: &Wanted) -> anyhow::Result<Vec<Tick>> {
    let venues = texts(column(table, "venue")?, "venue")?;
    let symbols = texts(column(table, "symbol")?, "symbol")?;
    let rows = venues.len();
    anyhow::ensure!(symbols.len() == rows, "Rayforce ticks: columns differ in length");
    let (last, bid, ask) = (
        optional_floats(table, "last", rows)?,
        optional_floats(table, "bid", rows)?,
        optional_floats(table, "ask", rows)?,
    );
    let (traded, quoted, observed) = (
        optional_seconds(table, "last_ts", rows)?,
        optional_seconds(table, "quote_ts", rows)?,
        optional_seconds(table, "observed", rows)?,
    );
    venues
        .into_iter()
        .zip(symbols)
        .enumerate()
        .map(|(row, id)| {
            let symbol = wanted
                .keys
                .get(&id)
                .with_context(|| format!("Rayforce tick for {}/{}, which was not asked for", id.0, id.1))?
                .clone();
            Ok(Tick {
                symbol,
                last: last[row].zip(traded[row]),
                bid: bid[row],
                ask: ask[row],
                quoted: quoted[row],
                observed: observed[row],
            })
        })
        .collect()
}
