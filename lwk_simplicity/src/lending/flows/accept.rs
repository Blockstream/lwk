use lending_contracts::programs::{
    lending::LendingOffer, program::SimplexProgram, script_auth::ScriptAuth,
};
use lwk_wollet::elements::{
    pset::PartiallySignedTransaction, AssetId, OutPoint, Transaction, Txid,
};
use simplex::{
    provider::SimplicityNetwork,
    transaction::{FinalTransaction, PartialInput, PartialOutput, RequiredSignature, UTXO},
};

use super::create_offer::parse_and_verify_lending_offer;
use crate::lending::core::LendingSession;
use crate::lending::error::LendingError;
use crate::lending::verification::{
    check_change_outputs, check_issuance, get_prevout, parse_explicit,
};

impl LendingSession {
    /// Accept a pending borrow offer as a lender.
    ///
    /// # Errors
    /// Returns an error if the wallet has no suitable principal or fee UTXOs, the pending offer
    /// creation transaction cannot be fetched, or the lending transaction construction fails.
    pub fn accept_offer(
        &mut self,
        details: AcceptOfferDetails,
    ) -> Result<AcceptOfferTransaction, LendingError> {
        const FEE_ESTIMATE: u64 = 250;
        const LENDER_NFT_VOUT: usize = 3;
        const COVENANT_VOUT: usize = 5;

        // Fetch the pending offer creation transaction
        let creation_tx = self.get_transaction(&details.pending_offer_creation_txid)?;
        let (factory_auth_tx, factory_tx) = self.extract_auth_and_factory_tx(&creation_tx)?;

        // Reconstruct the LendingOffer from the creation transaction
        let mut offer = parse_and_verify_lending_offer(
            &creation_tx,
            self.protocol_fee_keeper_asset_id,
            self.network,
            &factory_auth_tx,
            &factory_tx,
        )?;

        let offer_params = *offer.get_parameters();

        // Get covenant UTXO
        let covenant_txout = creation_tx
            .output
            .get(COVENANT_VOUT)
            .ok_or_else(|| {
                LendingError::Generic("covenant output not found in creation tx".into())
            })?
            .clone();

        let pending_offer_utxo = UTXO {
            outpoint: OutPoint {
                txid: details.pending_offer_creation_txid,
                vout: COVENANT_VOUT as u32,
            },
            txout: covenant_txout.clone(),
            secrets: None,
        };

        // Get lender NFT UTXO
        let lender_nft_txout = creation_tx
            .output
            .get(LENDER_NFT_VOUT)
            .ok_or_else(|| {
                LendingError::Generic("lender NFT output not found in creation tx".into())
            })?
            .clone();

        let lender_nft_utxo = UTXO {
            outpoint: OutPoint {
                txid: details.pending_offer_creation_txid,
                vout: LENDER_NFT_VOUT as u32,
            },
            txout: lender_nft_txout.clone(),
            secrets: None,
        };

        // Find collateral UTXO via wollet
        let principal_utxo = self.get_utxo(
            offer_params.principal_asset_id,
            offer_params.offer_parameters.principal_amount,
            &[],
        )?;

        // Select a UTXO for a fee
        // TODO: don't select if collateral_asset_id == policy_asset
        let fee_funding_utxo =
            self.get_utxo(self.policy_asset, FEE_ESTIMATE, &[principal_utxo.outpoint])?;

        // Build transaction
        let mut ft = FinalTransaction::new();

        // - Input 0: pending offer covenant program input
        // - Input 1: lender NFT ScriptAuth unlock
        // - Output 0: active offer covenant output (collateral)
        // - Output 1: principal asset auth output
        offer.attach_acceptance(&mut ft, pending_offer_utxo, lender_nft_utxo);

        // Input 2: principal UTXO
        ft.add_input(
            PartialInput::new(principal_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        // Input 3: fee funding UTXO
        ft.add_input(
            PartialInput::new(fee_funding_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        // Output 2: Return lender NFT to lender
        let (user_script, _) = self.get_spk_bk(false)?;
        ft.add_output(PartialOutput::new(
            user_script,
            1,
            offer_params.lender_nft_asset_id,
        ));

        // Optionaly change output for principal_asset_id
        if principal_utxo.amount() > offer_params.offer_parameters.principal_amount {
            let (change_script, change_pk) = self.get_spk_bk(true)?;
            ft.add_output(
                PartialOutput::new(
                    change_script,
                    principal_utxo.amount() - offer_params.offer_parameters.principal_amount,
                    offer_params.principal_asset_id,
                )
                .with_blinding_key(change_pk),
            );
        }

        // Add fee
        let _ = self.add_fee(&mut ft)?;

        let pset = self.blind_and_finalize(&mut ft)?;

        Ok(AcceptOfferTransaction { pset })
    }
}

pub struct AcceptOfferDetails {
    pub pending_offer_creation_txid: Txid,
}

pub struct AcceptOfferTransaction {
    pset: PartiallySignedTransaction,
}

impl AcceptOfferTransaction {
    pub fn inner(&self) -> &PartiallySignedTransaction {
        &self.pset
    }

    pub fn into_inner(self) -> PartiallySignedTransaction {
        self.pset
    }
}

pub(crate) fn parse_and_verify_offer_acceptance(
    acceptance_tx: &Transaction,
    creation_tx: &Transaction,
    protocol_fee_keeper_asset_id: AssetId,
    network: SimplicityNetwork,
    auth_tx: &Transaction,
    factory_tx: &Transaction,
) -> Result<LendingOffer, LendingError> {
    const NFT_AMOUNT: u64 = 1;
    let policy_asset = network.policy_asset();

    let offer = parse_and_verify_lending_offer(
        creation_tx,
        protocol_fee_keeper_asset_id,
        network,
        auth_tx,
        factory_tx,
    )?;

    let params = *offer.get_parameters();
    let collateral_asset = params.collateral_asset_id;
    let collateral_amount = params.offer_parameters.collateral_amount;
    let principal_asset = params.principal_asset_id;
    let principal_amount = params.offer_parameters.principal_amount;
    let lender_nft = params.lender_nft_asset_id;

    let total_debt = params.offer_parameters.get_total_amount_to_repay();
    let active_offer = LendingOffer::new_active(params, total_debt);

    let active_offer_script = active_offer.get_script_pubkey();
    let pending_offer_script = offer.get_script_pubkey();
    let script_auth = ScriptAuth::from_simplex_program(&offer);
    let script_auth_script = script_auth.get_script_pubkey();
    let principal_auth_script = params.get_principal_output_asset_auth().get_script_pubkey();

    (|| -> Result<(), &str> {
        // Inputs
        let Some([ref in0, ref in1]) = acceptance_tx.input.get(..2) else {
            Err("too few inputs")?
        };

        // principal, fee funding
        if acceptance_tx.input.len() > 4 {
            Err("too many inputs")?;
        }

        // Input 0: pending offer covenant
        // The collateral is locked in the pending offer, spending it transitions the
        // offer to active
        check_issuance(in0, None, None)?;
        let prev_out0 = get_prevout(creation_tx, in0.previous_output)?;
        let (in0_asset, in0_value, in0_script) = parse_explicit(prev_out0)?;
        if in0_asset != collateral_asset
            || in0_value != collateral_amount
            || in0_script != pending_offer_script
        {
            Err("pending offer input invalid")?
        }

        // Input 1: lender NFT ScriptAuth
        // Unlocks the lender NFT, authorizing the spend of the pending offer
        check_issuance(in1, None, None)?;
        let prev_out1 = get_prevout(creation_tx, in1.previous_output)?;
        let (in1_asset, in1_value, in1_script) = parse_explicit(prev_out1)?;
        if in1_asset != lender_nft || in1_value != NFT_AMOUNT || in1_script != script_auth_script {
            Err("lender NFT input invalid")?
        }

        // Remaining inputs should not be issuances
        for input in acceptance_tx.input.iter().skip(2) {
            check_issuance(input, None, None)?;
        }

        // Outputs
        let Some([ref out0, ref out1, ref out2]) = acceptance_tx.output.get(..3) else {
            Err("too few outputs")?
        };

        // Principal change, fee, policy asset change
        if acceptance_tx.output.len() > 6 {
            Err("too many outputs")?;
        }

        // Output 0: active offer covenant
        // Same collateral as the pending offer, now locked with the active covenant
        let (out0_asset, out0_value, out0_script) = parse_explicit(out0)?;
        if out0_asset != collateral_asset
            || out0_value != collateral_amount
            || out0_script != active_offer_script
        {
            Err("active covenant output mismatch")?
        }

        // Output 1: principal asset auth
        // Could be claimed by the borrower with NFT
        let (out1_asset, out1_value, out1_script) = parse_explicit(out1)?;
        if out1_asset != principal_asset
            || out1_value != principal_amount
            || out1_script != principal_auth_script
        {
            Err("principal asset auth output mismatch")?
        }

        // Output 2: lender NFT
        // Returned to the lender's wallet, kept to claim the repayment later
        let (out2_asset, out2_value, out2_script) = parse_explicit(out2)?;
        if out2_asset != lender_nft
            || out2_value != NFT_AMOUNT
            || out2_script == active_offer_script
            || out2_script == pending_offer_script
            || out2_script == principal_auth_script
            || out2_script == script_auth_script
            || out2_script.is_op_return()
        {
            Err("lender NFT output invalid")?
        }

        // Change and fee outputs could only hold principal or policy asset and must not
        // replicate any of the protocol outputs.
        check_change_outputs(
            acceptance_tx.output.iter().skip(3),
            &[
                &active_offer_script,
                &pending_offer_script,
                &principal_auth_script,
                &script_auth_script,
            ],
            &[principal_asset, policy_asset],
        )?;

        Ok(())
    })()
    .map_err(|msg| LendingError::InvalidOfferAcceptance(msg.to_string()))?;

    Ok(active_offer)
}
