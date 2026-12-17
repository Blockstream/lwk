use lending_contracts::programs::asset_auth::{
    AssetAuth, AssetAuthParameters, AssetAuthWitnessParams,
};
use lwk_wollet::elements::{pset::PartiallySignedTransaction, OutPoint, Txid};
use simplex::transaction::{
    FinalTransaction, PartialInput, PartialOutput, RequiredSignature, UTXO,
};

use super::accept::parse_and_verify_offer_acceptance;
use crate::lending::core::LendingSession;
use crate::lending::error::LendingError;

impl LendingSession {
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
            self.network,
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
            network: self.network,
        });

        let borrower_nft_utxo =
            self.get_explicit_utxo(offer_params.borrower_nft_asset_id, 1, &[])?;

        let fee_funding_utxo = self.get_utxo(
            self.policy_asset,
            FEE_ESTIMATE,
            &[borrower_nft_utxo.outpoint],
        )?;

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
}

pub struct ClaimPrincipalDetails {
    pub acceptance_txid: Txid,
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
