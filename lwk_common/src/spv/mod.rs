//! Light-client verification of transactions and blocks.

mod block_signature;
mod dynafed;
mod tx_inclusion;

pub use block_signature::verify_block_signature;
pub use dynafed::HeadersVerifier;
pub use tx_inclusion::{verify_tx_inclusion, TxInclusionProof};

/// Error verifying headers.
///
/// **Experimental**: this API might change without notice.
#[derive(thiserror::Error, Debug, PartialEq, Eq)]
pub enum SpvError {
    /// The header bytes can't be decoded.
    #[error("header bytes can't be decoded")]
    InvalidHeaderEncoding,

    /// The genesis header doesn't match the network genesis hash.
    #[error("genesis header doesn't match the network")]
    GenesisMismatch,

    /// The headers aren't a pre-dynafed header followed by a dynafed header.
    #[error("headers aren't the last pre-dynafed and the first dynafed headers")]
    NotActivationBoundary,

    /// The first dynafed header doesn't commit to the last pre-dynafed header.
    #[error("first dynafed header doesn't follow the last pre-dynafed header")]
    UnlinkedHeaders,

    /// The first dynafed header isn't signed under the genesis challenge.
    #[error("first dynafed header isn't signed under the genesis challenge")]
    InvalidActivationSignature,

    /// The header is pre-dynafed at or above the activation height, or dynafed below it.
    #[error("header format doesn't match its height")]
    UnexpectedFormat,

    /// The header isn't signed under the params at its height.
    #[error("header isn't signed under the params at its height")]
    InvalidSignature,

    /// The params at the header height aren't verified yet.
    #[error("params at the header height aren't verified yet")]
    NotCovered,
}
