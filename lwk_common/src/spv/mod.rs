//! Light-client verification of transactions and blocks.

mod tx_inclusion;

pub use tx_inclusion::{verify_tx_inclusion, TxInclusionProof};
