//! STOCK Act congressional trade disclosures, ingested directly from the
//! official sources: the Senate eFD system and the House Clerk's PTR filings.
//!
//! Without the `ingest` feature there is no SQLite and no ingest, and [`db`] is an empty stand-in.

#[cfg(feature = "ingest")]
pub mod db;
#[cfg(not(feature = "ingest"))]
#[path = "db_empty.rs"]
pub mod db;
#[cfg(feature = "ingest")]
pub mod house;
pub mod model;
pub mod performance;
#[cfg(feature = "ingest")]
pub mod refresh;
#[cfg(feature = "ingest")]
pub mod roster;
#[cfg(feature = "ingest")]
pub mod senate;

pub use db::Db;
pub use model::{AmountRange, Chamber, ParsedTrade, Party, Politician, Trade, TxType};
