use super::setup::*;

#[tokio::test]
async fn test_borrow_flow() {
    let mut env = LendingSessionTest::initialize().await;
    let indexer_client = env.indexer_client.clone();

    let principal = env.principal;
    let collateral = env.collateral;
    let protocol_fee_keeper_asset_id = env.protocol_fee_keeper_asset_id;

    // Prepare borrower for offer creation
    // This would create a 'Factory' simplicity covenant as a standalone asset,
    // which would ensure that offers would be created properly, eliminating the risk of locking coins.
    let prepared = env
        .borrower_session
        .borrower_prepare(BorrowerAccountParams {})
        .unwrap();
    let txid = env.complete_borrower(prepared.inner().clone());
    let transaction = env.client.get_transaction(txid).unwrap();

    // Check if indexer is showing our factory by script_pubkey
    let spk = format!("{:x}", transaction.output[0].script_pubkey);
    let factory = wait_factory(spk, &env.indexer_client).await;

    // Create borrow details
    let borrow_details = OfferDetails {
        principal_asset_id: principal,
        principal_amount: 10_000,
        collateral_asset_id: collateral,
        collateral_amount: 200_000,
        // 60 blocks after the current one
        loan_expiration_time: env.env.elementsd_height() as u32 + 60,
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
    let create = env
        .borrower_session
        .borrower_create_offer(borrow_details, factory)
        .unwrap();

    let creation_txid = env.complete_borrower(create.into_inner());

    // Check if indexer is showing our offer.
    let offer = wait_offer(OfferStatus::Pending, None, &env.indexer_client).await;
    let item = offer;

    // Sync the lender session created during initialization to pick up the pending offer
    env.lender_session.sync().unwrap();

    // Accept pending offer by its TXID.
    // This would lock the principal with a simplicity covenant, which could be unlocked with the borrower
    // NFT, send a lender NFT to the lender's address and change the offer status of the Lending
    // simplicity covenant to Active.
    // Note that we don't need a borrower to accept.
    let accept = env
        .lender_session
        .accept_offer(AcceptOfferDetails {
            pending_offer_creation_txid: creation_txid,
            protocol_fee_keeper_asset_id: PROTOCOL_FEE_KEEPER_ASSET_ID,
        })
        .unwrap();

    let acceptance_txid = env.complete_lender(accept.into_inner());
    env.borrower_session.sync().unwrap();

    // Verify the offer status changed to Active in the indexer
    wait_offer(OfferStatus::Active, Some(item.id.clone()), &indexer_client).await;

    // Claim principal as the borrower which would send principal to the borrower's address.
    let claim = env
        .borrower_session
        .claim_principal(ClaimPrincipalDetails {
            acceptance_txid,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();

    env.complete_borrower(claim.into_inner());

    // Check if principal present in the wallet
    assert!(env.borrower_balance(principal) >= 10000);

    // Fund borrower with principal asset for repayment
    fund_wollet(
        &mut env.borrower_wollet,
        &mut env.client,
        &env.env,
        100_000,
        Some(principal),
    );
    env.borrower_session.sync().unwrap();

    // Fully repay the loan as a borrower.
    // This would send principal to the lender vault, protocol fee keeper vault and return
    // locked collateral to the borrower.
    let covenant_outpoint = lwk_wollet::elements::OutPoint {
        txid: acceptance_txid,
        vout: 0,
    };

    let repay = env
        .borrower_session
        .fully_repay_loan(RepaymentDetails {
            active_covenant_outpoint: covenant_outpoint,
            // principal 10_000 + 20% interest = 12_000
            current_debt: 12_000,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();

    let repayment_txid = env.complete_borrower(repay.into_inner());

    // Verify the offer status changed to Repaid in the indexer
    wait_offer(
        OfferStatus::Repaid,
        Some(item.id.clone()),
        &env.indexer_client,
    )
    .await;

    // Lender claims the principal from the finalized vault after full repayment
    env.lender_session.sync().unwrap();

    let claim_repayment = env
        .lender_session
        .lender_final_claim(ClaimRepaymentDetails {
            lending_creation_txid: creation_txid,
            repayment_txid,
            last_debt: 12000,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();

    env.complete_lender(claim_repayment.into_inner());

    // starting principal amount + 20% interest rate - 10% from interest for protocol keeper
    assert_eq!(env.lender_balance(principal), 11800);
}

#[tokio::test]
async fn test_cancel_offer() {
    let mut env = LendingSessionTest::initialize().await;
    let principal = env.principal;
    let collateral = env.collateral;
    let protocol_fee_keeper_asset_id = env.protocol_fee_keeper_asset_id;

    let prepared = env
        .borrower_session
        .borrower_prepare(BorrowerAccountParams {})
        .unwrap();
    let txid = env.complete_borrower(prepared.inner().clone());
    let transaction = env.client.get_transaction(txid).unwrap();

    let spk = format!("{:x}", transaction.output[0].script_pubkey);
    let factory = wait_factory(spk, &env.indexer_client).await;

    let borrow_details = OfferDetails {
        principal_asset_id: principal,
        principal_amount: 10_000,
        collateral_asset_id: collateral,
        collateral_amount: 200_000,
        loan_expiration_time: env.env.elementsd_height() as u32 + 60,
        principal_interest_rate: 2_000,
        protocol_fee_keeper_asset_id,
    };

    let create = env
        .borrower_session
        .borrower_create_offer(borrow_details, factory)
        .unwrap();
    let creation_txid = env.complete_borrower(create.into_inner());

    let item = wait_offer(OfferStatus::Pending, None, &env.indexer_client).await;

    // Cancel the pending offer
    let cancel = env
        .borrower_session
        .cancel_offer(CancelOfferDetails {
            creation_txid,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    env.complete_borrower(cancel.into_inner());

    // Verify collateral is back
    assert!(env.borrower_balance(collateral) >= INITIAL_COLLATERAL);

    // Verify the offer status changed to Cancelled
    wait_offer(
        OfferStatus::Cancelled,
        Some(item.id.clone()),
        &env.indexer_client,
    )
    .await;
}

#[tokio::test]
async fn test_liquidate_offer() {
    let mut env = LendingSessionTest::initialize().await;
    let indexer_client = env.indexer_client.clone();

    let principal = env.principal;
    let collateral = env.collateral;
    let protocol_fee_keeper_asset_id = env.protocol_fee_keeper_asset_id;

    let prepared = env
        .borrower_session
        .borrower_prepare(BorrowerAccountParams {})
        .unwrap();
    let txid = env.complete_borrower(prepared.inner().clone());
    let transaction = env.client.get_transaction(txid).unwrap();

    let spk = format!("{:x}", transaction.output[0].script_pubkey);
    let factory = wait_factory(spk, &env.indexer_client).await;

    let borrow_details = OfferDetails {
        principal_asset_id: principal,
        principal_amount: 10_000,
        collateral_asset_id: collateral,
        collateral_amount: 200_000,
        loan_expiration_time: env.env.elementsd_height() as u32 + 10,
        principal_interest_rate: 2_000,
        protocol_fee_keeper_asset_id,
    };

    let create = env
        .borrower_session
        .borrower_create_offer(borrow_details, factory)
        .unwrap();
    let creation_txid = env.complete_borrower(create.into_inner());

    let item = wait_offer(OfferStatus::Pending, None, &env.indexer_client).await;

    // Sync the lender session created during initialization to pick up the pending offer
    env.lender_session.sync().unwrap();

    let accept = env
        .lender_session
        .accept_offer(AcceptOfferDetails {
            pending_offer_creation_txid: creation_txid,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    let acceptance_txid = env.complete_lender(accept.into_inner());

    wait_offer(OfferStatus::Active, Some(item.id.clone()), &indexer_client).await;

    let covenant_outpoint = lwk_wollet::elements::OutPoint {
        txid: acceptance_txid,
        vout: 0,
    };

    // liquidate before expiration should fail to broadcast
    env.lender_session
        .liquidate_offer(LiquidateOfferDetails {
            active_covenant_outpoint: covenant_outpoint,
            protocol_fee_keeper_asset_id,
        })
        .err()
        .expect("Liquidation should fail before expiration time");

    // Mine blocks past the expiration height
    env.env.elementsd_generate(15);
    env.lender_session.sync().unwrap();

    // Wait for the client to fetch new mined blocks, because we are relying on this info in
    // liquidation method.
    let current_height = env.env.elementsd_height() as u32;
    for _ in 0..20 {
        let tip = env.client.tip().unwrap();
        if tip.height == current_height {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }

    let liquidate = env
        .lender_session
        .liquidate_offer(LiquidateOfferDetails {
            active_covenant_outpoint: covenant_outpoint,
            protocol_fee_keeper_asset_id,
        })
        .unwrap();
    env.complete_lender(liquidate.into_inner());

    // Verify lender received the collateral
    assert!(env.lender_balance(collateral) >= 200_000);

    wait_offer(OfferStatus::Liquidated, Some(item.id), &indexer_client).await;
}
