use crate::test_wollet::*;
use elements::bitcoin::bip32::{DerivationPath, Fingerprint};
use elements::bitcoin::hashes::{hash160, Hash};
use lwk_common::Signer;
use lwk_signer::*;
use lwk_test_util::*;
use lwk_wollet::*;
use std::collections::BTreeSet;
use std::str::FromStr;

#[test]
fn test_singlekey() {
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let view_key = "1111111111111111111111111111111111111111111111111111111111111111";
    let sk_a = secp256k1::SecretKey::from_str(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    )
    .unwrap();
    let sk_b = secp256k1::SecretKey::from_str(
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    )
    .unwrap();
    let sk_c = secp256k1::SecretKey::from_str(
        "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
    )
    .unwrap();
    let pk_a = sk_a.public_key(&EC);
    let pk_b = sk_b.public_key(&EC);
    let pk_c = sk_c.public_key(&EC);
    let desc = format!("ct({view_key},elsh(multi(2,{pk_a},{pk_b},{pk_c})))");
    let client = test_client_electrum(&env.electrum_url());
    let mut wallet = TestWollet::new(client, &desc);

    wallet.fund_btc(&env);
    let balance_before = wallet.balance_btc();

    // Send some L-BTC to another address
    let node_addr = env.elementsd_getnewaddress();
    let satoshi = 5000;

    // Create tx
    let mut pset = wallet
        .tx_builder()
        .add_lbtc_recipient(&node_addr, satoshi)
        .unwrap()
        .finish()
        .unwrap();
    pset.inputs_mut()[0].sighash_type =
        Some(elements::EcdsaSighashType::SinglePlusAnyoneCanPay.into());

    // Default options refuse a non-default sighash
    assert!(matches!(
        sign_with_seckey(sk_a, &mut pset),
        Err(SignError::NonDefaultSighash { index: 0, .. })
    ));
    assert!(pset.inputs()[0].partial_sigs.is_empty());

    // Options that allow a different sighash still refuse it
    let mut pset_single = pset.clone();
    pset_single.inputs_mut()[0].sighash_type = Some(elements::EcdsaSighashType::Single.into());
    assert!(matches!(
        sign_with_seckey_with_options(
            sk_a,
            &mut pset_single,
            &SignOptions::allow_sighash_single_anyonecanpay()
        ),
        Err(SignError::NonDefaultSighash { index: 0, .. })
    ));

    // Allowed non-default sighashes are signed
    assert_eq!(
        sign_with_seckey_with_options(
            sk_a,
            &mut pset,
            &SignOptions::allow_sighash_single_anyonecanpay()
        )
        .unwrap(),
        1
    );
    assert_eq!(
        sign_with_seckey_with_options(sk_b, &mut pset, &SignOptions::dangerous_allow_any_sighash())
            .unwrap(),
        1
    );

    // Finalize and send the PSET
    wallet.send(&mut pset);

    let balance_after = wallet.balance_btc();

    assert!(balance_before > balance_after);
}

#[test]
fn test_non_std_legacy_multisig() {
    let env = TestEnvBuilder::from_env().with_esplora().build();

    // Receiver wallet
    let recv_signer = generate_signer();
    let recv_xpub = recv_signer.xpub();
    let recv_desc = format!("ct(elip151,elwpkh({recv_xpub}/*))");
    let recv_client = test_client_electrum(&env.electrum_url());
    let mut recv_wallet = TestWollet::new(recv_client, &recv_desc);
    let recv_addr = recv_wallet.address();
    assert_eq!(recv_wallet.balance_btc(), 0);

    // P2SH 2of3 with 3 single keys blinded in a non standard way

    // 3 single keys
    let wif_aa = "cTJTN1hGHqucsgqmYVbhU3g4eU9g5HzE1sxuSY32M1xap1K4sYHF";
    let wif_bb = "cTsdXxTC346tsb7HaddDzC5dTqAT8XCsdJsacS4N3ak2mCGGZcN5";
    let wif_cc = "cUSohuD7nGJAsVNocmekWLVCHCBEBkRXEjnFnL5hk9XUiPBCLR4d";
    let sk_a = bitcoin::PrivateKey::from_wif(wif_aa).unwrap().inner;
    let sk_b = bitcoin::PrivateKey::from_wif(wif_bb).unwrap().inner;
    let sk_c = bitcoin::PrivateKey::from_wif(wif_cc).unwrap().inner;
    let pk_a = sk_a.public_key(&EC);
    let pk_b = sk_b.public_key(&EC);
    let pk_c = sk_c.public_key(&EC);

    // A temporary descriptor blinding key
    let view_key = "1111111111111111111111111111111111111111111111111111111111111111";
    // P2SH 2of3 with 3 single pubkeys
    let desc = format!("ct({view_key},elsh(multi(2,{pk_a},{pk_b},{pk_c})))");

    // Create the wallet
    let client = test_client_electrum(&env.electrum_url());
    let mut wallet = TestWollet::new(client, &desc);

    // Get an address
    let mut addr = wallet.address();
    // But use another blinding key
    // `elements-cli dumpblindingkey $ADDR` returns 64 hex chars
    let blinding_privkey = secp256k1::SecretKey::from_str(
        "7777777777777777777777777777777777777777777777777777777777777777",
    )
    .unwrap();
    addr.blinding_pubkey = Some(blinding_privkey.public_key(&EC));

    // Fund the address with an asset
    let satoshi = 10_000;
    let asset = env.elementsd_issueasset(satoshi);
    let txid = env.elementsd_sendtoaddress(&addr, satoshi, Some(asset));
    wallet.wait_for_tx_outside_list(&txid);

    // Get external utxo
    let mut utxos = wallet.wollet.unblind_utxos_with(blinding_privkey).unwrap();
    assert_eq!(utxos.len(), 1);
    let external_utxo = utxos.pop().unwrap();

    // Fund with some btc for the fees
    wallet.fund_btc(&env);

    // Create spending tx
    let mut pset = wallet
        .tx_builder()
        .add_external_utxos(vec![external_utxo])
        .unwrap()
        .add_recipient(&recv_addr, satoshi, asset)
        .unwrap()
        .drain_lbtc_wallet()
        .drain_lbtc_to(&recv_addr)
        .unwrap()
        .finish()
        .unwrap();

    sign_with_seckey(sk_a, &mut pset).unwrap();
    sign_with_seckey(sk_b, &mut pset).unwrap();
    wallet.send(&mut pset);
    recv_wallet.sync();

    // Check receiver balance
    assert_eq!(recv_wallet.balance(&asset), 10_000);
    assert!(recv_wallet.balance_btc() > 0);
    assert_eq!(wallet.balance_btc(), 0);
}

#[test]
fn test_miniscript_and_threshold() {
    let env = TestEnvBuilder::from_env().with_electrum().build();

    let s1 = generate_signer();
    let s2 = generate_signer();
    let s3 = generate_signer();
    let bip = lwk_common::Bip::Bip87;
    let is_mainnet = false;
    let xpub1 = s1.keyorigin_xpub(bip, is_mainnet).unwrap();
    let xpub2 = s2.keyorigin_xpub(bip, is_mainnet).unwrap();
    let xpub3 = s3.keyorigin_xpub(bip, is_mainnet).unwrap();

    let wif_aa = "cTJTN1hGHqucsgqmYVbhU3g4eU9g5HzE1sxuSY32M1xap1K4sYHF";
    let sk_a = bitcoin::PrivateKey::from_wif(wif_aa).unwrap().inner;
    let pk_a = sk_a.public_key(&EC);

    let view_key = "1111111111111111111111111111111111111111111111111111111111111111";
    let desc = format!(
        "ct({view_key},elwsh(and_v(v:pk({pk_a}),multi(2,{xpub1}/0/*,{xpub2}/0/*,{xpub3}/0/*))))"
    );

    // Create the wallet
    let client = test_client_electrum(&env.electrum_url());
    let mut wallet = TestWollet::new(client, &desc);

    let policy_asset = wallet.policy_asset();
    wallet.fund_btc(&env);
    let balance_before = wallet.balance_btc();
    assert!(balance_before > 0);

    let satoshi = 10_000;
    let node_addr = env.elementsd_getnewaddress();
    let mut pset = wallet
        .tx_builder()
        .add_lbtc_recipient(&node_addr, satoshi)
        .unwrap()
        .finish()
        .unwrap();

    let details = wallet.wollet.get_details(&pset).unwrap();
    let fee = details.fees_in(&policy_asset);
    wallet.sign(&s1, &mut pset);
    wallet.sign(&s2, &mut pset);
    sign_with_seckey(sk_a, &mut pset).unwrap();

    wallet.send(&mut pset);
    let balance_after = wallet.balance_btc();
    assert_eq!(balance_after, balance_before - satoshi - fee);
}

#[test]
fn test_multipath_single_key() {
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let view_key = generate_view_key();
    let satoshi = 10_000;

    let signer_a = generate_signer();
    let xpub_a = signer_a
        .keyorigin_xpub(lwk_common::Bip::Bip87, false)
        .unwrap();
    let fp_a = signer_a.fingerprint();

    // Single key without origin
    let wif = "cTJTN1hGHqucsgqmYVbhU3g4eU9g5HzE1sxuSY32M1xap1K4sYHF";
    let sk = bitcoin::PrivateKey::from_wif(wif).unwrap().inner;
    let pk = sk.public_key(&EC);
    // Without origin miniscript hashes the key itself
    let h = hash160::Hash::hash(&pk.serialize()).to_byte_array();
    let fp_pk = Fingerprint::from([h[0], h[1], h[2], h[3]]);

    // Single key with origin
    let signer_b = generate_signer();
    let fp_b = signer_b.fingerprint();

    for origin in [None, Some("87h/1h/0h/0/1"), Some("87h/1h/0h/0h/1h")] {
        let (key, fp_p) = match origin {
            Some(path) => {
                let der_path = DerivationPath::from_str(&format!("m/{path}")).unwrap();
                let pk_b = signer_b.derive_xpub(&der_path).unwrap().public_key;
                (format!("[{fp_b}/{path}]{pk_b}"), fp_b)
            }
            None => (pk.to_string(), fp_pk),
        };

        let desc = format!("ct({view_key},elwsh(multi(2,{key},{xpub_a}/<0;1>/*)))");
        let client = test_client_electrum(&env.electrum_url());
        let mut wallet = TestWollet::new(client, &desc);
        let lbtc = wallet.policy_asset();

        wallet.fund_btc(&env);
        let balance_before = wallet.balance_btc();

        let node_addr = env.elementsd_getnewaddress();
        let mut pset = wallet
            .tx_builder()
            .add_lbtc_recipient(&node_addr, satoshi)
            .unwrap()
            .finish()
            .unwrap();

        let details = wallet.wollet.get_details(&pset).unwrap();
        let fee = details.fees_in(&lbtc);
        // Change is recognized
        assert_eq!(details.balances()[&lbtc], -((satoshi + fee) as i64));
        assert_eq!(details.fingerprints_missing(), BTreeSet::from([fp_a, fp_p]));

        wallet.sign(&signer_a, &mut pset);
        if origin.is_some() {
            wallet.sign(&signer_b, &mut pset);
        } else {
            sign_with_seckey(sk, &mut pset).unwrap();
        }
        let details = wallet.wollet.get_details(&pset).unwrap();
        assert_eq!(details.fingerprints_has(), BTreeSet::from([fp_a, fp_p]));

        wallet.send(&mut pset);
        // Change on the internal chain is found
        assert_eq!(wallet.balance_btc(), balance_before - satoshi - fee);
    }
}
