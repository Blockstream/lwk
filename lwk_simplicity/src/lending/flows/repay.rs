use lending_contracts::programs::{
    lending::{LendingOffer, LendingOfferParameters, OfferRepaymentPhase},
    program::SimplexProgram,
};
use lwk_wollet::elements::{
    pset::PartiallySignedTransaction, AssetId, OutPoint, Transaction, TxOut, Txid,
};
use simplex::{
    provider::SimplicityNetwork,
    transaction::{FinalTransaction, PartialInput, PartialOutput, RequiredSignature, UTXO},
};

use super::accept::parse_and_verify_offer_acceptance;
use crate::lending::core::LendingSession;
use crate::lending::error::LendingError;
use crate::lending::verification::{parse_explicit, verify_active_vault_output};

impl LendingSession {
    /// Fully repay an active loan.
    ///
    /// Spends the active covenant UTXO and the borrower's NFT to finalize the repayment,
    /// returning the collateral to the borrower's wallet.
    ///
    /// # Errors
    /// Returns an error if the wallet has no suitable principal or fee UTXOs, the acceptance or
    /// creation transaction cannot be fetched, or the lending transaction construction fails.
    pub fn fully_repay_loan(
        &mut self,
        details: RepaymentDetails,
    ) -> Result<RepayOfferTransaction, LendingError> {
        const FEE_ESTIMATE: u64 = 250;

        let current_debt = details.current_debt;

        let state = self.reconstruct_repayment_state(details.covenant_txid, current_debt)?;
        let offer_params = state.offer_params;

        let borrower_nft_utxo =
            self.get_explicit_utxo(offer_params.borrower_nft_asset_id, 1, &[])?;

        let principal_utxo = self.get_utxo(
            offer_params.principal_asset_id,
            current_debt,
            &[borrower_nft_utxo.outpoint],
        )?;

        let fee_funding_utxo = self.get_utxo(
            self.policy_asset,
            FEE_ESTIMATE,
            &[borrower_nft_utxo.outpoint, principal_utxo.outpoint],
        )?;

        let mut ft = FinalTransaction::new();

        // Input 0: borrower NFT, burned by the covenant
        ft.add_input(
            PartialInput::new(borrower_nft_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        let mut offer = state.offer;

        // - Input 1: active offer covenant
        // - Output 0: borrower NFT burn
        // - Output 1: lender vault
        // - Output 2: protocol fee vault
        // The lender and protocol fee vaults are attached as additional inputs in the
        // RepayingOfferFee/RepayingPrincipal phases.
        offer.attach_full_repayment(
            &mut ft,
            state.active_covenant_utxo,
            state.lender_vault_utxo,
            state.protocol_fee_vault_utxo,
        );

        // Principal UTXO
        ft.add_input(
            PartialInput::new(principal_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        // Fee funding UTXO
        ft.add_input(
            PartialInput::new(fee_funding_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        // Output: remaining collateral returned to the borrower
        let (user_script, user_pk) = self.get_spk_bk(false)?;
        ft.add_output(
            PartialOutput::new(
                user_script,
                state.collateral_remaining,
                offer_params.collateral_asset_id,
            )
            .with_blinding_key(user_pk),
        );

        // Optional change output for principal_asset_id
        if principal_utxo.amount() > current_debt {
            let (change_script, change_pk) = self.get_spk_bk(true)?;
            ft.add_output(
                PartialOutput::new(
                    change_script,
                    principal_utxo.amount() - current_debt,
                    offer_params.principal_asset_id,
                )
                .with_blinding_key(change_pk),
            );
        }

        // Add fee
        let _ = self.add_fee(&mut ft)?;

        let pset = self.blind_and_finalize(&mut ft)?;

        Ok(RepayOfferTransaction { pset })
    }

    /// Partially repay an active loan.
    ///
    /// Spends the active covenant UTXO together with the borrower's NFT and, depending on the
    /// repayment phase, the existing lender/protocol-fee vaults.
    ///
    /// # Errors
    /// Returns an error if the covenant does not match the reconstructed state or if the wallet
    /// has no suitable NFT/principal/fee UTXOs.
    pub fn partially_repay_loan(
        &mut self,
        details: PartialRepaymentDetails,
    ) -> Result<PartialRepayOfferTransaction, LendingError> {
        const FEE_ESTIMATE: u64 = 250;
        const NFT_AMOUNT: u64 = 1;

        let current_debt = details.current_debt;

        if details.amount_to_repay == 0 || details.amount_to_repay >= current_debt {
            return Err(LendingError::InvalidOfferPartialRepayment(format!(
                "amount to repay must be within (0, {current_debt}), got {}",
                details.amount_to_repay
            )));
        }

        let debt_after = current_debt - details.amount_to_repay;

        let state = self.reconstruct_repayment_state(details.covenant_txid, current_debt)?;
        let offer_params = state.offer_params;

        // Find borrower NFT and principal UTXOs via wollet
        let borrower_nft_utxo =
            self.get_explicit_utxo(offer_params.borrower_nft_asset_id, 1, &[])?;
        let principal_utxo = self.get_utxo(
            offer_params.principal_asset_id,
            details.amount_to_repay,
            &[borrower_nft_utxo.outpoint],
        )?;
        // Select a UTXO for a fee
        let fee_funding_utxo = self.get_utxo(
            self.policy_asset,
            FEE_ESTIMATE,
            &[borrower_nft_utxo.outpoint, principal_utxo.outpoint],
        )?;

        // Collateral to unlock uses the covenant's exact formula
        let collateral_to_unlock = offer_params
            .offer_parameters
            .get_already_unlocked_collateral(debt_after)
            .saturating_sub(
                offer_params
                    .offer_parameters
                    .get_already_unlocked_collateral(current_debt),
            );

        // Build transaction
        let mut ft = FinalTransaction::new();

        // Input 0: borrower NFT
        ft.add_input(
            PartialInput::new(borrower_nft_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        // Output 0: borrower NFT (returned on a partial repayment)
        let (user_script, user_pk) = self.get_spk_bk(false)?;
        ft.add_output(PartialOutput::new(
            user_script.clone(),
            NFT_AMOUNT,
            offer_params.borrower_nft_asset_id,
        ));

        // - Input 1: active offer covenant
        // - Output 1: continuing offer covenant with the reduced debt
        // - Input 2: lender vault (RepayingOfferFee/RepayingPrincipal phases)
        // - Output 2: lender vault
        // - Input 3: protocol fee vault (RepayingOfferFee phase)
        // - Output 3: protocol fee vault
        let mut offer = state.offer;
        offer.attach_partial_repayment(
            &mut ft,
            state.active_covenant_utxo,
            state.lender_vault_utxo,
            state.protocol_fee_vault_utxo,
            details.amount_to_repay,
        );

        // Principal UTXO
        ft.add_input(
            PartialInput::new(principal_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        // Fee funding UTXO
        ft.add_input(
            PartialInput::new(fee_funding_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        // Output: unlocked collateral to the borrower.
        if collateral_to_unlock > 0 {
            ft.add_output(
                PartialOutput::new(
                    user_script,
                    collateral_to_unlock,
                    offer_params.collateral_asset_id,
                )
                .with_blinding_key(user_pk),
            );
        }

        // Optional change output for principal_asset_id
        if principal_utxo.amount() > details.amount_to_repay {
            let (change_script, change_pk) = self.get_spk_bk(true)?;
            ft.add_output(
                PartialOutput::new(
                    change_script,
                    principal_utxo.amount() - details.amount_to_repay,
                    offer_params.principal_asset_id,
                )
                .with_blinding_key(change_pk),
            );
        }

        // Add fee
        let _ = self.add_fee(&mut ft)?;

        let pset = self.blind_and_finalize(&mut ft)?;

        Ok(PartialRepayOfferTransaction { pset })
    }

    /// Reconstruct the active offer state needed to build a repayment, verifying the offer
    /// parameters against the creation transaction and `current_debt` against the on-chain
    /// covenant.
    fn reconstruct_repayment_state(
        &self,
        covenant_txid: Txid,
        current_debt: u64,
    ) -> Result<RepaymentState, LendingError> {
        const PENDING_COVENANT_VOUT: u32 = 5;

        // Fetch the transaction containing the active covenant
        let covenant_tx = self.get_transaction(&covenant_txid)?;

        let (covenant_vout, acceptance_tx) = match covenant_tx.input.first() {
            Some(input) if input.previous_output.vout == PENDING_COVENANT_VOUT => {
                (0, covenant_tx.clone())
            }
            _ => (
                1,
                self.find_acceptance_tx(OutPoint {
                    txid: covenant_txid,
                    vout: 1,
                })?,
            ),
        };

        let creation_txid = acceptance_tx
            .input
            .first()
            .ok_or_else(|| {
                LendingError::InvalidOfferRepayment(
                    "acceptance transaction has no inputs".to_string(),
                )
            })?
            .previous_output
            .txid;
        let creation_tx = self.get_transaction(&creation_txid)?;
        let (factory_auth_tx, factory_tx) = self.extract_auth_and_factory_tx(&creation_tx)?;
        let verified = parse_and_verify_active_offer(
            &covenant_tx,
            covenant_vout,
            current_debt,
            &acceptance_tx,
            &creation_tx,
            self.protocol_fee_keeper_asset_id,
            self.network,
            &factory_auth_tx,
            &factory_tx,
        )?;

        let offer = verified.offer;
        let offer_params = *offer.get_parameters();

        let active_covenant_utxo = UTXO {
            outpoint: OutPoint {
                txid: covenant_txid,
                vout: covenant_vout,
            },
            txout: verified.covenant_txout,
            secrets: None,
        };
        let lender_vault_utxo = verified.lender_vault_txout.map(|txout| UTXO {
            outpoint: OutPoint {
                txid: covenant_txid,
                vout: 2,
            },
            txout,
            secrets: None,
        });
        let protocol_fee_vault_utxo = verified.protocol_fee_vault_txout.map(|txout| UTXO {
            outpoint: OutPoint {
                txid: covenant_txid,
                vout: 3,
            },
            txout,
            secrets: None,
        });

        Ok(RepaymentState {
            offer,
            offer_params,
            active_covenant_utxo,
            lender_vault_utxo,
            protocol_fee_vault_utxo,
            collateral_remaining: verified.collateral_remaining,
        })
    }
}

/// Reconstructed state of an active offer needed to build a repayment transaction.
struct RepaymentState {
    offer: LendingOffer,
    offer_params: LendingOfferParameters,
    active_covenant_utxo: UTXO,
    lender_vault_utxo: Option<UTXO>,
    protocol_fee_vault_utxo: Option<UTXO>,
    collateral_remaining: u64,
}

#[derive(Clone)]
pub struct RepaymentDetails {
    pub covenant_txid: Txid,
    pub current_debt: u64,
}

#[derive(Clone)]
pub struct PartialRepaymentDetails {
    pub covenant_txid: Txid,
    pub current_debt: u64,
    pub amount_to_repay: u64,
}

pub struct RepayOfferTransaction {
    pset: PartiallySignedTransaction,
}

impl RepayOfferTransaction {
    pub fn inner(&self) -> &PartiallySignedTransaction {
        &self.pset
    }

    pub fn into_inner(self) -> PartiallySignedTransaction {
        self.pset
    }
}

pub struct PartialRepayOfferTransaction {
    pset: PartiallySignedTransaction,
}

impl PartialRepayOfferTransaction {
    pub fn inner(&self) -> &PartiallySignedTransaction {
        &self.pset
    }

    pub fn into_inner(self) -> PartiallySignedTransaction {
        self.pset
    }
}

/// Verified active offer reconstructed from its creation transaction.
pub(crate) struct VerifiedActiveOffer {
    pub offer: LendingOffer,
    pub collateral_remaining: u64,
    pub covenant_txout: TxOut,
    pub lender_vault_txout: Option<TxOut>,
    pub protocol_fee_vault_txout: Option<TxOut>,
}

/// Verify the active offer state needed to build a repayment.
#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_and_verify_active_offer(
    covenant_tx: &Transaction,
    covenant_vout: u32,
    current_debt: u64,
    acceptance_tx: &Transaction,
    creation_tx: &Transaction,
    protocol_fee_keeper_asset_id: AssetId,
    network: SimplicityNetwork,
    auth_tx: &Transaction,
    factory_tx: &Transaction,
) -> Result<VerifiedActiveOffer, LendingError> {
    let accepted_offer = parse_and_verify_offer_acceptance(
        acceptance_tx,
        creation_tx,
        protocol_fee_keeper_asset_id,
        network,
        auth_tx,
        factory_tx,
    )?;
    let params = *accepted_offer.get_parameters();

    let total_amount_to_repay = params.offer_parameters.get_total_amount_to_repay();
    if current_debt > total_amount_to_repay {
        return Err(LendingError::InvalidOfferRepayment(format!(
            "current debt {current_debt} exceeds the offer's total amount to repay {total_amount_to_repay}"
        )));
    }

    let offer = LendingOffer::new_active(params, current_debt);
    let phase = params.offer_parameters.get_repayment_phase(current_debt);

    // The covenant is output 0 of the acceptance transaction and output 1 of the
    // last repayment transaction after acceptance
    let expected_covenant_vout = match phase {
        OfferRepaymentPhase::NoRepayments => 0,
        OfferRepaymentPhase::RepayingOfferFee | OfferRepaymentPhase::RepayingPrincipal => 1,
        OfferRepaymentPhase::Repaid => {
            return Err(LendingError::InvalidOfferRepayment(
                "offer is already fully repaid".to_string(),
            ));
        }
    };
    if covenant_vout != expected_covenant_vout {
        return Err(LendingError::InvalidOfferRepayment(format!(
            "active covenant must be output {expected_covenant_vout}, got {covenant_vout}"
        )));
    }

    let covenant_txout = covenant_tx
        .output
        .get(covenant_vout as usize)
        .ok_or_else(|| {
            LendingError::InvalidOfferRepayment(format!(
                "covenant output {covenant_vout} not found in transaction"
            ))
        })?;

    let (asset, collateral_remaining, script) = parse_explicit(covenant_txout)
        .map_err(|msg| LendingError::InvalidOfferRepayment(msg.to_string()))?;

    if script != offer.get_script_pubkey() {
        return Err(LendingError::InvalidOfferRepayment(
            "active covenant script does not match the reconstructed debt".to_string(),
        ));
    }

    let expected_collateral = params.offer_parameters.collateral_amount
        - params
            .offer_parameters
            .get_already_unlocked_collateral(current_debt);
    if asset != params.collateral_asset_id || collateral_remaining != expected_collateral {
        return Err(LendingError::InvalidOfferRepayment(
            "active covenant collateral does not match the reconstructed debt".to_string(),
        ));
    }

    // In the supply phases the current vaults are output 2/3 of the same transaction that holds
    // the covenant
    let (lender_vault_txout, protocol_fee_vault_txout) = match phase {
        OfferRepaymentPhase::NoRepayments => (None, None),
        OfferRepaymentPhase::RepayingOfferFee | OfferRepaymentPhase::RepayingPrincipal => {
            let lender_vault_txout =
                verify_active_vault_output(covenant_tx, 2, &params.get_lender_vault(current_debt))?;

            let protocol_fee_vault_txout = if phase == OfferRepaymentPhase::RepayingOfferFee {
                Some(verify_active_vault_output(
                    covenant_tx,
                    3,
                    &params.get_protocol_fee_vault(current_debt),
                )?)
            } else {
                None
            };

            (Some(lender_vault_txout), protocol_fee_vault_txout)
        }
        OfferRepaymentPhase::Repaid => unreachable!("handled above"),
    };

    Ok(VerifiedActiveOffer {
        offer,
        collateral_remaining,
        covenant_txout: covenant_txout.clone(),
        lender_vault_txout,
        protocol_fee_vault_txout,
    })
}
