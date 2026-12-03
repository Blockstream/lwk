//! Light-client verification of transactions and blocks.

mod block_signature;
mod tx_inclusion;

pub use block_signature::verify_block_signature;
pub use tx_inclusion::{verify_tx_inclusion, TxInclusionProof};
