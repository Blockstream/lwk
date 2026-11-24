use std::collections::BTreeSet;
use std::str::FromStr;

use elements::bitcoin::bip32::Fingerprint;
use elements::bitcoin::hashes::{hash160, Hash};
use elements::bitcoin::PrivateKey;
use elements_miniscript::{
    bitcoin::bip32::DerivationPath, ConfidentialDescriptor, DescriptorPublicKey,
};
use lwk_common::{singlesig_desc, Signer, Singlesig};
use lwk_jade::{
    register_multisig::{GetRegisteredMultisigParams, JadeDescriptor, RegisterMultisigParams},
    TestJadeEmulator,
};
use lwk_signer::{sign_with_seckey, AnySigner, SignerError};
use lwk_test_util::{generate_view_key, init_logging, TestEnv, TestEnvBuilder, TEST_MNEMONIC};
use lwk_wollet::{WolletDescriptor, EC};

use crate::test_wollet::{generate_signer, multisig_desc, test_client_electrum, TestWollet};

pub fn jade_setup(mnemonic: &str) -> TestJadeEmulator {
    let mut test_jade_emul = TestJadeEmulator::new();
    test_jade_emul.set_debug_mnemonic(mnemonic);
    test_jade_emul
}

fn roundtrip(
    env: &TestEnv,
    signers: &[&AnySigner],
    variant: Option<lwk_common::Singlesig>,
    threshold: Option<usize>,
) {
    let desc_str = match signers.len() {
        1 => singlesig_desc(
            signers[0],
            variant.unwrap(),
            lwk_common::DescriptorBlindingKey::Slip77,
        )
        .unwrap(),
        _ => {
            let desc = multisig_desc(signers, threshold.unwrap());
            register_multisig(signers, "custody", &desc);
            desc
        }
    };
    let client = test_client_electrum(&env.electrum_url());
    let opt = crate::test_wollet::TestWolletOpt {
        network: Some(env.elementsd_network()),
        ..Default::default()
    };
    let mut wallet = TestWollet::with_opt(client, &desc_str, &opt);

    wallet.fund_btc(env);

    let node_address = env.elementsd_getnewaddress();
    wallet.send_btc(signers, None, Some((node_address, 10_000)));

    let contract = "{\"entity\":{\"domain\":\"test.com\"},\"issuer_pubkey\":\"0337cceec0beea0232ebe14cba0197a9fbd45fcf2ec946749de920e71434c2b904\",\"name\":\"Test\",\"precision\":2,\"ticker\":\"TEST\",\"version\":0}";
    let (asset, _token) = wallet.issueasset(signers, 10_000, 1, Some(contract), None);
    wallet.reissueasset(signers, 10, &asset, None);
    wallet.burnasset(signers, 10, &asset, None);
    let node_address = env.elementsd_getnewaddress();
    wallet.send_asset(signers, &node_address, &asset, None);
    let node_address1 = env.elementsd_getnewaddress();
    let node_address2 = env.elementsd_getnewaddress();
    wallet.send_many(
        signers,
        &node_address1,
        &asset,
        &node_address2,
        &wallet.policy_asset(),
        None,
    );
}

fn emul_roundtrip_singlesig(variant: Singlesig) {
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let jade_init = jade_setup(TEST_MNEMONIC);
    let xpub_identifier = jade_init.jade.identifier().unwrap();
    let signers = &[&AnySigner::Jade(jade_init.jade, xpub_identifier)];
    roundtrip(&env, signers, Some(variant), None);
}

fn emul_roundtrip_multisig(threshold: usize) {
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let jade_init = jade_setup(TEST_MNEMONIC);
    let sw_signer = generate_signer();
    let xpub_identifier = jade_init.jade.identifier().unwrap();
    let signers = &[
        &AnySigner::Jade(jade_init.jade, xpub_identifier),
        &AnySigner::Software(sw_signer),
    ];
    roundtrip(&env, signers, None, Some(threshold));
}

fn sign_explicit_jade_input(env: &TestEnv, signer: &AnySigner) {
    let desc_str = singlesig_desc(
        signer,
        Singlesig::Wpkh,
        lwk_common::DescriptorBlindingKey::Slip77,
    )
    .unwrap();
    let client = test_client_electrum(&env.electrum_url());
    let mut wallet = TestWollet::new(client, &desc_str);

    wallet.fund_explicit(env, 100_000, None, None);
    let explicit_utxos = wallet.wollet.explicit_utxos().unwrap();
    assert_eq!(explicit_utxos.len(), 1);
    let external_utxo = explicit_utxos[0].clone();

    let node_address = env.elementsd_getnewaddress();
    let mut pset = wallet
        .tx_builder()
        .add_lbtc_recipient(&node_address, 10_000)
        .unwrap()
        .add_external_utxos(vec![external_utxo])
        .unwrap()
        .finish()
        .unwrap();

    let sigs_added_or_overwritten = signer.sign(&mut pset).unwrap();
    assert!(sigs_added_or_overwritten > 0);

    let txid = wallet.send(&mut pset);
    assert!(wallet.wollet.transaction(&txid).unwrap().is_some());
}

fn sign_explicit_jade_output(env: &TestEnv, signer: &AnySigner) {
    let desc_str = singlesig_desc(
        signer,
        Singlesig::Wpkh,
        lwk_common::DescriptorBlindingKey::Slip77,
    )
    .unwrap();
    let client = test_client_electrum(&env.electrum_url());
    let mut wallet = TestWollet::new(client, &desc_str);

    wallet.fund_btc(env);

    let mut explicit_address = env.elementsd_getnewaddress();
    explicit_address.blinding_pubkey = None;
    let mut pset = wallet
        .tx_builder()
        .add_explicit_recipient(&explicit_address, 10_000, wallet.policy_asset())
        .unwrap()
        .finish()
        .unwrap();

    let sigs_added_or_overwritten = signer.sign(&mut pset).unwrap();
    assert!(sigs_added_or_overwritten > 0);

    let txid = wallet.send(&mut pset);
    assert!(wallet.wollet.transaction(&txid).unwrap().is_some());
}

fn sign_mixed_jade_input(env: &TestEnv, signer: &AnySigner) {
    let jade_desc_str = singlesig_desc(
        signer,
        Singlesig::Wpkh,
        lwk_common::DescriptorBlindingKey::Slip77,
    )
    .unwrap();
    let sw_signer = AnySigner::Software(generate_signer());
    let sw_desc_str = singlesig_desc(
        &sw_signer,
        Singlesig::Wpkh,
        lwk_common::DescriptorBlindingKey::Slip77,
    )
    .unwrap();
    let client = test_client_electrum(&env.electrum_url());
    let mut jade_wallet = TestWollet::new(client, &jade_desc_str);
    let client = test_client_electrum(&env.electrum_url());
    let mut sw_wallet = TestWollet::new(client, &sw_desc_str);

    jade_wallet.fund_btc(env);
    sw_wallet.fund_btc(env);
    let utxo = sw_wallet.wollet.utxos().unwrap()[0].clone();
    let external_utxo = sw_wallet.make_external(&utxo);
    let jade_utxo = jade_wallet.wollet.utxos().unwrap()[0].outpoint;

    let node_address = env.elementsd_getnewaddress();
    // Select the jade utxo explicitly, so that jade has an input to sign.
    let mut pset = jade_wallet
        .tx_builder()
        .add_lbtc_recipient(&node_address, 110_000)
        .unwrap()
        .add_external_utxos(vec![external_utxo])
        .unwrap()
        .set_wallet_utxos(vec![jade_utxo])
        .finish()
        .unwrap();

    sw_wallet.wollet.add_details(&mut pset).unwrap();

    let sw_fingerprint = sw_signer.fingerprint().unwrap();
    let jade_sigs = signer.sign(&mut pset).unwrap();
    assert!(jade_sigs > 0);
    assert!(pset.inputs().iter().all(|input| {
        !input
            .bip32_derivation
            .values()
            .any(|(fingerprint, _)| fingerprint == &sw_fingerprint)
            || input.partial_sigs.is_empty()
    }));
    let sw_sigs = sw_signer.sign(&mut pset).unwrap();
    assert!(sw_sigs > 0);

    let txid = jade_wallet.send(&mut pset);
    assert!(jade_wallet.wollet.transaction(&txid).unwrap().is_some());
}

fn reject_duplicate_jade_derivations(env: &TestEnv, signer: &AnySigner) {
    let fingerprint = signer.fingerprint().unwrap();
    let xpubs = ["48h/1h/0h/2h", "48h/1h/1h/2h"]
        .into_iter()
        .map(|path_str| {
            let path = DerivationPath::from_str(&format!("m/{path_str}")).unwrap();
            let xpub = signer.derive_xpub(&path).unwrap();
            (Some((fingerprint, path)), xpub)
        })
        .collect();

    let desc = lwk_common::multisig_desc(
        2,
        xpubs,
        lwk_common::Multisig::Wsh,
        lwk_common::DescriptorBlindingKey::Slip77Rand,
    )
    .unwrap();

    register_multisig(&[signer], "dupejade", &desc);
    let client = test_client_electrum(&env.electrum_url());
    let mut wallet = TestWollet::new(client, &desc);

    wallet.fund_btc(env);
    let node_address = env.elementsd_getnewaddress();
    let mut pset = wallet
        .tx_builder()
        .add_lbtc_recipient(&node_address, 10_000)
        .unwrap()
        .finish()
        .unwrap();

    let err = signer.sign(&mut pset).unwrap_err();
    assert!(matches!(
        err,
        SignerError::JadeError(lwk_jade::Error::MultipleBip32DerivationsInput(0))
    ));
}

#[test]
fn emul_roundtrip_wpkh() {
    emul_roundtrip_singlesig(Singlesig::Wpkh);
}

#[test]
fn emul_roundtrip_shwpkh() {
    emul_roundtrip_singlesig(Singlesig::ShWpkh);
}

#[test]
fn emul_roundtrip_2of2() {
    emul_roundtrip_multisig(2);
}

#[test]
fn emul_roundtrip_tr() {
    emul_roundtrip_singlesig(Singlesig::Tr);
}

#[test]
fn jade_slip77() {
    init_logging();
    let jade_init = jade_setup(TEST_MNEMONIC);

    let script_variant = lwk_common::Singlesig::Wpkh;
    let blinding_variant = lwk_common::DescriptorBlindingKey::Slip77;
    let desc_str =
        lwk_common::singlesig_desc(&jade_init.jade, script_variant, blinding_variant).unwrap();
    assert!(desc_str.contains(lwk_test_util::TEST_MNEMONIC_SLIP77))
}

#[test]
fn emul_explicit() {
    init_logging();
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let jade = jade_setup(TEST_MNEMONIC);
    let id = jade.jade.identifier().unwrap();
    let jade_signer = AnySigner::Jade(jade.jade, id);

    sign_explicit_jade_input(&env, &jade_signer);
    sign_explicit_jade_output(&env, &jade_signer);
    sign_mixed_jade_input(&env, &jade_signer);
    reject_duplicate_jade_derivations(&env, &jade_signer);
}

fn multi_multisig(env: &TestEnv, jade_signer: &AnySigner) {
    // Signers: jade, sw1, sw2
    let sw_signer1 = AnySigner::Software(generate_signer());
    let sw_signer2 = AnySigner::Software(generate_signer());

    // Wallet multi1
    let signers_m1 = &[jade_signer, &sw_signer1];
    let desc = multisig_desc(signers_m1, 2);
    register_multisig(signers_m1, "multi1", &desc);
    let client = test_client_electrum(&env.electrum_url());
    let mut w1 = TestWollet::new(client, &desc);

    // Wallet multi2
    let signers_m2 = &[jade_signer, &sw_signer2];
    let desc = multisig_desc(signers_m2, 2);
    register_multisig(signers_m2, "multi2", &desc);
    let client = test_client_electrum(&env.electrum_url());
    let mut w2 = TestWollet::new(client, &desc);

    // Jade has now 2 registered multisigs

    // Fund multi1
    w1.fund_btc(env);

    // Spend from multi1 (with change)
    let node_address = env.elementsd_getnewaddress();
    w1.send_btc(signers_m1, None, Some((node_address, 10_000)));

    // Spend from multi1 to a change address of multi2 (with change)
    // (Jade shows both "change" outputs in this case)
    let w2_address = w2.wollet.change(None).unwrap().address().clone();

    let mut pset = w1
        .tx_builder()
        .add_lbtc_recipient(&w2_address, 10_000)
        .unwrap()
        .finish()
        .unwrap();

    w2.wollet.add_details(&mut pset).unwrap();
    for signer in signers_m1 {
        w1.sign(signer, &mut pset);
    }
    w1.send(&mut pset);
    w2.sync();
    assert!(w2.balance(&w2.policy_asset()) > 0);

    // Spend from multi2
    let node_address = env.elementsd_getnewaddress();
    w2.send_btc(signers_m2, None, Some((node_address, 1_000)));
}

#[test]
fn sign_vs_sign_psbt() {
    init_logging();
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let jade_init = jade_setup(TEST_MNEMONIC);
    let id = jade_init.jade.identifier().unwrap();
    let jade_signer = AnySigner::Jade(jade_init.jade, id);

    let desc_str = singlesig_desc(
        &jade_signer,
        Singlesig::Wpkh,
        lwk_common::DescriptorBlindingKey::Slip77,
    )
    .unwrap();
    let client = test_client_electrum(&env.electrum_url());
    let mut wallet = TestWollet::new(client, &desc_str);

    wallet.fund_btc(&env);

    let node_address = env.elementsd_getnewaddress();
    let pset = wallet
        .tx_builder()
        .add_lbtc_recipient(&node_address, 10_000)
        .unwrap()
        .finish()
        .unwrap();

    let mut pset_a = pset.clone();
    let sigs_a = jade_signer.sign(&mut pset_a).unwrap();
    assert!(sigs_a > 0);

    let (jade, _) = match &jade_signer {
        AnySigner::Jade(j, id) => (j, id),
        _ => panic!("expected Jade signer"),
    };
    let mut pset_b = jade.sign_v2(&pset).unwrap();

    // Both methods should sign the same number of inputs
    let sigs_b: usize = pset_b
        .inputs()
        .iter()
        .map(|input| input.partial_sigs.len() + input.tap_key_sig.iter().count())
        .sum();
    assert_eq!(
        sigs_a, sigs_b as u32,
        "sign and sign_psbt produced different signature counts"
    );

    let balance_before = wallet.balance(&wallet.policy_asset());

    wallet.send(&mut pset_b);

    // Balance should decrease
    assert!(wallet.balance(&wallet.policy_asset()) < balance_before);
}

// Test with larger PSET to test if we handling correctly chunking
#[test]
fn large_pset_sign_psbt() {
    init_logging();
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let jade_init = jade_setup(TEST_MNEMONIC);
    let id = jade_init.jade.identifier().unwrap();
    let jade_signer = AnySigner::Jade(jade_init.jade, id);

    let desc_str = singlesig_desc(
        &jade_signer,
        Singlesig::Wpkh,
        lwk_common::DescriptorBlindingKey::Slip77,
    )
    .unwrap();
    let client = test_client_electrum(&env.electrum_url());
    let mut wallet = TestWollet::new(client, &desc_str);

    let num_inputs = 15;
    for _ in 0..num_inputs {
        wallet.fund_btc(&env);
    }

    assert!(
        wallet.wollet.utxos().unwrap().len() >= num_inputs,
        "expected at least {num_inputs} UTXOs"
    );

    let node_address = env.elementsd_getnewaddress();
    let mut pset = wallet
        .tx_builder()
        .drain_lbtc_wallet()
        .drain_lbtc_to(&node_address)
        .unwrap()
        .finish()
        .unwrap();

    assert!(
        pset.inputs().len() >= num_inputs,
        "expected at least {num_inputs} inputs, got {}",
        pset.inputs().len()
    );
    let pset_size = elements::encode::serialize(&pset).len();
    assert!(
        pset_size > 3000,
        "expected PSET > 3KB to trigger multi-part response, got {pset_size} bytes"
    );

    let (jade, _) = match &jade_signer {
        AnySigner::Jade(j, id) => (j, id),
        _ => panic!("expected Jade signer"),
    };
    pset = jade.sign_v2(&pset).unwrap();

    let sigs_added: usize = pset
        .inputs()
        .iter()
        .map(|input| input.partial_sigs.len() + input.tap_key_sig.iter().count())
        .sum();
    assert!(
        sigs_added == num_inputs,
        "expected at least {num_inputs} signatures, got {sigs_added}"
    );

    let balance_before = wallet.balance(&wallet.policy_asset());

    wallet.send(&mut pset);

    // Balance should decrease
    assert!(wallet.balance(&wallet.policy_asset()) < balance_before);
}

#[test]
fn emul_multi_multisig() {
    init_logging();
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let jade = jade_setup(TEST_MNEMONIC);
    let id = jade.jade.identifier().unwrap();
    let jade_signer = AnySigner::Jade(jade.jade, id);
    multi_multisig(&env, &jade_signer);
}

fn multipath_single_key(env: &TestEnv, jade_signer: &AnySigner) {
    let fp_jade = jade_signer.fingerprint().unwrap();
    let xpub_jade = jade_signer
        .keyorigin_xpub(lwk_common::Bip::Bip87, false)
        .unwrap();

    // Single key without origin
    let wif = "cTJTN1hGHqucsgqmYVbhU3g4eU9g5HzE1sxuSY32M1xap1K4sYHF";
    let sk = PrivateKey::from_wif(wif).unwrap().inner;
    let pk = sk.public_key(&EC);
    // Without origin miniscript hashes the key itself
    let h = hash160::Hash::hash(&pk.serialize()).to_byte_array();
    let fp_pk = Fingerprint::from([h[0], h[1], h[2], h[3]]);

    let view_key = generate_view_key();
    let desc = format!("ct({view_key},elwsh(multi(2,{pk},{xpub_jade}/<0;1>/*)))");
    let client = test_client_electrum(&env.electrum_url());
    let mut wallet = TestWollet::new(client, &desc);
    let lbtc = wallet.policy_asset();

    wallet.fund_btc(env);
    let balance_before = wallet.balance_btc();

    let satoshi = 10_000;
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
    assert_eq!(
        details.fingerprints_missing(),
        BTreeSet::from([fp_jade, fp_pk])
    );

    wallet.sign(jade_signer, &mut pset);
    sign_with_seckey(sk, &mut pset).unwrap();
    let details = wallet.wollet.get_details(&pset).unwrap();
    assert_eq!(details.fingerprints_has(), BTreeSet::from([fp_jade, fp_pk]));

    wallet.send(&mut pset);
    // Change on the internal chain is found
    assert_eq!(wallet.balance_btc(), balance_before - satoshi - fee);
}

#[test]
fn emul_multipath_single_key() {
    init_logging();
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let jade_init = jade_setup(TEST_MNEMONIC);
    let id = jade_init.jade.identifier().unwrap();
    let jade_signer = AnySigner::Jade(jade_init.jade, id);

    multipath_single_key(&env, &jade_signer);
}

#[cfg(feature = "amp2")]
#[test]
fn emul_elip153_flow() {
    // Same e2e flow as `test_elip153_flow` in lwk_wollet/tests/amp2.rs, but signing with a
    // Jade emulator instead of a software signer.
    init_logging();
    let env = TestEnvBuilder::from_env()
        .with_electrum()
        .with_amp2()
        .build();
    let jade_init = jade_setup(TEST_MNEMONIC);
    let id = jade_init.jade.identifier().unwrap();
    let jade_signer = AnySigner::Jade(jade_init.jade, id);

    crate::amp2::elip153_flow(&env, &jade_signer);
}

#[cfg(feature = "serial")]
mod serial {
    use super::*;
    use elements::{bitcoin::sign_message::signed_msg_hash, secp256k1_zkp::Secp256k1};
    use lwk_jade::Jade;

    #[test]
    #[ignore = "requires hardware jade: initialized with localtest network, connected via usb/serial; confirm message on device screen"]
    fn jade_sign_message() {
        let network = lwk_common::Network::default_regtest();
        let ports = Jade::available_ports_with_jade();
        let port_name = &ports.first().unwrap().port_name;
        let jade = Jade::from_serial(network, port_name, None).unwrap();
        let message = "Hello serial world!";
        let path: DerivationPath = "m/0".parse().unwrap();

        let signature = jade.sign_message(message, &path).unwrap();
        let xpub = jade.derive_xpub(&path).unwrap();
        let recovered = signature
            .recover_pubkey(&Secp256k1::verification_only(), signed_msg_hash(message))
            .unwrap();

        assert_eq!(recovered.inner, xpub.public_key);
    }

    #[test]
    #[ignore = "requires hardware jade: initialized with localtest network, connected via usb/serial"]
    fn jade_roundtrip() {
        let env = TestEnvBuilder::from_env().with_electrum().build();
        let network = lwk_common::Network::default_regtest();
        let ports = Jade::available_ports_with_jade();
        let port_name = &ports.first().unwrap().port_name;
        let jade = Jade::from_serial(network, port_name, None).unwrap();
        let id = jade.identifier().unwrap();
        let jade_signer = AnySigner::Jade(jade, id);
        let signers = &[&jade_signer];

        roundtrip(&env, signers, Some(Singlesig::Wpkh), None);
        roundtrip(&env, signers, Some(Singlesig::ShWpkh), None);
        // multisig
        let sw_signer = AnySigner::Software(generate_signer());
        let signers = &[&jade_signer, &sw_signer];
        roundtrip(&env, signers, None, Some(2));
    }

    #[test]
    #[ignore = "requires hardware jade: initialized with localtest network, connected via usb/serial"]
    fn jade_multi_multisig() {
        init_logging();
        let env = TestEnvBuilder::from_env().with_electrum().build();
        let network = lwk_common::Network::default_regtest();
        let ports = Jade::available_ports_with_jade();
        let port_name = &ports.first().unwrap().port_name;
        let jade = Jade::from_serial(network, port_name, None).unwrap();
        let id = jade.identifier().unwrap();
        let jade_signer = AnySigner::Jade(jade, id);
        multi_multisig(&env, &jade_signer);
    }

    #[test]
    #[ignore = "requires hardware jade: initialized with localtest network, connected via usb/serial"]
    fn jade_elip153_flow() {
        init_logging();
        let env = TestEnvBuilder::from_env()
            .with_electrum()
            .with_amp2()
            .build();
        let network = lwk_common::Network::default_regtest();
        let ports = Jade::available_ports_with_jade();
        let port_name = &ports.first().unwrap().port_name;
        let jade = Jade::from_serial(network, port_name, None).unwrap();
        let id = jade.identifier().unwrap();
        let jade_signer = AnySigner::Jade(jade, id);

        // TODO: Jade shows change output: register multisig/descriptor on Jade to avoid it
        // TODO: Confirm address on Jade (requires Jade to support view keys)
        crate::amp2::elip153_flow(&env, &jade_signer);
    }

    #[test]
    #[ignore = "requires hardware jade: initialized with localtest network, connected via usb/serial; confirm transaction on device screen"]
    fn jade_explicit() {
        init_logging();
        let env = TestEnvBuilder::from_env().with_electrum().build();
        let network = lwk_common::Network::default_regtest();
        let ports = Jade::available_ports_with_jade();
        let port_name = &ports.first().unwrap().port_name;
        let jade = Jade::from_serial(network, port_name, None).unwrap();
        let id = jade.identifier().unwrap();
        let jade_signer = AnySigner::Jade(jade, id);

        sign_explicit_jade_input(&env, &jade_signer);
        sign_explicit_jade_output(&env, &jade_signer);
        sign_mixed_jade_input(&env, &jade_signer);
    }

    #[test]
    #[ignore = "requires hardware jade: initialized with localtest network, connected via usb/serial; confirm transaction on device screen"]
    fn jade_multipath_single_key() {
        init_logging();
        let env = TestEnvBuilder::from_env().with_electrum().build();
        let network = lwk_common::Network::default_regtest();
        let ports = Jade::available_ports_with_jade();
        let port_name = &ports.first().unwrap().port_name;
        let jade = Jade::from_serial(network, port_name, None).unwrap();
        let id = jade.identifier().unwrap();
        let jade_signer = AnySigner::Jade(jade, id);

        multipath_single_key(&env, &jade_signer);
    }
}

pub fn register_multisig(signers: &[&AnySigner], name: &str, desc: &str) {
    // Register a multisig descriptor on each *jade* signer
    let desc_orig: WolletDescriptor = desc.parse().unwrap();
    let desc: JadeDescriptor = desc_orig.ct_descriptor().unwrap().try_into().unwrap();
    let params = RegisterMultisigParams {
        network: lwk_common::Network::default_regtest(),
        multisig_name: name.into(),
        descriptor: desc,
    };

    let params_get = GetRegisteredMultisigParams {
        multisig_name: name.into(),
    };

    for signer in signers {
        if let AnySigner::Jade(s, _) = signer {
            s.register_multisig(params.clone()).unwrap();

            let r = s.get_registered_multisig(params_get.clone()).unwrap();
            let desc_elements =
                ConfidentialDescriptor::<DescriptorPublicKey>::try_from(&r.descriptor).unwrap();
            let desc_wollet = WolletDescriptor::try_from(desc_elements).unwrap();
            assert_eq!(desc_orig.to_string(), desc_wollet.to_string());
        }
    }
}
