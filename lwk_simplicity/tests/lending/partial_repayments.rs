use super::setup::*;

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
    let txid = setup.complete_borrower(prepared.inner().clone());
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
    let creation_txid = setup.complete_borrower(create.into_inner());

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
    let acceptance_txid = setup.complete_lender(accept.into_inner());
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
    setup.complete_borrower(claim.into_inner());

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

    assert!(setup
        .borrower_session
        .fully_repay_loan(RepaymentDetails {
            active_covenant_outpoint: lwk_wollet::elements::OutPoint {
                txid: acceptance_txid,
                vout: 0,
            },
            current_debt: TOTAL_DEBT + 1,
            protocol_fee_keeper_asset_id,
        })
        .is_err());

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
    let partial_1_txid = setup.complete_borrower(partial.into_inner());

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
    let partial_2_txid = setup.complete_borrower(partial.into_inner());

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
    let partial_3_txid = setup.complete_borrower(partial.into_inner());

    let covenant_outpoint = lwk_wollet::elements::OutPoint {
        txid: partial_3_txid,
        vout: 1,
    };

    // Repaying the whole remaining debt through `partially_repay_loan` is rejected: that is a
    // full repayment and must go through `fully_repay_loan`.
    let mut details = PartialRepaymentDetails {
        active_covenant_outpoint: covenant_outpoint,
        current_debt: 4_000,
        amount_to_repay: 4_000,
        protocol_fee_keeper_asset_id,
    };
    assert!(setup
        .borrower_session
        .partially_repay_loan(details.clone())
        .is_err());

    // Zero and above-debt amounts are rejected.
    details.amount_to_repay = 0;
    assert!(setup
        .borrower_session
        .partially_repay_loan(details.clone())
        .is_err());
    details.amount_to_repay = 5_000;
    assert!(setup
        .borrower_session
        .partially_repay_loan(details)
        .is_err());

    // A wrong `current_debt` does not match the on-chain covenant script and is rejected.
    let mut repayment = RepaymentDetails {
        active_covenant_outpoint: covenant_outpoint,
        current_debt: 4_001,
        protocol_fee_keeper_asset_id,
    };
    assert!(setup
        .borrower_session
        .fully_repay_loan(repayment.clone())
        .is_err());

    // Full repayment of the remaining debt
    repayment.current_debt = 4_000;
    let repay = setup.borrower_session.fully_repay_loan(repayment).unwrap();
    let repayment_txid = setup.complete_borrower(repay.into_inner());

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
    setup.complete_lender(claim_repayment.into_inner());

    // The lender receives principal + interest - protocol fee regardless of how the repayment
    // was split between partial and full transactions.
    assert_eq!(setup.lender_balance(principal), 11_800);

    // All the collateral locked at offer creation is returned to the borrower.
    assert!(setup.borrower_balance(collateral) >= INITIAL_COLLATERAL);
}
