use lwk_common::{calculate_fee, Network};
use lwk_wollet::{
    bitcoin,
    blocking::EsploraClient,
    elements::{
        pset::{PartiallySignedTransaction, PsetBlindError},
        AssetId, OutPoint, Script, Transaction, Txid,
    },
    ElectrumClient, Wollet, WolletBuilder, WolletDescriptor, EC,
};

use rand::thread_rng;

use simplex::{
    provider::SimplicityNetwork,
    transaction::{FinalTransaction, PartialOutput, UTXO},
};

use crate::lending::network::to_simplicity_network;
use crate::lending::{client::AnyClient, error::LendingError};

pub struct LendingSession {
    pub(crate) network: SimplicityNetwork,
    pub(crate) indexer_url: String,
    pub(crate) wollet: Wollet,
    pub(crate) client: AnyClient,
    pub(crate) fee_rate: f32,

    pub(crate) policy_asset: AssetId,
    pub(crate) protocol_fee_keeper_asset_id: AssetId,
}

impl LendingSession {
    pub fn builder(network: Network, descriptor: WolletDescriptor) -> LendingSessionBuilder {
        LendingSessionBuilder::new(network, descriptor)
    }

    pub fn indexer_url(&self) -> &str {
        &self.indexer_url
    }

    pub fn sync(&mut self) -> Result<(), LendingError> {
        let update = self.client.full_scan(&self.wollet)?;
        if let Some(update) = update {
            self.wollet.apply_update(update)?;
        }
        Ok(())
    }

    pub fn set_fee_rate(&mut self, fee_rate: f32) {
        self.fee_rate = fee_rate;
    }

    /// Finalizes PSET with wollet
    pub fn finalize(
        &self,
        pset: &mut PartiallySignedTransaction,
    ) -> Result<Transaction, LendingError> {
        self.wollet.finalize(pset).map_err(LendingError::Wallet)
    }

    /// Extracts PSET, blind, add details, append required witness for simplicity outputs for given
    /// FinalTransaction
    pub(crate) fn blind_and_finalize(
        &self,
        ft: &mut FinalTransaction,
    ) -> Result<PartiallySignedTransaction, LendingError> {
        let mut rng = thread_rng();

        let (mut pset, inp_txout_sec) = ft.extract_pst();
        pset.blind_last(&mut rng, &EC, &inp_txout_sec)?;

        self.wollet.add_details(&mut pset)?;

        self.finalize_program_inputs(ft, &mut pset)?;

        Ok(pset)
    }

    /// Finalize Simplicity program inputs on the PSET.
    ///
    /// This function is applicable only for simplicity-lending, because it doesn't use any
    /// simplicity programs with signatures.
    fn finalize_program_inputs(
        &self,
        ft: &FinalTransaction,
        pset: &mut PartiallySignedTransaction,
    ) -> Result<(), LendingError> {
        for (index, final_input) in ft.inputs().iter().enumerate() {
            let Some(program_input) = &final_input.program_input else {
                continue;
            };

            let witness_values = program_input.witness.clone();

            let pruned_witness = program_input
                .program
                .finalize(pset, &witness_values, index, &self.network)
                .map_err(|e| LendingError::Generic(format!("program finalization error: {e}")))?;

            pset.inputs_mut()[index].final_script_witness = Some(pruned_witness.into());
        }

        Ok(())
    }

    // TODO: we could add multiple utxo with sum > sats for more flexibility
    /// Return simplex [`UTXO`] with given asset ID and a amount higher than given sats.
    /// Searches for suitable UTXO inside wallet cache.
    ///
    /// # Errors
    ///
    /// Return an error if suitable UTXO not found.
    pub(crate) fn get_utxo(
        &self,
        asset_id: AssetId,
        sats: u64,
        excluded: &[OutPoint],
    ) -> Result<UTXO, LendingError> {
        let utxos = self.wollet.utxos().map_err(LendingError::Wallet)?;
        let utxo = utxos
            .into_iter()
            .filter(|u| {
                u.unblinded.asset == asset_id
                    && u.unblinded.value >= sats
                    && !excluded.contains(&u.outpoint)
            })
            .min_by_key(|u| u.unblinded.value)
            .ok_or(LendingError::Generic(format!(
                "No suitable UTXO found for {asset_id} with amount {sats}"
            )))?;
        let txid = &utxo.outpoint.txid;

        let tx = self
            .wollet
            .transaction(txid)?
            .ok_or(LendingError::Generic(format!(
                "transaction with txid {txid} was not found in wallet"
            )))?;
        let vout = utxo.outpoint.vout;

        let txout = tx
            .tx
            .output
            .get(vout as usize)
            .ok_or(LendingError::Generic(format!(
                "Output for txid {txid} with vout {vout} was not found"
            )))?;

        Ok(UTXO {
            outpoint: utxo.outpoint,
            txout: txout.clone(),
            secrets: Some(utxo.unblinded),
        })
    }

    /// Return simplex [`UTXO`] for an explicit (non-confidential) UTXO with given asset ID and a amount higher than given sats.
    /// Searches for suitable UTXO inside wallet cache and could be used to discover explicit NFTs
    ///
    /// # Errors
    ///
    /// Return an error if suitable UTXO not found.
    pub(crate) fn get_explicit_utxo(
        &self,
        asset_id: AssetId,
        sats: u64,
        excluded: &[OutPoint],
    ) -> Result<UTXO, LendingError> {
        let utxos = self.wollet.explicit_utxos().map_err(LendingError::Wallet)?;
        let utxo = utxos
            .into_iter()
            .filter(|u| {
                u.unblinded.asset == asset_id
                    && u.unblinded.value >= sats
                    && !excluded.contains(&u.outpoint)
            })
            .min_by_key(|u| u.unblinded.value)
            .ok_or(LendingError::Generic(format!(
                "No suitable explicit UTXO found for {asset_id} with amount {sats}"
            )))?;
        Ok(UTXO {
            outpoint: utxo.outpoint,
            txout: utxo.txout.clone(),
            secrets: Some(utxo.unblinded),
        })
    }

    // TODO: should we add more policy_asset inputs here if fee is not fully covered?
    /// Estimate the fee for the given [`FinalTransaction`] and adds fee and change output.
    /// `fee_rate` is fee rate in sats/kvb.
    ///
    /// Returns the computed fee in satoshis, or an error if funds are insufficient.
    pub(crate) fn add_fee(&self, ft: &mut FinalTransaction) -> Result<u64, LendingError> {
        let (mut pset, inp_txout_sec) = ft.extract_pst();
        let mut rng = thread_rng();
        pset.blind_last(&mut rng, &EC, &inp_txout_sec)
            .or_else(|e| match e {
                // We ignoring this error because we can have simplicity-only outputs
                PsetBlindError::AtleastOneOutputBlind => Ok(Default::default()),
                other => Err(other),
            })
            .map_err(lwk_wollet::Error::from)?;
        let tx = pset.extract_tx().map_err(lwk_wollet::Error::from)?;

        let weight = tx.discount_weight();
        let fee = calculate_fee(weight, self.fee_rate);

        let available_delta =
            u64::try_from(ft.calculate_fee_delta(&self.network)).map_err(|_| {
                LendingError::Generic("fee delta is negative, no L-BTC available for fee".into())
            })?;

        if available_delta < fee {
            return Err(LendingError::Generic(format!(
                "insufficient L-BTC for fee: need {fee}, have {available_delta}"
            )));
        }

        let change = available_delta - fee;

        ft.add_output(PartialOutput::new(
            Script::default(),
            fee,
            self.policy_asset,
        ));
        if change != 0 {
            let (change_script, change_pk) = self.get_spk_bk(true)?;

            ft.add_output(
                PartialOutput::new(change_script, change, self.policy_asset)
                    .with_blinding_key(change_pk),
            );
        }

        Ok(fee)
    }

    pub(crate) fn get_spk_bk(
        &self,
        is_change: bool,
    ) -> Result<(Script, bitcoin::PublicKey), LendingError> {
        let addr = if is_change {
            self.wollet.change(None)?
        } else {
            self.wollet.address(None)?
        };
        let script = addr.address().script_pubkey();
        let blinding = addr
            .address()
            .blinding_pubkey
            .ok_or(LendingError::Generic("address has no blinding key".into()))?;
        let pk = bitcoin::PublicKey::from(blinding);
        Ok((script, pk))
    }

    /// Get transaction by the Txid.
    ///
    /// Firstly we trying to extract transaction from Wallet, if that failed we fallback to client.
    pub(crate) fn get_transaction(&self, txid: &Txid) -> Result<Transaction, LendingError> {
        if let Ok(Some(wollet_tx)) = self.wollet.transaction(txid) {
            Ok(wollet_tx.tx)
        } else {
            self.client.get_transaction(*txid).map_err(|e| e.into())
        }
    }

    /// Get Factory auth and factory program from the offer creation transaction
    pub(crate) fn extract_auth_and_factory_tx(
        &self,
        creation_tx: &Transaction,
    ) -> Result<(Transaction, Transaction), LendingError> {
        Ok((
            self.get_transaction(
                &creation_tx
                    .input
                    .first()
                    .ok_or_else(|| LendingError::Generic("tx has no inputs".to_string()))?
                    .previous_output
                    .txid,
            )?,
            self.get_transaction(
                &creation_tx
                    .input
                    .get(1)
                    .ok_or_else(|| LendingError::Generic("tx has no inputs".to_string()))?
                    .previous_output
                    .txid,
            )?,
        ))
    }

    /// Walk back from the active covenant to the offer acceptance transaction.
    pub(crate) fn find_acceptance_tx(
        &self,
        covenant_outpoint: OutPoint,
    ) -> Result<Transaction, LendingError> {
        let mut outpoint = covenant_outpoint;
        loop {
            let tx = self.get_transaction(&outpoint.txid)?;
            match outpoint.vout {
                0 => return Ok(tx),
                1 => {
                    outpoint = tx
                        .input
                        .get(1)
                        .ok_or_else(|| {
                            LendingError::InvalidOfferRepayment(
                                "partial repayment transaction has no covenant input".to_string(),
                            )
                        })?
                        .previous_output;
                }
                vout => {
                    return Err(LendingError::InvalidOfferRepayment(format!(
                        "unexpected active covenant output index {vout}"
                    )));
                }
            }
        }
    }

    pub fn wollet(&self) -> &Wollet {
        &self.wollet
    }
}

/// Builder for creating a [`LendingSession`].
pub struct LendingSessionBuilder {
    network: Network,
    indexer_url: Option<String>,
    descriptor: WolletDescriptor,
    client: Option<AnyClient>,
    fee_rate: f32,
    protocol_fee_keeper_asset_id: Option<AssetId>,
}

impl LendingSessionBuilder {
    /// Create a new [`LendingSessionBuilder`] with required parameters.
    pub fn new(network: Network, descriptor: WolletDescriptor) -> Self {
        Self {
            network,
            descriptor,
            indexer_url: None,
            client: None,
            fee_rate: lwk_common::DEFAULT_FEE_RATE,
            protocol_fee_keeper_asset_id: None,
        }
    }

    pub fn set_indexer_url(mut self, indexer_url: String) -> Self {
        self.indexer_url = Some(indexer_url);
        self
    }

    pub fn set_electrum_client(mut self, client: ElectrumClient) -> Self {
        self.client = Some(AnyClient::Electrum(Box::new(client)));
        self
    }

    pub fn set_esplora_client(mut self, client: EsploraClient) -> Self {
        self.client = Some(AnyClient::Esplora(Box::new(client)));
        self
    }

    pub fn set_fee_rate(mut self, fee_rate: f32) -> Self {
        self.fee_rate = fee_rate;
        self
    }

    pub fn set_protocol_fee_keeper_asset_id(
        mut self,
        protocol_fee_keeper_asset_id: AssetId,
    ) -> Self {
        self.protocol_fee_keeper_asset_id = Some(protocol_fee_keeper_asset_id);
        self
    }

    /// Build the [`LendingSession`].
    pub fn build(self) -> Result<LendingSession, LendingError> {
        let client = self
            .client
            .ok_or_else(|| LendingError::Config("blockchain client is required".into()))?;

        let indexer_url = self
            .indexer_url
            .ok_or_else(|| LendingError::Config("indexer url is required".into()))?;

        let protocol_fee_keeper_asset_id = self.protocol_fee_keeper_asset_id.ok_or_else(|| {
            LendingError::Config("protocol fee keeper asset id is required".into())
        })?;

        let wollet = WolletBuilder::new(self.network, self.descriptor)
            .build()
            .map_err(LendingError::Wallet)?;
        Ok(LendingSession {
            network: to_simplicity_network(self.network),
            wollet,
            indexer_url,
            client,
            fee_rate: self.fee_rate,
            protocol_fee_keeper_asset_id,
            policy_asset: *self.network.policy_asset(),
        })
    }
}
