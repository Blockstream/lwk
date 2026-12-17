use lending_contracts::programs::{
    issuance_factory::{IssuanceFactory, IssuanceFactoryParameters},
    program::SimplexProgram,
};
use lending_contracts::utils::get_random_seed;
use lwk_wollet::elements::{pset::PartiallySignedTransaction, Address, AssetId};
use simplex::transaction::{
    partial_input::IssuanceInput, FinalTransaction, PartialInput, PartialOutput, RequiredSignature,
};

use crate::lending::core::LendingSession;
use crate::lending::error::LendingError;

impl LendingSession {
    /// One-time action from every user to prepare for creating an offer.
    pub fn borrower_prepare(
        &self,
        _params: BorrowerAccountParams,
    ) -> Result<BorrowerAccountCreationResult, LendingError> {
        const ISSUANCE_AMOUNT: u64 = 2;
        const FACTORY_AUTH_AMOUNT: u64 = 1;
        const ISSUANCE_FACTORY_AMOUNT: u64 = 1;
        const FEE_ESTIMATE: u64 = 250;

        let funding_utxo = self.get_utxo(self.policy_asset, FEE_ESTIMATE, &[])?;

        let parameters = IssuanceFactoryParameters {
            issuing_utxos_count: 2,
            reissuance_flags: 0,
            network: self.network,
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
