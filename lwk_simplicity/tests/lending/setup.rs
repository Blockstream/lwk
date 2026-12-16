pub use lwk_common::Signer;
pub use lwk_signer::SwSigner;
pub use lwk_wollet::blocking::BlockchainBackend;
pub use lwk_wollet::elements::pset::PartiallySignedTransaction;
pub use lwk_wollet::elements::{AssetId, Txid};
pub use std::str::FromStr;

pub use super::common::*;
pub use super::indexer::*;
pub use lwk_simplicity::lending::*;
pub use lwk_test_util::*;
pub use lwk_wollet::*;

pub const INITIAL_COLLATERAL: u64 = 500_000;
pub const INITIAL_PRINCIPAL: u64 = 10_000;

pub fn complete(
    mut pset: PartiallySignedTransaction,
    env: &TestEnv,
    client: &ElectrumClient,
    signer: &SwSigner,
    session: &mut LendingSession,
) -> Txid {
    signer.sign(&mut pset).unwrap();
    let tx = session.finalize(&mut pset).unwrap();
    let txid = client.broadcast(&tx).unwrap();
    env.elementsd_generate(1);
    session.sync().unwrap();
    txid
}

pub fn balance(wollet: &Wollet, asset_id: AssetId) -> u64 {
    wollet
        .balance()
        .unwrap()
        .get(&asset_id)
        .copied()
        .unwrap_or(0)
}

pub struct LendingSessionTest {
    pub env: TestEnv,
    pub client: ElectrumClient,
    pub indexer_client: IndexerClient,
    pub _indexer_ctx: IndexerContext,

    pub borrower_signer: SwSigner,
    pub borrower_wollet: Wollet,
    pub borrower_session: LendingSession,

    pub lender_signer: SwSigner,
    pub lender_session: LendingSession,

    pub principal: AssetId,
    pub collateral: AssetId,
    pub protocol_fee_keeper_asset_id: AssetId,
}

impl LendingSessionTest {
    pub async fn initialize() -> Self {
        let env = TestEnvBuilder::from_env()
            .with_electrum()
            .with_esplora()
            .build();
        let mut client = electrum_client(&env);
        let (indexer_client, indexer_ctx) = launch_indexer(&env).await;
        let network = env.elementsd_network();

        // Create borrower
        let borrower_signer = generate_signer();
        let view_key = generate_view_key();
        let desc = format!("ct({},elwpkh({}/*))", view_key, borrower_signer.xpub());
        let borrower_wd = WolletDescriptor::from_str(&desc).unwrap();
        let mut borrower_wollet = WolletBuilder::new(network, borrower_wd.clone())
            .build()
            .unwrap();

        // Create lender
        let lender_signer = generate_signer();
        let view_key = generate_view_key();
        let desc = format!("ct({},elwpkh({}/*))", view_key, lender_signer.xpub());
        let lender_wd = WolletDescriptor::from_str(&desc).unwrap();
        let mut lender_wollet = WolletBuilder::new(network, lender_wd.clone())
            .build()
            .unwrap();

        // Issue assets
        let collateral = env.elementsd_issueasset(1_000_000);
        let principal = env.elementsd_issueasset(1_000_000);

        // Asset ID of the indexer maintainer, which serves as authentication.
        // Some percentage of the repaid principal (right now it is 10%) would be locked
        // in the simplicity covenant, which can be unlocked only with this asset ID.
        // Without that, the indexer wouldn't see an offer.
        let protocol_fee_keeper_asset_id = PROTOCOL_FEE_KEEPER_ASSET_ID;

        // Fund borrower with L-BTC and collateral asset
        fund_wollet(&mut borrower_wollet, &mut client, &env, 500_000, None);
        fund_wollet(
            &mut borrower_wollet,
            &mut client,
            &env,
            INITIAL_COLLATERAL,
            Some(collateral),
        );

        // Fund lender with L-BTC and principal asset
        fund_wollet(&mut lender_wollet, &mut client, &env, 500_000, None);
        fund_wollet(
            &mut lender_wollet,
            &mut client,
            &env,
            INITIAL_PRINCIPAL,
            Some(principal),
        );

        // Create lending session for borrower
        let mut borrower_session = LendingSession::builder(network, borrower_wd.clone())
            .set_indexer_url(indexer_client.base_url().into())
            .set_electrum_client(client)
            .set_protocol_fee_keeper_asset_id(protocol_fee_keeper_asset_id)
            .build()
            .unwrap();

        let client = electrum_client(&env);

        borrower_session.sync().unwrap();

        let lender_session = LendingSession::builder(network, lender_wd)
            .set_indexer_url(indexer_client.base_url().into())
            .set_electrum_client(client)
            .set_protocol_fee_keeper_asset_id(protocol_fee_keeper_asset_id)
            .build()
            .unwrap();

        let client = electrum_client(&env);

        Self {
            env,
            client,
            indexer_client,
            _indexer_ctx: indexer_ctx,
            borrower_signer,
            borrower_wollet,
            borrower_session,
            lender_signer,
            lender_session,
            collateral,
            principal,
            protocol_fee_keeper_asset_id,
        }
    }

    pub fn complete_borrower(&mut self, pset: PartiallySignedTransaction) -> Txid {
        complete(
            pset,
            &self.env,
            &self.client,
            &self.borrower_signer,
            &mut self.borrower_session,
        )
    }

    pub fn complete_lender(&mut self, pset: PartiallySignedTransaction) -> Txid {
        complete(
            pset,
            &self.env,
            &self.client,
            &self.lender_signer,
            &mut self.lender_session,
        )
    }

    pub fn borrower_balance(&self, asset_id: AssetId) -> u64 {
        balance(self.borrower_session.wollet(), asset_id)
    }

    pub fn lender_balance(&self, asset_id: AssetId) -> u64 {
        balance(self.lender_session.wollet(), asset_id)
    }
}
