use lending_contracts::programs::{
    lending::{LendingOffer, OfferRepaymentPhase},
    program::SimplexProgram,
};
use lwk_wollet::elements::{
    confidential::{AssetBlindingFactor, ValueBlindingFactor},
    pset::PartiallySignedTransaction,
    AssetId, OutPoint, Script, Transaction, TxOutSecrets, Txid,
};
use simplex::{
    provider::SimplicityNetwork,
    transaction::{FinalTransaction, PartialInput, PartialOutput, RequiredSignature, UTXO},
};

use super::repay::parse_and_verify_active_offer;
use crate::lending::core::LendingSession;
use crate::lending::error::LendingError;
use crate::lending::verification::{check_change_outputs, check_issuance, parse_explicit};

impl LendingSession {
    /// Claim funds from the finalized lender vault after the borrower has repaid.
    ///
    /// After a full repayment, the lender vault transitions to a finalized state.
    /// The lender withdraws all funds using their lender NFT as authorization.
    ///
    /// # Errors
    /// Returns an error if the wallet has no suitable lender NFT or fee UTXO, the creation or
    /// repayment transaction cannot be fetched, or the transaction construction fails.
    pub fn lender_final_claim(
        &mut self,
        details: ClaimRepaymentDetails,
    ) -> Result<ClaimRepaymentTransaction, LendingError> {
        const FEE_ESTIMATE: u64 = 250;
        const LENDER_NFT_INPUT_INDEX: u32 = 1;
        const LENDER_NFT_BURN_OUTPUT_INDEX: u32 = 0;
        const LENDER_VAULT_VOUT: u32 = 1;

        // Fetch the repayment and the transaction containing the active covenant it spends.
        let repayment_tx = self.get_transaction(&details.repayment_txid)?;
        let covenant_outpoint = repayment_tx
            .input
            .get(1)
            .ok_or_else(|| LendingError::Generic("repayment tx has no covenant input".into()))?
            .previous_output;
        let covenant_tx = self.get_transaction(&covenant_outpoint.txid)?;
        let acceptance_tx = self.find_acceptance_tx(covenant_outpoint)?;

        // Verify the offer parameters and the repayment transaction input-by-input.
        let creation_txid = acceptance_tx
            .input
            .first()
            .ok_or_else(|| LendingError::Generic("acceptance tx has no inputs".into()))?
            .previous_output
            .txid;
        let creation_tx = self.get_transaction(&creation_txid)?;
        let (factory_auth_tx, factory_tx) = self.extract_auth_and_factory_tx(&creation_tx)?;
        let offer = parse_and_verify_offer_repayment(
            &repayment_tx,
            &covenant_tx,
            covenant_outpoint,
            details.last_debt,
            details.last_debt,
            &acceptance_tx,
            &creation_tx,
            self.protocol_fee_keeper_asset_id,
            self.network,
            &factory_auth_tx,
            &factory_tx,
        )?;
        let offer_params = *offer.get_parameters();

        let finalized_vault = offer_params.get_lender_vault(0);

        let vault_txout = repayment_tx
            .output
            .get(LENDER_VAULT_VOUT as usize)
            .cloned()
            .ok_or_else(|| {
                LendingError::Generic(
                    "finalized lender vault output not found in repayment tx".into(),
                )
            })?;

        let vault_amount = vault_txout
            .value
            .explicit()
            .ok_or(LendingError::Generic("vault amount is not explicit".into()))?;

        let vault_utxo = UTXO {
            outpoint: OutPoint {
                txid: details.repayment_txid,
                vout: LENDER_VAULT_VOUT,
            },
            txout: vault_txout.clone(),
            secrets: Some(TxOutSecrets {
                asset: offer_params.principal_asset_id,
                asset_bf: AssetBlindingFactor::zero(),
                value: vault_amount,
                value_bf: ValueBlindingFactor::zero(),
            }),
        };

        let lender_nft_utxo = self.get_explicit_utxo(offer_params.lender_nft_asset_id, 1, &[])?;

        let fee_funding_utxo =
            self.get_utxo(self.policy_asset, FEE_ESTIMATE, &[lender_nft_utxo.outpoint])?;

        let mut ft = FinalTransaction::new();

        finalized_vault.attach_withdrawing_all(
            &mut ft,
            vault_utxo,
            LENDER_NFT_INPUT_INDEX,
            LENDER_NFT_BURN_OUTPUT_INDEX,
        );

        ft.add_input(
            PartialInput::new(lender_nft_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        ft.add_output(PartialOutput::new(
            Script::new_op_return(b"burn"),
            1,
            offer_params.lender_nft_asset_id,
        ));

        ft.add_input(
            PartialInput::new(fee_funding_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        let (user_script, user_pk) = self.get_spk_bk(false)?;
        ft.add_output(
            PartialOutput::new(user_script, vault_amount, offer_params.principal_asset_id)
                .with_blinding_key(user_pk),
        );

        let _ = self.add_fee(&mut ft)?;

        let pset = self.blind_and_finalize(&mut ft)?;

        Ok(ClaimRepaymentTransaction { pset })
    }
}

pub struct ClaimRepaymentDetails {
    pub repayment_txid: Txid,
    /// Debt before the (full) repayment that finalized the lender vault.
    pub last_debt: u64,
}

pub struct ClaimRepaymentTransaction {
    pset: PartiallySignedTransaction,
}

impl ClaimRepaymentTransaction {
    pub fn inner(&self) -> &PartiallySignedTransaction {
        &self.pset
    }

    pub fn into_inner(self) -> PartiallySignedTransaction {
        self.pset
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_and_verify_offer_repayment(
    repayment_tx: &Transaction,
    covenant_tx: &Transaction,
    covenant_outpoint: OutPoint,
    current_debt: u64,
    amount_to_repay: u64,
    acceptance_tx: &Transaction,
    creation_tx: &Transaction,
    protocol_fee_keeper_asset_id: AssetId,
    network: SimplicityNetwork,
    auth_tx: &Transaction,
    factory_tx: &Transaction,
) -> Result<LendingOffer, LendingError> {
    const NFT_AMOUNT: u64 = 1;

    if amount_to_repay == 0 || amount_to_repay > current_debt {
        return Err(LendingError::InvalidOfferRepayment(format!(
            "amount to repay must be within (0, {current_debt}], got {amount_to_repay}"
        )));
    }

    let state = parse_and_verify_active_offer(
        covenant_tx,
        covenant_outpoint.vout,
        current_debt,
        acceptance_tx,
        creation_tx,
        protocol_fee_keeper_asset_id,
        network,
        auth_tx,
        factory_tx,
    )?;
    let offer = state.offer;
    let params = *offer.get_parameters();

    let policy_asset = network.policy_asset();
    let collateral_asset = params.collateral_asset_id;
    let principal_asset = params.principal_asset_id;
    let borrower_nft = params.borrower_nft_asset_id;

    let offer_parameters = params.offer_parameters;
    let is_full = amount_to_repay == current_debt;
    let debt_after = current_debt - amount_to_repay;
    let phase = offer_parameters.get_repayment_phase(current_debt);

    let (has_lender_vault_input, has_protocol_fee_vault_input, has_protocol_fee_vault_output) =
        match phase {
            OfferRepaymentPhase::NoRepayments => (false, false, true),
            OfferRepaymentPhase::RepayingOfferFee => (true, true, true),
            OfferRepaymentPhase::RepayingPrincipal => (true, false, false),
            OfferRepaymentPhase::Repaid => {
                return Err(LendingError::InvalidOfferRepayment(
                    "offer is already fully repaid".to_string(),
                ));
            }
        };

    // Collateral unlocked by this repayment (partial) or returned in full
    let collateral_amount = offer_parameters.collateral_amount;
    let collateral_after =
        collateral_amount - offer_parameters.get_already_unlocked_collateral(debt_after);

    // Expected output covenants after the repayment.
    let lender_vault = params.get_lender_vault(debt_after);
    let lender_vault_script = lender_vault.get_script_pubkey();
    let lender_vault_amount = lender_vault.get_already_supplied_amount();

    let protocol_fee_vault = params.get_protocol_fee_vault(debt_after);
    let protocol_fee_vault_script = protocol_fee_vault.get_script_pubkey();
    let protocol_fee_vault_amount = protocol_fee_vault.get_already_supplied_amount();
    let continuing_offer_script = LendingOffer::new_active(params, debt_after).get_script_pubkey();
    let covenant_script = offer.get_script_pubkey();

    (|| -> Result<(), &str> {
        // Inputs
        let Some([ref in0, ref in1]) = repayment_tx.input.get(..2) else {
            Err("too few inputs")?
        };

        // Input 0: borrower NFT (burned on a full repayment, returned on a partial one)
        check_issuance(in0, None, None)?;

        // Input 1: active offer covenant
        check_issuance(in1, None, None)?;
        if in1.previous_output != covenant_outpoint {
            Err("active covenant input does not spend the verified covenant")?
        }

        let mut covenant_input_end = 2;

        // Input 2: lender vault (RepayingOfferFee/RepayingPrincipal phases)
        if has_lender_vault_input {
            let in2 = repayment_tx
                .input
                .get(covenant_input_end)
                .ok_or("too few inputs")?;
            check_issuance(in2, None, None)?;
            let expected = OutPoint {
                txid: covenant_outpoint.txid,
                vout: 2,
            };
            if in2.previous_output != expected {
                Err("lender vault input does not spend the verified vault")?
            }
            covenant_input_end += 1;
        }

        // Input 3: protocol fee vault (RepayingOfferFee phase)
        if has_protocol_fee_vault_input {
            let in3 = repayment_tx
                .input
                .get(covenant_input_end)
                .ok_or("too few inputs")?;
            check_issuance(in3, None, None)?;
            let expected = OutPoint {
                txid: covenant_outpoint.txid,
                vout: 3,
            };
            if in3.previous_output != expected {
                Err("protocol fee vault input does not spend the verified vault")?
            }
            covenant_input_end += 1;
        }

        // Remaining inputs fund the principal and the fee
        for input in repayment_tx.input.iter().skip(covenant_input_end) {
            check_issuance(input, None, None)?;
        }

        // Outputs
        // - full:    [nft burn, lender vault, protocol fee vault, collateral, change/fee]
        // - partial: [nft, continuing covenant, lender vault, protocol fee vault, collateral, change/fee]
        // The protocol fee vault output is absent in the RepayingPrincipal phase.
        let forbidden_scripts = [
            &covenant_script,
            &continuing_offer_script,
            &lender_vault_script,
            &protocol_fee_vault_script,
        ];

        match (is_full, has_protocol_fee_vault_output) {
            (true, true) => {
                let Some([ref out0, ref out1, ref out2]) = repayment_tx.output.get(..3) else {
                    Err("too few outputs")?
                };

                // collateral, principal change, fee, policy change
                if repayment_tx.output.len() > 7 {
                    Err("too many outputs")?;
                }

                // Output 0: borrower NFT burn
                let (out0_asset, out0_value, out0_script) = parse_explicit(out0)?;
                if out0_asset != borrower_nft
                    || out0_value != NFT_AMOUNT
                    || !out0_script.is_op_return()
                {
                    Err("borrower NFT burn output invalid")?
                }

                // Output 1: finalized lender vault
                let (out1_asset, out1_value, out1_script) = parse_explicit(out1)?;
                if out1_asset != principal_asset
                    || out1_value != lender_vault_amount
                    || out1_script != lender_vault_script
                {
                    Err("lender vault output mismatch")?
                }

                // Output 2: finalized protocol fee vault
                let (out2_asset, out2_value, out2_script) = parse_explicit(out2)?;
                if out2_asset != principal_asset
                    || out2_value != protocol_fee_vault_amount
                    || out2_script != protocol_fee_vault_script
                {
                    Err("protocol fee vault output mismatch")?
                }

                // collateral, fee, change
                check_change_outputs(
                    repayment_tx.output.iter().skip(3),
                    &forbidden_scripts,
                    &[principal_asset, policy_asset, collateral_asset],
                )?;
            }
            (true, false) => {
                let Some([ref out0, ref out1]) = repayment_tx.output.get(..2) else {
                    Err("too few outputs")?
                };

                // collateral, principal change, fee, policy change
                if repayment_tx.output.len() > 6 {
                    Err("too many outputs")?;
                }

                // Output 0: borrower NFT burn
                let (out0_asset, out0_value, out0_script) = parse_explicit(out0)?;
                if out0_asset != borrower_nft
                    || out0_value != NFT_AMOUNT
                    || !out0_script.is_op_return()
                {
                    Err("borrower NFT burn output invalid")?
                }

                // Output 1: finalized lender vault
                let (out1_asset, out1_value, out1_script) = parse_explicit(out1)?;
                if out1_asset != principal_asset
                    || out1_value != lender_vault_amount
                    || out1_script != lender_vault_script
                {
                    Err("lender vault output mismatch")?
                }

                // collateral, fee, change
                check_change_outputs(
                    repayment_tx.output.iter().skip(2),
                    &forbidden_scripts,
                    &[principal_asset, policy_asset, collateral_asset],
                )?;
            }
            (false, true) => {
                let Some([ref out0, ref out1, ref out2, ref out3]) = repayment_tx.output.get(..4)
                else {
                    Err("too few outputs")?
                };

                // collateral, principal change, fee, policy change
                if repayment_tx.output.len() > 8 {
                    Err("too many outputs")?;
                }

                // Output 0: borrower NFT returned
                let (out0_asset, out0_value, out0_script) = parse_explicit(out0)?;
                if out0_asset != borrower_nft
                    || out0_value != NFT_AMOUNT
                    || out0_script.is_op_return()
                {
                    Err("borrower NFT output invalid")?
                }

                // Output 1: continuing covenant
                let (out1_asset, out1_value, out1_script) = parse_explicit(out1)?;
                if out1_asset != collateral_asset
                    || out1_value != collateral_after
                    || out1_script != continuing_offer_script
                {
                    Err("continuing covenant output mismatch")?
                }

                // Output 2: lender vault
                let (out2_asset, out2_value, out2_script) = parse_explicit(out2)?;
                if out2_asset != principal_asset
                    || out2_value != lender_vault_amount
                    || out2_script != lender_vault_script
                {
                    Err("lender vault output mismatch")?
                }

                // Output 3: protocol fee vault
                let (out3_asset, out3_value, out3_script) = parse_explicit(out3)?;
                if out3_asset != principal_asset
                    || out3_value != protocol_fee_vault_amount
                    || out3_script != protocol_fee_vault_script
                {
                    Err("protocol fee vault output mismatch")?
                }

                // collateral, fee, change
                check_change_outputs(
                    repayment_tx.output.iter().skip(4),
                    &forbidden_scripts,
                    &[principal_asset, policy_asset, collateral_asset],
                )?;
            }
            (false, false) => {
                let Some([ref out0, ref out1, ref out2]) = repayment_tx.output.get(..3) else {
                    Err("too few outputs")?
                };

                // collateral, principal change, fee, policy change
                if repayment_tx.output.len() > 7 {
                    Err("too many outputs")?;
                }

                // Output 0: borrower NFT returned
                let (out0_asset, out0_value, out0_script) = parse_explicit(out0)?;
                if out0_asset != borrower_nft
                    || out0_value != NFT_AMOUNT
                    || out0_script.is_op_return()
                {
                    Err("borrower NFT output invalid")?
                }

                // Output 1: continuing covenant
                let (out1_asset, out1_value, out1_script) = parse_explicit(out1)?;
                if out1_asset != collateral_asset
                    || out1_value != collateral_after
                    || out1_script != continuing_offer_script
                {
                    Err("continuing covenant output mismatch")?
                }

                // Output 2: lender vault
                let (out2_asset, out2_value, out2_script) = parse_explicit(out2)?;
                if out2_asset != principal_asset
                    || out2_value != lender_vault_amount
                    || out2_script != lender_vault_script
                {
                    Err("lender vault output mismatch")?
                }

                // collateral, fee, change
                check_change_outputs(
                    repayment_tx.output.iter().skip(3),
                    &forbidden_scripts,
                    &[principal_asset, policy_asset, collateral_asset],
                )?;
            }
        }

        Ok(())
    })()
    .map_err(|msg| LendingError::InvalidOfferRepayment(msg.to_string()))?;

    Ok(offer)
}
