//! Track the federation params, starting from the switch from pre-dynafed headers.

use elements::dynafed::Params;
use elements::encode::deserialize;
use elements::genesis::{genesis_block, NetworkParams};
use elements::{BlockExtData, BlockHeader, Script};

use crate::network::ElementsParams;
use crate::spv::{verify_block_signature, SpvError};
use crate::Network;

/// Verified federation params, from the dynafed activation onwards.
///
/// **Experimental**: this API might change without notice.
pub struct HeadersVerifier {
    /// Network of the verified chain.
    network: Network,
    /// Signblockscript of the pre-dynafed headers.
    legacy_challenge: Script,
    /// Params and block height from which they start.
    params: Vec<(u32, Params)>,
    /// First height whose params transition isn't verified yet.
    covered_until: u32,
}

impl HeadersVerifier {
    /// Creates a verifier for Liquid, from its hardcoded activation headers.
    pub fn new_liquid() -> Result<Self, SpvError> {
        Self::new_hardcoded(
            Network::Liquid,
            &NetworkParams::liquidv1(),
            include_str!("headers/block_header_1_517_039.hex"),
            include_str!("headers/block_header_1_517_040.hex"),
        )
    }

    /// Creates a verifier for Liquid testnet, from its hardcoded activation headers.
    pub fn new_testnet() -> Result<Self, SpvError> {
        Self::new_hardcoded(
            Network::TestnetLiquid,
            &NetworkParams::liquidtestnet(),
            include_str!("headers/block_header_testnet_431.hex"),
            include_str!("headers/block_header_testnet_432.hex"),
        )
    }

    /// Creates a verifier for a custom network, deriving the first dynafed params from the activation headers.
    pub fn new_custom(
        params: ElementsParams,
        genesis: &BlockHeader,
        last_legacy: &BlockHeader,
        first_dynafed: &BlockHeader,
    ) -> Result<Self, SpvError> {
        Self::new(
            Network::CustomElements(params),
            genesis,
            last_legacy,
            first_dynafed,
        )
    }

    fn new_hardcoded(
        network: Network,
        genesis_params: &NetworkParams,
        last_legacy: &str,
        first_dynafed: &str,
    ) -> Result<Self, SpvError> {
        let header = |hex: &str| -> Result<BlockHeader, SpvError> {
            let bytes = elements::hex::decode_to_vec(hex.trim())
                .map_err(|_| SpvError::InvalidHeaderEncoding)?;
            deserialize(&bytes).map_err(|_| SpvError::InvalidHeaderEncoding)
        };
        let genesis = genesis_block(genesis_params).header;
        Self::new(
            network,
            &genesis,
            &header(last_legacy)?,
            &header(first_dynafed)?,
        )
    }

    fn new(
        network: Network,
        genesis: &BlockHeader,
        last_legacy: &BlockHeader,
        first_dynafed: &BlockHeader,
    ) -> Result<Self, SpvError> {
        if genesis.block_hash() != network.genesis_hash() {
            return Err(SpvError::GenesisMismatch);
        }
        let BlockExtData::Proof { challenge, .. } = &genesis.ext else {
            return Err(SpvError::GenesisMismatch);
        };

        let BlockExtData::Dynafed { current, .. } = &first_dynafed.ext else {
            return Err(SpvError::NotActivationBoundary);
        };
        if last_legacy.is_dynafed() {
            return Err(SpvError::NotActivationBoundary);
        }
        if last_legacy.height.checked_add(1) != Some(first_dynafed.height) {
            return Err(SpvError::NotActivationBoundary);
        }
        if first_dynafed.prev_blockhash != last_legacy.block_hash() {
            return Err(SpvError::UnlinkedHeaders);
        }

        // The first dynafed params wrap the pre-dynafed challenge in P2WSH.
        // https://github.com/ElementsProject/elements/blob/acbf560ac73985ce6517c2b9f77d709ff8f5888e/src/dynafed.cpp#L77-L79
        if !verify_block_signature(first_dynafed, &challenge.to_v0_p2wsh()) {
            return Err(SpvError::InvalidActivationSignature);
        }
        // The first dynafed params are covered until the next epoch, whose transition isn't verified yet.
        let epoch_length = network.dynamic_epoch_length();
        let covered_until = (first_dynafed.height / epoch_length)
            .saturating_add(1)
            .saturating_mul(epoch_length);
        Ok(Self {
            network,
            legacy_challenge: challenge.clone(),
            params: vec![(first_dynafed.height, current.clone())],
            covered_until,
        })
    }

    /// Verifies the transition at the end of the covered epoch from its headers and extends the coverage to the next epoch.
    pub fn advance(&mut self, _headers: &[BlockHeader]) -> Result<(), SpvError> {
        todo!()
    }

    /// Verifies that `header` is signed under the verified params at its height.
    pub fn verify_header(&self, header: &BlockHeader) -> Result<(), SpvError> {
        // The genesis is unsigned.
        if header.height == 0 {
            if header.block_hash() != self.network.genesis_hash() {
                return Err(SpvError::GenesisMismatch);
            }
            return Ok(());
        }
        if header.height >= self.covered_until {
            return Err(SpvError::NotCovered);
        }

        let activation_height = self.params[0].0;
        let legacy_height = header.height < activation_height;
        let signblockscript = match (legacy_height, !header.is_dynafed()) {
            (true, true) => &self.legacy_challenge,
            (false, false) => {
                let index = self
                    .params
                    .partition_point(|(start, _)| *start <= header.height);
                let Some(signblockscript) = self.params[index - 1].1.signblockscript() else {
                    return Err(SpvError::InvalidSignature);
                };
                signblockscript
            }
            _ => return Err(SpvError::UnexpectedFormat),
        };
        if !verify_block_signature(header, signblockscript) {
            return Err(SpvError::InvalidSignature);
        }
        Ok(())
    }
}
