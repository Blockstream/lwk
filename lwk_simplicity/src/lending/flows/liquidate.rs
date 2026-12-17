use lwk_wollet::elements::{pset::PartiallySignedTransaction, OutPoint, Txid};
use simplex::transaction::{
    FinalTransaction, PartialInput, PartialOutput, RequiredSignature, UTXO,
};

use super::accept::parse_and_verify_offer_acceptance;
use crate::lending::core::LendingSession;
use crate::lending::error::LendingError;

impl LendingSession {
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
            outpoint: OutPoint {
                txid: details.acceptance_txid,
                vout: ACTIVE_COVENANT_VOUT,
            },
            txout: covenant_txout.clone(),
            secrets: None,
        };

        let lender_nft_utxo = self.get_explicit_utxo(offer_params.lender_nft_asset_id, 1, &[])?;

        let fee_funding_utxo =
            self.get_utxo(self.policy_asset, FEE_ESTIMATE, &[lender_nft_utxo.outpoint])?;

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
}

pub struct LiquidateOfferDetails {
    pub acceptance_txid: Txid,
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
