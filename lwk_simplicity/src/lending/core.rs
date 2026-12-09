use lwk_common::{calculate_fee, Network};
use lwk_wollet::{
    bitcoin,
    blocking::EsploraClient,
    elements::{
        confidential::{AssetBlindingFactor, ValueBlindingFactor},
        pset::{PartiallySignedTransaction, PsetBlindError},
        Address, AssetId, OutPoint, Script, Transaction, TxOutSecrets, Txid,
    },
    ElectrumClient, Wollet, WolletBuilder, WolletDescriptor, EC,
};

use rand::thread_rng;

use simplex::transaction::{
    partial_input::IssuanceInput, FinalTransaction, PartialInput, PartialOutput, RequiredSignature,
    UTXO,
};

use lending_contracts::programs::{
    asset_auth::{AssetAuth, AssetAuthParameters, AssetAuthWitnessParams},
    issuance_factory::{IssuanceFactory, IssuanceFactoryParameters},
    lending::{LendingOfferParameters, OfferParameters},
};
use lending_contracts::programs::{lending::LendingOffer, program::SimplexProgram};
use lending_contracts::utils::get_random_seed;

use crate::lending::network::to_simplicity_network;
use crate::lending::{client::AnyClient, indexer::response::FactoryDetailsResponse};
use crate::lending::{
    error::LendingError,
    verification::{
        parse_and_verify_active_offer, parse_and_verify_issuance_factory,
        parse_and_verify_lending_offer, parse_and_verify_offer_acceptance,
        parse_and_verify_offer_repayment, verify_issuance_factory_utxos,
    },
};

/// Reconstructed state of an active offer needed to build a repayment transaction.
struct RepaymentState {
    offer: LendingOffer,
    offer_params: LendingOfferParameters,
    active_covenant_utxo: UTXO,
    lender_vault_utxo: Option<UTXO>,
    protocol_fee_vault_utxo: Option<UTXO>,
    collateral_remaining: u64,
}

pub struct LendingSession {
    network: Network,
    indexer_url: String,
    wollet: Wollet,
    client: AnyClient,
    fee_rate: f32,

    protocol_fee_keeper_asset_id: AssetId,
}

impl LendingSession {
    pub fn builder(network: Network, descriptor: WolletDescriptor) -> LendingSessionBuilder {
        LendingSessionBuilder::new(network, descriptor)
    }

    pub fn network(&self) -> Network {
        self.network
    }

    pub fn indexer_url(&self) -> &str {
        &self.indexer_url
    }

    /// One-time action from every user to prepare for creating an offer.
    pub fn borrower_prepare(
        &self,
        _params: BorrowerAccountParams,
    ) -> Result<BorrowerAccountCreationResult, LendingError> {
        const ISSUANCE_AMOUNT: u64 = 2;
        const FACTORY_AUTH_AMOUNT: u64 = 1;
        const ISSUANCE_FACTORY_AMOUNT: u64 = 1;
        const FEE_ESTIMATE: u64 = 250;

        let policy_asset = *self.network.policy_asset();

        let funding_utxo = self.get_utxo(policy_asset, FEE_ESTIMATE, &[])?;

        let parameters = IssuanceFactoryParameters {
            issuing_utxos_count: 2,
            reissuance_flags: 0,
            network: to_simplicity_network(self.network),
        };
        let issuance_factory = IssuanceFactory::new(parameters);

        let mut ft = FinalTransaction::new();
        let entropy = get_random_seed();

        let issuance_details = ft.add_issuance_input(
            PartialInput::new(funding_utxo.clone()),
            IssuanceInput::new_issuance(ISSUANCE_AMOUNT, 0, entropy),
            RequiredSignature::NativeEcdsa,
        );

        let (user_script, _) = self.get_spk_bk(false)?;
        ft.add_output(PartialOutput::new(
            user_script,
            FACTORY_AUTH_AMOUNT,
            issuance_details.asset_id,
        ));

        issuance_factory.attach_creation(
            &mut ft,
            issuance_details.asset_id,
            ISSUANCE_FACTORY_AMOUNT,
        );

        let _ = self.add_fee(&mut ft)?;

        let pset = self.blind_and_finalize(&mut ft)?;

        let factory_address = lwk_wollet::elements::Address::from_script(
            &issuance_factory.get_script_pubkey(),
            None,
            self.network.address_params(),
        )
        .ok_or_else(|| LendingError::Generic("invalid factory script_pubkey".into()))?;

        Ok(BorrowerAccountCreationResult {
            pset,
            factory_address,
            issued_asset_id: issuance_details.asset_id,
        })
    }

    // TODO: we shouldn't have so many network calls in this function
    /// Create a borrow offer
    ///
    /// # Errors
    /// Returns an error if the wallet has no suitable UTXOs or the lending transaction construction
    /// fails.
    pub fn borrower_create_offer(
        &mut self,
        details: OfferDetails,
        factory: FactoryDetails,
    ) -> Result<CreateBorrowTransaction, LendingError> {
        const NFT_AMOUNT: u64 = 1;
        const FEE_ESTIMATE: u64 = 250;

        let policy_asset = *self.network.policy_asset();

        let issuance_factory_params = IssuanceFactoryParameters {
            issuing_utxos_count: 2,
            reissuance_flags: 0,
            network: to_simplicity_network(self.network),
        };

        let factory_creation_tx = self.get_transaction(&factory.created_at_txid)?;
        let verified_factory =
            parse_and_verify_issuance_factory(&factory_creation_tx, issuance_factory_params)?;
        if verified_factory.factory_asset_id != factory.factory_asset_id {
            return Err(LendingError::InvalidIssuanceFactory(
                "factory asset does not match the creation transaction".into(),
            ));
        }

        let factory_asset_id = verified_factory.factory_asset_id;
        let issuance_factory = verified_factory.factory;

        // Fetch the transactions containing the current factory UTXOs.
        let prepare_tx = self.get_transaction(&factory.auth_utxo.txid)?;
        let program_tx = self.get_transaction(&factory.program_utxo.txid)?;

        let auth_txout = prepare_tx
            .output
            .get(factory.auth_utxo.vout as usize)
            .ok_or_else(|| LendingError::Generic("auth vout out of bounds".into()))?
            .clone();

        let auth_script = auth_txout.script_pubkey.clone();
        let program_txout = program_tx
            .output
            .get(factory.program_utxo.vout as usize)
            .ok_or_else(|| LendingError::Generic("program vout out of bounds".into()))?
            .clone();

        let auth_is_wallet_utxo = self.wollet.explicit_utxos()?.into_iter().any(|utxo| {
            utxo.outpoint == factory.auth_utxo
                && utxo.unblinded.asset == factory_asset_id
                && utxo.unblinded.value == NFT_AMOUNT
        });
        if !auth_is_wallet_utxo {
            return Err(LendingError::InvalidIssuanceFactory(
                "factory auth UTXO is not an unspent wallet UTXO".into(),
            ));
        }

        verify_issuance_factory_utxos(
            &issuance_factory,
            factory_asset_id,
            &auth_txout,
            &program_txout,
        )?;

        let collateral_utxo =
            self.get_utxo(details.collateral_asset_id, details.collateral_amount, &[])?;

        let fee_funding_utxo =
            self.get_utxo(policy_asset, FEE_ESTIMATE, &[collateral_utxo.outpoint])?;

        // Use shared entropy for both NFTs
        let nfts_entropy = get_random_seed();

        // Build the transaction
        let mut ft = FinalTransaction::new();

        // Input 0: auth UTXO
        ft.add_input(
            PartialInput::new(UTXO {
                outpoint: factory.auth_utxo,
                txout: auth_txout.clone(),
                secrets: None,
            }),
            RequiredSignature::NativeEcdsa,
        );

        // Output 0: auth UTXO
        ft.add_output(PartialOutput::new(
            auth_script,
            NFT_AMOUNT,
            factory_asset_id,
        ));

        // - Input 1: program UTXO with borrower NFT issuance
        // - Output 1: program UTXO
        let program_issuance = IssuanceInput::new_issuance(NFT_AMOUNT, 0, nfts_entropy);
        let borrower_nft_details = issuance_factory.attach_assets_issuance(
            &mut ft,
            UTXO {
                outpoint: factory.program_utxo,
                txout: program_txout.clone(),
                secrets: None,
            },
            program_issuance,
        );

        // Output 2: borrower NFT to user (from the factory issuance)
        let (user_script, _) = self.get_spk_bk(false)?;
        ft.add_output(PartialOutput::new(
            user_script,
            NFT_AMOUNT,
            borrower_nft_details.asset_id,
        ));

        // Input 2: collateral UTXO with lender NFT issuance
        let lender_nft_issuance = IssuanceInput::new_issuance(NFT_AMOUNT, 0, nfts_entropy);
        let lender_nft_details = ft.add_issuance_input(
            PartialInput::new(collateral_utxo.clone()),
            lender_nft_issuance,
            RequiredSignature::NativeEcdsa,
        );

        // Input 3: fee funding UTXO
        ft.add_input(
            PartialInput::new(fee_funding_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        // Build the LendingOffer
        let lending_offer_params = LendingOfferParameters {
            collateral_asset_id: details.collateral_asset_id,
            principal_asset_id: details.principal_asset_id,
            borrower_nft_asset_id: borrower_nft_details.asset_id,
            lender_nft_asset_id: lender_nft_details.asset_id,
            protocol_fee_keeper_asset_id: self.protocol_fee_keeper_asset_id,
            offer_parameters: OfferParameters {
                collateral_amount: details.collateral_amount,
                principal_amount: details.principal_amount,
                loan_expiration_time: details.loan_expiration_time,
                principal_interest_rate: details.principal_interest_rate,
            },
            network: to_simplicity_network(self.network),
        };
        let lending_offer = LendingOffer::new_pending(lending_offer_params);

        // - Output 3: lender NFT with ScriptAuth
        // - Output 4: OP_RETURN metadata
        // - Output 5: lending covenant collateral
        lending_offer.attach_creation(&mut ft);

        // Add collateral change output
        if collateral_utxo.amount() > details.collateral_amount {
            let (change_script, change_pk) = self.get_spk_bk(true)?;
            ft.add_output(
                PartialOutput::new(
                    change_script,
                    collateral_utxo.amount() - details.collateral_amount,
                    details.collateral_asset_id,
                )
                .with_blinding_key(change_pk),
            );
        }

        // Add fee
        let _ = self.add_fee(&mut ft)?;

        let pset = self.blind_and_finalize(&mut ft)?;

        Ok(CreateBorrowTransaction { pset })
    }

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

        let policy_asset = *self.network.policy_asset();

        let current_debt = details.current_debt;

        let state =
            self.reconstruct_repayment_state(details.active_covenant_outpoint, current_debt)?;
        let offer_params = state.offer_params;

        let borrower_nft_utxo =
            self.get_explicit_utxo(offer_params.borrower_nft_asset_id, 1, &[])?;

        let principal_utxo = self.get_utxo(
            offer_params.principal_asset_id,
            current_debt,
            &[borrower_nft_utxo.outpoint],
        )?;

        let fee_funding_utxo = self.get_utxo(
            policy_asset,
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

        let policy_asset = *self.network.policy_asset();

        let current_debt = details.current_debt;

        if details.amount_to_repay == 0 || details.amount_to_repay >= current_debt {
            return Err(LendingError::InvalidOfferPartialRepayment(format!(
                "amount to repay must be within (0, {current_debt}), got {}",
                details.amount_to_repay
            )));
        }

        let debt_after = current_debt - details.amount_to_repay;

        let state =
            self.reconstruct_repayment_state(details.active_covenant_outpoint, current_debt)?;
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
            policy_asset,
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
    /// Cancel a pending borrow offer.
    ///
    /// The borrower recovers their locked collateral and burns both the borrower and
    /// lender NFTs. The offer must still be in a pending state.
    ///
    /// # Errors
    /// Returns an error if the wallet has no suitable NFT or fee UTXOs, the creation
    /// transaction cannot be fetched, or the transaction construction fails.
    pub fn cancel_offer(
        &mut self,
        details: CancelOfferDetails,
    ) -> Result<CancelOfferTransaction, LendingError> {
        const FEE_ESTIMATE: u64 = 250;
        const PENDING_COVENANT_VOUT: usize = 5;
        const LENDER_NFT_VOUT: usize = 3;

        let policy_asset = *self.network.policy_asset();
        let simplex_network = to_simplicity_network(self.network);

        let creation_tx = self.get_transaction(&details.creation_txid)?;
        let (factory_auth_tx, factory_tx) = self.extract_auth_and_factory_tx(&creation_tx)?;

        let offer = parse_and_verify_lending_offer(
            &creation_tx,
            self.protocol_fee_keeper_asset_id,
            simplex_network,
            &factory_auth_tx,
            &factory_tx,
        )?;
        let offer_params = *offer.get_parameters();

        let covenant_txout = creation_tx
            .output
            .get(PENDING_COVENANT_VOUT)
            .ok_or_else(|| {
                LendingError::Generic("pending covenant output not found in creation tx".into())
            })?
            .clone();

        let pending_offer_utxo = UTXO {
            outpoint: OutPoint {
                txid: details.creation_txid,
                vout: PENDING_COVENANT_VOUT as u32,
            },
            txout: covenant_txout.clone(),
            secrets: None,
        };

        let lender_nft_txout = creation_tx
            .output
            .get(LENDER_NFT_VOUT)
            .ok_or_else(|| {
                LendingError::Generic("lender NFT output not found in creation tx".into())
            })?
            .clone();

        let lender_nft_utxo = UTXO {
            outpoint: OutPoint {
                txid: details.creation_txid,
                vout: LENDER_NFT_VOUT as u32,
            },
            txout: lender_nft_txout.clone(),
            secrets: None,
        };

        let borrower_nft_utxo =
            self.get_explicit_utxo(offer_params.borrower_nft_asset_id, 1, &[])?;

        let fee_funding_utxo =
            self.get_utxo(policy_asset, FEE_ESTIMATE, &[borrower_nft_utxo.outpoint])?;

        let mut ft = FinalTransaction::new();

        offer.attach_cancellation(&mut ft, pending_offer_utxo, lender_nft_utxo);

        ft.add_input(
            PartialInput::new(borrower_nft_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        ft.add_input(
            PartialInput::new(fee_funding_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        let (user_script, user_pk) = self.get_spk_bk(false)?;
        ft.add_output(
            PartialOutput::new(
                user_script,
                offer_params.offer_parameters.collateral_amount,
                offer_params.collateral_asset_id,
            )
            .with_blinding_key(user_pk),
        );

        let _ = self.add_fee(&mut ft)?;

        let pset = self.blind_and_finalize(&mut ft)?;

        Ok(CancelOfferTransaction { pset })
    }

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

        let policy_asset = *self.network.policy_asset();
        let simplex_network = to_simplicity_network(self.network);

        // Fetch the pending offer creation transaction
        let creation_tx = self.get_transaction(&details.pending_offer_creation_txid)?;
        let (factory_auth_tx, factory_tx) = self.extract_auth_and_factory_tx(&creation_tx)?;

        // Reconstruct the LendingOffer from the creation transaction
        let mut offer = parse_and_verify_lending_offer(
            &creation_tx,
            self.protocol_fee_keeper_asset_id,
            simplex_network,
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
            self.get_utxo(policy_asset, FEE_ESTIMATE, &[principal_utxo.outpoint])?;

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

    /// Claim the principal asset locked in the AssetAuth output created during acceptance.
    ///
    /// The borrower uses borrower NFT to unlock the AssetAuth covenant, receiving
    /// both the borrower NFT back and the principal asset.
    ///
    /// # Errors
    /// Returns an error if the wallet has no suitable fee UTXO, the acceptance or creation
    /// transaction cannot be fetched, or the transaction construction fails.
    pub fn claim_principal(
        &mut self,
        details: ClaimPrincipalDetails,
    ) -> Result<ClaimPrincipalTransaction, LendingError> {
        const PRINCIPAL_ASSET_AUTH_VOUT: u32 = 1;
        const BORROWER_NFT_OUTPUT_INDEX: u32 = 0;
        const BORROWER_NFT_INPUT_INDEX: u32 = 1;

        const FEE_ESTIMATE: u64 = 250;

        let policy_asset = *self.network.policy_asset();
        let simplex_network = to_simplicity_network(self.network);

        let acceptance_tx = self.get_transaction(&details.acceptance_txid)?;

        let creation_txid = acceptance_tx
            .input
            .first()
            .ok_or_else(|| LendingError::Generic("acceptance tx has no inputs".into()))?
            .previous_output
            .txid;

        let creation_tx = self.get_transaction(&creation_txid)?;
        let (factory_auth_tx, factory_tx) = self.extract_auth_and_factory_tx(&creation_tx)?;

        let offer = parse_and_verify_offer_acceptance(
            &acceptance_tx,
            &creation_tx,
            self.protocol_fee_keeper_asset_id,
            simplex_network,
            &factory_auth_tx,
            &factory_tx,
        )?;
        let offer_params = *offer.get_parameters();

        let principal_auth_txout = acceptance_tx
            .output
            .get(PRINCIPAL_ASSET_AUTH_VOUT as usize)
            .ok_or_else(|| LendingError::Generic("principal AssetAuth output not found".into()))?
            .clone();

        let principal_auth_utxo = UTXO {
            outpoint: OutPoint {
                txid: details.acceptance_txid,
                vout: PRINCIPAL_ASSET_AUTH_VOUT,
            },
            txout: principal_auth_txout.clone(),
            secrets: None,
        };

        let asset_auth = AssetAuth::new(AssetAuthParameters {
            asset_id: offer_params.borrower_nft_asset_id,
            asset_amount: 1,
            with_asset_burn: false,
            network: simplex_network,
        });

        let borrower_nft_utxo =
            self.get_explicit_utxo(offer_params.borrower_nft_asset_id, 1, &[])?;

        let fee_funding_utxo =
            self.get_utxo(policy_asset, FEE_ESTIMATE, &[borrower_nft_utxo.outpoint])?;

        let mut ft = FinalTransaction::new();

        asset_auth.attach_unlocking(
            &mut ft,
            principal_auth_utxo,
            AssetAuthWitnessParams::new(BORROWER_NFT_INPUT_INDEX, BORROWER_NFT_OUTPUT_INDEX),
        );

        ft.add_input(
            PartialInput::new(borrower_nft_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        ft.add_input(
            PartialInput::new(fee_funding_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        let (user_script, user_pk) = self.get_spk_bk(false)?;
        ft.add_output(PartialOutput::new(
            user_script.clone(),
            1,
            offer_params.borrower_nft_asset_id,
        ));

        ft.add_output(
            PartialOutput::new(
                user_script,
                offer_params.offer_parameters.principal_amount,
                offer_params.principal_asset_id,
            )
            .with_blinding_key(user_pk),
        );

        let _ = self.add_fee(&mut ft)?;

        let pset = self.blind_and_finalize(&mut ft)?;

        Ok(ClaimPrincipalTransaction { pset })
    }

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

        let policy_asset = *self.network.policy_asset();
        let simplex_network = to_simplicity_network(self.network);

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
        let creation_tx = self.get_transaction(&details.lending_creation_txid)?;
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
            simplex_network,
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
            self.get_utxo(policy_asset, FEE_ESTIMATE, &[lender_nft_utxo.outpoint])?;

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

    /// Liquidate an expired active offer.
    ///
    /// Called by the lender after the loan expiration time has passed. The lender
    /// claims the collateral and burns their lender NFT.
    ///
    /// # Errors
    /// Returns an error if the wallet has no suitable lender NFT or fee UTXO, the
    /// acceptance or creation transaction cannot be fetched, or the transaction
    /// construction fails.
    pub fn liquidate_offer(
        &mut self,
        details: LiquidateOfferDetails,
    ) -> Result<LiquidateOfferTransaction, LendingError> {
        const FEE_ESTIMATE: u64 = 250;
        const ACTIVE_COVENANT_VOUT: u32 = 0;

        if details.active_covenant_outpoint.vout != ACTIVE_COVENANT_VOUT {
            return Err(LendingError::Generic(format!(
                "active covenant outpoint must reference output {ACTIVE_COVENANT_VOUT}, got {}",
                details.active_covenant_outpoint.vout
            )));
        }

        let policy_asset = *self.network.policy_asset();
        let simplex_network = to_simplicity_network(self.network);

        let acceptance_tx = self.get_transaction(&details.active_covenant_outpoint.txid)?;

        let creation_txid = acceptance_tx
            .input
            .first()
            .ok_or_else(|| LendingError::Generic("acceptance tx has no inputs".into()))?
            .previous_output
            .txid;

        let creation_tx = self.get_transaction(&creation_txid)?;
        let (factory_auth_tx, factory_tx) = self.extract_auth_and_factory_tx(&creation_tx)?;

        let offer = parse_and_verify_offer_acceptance(
            &acceptance_tx,
            &creation_tx,
            self.protocol_fee_keeper_asset_id,
            simplex_network,
            &factory_auth_tx,
            &factory_tx,
        )?;

        let offer_params = *offer.get_parameters();
        let tip = self.client.tip()?;

        if tip.height <= offer_params.offer_parameters.loan_expiration_time {
            return Err(LendingError::CannotLiquidate {
                current_height: tip.height,
                loan_expiration_height: offer_params.offer_parameters.loan_expiration_time,
            });
        }

        let covenant_txout = acceptance_tx
            .output
            .get(ACTIVE_COVENANT_VOUT as usize)
            .ok_or_else(|| {
                LendingError::Generic("covenant output not found in acceptance tx".into())
            })?
            .clone();

        let active_offer_utxo = UTXO {
            outpoint: details.active_covenant_outpoint,
            txout: covenant_txout.clone(),
            secrets: None,
        };

        let lender_nft_utxo = self.get_explicit_utxo(offer_params.lender_nft_asset_id, 1, &[])?;

        let fee_funding_utxo =
            self.get_utxo(policy_asset, FEE_ESTIMATE, &[lender_nft_utxo.outpoint])?;

        let mut ft = FinalTransaction::new();

        offer.attach_liquidation(&mut ft, active_offer_utxo);

        ft.add_input(
            PartialInput::new(lender_nft_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        ft.add_input(
            PartialInput::new(fee_funding_utxo.clone()),
            RequiredSignature::NativeEcdsa,
        );

        let (user_script, user_pk) = self.get_spk_bk(false)?;
        ft.add_output(
            PartialOutput::new(
                user_script,
                offer_params.offer_parameters.collateral_amount,
                offer_params.collateral_asset_id,
            )
            .with_blinding_key(user_pk),
        );

        let _ = self.add_fee(&mut ft)?;

        let pset = self.blind_and_finalize(&mut ft)?;

        Ok(LiquidateOfferTransaction { pset })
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
    fn blind_and_finalize(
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
        let simplex_network = to_simplicity_network(self.network);
        for (index, final_input) in ft.inputs().iter().enumerate() {
            let Some(program_input) = &final_input.program_input else {
                continue;
            };

            let witness_values = program_input.witness.clone();

            let pruned_witness = program_input
                .program
                .finalize(pset, &witness_values, index, &simplex_network)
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
    fn get_utxo(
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
    fn get_explicit_utxo(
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
    fn add_fee(&self, ft: &mut FinalTransaction) -> Result<u64, LendingError> {
        let simplex_network = to_simplicity_network(self.network);
        let policy_asset = *self.network.policy_asset();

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
            u64::try_from(ft.calculate_fee_delta(&simplex_network)).map_err(|_| {
                LendingError::Generic("fee delta is negative, no L-BTC available for fee".into())
            })?;

        if available_delta < fee {
            return Err(LendingError::Generic(format!(
                "insufficient L-BTC for fee: need {fee}, have {available_delta}"
            )));
        }

        let change = available_delta - fee;

        ft.add_output(PartialOutput::new(Script::default(), fee, policy_asset));
        if change != 0 {
            let (change_script, change_pk) = self.get_spk_bk(true)?;

            ft.add_output(
                PartialOutput::new(change_script, change, policy_asset)
                    .with_blinding_key(change_pk),
            );
        }

        Ok(fee)
    }

    fn get_spk_bk(&self, is_change: bool) -> Result<(Script, bitcoin::PublicKey), LendingError> {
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
    fn get_transaction(&self, txid: &Txid) -> Result<Transaction, LendingError> {
        if let Ok(Some(wollet_tx)) = self.wollet.transaction(txid) {
            Ok(wollet_tx.tx)
        } else {
            self.client.get_transaction(*txid).map_err(|e| e.into())
        }
    }

    /// Get Factory auth and factory program from the offer creation transaction
    fn extract_auth_and_factory_tx(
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

    /// Reconstruct the active offer state needed to build a repayment, verifying the offer
    /// parameters against the creation transaction and `current_debt` against the on-chain
    /// covenant.
    fn reconstruct_repayment_state(
        &self,
        active_covenant_outpoint: OutPoint,
        current_debt: u64,
    ) -> Result<RepaymentState, LendingError> {
        let simplex_network = to_simplicity_network(self.network);

        // Fetch the transaction containing the active covenant
        let covenant_tx = self.get_transaction(&active_covenant_outpoint.txid)?;

        let acceptance_tx = self.find_acceptance_tx(active_covenant_outpoint)?;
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
            active_covenant_outpoint.vout,
            current_debt,
            &acceptance_tx,
            &creation_tx,
            self.protocol_fee_keeper_asset_id,
            simplex_network,
            &factory_auth_tx,
            &factory_tx,
        )?;

        let offer = verified.offer;
        let offer_params = *offer.get_parameters();
        let covenant_txid = active_covenant_outpoint.txid;

        let active_covenant_utxo = UTXO {
            outpoint: active_covenant_outpoint,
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

    /// Walk back from the active covenant to the offer acceptance transaction.
    fn find_acceptance_tx(&self, covenant_outpoint: OutPoint) -> Result<Transaction, LendingError> {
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
            network: self.network,
            wollet,
            indexer_url,
            client,
            fee_rate: self.fee_rate,
            protocol_fee_keeper_asset_id,
        })
    }
}

pub struct FactoryDetails {
    created_at_txid: Txid,
    factory_asset_id: AssetId,
    auth_utxo: OutPoint,
    program_utxo: OutPoint,
}

impl TryFrom<FactoryDetailsResponse> for FactoryDetails {
    type Error = LendingError;

    fn try_from(value: FactoryDetailsResponse) -> Result<Self, Self::Error> {
        if matches!(
            value.status,
            super::indexer::response::FactoryStatus::Removed
        ) {
            return Err(LendingError::CannotParseFactory(
                "factory status is Removed".to_string(),
            ));
        }

        let auth_utxo = value.auth_utxo.ok_or(LendingError::CannotParseFactory(
            "auth_utxo is missing".to_string(),
        ))?;
        let program_utxo = value.program_utxo.ok_or(LendingError::CannotParseFactory(
            "program_utxo is missing".to_string(),
        ))?;

        Ok(Self {
            created_at_txid: value.created_at_txid,
            factory_asset_id: value.factory_asset_id,
            auth_utxo: OutPoint {
                txid: auth_utxo.txid,
                vout: auth_utxo.vout,
            },
            program_utxo: OutPoint {
                txid: program_utxo.txid,
                vout: program_utxo.vout,
            },
        })
    }
}

// TODO: add conversion from [`crate::lending::indexer::OfferListItem`]
pub struct OfferDetails {
    pub principal_asset_id: AssetId,
    pub principal_amount: u64,
    pub collateral_asset_id: AssetId,
    pub collateral_amount: u64,
    pub loan_expiration_time: u32,
    pub principal_interest_rate: u16,
}

pub struct AcceptOfferDetails {
    pub pending_offer_creation_txid: Txid,
}

pub struct CancelOfferDetails {
    pub creation_txid: Txid,
}

pub struct LiquidateOfferDetails {
    pub active_covenant_outpoint: OutPoint,
}

#[derive(Clone)]
pub struct RepaymentDetails {
    pub active_covenant_outpoint: OutPoint,
    pub current_debt: u64,
}

#[derive(Clone)]
pub struct PartialRepaymentDetails {
    pub active_covenant_outpoint: OutPoint,
    pub current_debt: u64,
    pub amount_to_repay: u64,
}

pub struct ClaimPrincipalDetails {
    pub acceptance_txid: Txid,
}

pub struct ClaimRepaymentDetails {
    pub lending_creation_txid: Txid,
    pub repayment_txid: Txid,
    /// Debt before the (full) repayment that finalized the lender vault.
    pub last_debt: u64,
}

pub struct BorrowerAccountParams {}

pub struct BorrowerAccountCreationResult {
    pset: PartiallySignedTransaction,
    pub factory_address: Address,
    pub issued_asset_id: AssetId,
}

impl BorrowerAccountCreationResult {
    pub fn inner(&self) -> &PartiallySignedTransaction {
        &self.pset
    }
    pub fn into_inner(self) -> PartiallySignedTransaction {
        self.pset
    }
}

pub struct CreateBorrowTransaction {
    pset: PartiallySignedTransaction,
}

impl CreateBorrowTransaction {
    pub fn inner(&self) -> &PartiallySignedTransaction {
        &self.pset
    }

    pub fn into_inner(self) -> PartiallySignedTransaction {
        self.pset
    }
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

pub struct CancelOfferTransaction {
    pset: PartiallySignedTransaction,
}

impl CancelOfferTransaction {
    pub fn inner(&self) -> &PartiallySignedTransaction {
        &self.pset
    }

    pub fn into_inner(self) -> PartiallySignedTransaction {
        self.pset
    }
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

pub struct LiquidateOfferTransaction {
    pset: PartiallySignedTransaction,
}

impl LiquidateOfferTransaction {
    pub fn inner(&self) -> &PartiallySignedTransaction {
        &self.pset
    }

    pub fn into_inner(self) -> PartiallySignedTransaction {
        self.pset
    }
}

pub struct ClaimPrincipalTransaction {
    pset: PartiallySignedTransaction,
}

impl ClaimPrincipalTransaction {
    pub fn inner(&self) -> &PartiallySignedTransaction {
        &self.pset
    }

    pub fn into_inner(self) -> PartiallySignedTransaction {
        self.pset
    }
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
