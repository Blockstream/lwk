use lwk_wollet::elements::{pset::PartiallySignedTransaction, OutPoint, Txid};
use simplex::transaction::{
    FinalTransaction, PartialInput, PartialOutput, RequiredSignature, UTXO,
};

use super::create_offer::parse_and_verify_lending_offer;
use crate::lending::core::LendingSession;
use crate::lending::error::LendingError;

impl LendingSession {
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

        let creation_tx = self.get_transaction(&details.creation_txid)?;
        let (factory_auth_tx, factory_tx) = self.extract_auth_and_factory_tx(&creation_tx)?;

        let offer = parse_and_verify_lending_offer(
            &creation_tx,
            self.protocol_fee_keeper_asset_id,
            self.network,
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

        let fee_funding_utxo = self.get_utxo(
            self.policy_asset,
            FEE_ESTIMATE,
            &[borrower_nft_utxo.outpoint],
        )?;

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
}

pub struct CancelOfferDetails {
    pub creation_txid: Txid,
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
