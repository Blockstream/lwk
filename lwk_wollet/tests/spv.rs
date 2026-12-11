use crate::test_wollet::*;
use lwk_test_util::*;
use lwk_wollet::clients::blocking::BlockchainBackend;
use lwk_wollet::*;
use std::collections::HashMap;

#[test]
fn test_tx_inclusion_proofs_electrum() {
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let client = test_client_electrum(&env.electrum_url());

    let signer = generate_signer();
    let view_key = generate_view_key();
    let desc_str = format!("ct({view_key},elwpkh({}/<0;1>/*))", signer.xpub());

    let mut wallet = TestWollet::new(client, &desc_str);

    let txid1 = wallet.fund(&env, 10_000, None, None);
    let txid2 = wallet.fund(&env, 20_000, None, None);
    env.elementsd_generate(1);
    wait_for_tx_confirmation(&mut wallet.wollet, &mut wallet.client, &txid2);

    // Both txs are mined in the same block.
    let height = wallet.get_tx(&txid1).height.unwrap();
    assert_eq!(wallet.get_tx(&txid2).height, Some(height));
    let root = wallet
        .client
        .get_headers(&[height], &HashMap::new())
        .unwrap()[0]
        .merkle_root;

    let txs = [(txid1, height), (txid2, height)];
    let proofs = wallet.client.get_tx_inclusion_proofs(&txs).unwrap();
    assert_eq!(proofs.len(), txs.len());

    assert!(verify_tx_inclusion(txid1, &proofs[0], root));
    assert!(verify_tx_inclusion(txid2, &proofs[1], root));
    assert!(!verify_tx_inclusion(txid1, &proofs[1], root));
    assert!(!verify_tx_inclusion(txid2, &proofs[0], root));
}

#[test]
fn test_dynafed_activation_height() {
    let env = TestEnvBuilder::from_env()
        .with_electrum()
        .with_dynafed_activation_height(15)
        .build();
    let client = test_client_electrum(&env.electrum_url());

    let [last_legacy, first_dynafed]: [_; 2] = client
        .get_headers(&[14, 15], &HashMap::new())
        .unwrap()
        .try_into()
        .unwrap();
    assert!(!last_legacy.is_dynafed());
    assert!(first_dynafed.is_dynafed());
}

fn elements_params(env: &TestEnv) -> lwk_common::ElementsParams {
    let Network::CustomElements(params) = env.elementsd_network() else {
        panic!("expected a custom network")
    };
    params
}

#[test]
fn test_headers_verifier_active_from_start() {
    let env = TestEnvBuilder::from_env().with_electrum().build();
    let client = test_client_electrum(&env.electrum_url());

    // Regtest is dynafed since block 1, so the last legacy header is the genesis.
    let [genesis, first_dynafed]: [_; 2] = client
        .get_headers(&[0, 1], &HashMap::new())
        .unwrap()
        .try_into()
        .unwrap();
    assert!(!genesis.is_dynafed());
    assert!(first_dynafed.is_dynafed());

    lwk_common::HeadersVerifier::new_custom(
        elements_params(&env),
        &genesis,
        &genesis,
        &first_dynafed,
    )
    .unwrap();
}

#[test]
fn test_headers_verifier_custom_activation_height() {
    let env = TestEnvBuilder::from_env()
        .with_electrum()
        .with_dynafed_activation_height(15)
        .build();
    let client = test_client_electrum(&env.electrum_url());

    let [genesis, last_legacy, first_dynafed]: [_; 3] = client
        .get_headers(&[0, 14, 15], &HashMap::new())
        .unwrap()
        .try_into()
        .unwrap();

    let verifier = lwk_common::HeadersVerifier::new_custom(
        elements_params(&env),
        &genesis,
        &last_legacy,
        &first_dynafed,
    )
    .unwrap();
    // With epoch length 10, the first dynafed params cover heights 15 to 19.
    let headers = client
        .get_headers(&[0, 15, 19, 20], &HashMap::new())
        .unwrap();
    let expected = [
        Ok(()),
        Ok(()),
        Ok(()),
        Err(lwk_common::SpvError::NotCovered),
    ];
    for (header, expected) in headers.iter().zip(expected) {
        assert_eq!(
            verifier.verify_header(header),
            expected,
            "{}",
            header.height
        );
    }
}
