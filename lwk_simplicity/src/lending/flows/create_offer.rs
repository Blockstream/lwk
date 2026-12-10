use lending_contracts::programs::{
    issuance_factory::{IssuanceFactory, IssuanceFactoryCreation, IssuanceFactoryParameters},
    lending::{LendingOffer, LendingOfferParameters, OfferParameters},
    program::{MetadataProgram, SimplexProgram},
    script_auth::ScriptAuth,
};
use lending_contracts::utils::{get_random_seed, op_return_payload};
use lwk_wollet::elements::{
    confidential::Value, pset::PartiallySignedTransaction, AssetBlindingNonce, AssetId, OutPoint,
    Transaction, TxOut, Txid,
};
use simplex::{
    provider::SimplicityNetwork,
    transaction::{
        partial_input::IssuanceInput, FinalTransaction, PartialInput, PartialOutput,
        RequiredSignature, UTXO,
    },
};

use crate::lending::core::LendingSession;
use crate::lending::error::LendingError;
use crate::lending::indexer::response::FactoryDetailsResponse;
use crate::lending::verification::{
    check_change_outputs, check_issuance, get_issuance_factory, get_prevout, parse_explicit,
};

impl LendingSession {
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

        let issuance_factory_params = IssuanceFactoryParameters {
            issuing_utxos_count: 2,
            reissuance_flags: 0,
            network: self.network,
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
            self.get_utxo(self.policy_asset, FEE_ESTIMATE, &[collateral_utxo.outpoint])?;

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
            network: self.network,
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
            crate::lending::indexer::response::FactoryStatus::Removed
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

pub(crate) fn parse_and_verify_issuance_factory(
    tx: &Transaction,
    expected_parameters: IssuanceFactoryParameters,
) -> Result<IssuanceFactoryCreation, LendingError> {
    let creation = IssuanceFactory::try_from_tx(tx, expected_parameters.network)?;
    let factory = &creation.factory;
    let actual_parameters = *factory.get_parameters();

    if actual_parameters.issuing_utxos_count != expected_parameters.issuing_utxos_count
        || actual_parameters.reissuance_flags != expected_parameters.reissuance_flags
    {
        return Err(LendingError::InvalidIssuanceFactory(
            "creation metadata does not match the expected factory parameters".to_string(),
        ));
    }

    let expected_factory = IssuanceFactory::new(expected_parameters);
    let factory_script = expected_factory.get_script_pubkey();
    if factory.get_script_pubkey() != factory_script {
        return Err(LendingError::InvalidIssuanceFactory(
            "factory script does not match the expected parameters".to_string(),
        ));
    }

    let factory_asset_id = creation.factory_asset_id;
    let policy_asset = expected_parameters.network.policy_asset();
    let metadata_index = IssuanceFactory::CREATION_METADATA_OUTPUT_INDEX;

    (|| -> Result<(), &str> {
        // Inputs: input 0 is the factory issuance
        let Some([ref in0]) = tx.input.get(..1) else {
            Err("too few inputs")?
        };
        if tx.input.len() > 1 {
            Err("too many inputs")?
        }

        if in0.asset_issuance.is_null() {
            Err("input 0 is not a factory issuance")?
        }
        if in0.asset_issuance.asset_blinding_nonce != AssetBlindingNonce::NEW_ISSUANCE {
            Err("factory asset is not a new issuance")?
        }
        if in0.asset_issuance.amount.explicit() != Some(2) {
            Err("factory issuance amount mismatch")?
        }
        if !matches!(
            in0.asset_issuance.inflation_keys,
            Value::Null | Value::Explicit(0)
        ) {
            Err("factory issuance must not create reissuance tokens")?
        }
        let (issued_asset, _token_asset) = in0.issuance_ids();
        if issued_asset != factory_asset_id {
            Err("factory asset does not match the issuance")?
        }

        // Outputs
        let Some([ref out0, ref out1, ref out2]) = tx.output.get(..metadata_index + 1) else {
            Err("too few outputs")?
        };

        // auth, program, metadata, change, fee
        if tx.output.len() > 5 {
            Err("too many outputs")?
        }
        if creation.auth_vout as usize != 0 || creation.program_vout as usize != 1 {
            Err("non-canonical factory output layout")?
        }

        // Output 0: program auth output, factory asset, amount 1
        let (auth_asset, auth_amount, auth_script) = parse_explicit(out0)?;
        if auth_asset != factory_asset_id
            || auth_amount != 1
            || auth_script == factory_script
            || auth_script.is_op_return()
        {
            Err("factory auth output mismatch")?
        }

        // Output 1: program output, same factory asset, amount 1
        let (program_asset, program_amount, program_script) = parse_explicit(out1)?;
        if program_asset != factory_asset_id
            || program_amount != 1
            || program_script != factory_script
        {
            Err("factory program output mismatch")?
        }

        // Output 2: OP_RETURN metadata
        let (_, metadata_value, metadata_script) = parse_explicit(out2)?;
        if !out2.is_null_data() || metadata_value != 0 || !metadata_script.is_op_return() {
            Err("missing factory creation metadata")?
        }
        let actual_metadata =
            op_return_payload(&metadata_script).ok_or("missing factory creation metadata")?;
        if actual_metadata != factory.encode_metadata_op_return().as_slice() {
            Err("factory creation metadata mismatch")?
        }

        // Change and fee outputs could only hold collateral or policy asset and must not
        // replicate any of the protocol outputs.
        check_change_outputs(
            tx.output.iter().skip(metadata_index + 1),
            &[&factory_script],
            &[policy_asset],
        )?;

        Ok(())
    })()
    .map_err(|msg| LendingError::InvalidIssuanceFactory(msg.to_string()))?;

    Ok(creation)
}

pub(crate) fn verify_issuance_factory_utxos(
    factory: &IssuanceFactory,
    factory_asset_id: AssetId,
    auth_txout: &TxOut,
    program_txout: &TxOut,
) -> Result<(), LendingError> {
    let factory_script = factory.get_script_pubkey();

    let (auth_asset, auth_amount, auth_script) = parse_explicit(auth_txout)
        .map_err(|msg| LendingError::InvalidIssuanceFactory(msg.to_string()))?;
    if auth_asset != factory_asset_id
        || auth_amount != 1
        || auth_script == factory_script
        || auth_script.is_op_return()
    {
        return Err(LendingError::InvalidIssuanceFactory(
            "factory auth UTXO does not match the verified factory".to_string(),
        ));
    }

    let (program_asset, program_amount, program_script) = parse_explicit(program_txout)
        .map_err(|msg| LendingError::InvalidIssuanceFactory(msg.to_string()))?;
    if program_asset != factory_asset_id || program_amount != 1 || program_script != factory_script
    {
        return Err(LendingError::InvalidIssuanceFactory(
            "factory program UTXO does not match the verified factory".to_string(),
        ));
    }

    Ok(())
}

pub(crate) fn parse_and_verify_lending_offer(
    tx: &Transaction,
    protocol_fee_keeper_asset_id: AssetId,
    network: SimplicityNetwork,
    auth_tx: &Transaction,
    factory_tx: &Transaction,
) -> Result<LendingOffer, LendingError> {
    const FACTORY_NFT_AMOUNT: u64 = 1;

    let policy_asset = network.policy_asset();

    // LendingOffer::try_from_tx unwraps outputs 2, 3 and 5 as explicit values, so we checking
    for index in [2, 3, 5] {
        let out = tx
            .output
            .get(index)
            .ok_or("too few outputs")
            .map_err(|msg| LendingError::InvalidLendingOffer(msg.to_string()))?;
        parse_explicit(out).map_err(|msg| LendingError::InvalidLendingOffer(msg.to_string()))?;
    }

    let offer = LendingOffer::try_from_tx(tx, protocol_fee_keeper_asset_id, network)?.offer;
    let params = offer.get_parameters();
    let script_auth = ScriptAuth::from_simplex_program(&offer);
    let factory = get_issuance_factory(&network);
    let factory_script = factory.get_script_pubkey();
    let script_auth_script = script_auth.get_script_pubkey();

    let expected_metadata = offer.encode_metadata_op_return();
    let offer_script = offer.get_script_pubkey();

    let collateral_asset = params.collateral_asset_id;
    let collateral_amount = params.offer_parameters.collateral_amount;

    let borrower_nft_expected = params.borrower_nft_asset_id;
    let lender_nft_expected = params.lender_nft_asset_id;

    (|| -> Result<(), &str> {
        // Inputs
        let Some([ref in0, ref in1, ref in2]) = tx.input.get(..3) else {
            Err("too few inputs")?
        };

        // collateral, fee funding
        if tx.input.len() > 5 {
            Err("too many inputs")?;
        }

        // Input 0: Factory auth
        // This is belongs to borrower with wallet script_pubkey, and can be spend as a regular output
        // It's have the same asset id as Factory program, and used to spend Factory program
        check_issuance(in0, None, None)?;
        let prev_out0 = get_prevout(auth_tx, in0.previous_output)?;

        let (in0_asset, in0_value, in0_script) = parse_explicit(prev_out0)?;

        // Script pubkey for this input could be any script which belongs to the borrower
        if in0_value != FACTORY_NFT_AMOUNT
            || in0_script == factory_script
            || in0_script.is_op_return()
        {
            Err("factory auth input invalid")?
        }

        // Input 1: Factory program
        // This is locked with simplicity covenant, which could be spend only if the same asset as
        // this UTXO is present in input 0 (Factory auth) and if transaction is correctly issuing a
        // new lender and borrower NFTs.
        // Contains an issue for borrower NFT.
        let borrower_nft = check_issuance(in1, Some(1), None)?.ok_or("input 1 missing issuance")?;
        let prev_out1 = get_prevout(factory_tx, in1.previous_output)?;
        let (in1_asset, in1_value, in1_script) = parse_explicit(prev_out1)?;

        if in1_script != factory_script || in1_value != FACTORY_NFT_AMOUNT {
            Err("factory program input invalid")?
        }

        // Input 2: Collateral
        // This is belongs to borrower with wallet script_pubkey, and can be spend as a regular output
        // Contains an issue for lender NFT
        let lender_nft = check_issuance(in2, Some(1), None)?.ok_or("input 1 missing issuance")?;

        // Remaining inputs should not be issuances
        for input in tx.input.iter().skip(3) {
            check_issuance(input, None, None)?;
        }

        // Outputs
        let Some([ref out0, ref out1, ref out2, ref out3, ref out4, ref out5]) = tx.output.get(..6)
        else {
            Err("too few outputs")?
        };

        // collateral change, policy asset change, fee
        if tx.output.len() > 9 {
            Err("too many outputs")?;
        }

        // Output 0: Factory auth
        // Have the same properties as Input 0
        let (out0_asset, out0_value, out0_script) = parse_explicit(out0)?;
        if out0_value != FACTORY_NFT_AMOUNT
            || out0_script == factory_script
            || out0_script.is_op_return()
        {
            Err("factory auth output invalid")?
        }

        // Output 1: Factory program
        // Have the same properties as Input 1
        let (out1_asset, out1_value, out1_script) = parse_explicit(out1)?;
        if out1_script != factory_script || out1_value != FACTORY_NFT_AMOUNT {
            Err("factory script output invalid")?
        }

        // This should be the same asset
        if out0_asset != in0_asset
            || out1_asset != in0_asset
            || out0_asset != in1_asset
            || out1_asset != in1_asset
        {
            Err("factory asset mismatch")?
        }

        // Output 2: borrower NFT
        // This is belongs to borrower with wallet script_pubkey, and can be spend as a regular output
        // Used similarly as Factory auth to claim principal after offer accepetence
        let (out2_asset, out2_value, _) = parse_explicit(out2)?;
        if out2_asset != borrower_nft_expected || out2_asset != borrower_nft || out2_value != 1 {
            Err("borrower NFT output invalid")?
        }

        // Output 3: lender NFT ScriptAuth
        // Could be claimed by the lender after offer acceptence
        let (out3_asset, out3_value, out3_script) = parse_explicit(out3)?;
        if out3_script != script_auth_script
            || out3_asset != lender_nft_expected
            || out3_asset != lender_nft
            || out3_value != 1
        {
            Err("lender NFT ScriptAuth output mismatch")?
        }

        // Output 4: OP_RETURN metadata
        // Used to reconstruct the offer info by indexer
        let (_, out4_value, out4_script) = parse_explicit(out4)?;
        if !out4.is_null_data() || out4_value != 0 || !out4_script.is_op_return() {
            Err("missing OP_RETURN metadata")?
        }

        // Recheck metadata
        let actual_metadata =
            op_return_payload(&out4_script).ok_or("missing OP_RETURN metadata")?;
        if actual_metadata != expected_metadata.as_slice() {
            Err("OP_RETURN metadata mismatch")?
        }

        // Output 5: collateral covenant
        // Main lending logic inside this covenant which could be spend after
        // cancelation/liquidation/repayment
        let (out5_asset, out5_value, out5_script) = parse_explicit(out5)?;
        if out5_script != offer_script
            || out5_asset != collateral_asset
            || out5_value != collateral_amount
        {
            Err("covenant output mismatch")?
        }

        // Change and fee outputs could only hold collateral or policy asset and must not
        // replicate any of the protocol outputs.
        check_change_outputs(
            tx.output.iter().skip(6),
            &[&factory_script, &offer_script, &script_auth_script],
            &[collateral_asset, policy_asset],
        )?;

        Ok(())
    })()
    .map_err(|msg| LendingError::InvalidLendingOffer(msg.to_string()))?;

    Ok(offer)
}
