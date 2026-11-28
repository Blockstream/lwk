use crate::test_wollet::*;
use lwk_test_util::*;
use lwk_wollet::*;

#[test]
fn test_build_tx() {
    let env = TestEnvBuilder::from_env().with_electrum().build();

    let s = generate_signer();
    let view_key = generate_view_key();
    let desc = format!("ct({view_key},elwpkh({}/*))", s.xpub());

    let client = test_client_electrum(&env.electrum_url());
    let mut w = TestWollet::new(client, &desc);

    let txid1 = w.fund_btc(&env);
    let lbtc = w.policy_asset();
    assert_eq!(w.wollet.all_unblinded().len(), 1);

    let node_addr = env.elementsd_getnewaddress();
    let buildtx = w
        .tx_builder()
        .add_recipient(&node_addr, 10_000, lbtc)
        .unwrap()
        .build()
        .unwrap();

    // Generate an update that allows us to persist the blinders
    let update = buildtx.update(&w.wollet).unwrap();
    w.wollet.apply_update(update).unwrap();

    // all_unblinded returns the new blinders even now
    let txid2 = buildtx.pset().extract_tx().unwrap().txid();
    let unblinded = w.wollet.all_unblinded();
    assert_eq!(unblinded.len(), 3);
    assert_eq!(unblinded.keys().filter(|op| op.txid == txid1).count(), 1);
    assert_eq!(unblinded.keys().filter(|op| op.txid == txid2).count(), 2);

    let mut pset = buildtx.pset().clone();
    w.sign(&s, &mut pset);
    let txid = w.send(&mut pset);
    let tx = w
        .wollet
        .tx_details(&txid, &TxOpt::default())
        .unwrap()
        .unwrap();
    // sent output
    assert!(tx.outputs()[0].unblinded().is_some());
    assert!(!tx.outputs()[0].is_explicit());
    // change
    assert!(tx.outputs()[1].unblinded().is_some());
    assert!(!tx.outputs()[1].is_explicit());
    // fee
    assert!(tx.outputs()[2].unblinded().is_some());
    assert!(tx.outputs()[2].is_explicit());
}

/// Two wallets swap L-BTC for an asset. Alice blinds the output funded by her input and hands
/// the PSET over; Bob's wallet completes the blinding knowing only the secrets of its own coin.
#[test]
fn test_blind_last_after_counterparty() {
    use elements::pset::{Input, Output, PartiallySignedTransaction};
    use std::collections::HashMap;

    const FEE: u64 = 1_000;
    let env = TestEnvBuilder::from_env().with_electrum().build();

    let signer_a = generate_signer();
    let desc_a = format!("ct({},elwpkh({}/*))", generate_view_key(), signer_a.xpub());
    let mut wa = TestWollet::new(test_client_electrum(&env.electrum_url()), &desc_a);

    let signer_b = generate_signer();
    let desc_b = format!("ct({},elwpkh({}/*))", generate_view_key(), signer_b.xpub());
    let mut wb = TestWollet::new(test_client_electrum(&env.electrum_url()), &desc_b);

    wa.fund_btc(&env);
    let asset = wb.fund_asset(&env);
    let lbtc = wa.policy_asset();

    let utxo_a = wa.wollet.utxos().unwrap().pop().unwrap();
    let utxo_b = wb.wollet.utxos().unwrap().pop().unwrap();
    let sats = utxo_a.unblinded.value - FEE;
    let units = utxo_b.unblinded.value;

    let mut pset = PartiallySignedTransaction::new_v2();
    for (w, utxo) in [(&mut wa, &utxo_a), (&mut wb, &utxo_b)] {
        let mut input = Input::from_prevout(utxo.outpoint);
        input.witness_utxo = Some(w.make_external(utxo).txout);
        pset.add_input(input);
    }
    // Each output is blinded by the party that funds it: L-BTC to Bob, the asset to Alice
    let recipients = [(wb.address(), sats, lbtc), (wa.address(), units, asset)];
    for (blinder, (address, amount, asset)) in recipients.into_iter().enumerate() {
        let blinding_key = address.blinding_pubkey.map(Into::into);
        let mut output = Output::new_explicit(address.script_pubkey(), amount, asset, blinding_key);
        output.blinder_index = Some(blinder as u32);
        pset.add_output(output);
    }
    pset.add_output(Output::new_explicit(Default::default(), FEE, lbtc, None));

    // A wallet with no coin in the PSET has nothing to blind with
    let desc_c = format!(
        "ct({},elwpkh({}/*))",
        generate_view_key(),
        generate_signer().xpub()
    );
    let wc = WolletBuilder::new(Network::default_regtest(), desc_c.parse().unwrap())
        .build()
        .unwrap();
    assert!(wc.blind_last(&mut pset.clone()).is_err());

    // Alice is not the last blinder
    let secrets_a = HashMap::from([(0, utxo_a.unblinded)]);
    pset.blind_non_last(&mut rand::thread_rng(), &EC, &secrets_a)
        .unwrap();
    assert!(pset.outputs()[0].value_rangeproof.is_some());
    assert!(pset.outputs()[1].value_rangeproof.is_none());

    // Bob receives the PSET and completes it
    let mut pset = pset_rt(&pset);
    wb.wollet.blind_last(&mut pset).unwrap();
    assert!(pset.outputs()[1].value_rangeproof.is_some());

    wa.wollet.add_details(&mut pset).unwrap();
    wb.wollet.add_details(&mut pset).unwrap();
    wa.sign(&signer_a, &mut pset);
    wb.sign(&signer_b, &mut pset);
    wa.send(&mut pset);
    wb.sync();

    assert_eq!(wa.balance(&asset), units);
    assert_eq!(wa.balance(&lbtc), 0);
    assert_eq!(wb.balance(&lbtc), sats);
    assert_eq!(wb.balance(&asset), 0);
}
