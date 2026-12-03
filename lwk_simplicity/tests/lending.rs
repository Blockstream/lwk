use indexer::*;
use lwk_common::Signer;
use lwk_signer::SwSigner;
use lwk_wollet::elements::AssetId;
use std::str::FromStr;

use lwk_simplicity::lending::*;
use lwk_test_util::*;
use lwk_wollet::blocking::BlockchainBackend;
use lwk_wollet::*;

mod common;
mod indexer;
use common::*;

struct LendingSessionTest {
    env: TestEnv,
    client: ElectrumClient,
    indexer_client: IndexerClient,
    _indexer_ctx: IndexerContext,

    borrower_signer: SwSigner,
    borrower_wollet: Wollet,
    borrower_session: LendingSession,

    lender_signer: SwSigner,
    lender_session: LendingSession,

    principal: AssetId,
    collateral: AssetId,
    protocol_fee_keeper_asset_id: AssetId,
}

impl LendingSessionTest {
    async fn initialize() -> Self {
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
        // this is separate NFT for protocol fee keeper (service/indexer maintainer)
        let protocol_fee_keeper_asset_id = PROTOCOL_FEE_KEEPER_ASSET_ID;

        // Fund borrower with L-BTC and collateral asset
        fund_wollet(&mut borrower_wollet, &mut client, &env, 500_000, None);
        fund_wollet(
            &mut borrower_wollet,
            &mut client,
            &env,
            500_000,
            Some(collateral),
        );

        // Fund lender with L-BTC and principal asset
        fund_wollet(&mut lender_wollet, &mut client, &env, 500_000, None);
        fund_wollet(
            &mut lender_wollet,
            &mut client,
            &env,
            10_000,
            Some(principal),
        );

        // Create lending session for borrower
        let mut borrower_session = LendingSession::builder(network, borrower_wd.clone())
            .set_indexer_url(indexer_client.base_url().into())
            .set_electrum_client(client)
            .build()
            .unwrap();

        let client = electrum_client(&env);

        borrower_session.sync().unwrap();

        let lender_session = LendingSession::builder(network, lender_wd)
            .set_indexer_url(indexer_client.base_url().into())
            .set_electrum_client(client)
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
}

#[tokio::test]
async fn test_borrow_flow() {
    let mut setup = LendingSessionTest::initialize().await;
    let indexer_client = setup.indexer_client.clone();

    let principal = setup.principal;
    let collateral = setup.collateral;
    // this is separate NFT for protocol fee keeper (service/indexer maintainer)
    let protocol_fee_keeper_asset_id = setup.protocol_fee_keeper_asset_id;

    // Prepare borrower for offer creation
    // This would create a 'Factory' simplicity covenant as a standalone asset,
    // which would ensure that offers would be created properly, eliminating the risk of locking coins.
    let prepared = setup
        .borrower_session
        .borrower_prepare(BorrowerAccountParams {})
        .unwrap();
    let mut pset = prepared.inner().clone();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let txid = setup.client.broadcast(&tx).unwrap();
    let transaction = setup.client.get_transaction(txid).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    // Check if indexer is showing our factory by script_pubkey
    let spk = format!("{:x}", transaction.output[0].script_pubkey);
    let factory = wait_factory(spk, &setup.indexer_client).await;

    // Create borrow details
    let borrow_details = OfferDetails {
        principal_asset_id: principal,
        principal_amount: 10_000,
        collateral_asset_id: collateral,
        collateral_amount: 200_000,
        // 60 blocks after the current one
        loan_expiration_time: setup.env.elementsd_height() as u32 + 60,
        // 20 % interest rate
        principal_interest_rate: 2_000,
        // Asset ID of the indexer maintainer, which serves as authentication.
        // Some percentage of the repaid principal (right now it is 10%) would be locked
        // in the simplicity covenant, which can be unlocked only with this asset ID.
        // Without that, the indexer wouldn't see an offer.
        protocol_fee_keeper_asset_id,
    };

    // Create an offer with given details. This would create a borrower NFT, which would be sent
    // to the borrower's address, and a lender NFT, which would be locked with a simplicity covenant
    // until the offer is accepted. Locked collateral from the borrower locked to the Lending
    // simplicity covenant.
    let create = setup
        .borrower_session
        .borrower_create_offer(borrow_details, factory)
        .unwrap();

    let mut pset = create.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let creation_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    // Check if indexer is showing our offer.
    let offer = wait_offer(OfferStatus::Pending, None, &setup.indexer_client).await;
    let item = offer;

    // Sync the lender session created during initialization to pick up the pending offer
    setup.lender_session.sync().unwrap();

    // Accept pending offer by its TXID.
    // This would lock the principal with a simplicity covenant, which could be unlocked with the borrower
    // NFT, send a lender NFT to the lender's address and change the offer status of the Lending
    // simplicity covenant to Active.
    // Note that we don't need a borrower to accept.
    let accept = setup
        .lender_session
        .accept_offer(AcceptOfferDetails {
            pending_offer_creation_txid: creation_txid,
            protocol_fee_keeper_asset_id: PROTOCOL_FEE_KEEPER_ASSET_ID,
        })
        .unwrap();

    let mut pset = accept.into_inner();
    setup.lender_signer.sign(&mut pset).unwrap();
    let tx = setup.lender_session.finalize(&mut pset).unwrap();
    let acceptance_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    // Verify the offer status changed to Active in the indexer
    wait_offer(OfferStatus::Active, Some(item.id.clone()), &indexer_client).await;

    // Claim principal as the borrower which would send principal to the borrower's address.
    let claim = setup
        .borrower_session
        .claim_principal(ClaimPrincipalDetails {
            acceptance_txid,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();

    let mut pset = claim.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    // Check if principal present in the wallet
    let balance = setup.borrower_session.wollet().balance().unwrap();
    let principal_balance = balance.get(&principal).copied().unwrap_or(0);
    assert!(
        principal_balance >= 10000,
        "borrower should have received the principal: got {principal_balance}, expected at least 10000"
    );

    // Fund borrower with principal asset for repayment
    fund_wollet(
        &mut setup.borrower_wollet,
        &mut setup.client,
        &setup.env,
        100_000,
        Some(principal),
    );
    setup.borrower_session.sync().unwrap();

    // Fully repay the loan as a borrower.
    // This would send principal to the lender vault, protocol fee keeper vault and return
    // locked collateral to the borrower.
    let covenant_outpoint = lwk_wollet::elements::OutPoint {
        txid: acceptance_txid,
        vout: 0,
    };

    let repay = setup
        .borrower_session
        .fully_repay_loan(RepaymentDetails {
            active_covenant_outpoint: covenant_outpoint,
            // principal 10_000 + 20% interest = 12_000
            current_debt: 12_000,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();

    let mut pset = repay.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let repayment_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);

    // Verify the offer status changed to Repaid in the indexer
    wait_offer(
        OfferStatus::Repaid,
        Some(item.id.clone()),
        &setup.indexer_client,
    )
    .await;

    // Lender claims the principal from the finalized vault after full repayment
    setup.lender_session.sync().unwrap();

    let claim_repayment = setup
        .lender_session
        .lender_final_claim(ClaimRepaymentDetails {
            lending_creation_txid: creation_txid,
            repayment_txid,
            last_debt: 12000,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();

    let mut pset = claim_repayment.into_inner();
    setup.lender_signer.sign(&mut pset).unwrap();
    let tx = setup.lender_session.finalize(&mut pset).unwrap();
    setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.lender_session.sync().unwrap();

    let balance = setup.lender_session.wollet().balance().unwrap();
    let principal_balance = balance.get(&principal).copied().unwrap_or(0);
    assert_eq!(
        principal_balance,
        // starting principal amount + 20% interest rate - 10% from interest for protocol keeper
        11800,
        "lender should have received principal from the finalized vault"
    );
}

#[tokio::test]
async fn test_partial_repayment_flow() {
    let mut setup = LendingSessionTest::initialize().await;
    let indexer_client = setup.indexer_client.clone();

    let principal = setup.principal;
    let collateral = setup.collateral;
    let protocol_fee_keeper_asset_id = setup.protocol_fee_keeper_asset_id;

    // Prepare borrower factory
    let prepared = setup
        .borrower_session
        .borrower_prepare(BorrowerAccountParams {})
        .unwrap();
    let mut pset = prepared.inner().clone();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();
    let transaction = setup.client.get_transaction(txid).unwrap();

    let spk = format!("{:x}", transaction.output[0].script_pubkey);
    let factory = wait_factory(spk, &setup.indexer_client).await;

    // Create the offer: principal 10_000 at 20% interest = total debt 12_000, total protocol
    // fee 200 (10% of the 2_000 interest).
    let borrow_details = OfferDetails {
        principal_asset_id: principal,
        principal_amount: 10_000,
        collateral_asset_id: collateral,
        collateral_amount: 200_000,
        loan_expiration_time: setup.env.elementsd_height() as u32 + 60,
        principal_interest_rate: 2_000,
        protocol_fee_keeper_asset_id,
    };

    let create = setup
        .borrower_session
        .borrower_create_offer(borrow_details, factory)
        .unwrap();
    let mut pset = create.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let creation_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    let item = wait_offer(OfferStatus::Pending, None, &indexer_client).await;

    // Accept the offer as the lender
    setup.lender_session.sync().unwrap();
    let accept = setup
        .lender_session
        .accept_offer(AcceptOfferDetails {
            pending_offer_creation_txid: creation_txid,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let mut pset = accept.into_inner();
    setup.lender_signer.sign(&mut pset).unwrap();
    let tx = setup.lender_session.finalize(&mut pset).unwrap();
    let acceptance_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.lender_session.sync().unwrap();
    // The borrower needs to see the acceptance before claiming the principal
    setup.borrower_session.sync().unwrap();
    wait_offer(OfferStatus::Active, Some(item.id.clone()), &indexer_client).await;

    // Claim the principal so the borrower can repay it
    let claim = setup
        .borrower_session
        .claim_principal(ClaimPrincipalDetails {
            acceptance_txid,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let mut pset = claim.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    // Fund the borrower with principal for the repayments
    fund_wollet(
        &mut setup.borrower_wollet,
        &mut setup.client,
        &setup.env,
        100_000,
        Some(principal),
    );
    setup.borrower_session.sync().unwrap();

    // principal 10_000 + 20% interest = 12_000 total debt
    const TOTAL_DEBT: u64 = 12_000;

    assert!(
        setup
            .borrower_session
            .fully_repay_loan(RepaymentDetails {
                active_covenant_outpoint: lwk_wollet::elements::OutPoint {
                    txid: acceptance_txid,
                    vout: 0,
                },
                current_debt: TOTAL_DEBT + 1,
                protocol_fee_keeper_asset_id,
            })
            .is_err(),
        "fully_repay_loan must reject a debt above the offer total"
    );

    // Partial #1: below the total fee, so the offer is in the NoRepayments phase and this tx
    // creates the lender and protocol fee vaults.
    let partial = setup
        .borrower_session
        .partially_repay_loan(PartialRepaymentDetails {
            active_covenant_outpoint: lwk_wollet::elements::OutPoint {
                txid: acceptance_txid,
                vout: 0,
            },
            current_debt: TOTAL_DEBT,
            amount_to_repay: 500,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let mut pset = partial.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let partial_1_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    // Partial #2: repays the remaining fee (500 + 1_500 = 2_000), so the protocol fee vault
    // reaches its supply goal and finalizes. The offer moves to the RepayingPrincipal phase.
    let partial = setup
        .borrower_session
        .partially_repay_loan(PartialRepaymentDetails {
            active_covenant_outpoint: lwk_wollet::elements::OutPoint {
                txid: partial_1_txid,
                vout: 1,
            },
            current_debt: TOTAL_DEBT - 500,
            amount_to_repay: 1_500,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let mut pset = partial.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let partial_2_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    // Partial #3: principal phase, only the lender vault is supplied.
    let partial = setup
        .borrower_session
        .partially_repay_loan(PartialRepaymentDetails {
            active_covenant_outpoint: lwk_wollet::elements::OutPoint {
                txid: partial_2_txid,
                vout: 1,
            },
            current_debt: 10_000,
            amount_to_repay: 6_000,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let mut pset = partial.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let partial_3_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    let covenant_outpoint = lwk_wollet::elements::OutPoint {
        txid: partial_3_txid,
        vout: 1,
    };

    // Repaying the whole remaining debt through `partially_repay_loan` is rejected: that is a
    // full repayment and must go through `fully_repay_loan`.
    assert!(
        setup
            .borrower_session
            .partially_repay_loan(PartialRepaymentDetails {
                active_covenant_outpoint: covenant_outpoint,
                current_debt: 4_000,
                amount_to_repay: 4_000,
                protocol_fee_keeper_asset_id,
            })
            .is_err(),
        "repaying the full debt via partially_repay_loan must fail"
    );

    // Zero and above-debt amounts are rejected.
    assert!(setup
        .borrower_session
        .partially_repay_loan(PartialRepaymentDetails {
            active_covenant_outpoint: covenant_outpoint,
            current_debt: 4_000,
            amount_to_repay: 0,
            protocol_fee_keeper_asset_id,
        })
        .is_err());
    assert!(setup
        .borrower_session
        .partially_repay_loan(PartialRepaymentDetails {
            active_covenant_outpoint: covenant_outpoint,
            current_debt: 4_000,
            amount_to_repay: 5_000,
            protocol_fee_keeper_asset_id,
        })
        .is_err());

    // A wrong `current_debt` does not match the on-chain covenant script and is rejected.
    assert!(
        setup
            .borrower_session
            .fully_repay_loan(RepaymentDetails {
                active_covenant_outpoint: covenant_outpoint,
                current_debt: 4_001,
                protocol_fee_keeper_asset_id,
            })
            .is_err(),
        "fully_repay_loan must reject a debt that does not match the covenant"
    );

    // Full repayment of the remaining debt
    let repay = setup
        .borrower_session
        .fully_repay_loan(RepaymentDetails {
            active_covenant_outpoint: covenant_outpoint,
            current_debt: 4_000,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let mut pset = repay.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let repayment_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    wait_offer(OfferStatus::Repaid, Some(item.id.clone()), &indexer_client).await;

    // Lender claims the finalized vault
    setup.lender_session.sync().unwrap();
    let claim_repayment = setup
        .lender_session
        .lender_final_claim(ClaimRepaymentDetails {
            lending_creation_txid: creation_txid,
            repayment_txid,
            last_debt: 4_000,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let mut pset = claim_repayment.into_inner();
    setup.lender_signer.sign(&mut pset).unwrap();
    let tx = setup.lender_session.finalize(&mut pset).unwrap();
    setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.lender_session.sync().unwrap();

    // The lender receives principal + interest - protocol fee regardless of how the repayment
    // was split between partial and full transactions.
    let balance = setup.lender_session.wollet().balance().unwrap();
    let principal_balance = balance.get(&principal).copied().unwrap_or(0);
    assert_eq!(
        principal_balance, 11_800,
        "lender should receive principal + interest - protocol fee after a sequence of partial repayments"
    );

    // All the collateral locked at offer creation is returned to the borrower.
    let balance = setup.borrower_session.wollet().balance().unwrap();
    let collateral_balance = balance.get(&collateral).copied().unwrap_or(0);
    assert!(
        collateral_balance >= 500_000,
        "borrower should have all collateral back: got {collateral_balance}, expected at least 500000"
    );
}

#[tokio::test]
async fn test_cancel_offer() {
    let mut setup = LendingSessionTest::initialize().await;
    let principal = setup.principal;
    let collateral = setup.collateral;
    let protocol_fee_keeper_asset_id = setup.protocol_fee_keeper_asset_id;

    let prepared = setup
        .borrower_session
        .borrower_prepare(BorrowerAccountParams {})
        .unwrap();
    let mut pset = prepared.inner().clone();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let txid = setup.client.broadcast(&tx).unwrap();
    let transaction = setup.client.get_transaction(txid).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    let spk = format!("{:x}", transaction.output[0].script_pubkey);
    let factory = wait_factory(spk, &setup.indexer_client).await;

    let borrow_details = OfferDetails {
        principal_asset_id: principal,
        principal_amount: 10_000,
        collateral_asset_id: collateral,
        collateral_amount: 200_000,
        loan_expiration_time: setup.env.elementsd_height() as u32 + 60,
        principal_interest_rate: 2_000,
        protocol_fee_keeper_asset_id,
    };

    let create = setup
        .borrower_session
        .borrower_create_offer(borrow_details, factory)
        .unwrap();
    let mut pset = create.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let creation_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    let item = wait_offer(OfferStatus::Pending, None, &setup.indexer_client).await;

    // Cancel the pending offer
    let cancel = setup
        .borrower_session
        .cancel_offer(CancelOfferDetails {
            creation_txid,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let mut pset = cancel.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    // Verify collateral is back
    let balance = setup.borrower_session.wollet().balance().unwrap();
    let collateral_balance = balance.get(&collateral).copied().unwrap_or(0);
    assert!(
        collateral_balance >= 200_000,
        "borrower should have received collateral back after cancellation"
    );

    // Verify the offer status changed to Cancelled
    wait_offer(
        OfferStatus::Cancelled,
        Some(item.id.clone()),
        &setup.indexer_client,
    )
    .await;
}

#[tokio::test]
async fn test_liquidate_offer() {
    let mut setup = LendingSessionTest::initialize().await;
    let indexer_client = setup.indexer_client.clone();

    let principal = setup.principal;
    let collateral = setup.collateral;
    let protocol_fee_keeper_asset_id = setup.protocol_fee_keeper_asset_id;

    let prepared = setup
        .borrower_session
        .borrower_prepare(BorrowerAccountParams {})
        .unwrap();
    let mut pset = prepared.inner().clone();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let txid = setup.client.broadcast(&tx).unwrap();
    let transaction = setup.client.get_transaction(txid).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    let spk = format!("{:x}", transaction.output[0].script_pubkey);
    let factory = wait_factory(spk, &setup.indexer_client).await;

    let borrow_details = OfferDetails {
        principal_asset_id: principal,
        principal_amount: 10_000,
        collateral_asset_id: collateral,
        collateral_amount: 200_000,
        loan_expiration_time: setup.env.elementsd_height() as u32 + 10,
        principal_interest_rate: 2_000,
        protocol_fee_keeper_asset_id,
    };

    let create = setup
        .borrower_session
        .borrower_create_offer(borrow_details, factory)
        .unwrap();
    let mut pset = create.into_inner();
    setup.borrower_signer.sign(&mut pset).unwrap();
    let tx = setup.borrower_session.finalize(&mut pset).unwrap();
    let creation_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.borrower_session.sync().unwrap();

    let item = wait_offer(OfferStatus::Pending, None, &setup.indexer_client).await;

    // Sync the lender session created during initialization to pick up the pending offer
    setup.lender_session.sync().unwrap();

    let accept = setup
        .lender_session
        .accept_offer(AcceptOfferDetails {
            pending_offer_creation_txid: creation_txid,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let mut pset = accept.into_inner();
    setup.lender_signer.sign(&mut pset).unwrap();
    let tx = setup.lender_session.finalize(&mut pset).unwrap();
    let acceptance_txid = setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.lender_session.sync().unwrap();

    wait_offer(OfferStatus::Active, Some(item.id.clone()), &indexer_client).await;

    let covenant_outpoint = lwk_wollet::elements::OutPoint {
        txid: acceptance_txid,
        vout: 0,
    };

    // liquidate before expiration should fail to broadcast
    setup
        .lender_session
        .liquidate_offer(LiquidateOfferDetails {
            active_covenant_outpoint: covenant_outpoint,
            protocol_fee_keeper_asset_id,
        })
        .err()
        .expect("Liquidation should fail before expiration time");

    // Mine blocks past the expiration height
    setup.env.elementsd_generate(15);
    setup.lender_session.sync().unwrap();

    // Wait for the client to fetch new mined blocks, because we are relying on this info in
    // liquidation method.
    let current_height = setup.env.elementsd_height() as u32;
    for _ in 0..20 {
        let tip = setup.client.tip().unwrap();
        if tip.height == current_height {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }

    let liquidate = setup
        .lender_session
        .liquidate_offer(LiquidateOfferDetails {
            active_covenant_outpoint: covenant_outpoint,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let mut pset = liquidate.into_inner();
    setup.lender_signer.sign(&mut pset).unwrap();
    let tx = setup.lender_session.finalize(&mut pset).unwrap();
    setup.client.broadcast(&tx).unwrap();
    setup.env.elementsd_generate(1);
    setup.lender_session.sync().unwrap();

    // Verify lender received the collateral
    let balance = setup.lender_session.wollet().balance().unwrap();
    let collateral_balance = balance.get(&collateral).copied().unwrap_or(0);
    assert!(
        collateral_balance >= 200_000,
        "lender should have received collateral from liquidation"
    );

    wait_offer(OfferStatus::Liquidated, Some(item.id), &indexer_client).await;
}
