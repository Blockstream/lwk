use crate::test_wollet::*;
use elements::AssetId;
use lwk_common::Network;
use lwk_common::Signer;
use lwk_test_util::*;
use lwk_wollet::clients::blocking::EsploraClient;
use lwk_wollet::registry::{blocking::Registry, RegistryPost};
use lwk_wollet::{Contract, Entity};

fn contract(version: u8) -> Contract {
    let builder = Contract::builder()
        .entity(Entity::Domain("liquidtestnet.com".into()))
        .name("Test Asset".into())
        .precision(0)
        .ticker(format!("TEST{version}"))
        .version(version);
    if version == 2 {
        builder.initial_issuer_pubkey([2; 33].into())
    } else {
        builder.issuer_pubkey([2; 33].into())
    }
    .build()
    .unwrap()
}

fn test_registry_inner(env: &TestEnv, registry_url: &str, contract: Contract) {
    // Create wallet
    let signer = generate_signer();
    let view_key = generate_view_key();
    let desc = format!("ct({view_key},elwpkh({}/*))", signer.xpub());
    let url = env.esplora_url();
    let client = EsploraClient::new(&url, Network::default_regtest()).unwrap();
    let mut w = TestWollet::new(client, &desc);
    w.fund_btc(env);

    // Issue an asset
    let mut pset = w
        .tx_builder()
        .issue_asset(10, None, 0, None, Some(contract.clone()))
        .unwrap()
        .finish()
        .unwrap();
    let asset_id = pset.inputs()[0].issuance_ids().0;

    let sigs_added = signer.sign(&mut pset).unwrap();
    assert_eq!(sigs_added, 1);

    let txid = w.send(&mut pset);
    env.elementsd_generate(2);
    wait_for_tx_confirmation(&mut w.wollet, &mut w.client, &txid);

    // Publish on asset registry
    let registry = Registry::new(registry_url).unwrap();
    let payload = RegistryPost::new(contract.clone(), asset_id);
    registry.post(&payload).unwrap();

    // Fetch from asset registry
    let data = registry.fetch(asset_id).unwrap();
    assert_eq!(data.contract, contract);
}

#[test]
fn test_registry() {
    let env = TestEnvBuilder::from_env()
        .with_electrum()
        .with_esplora()
        .with_registry()
        .build();
    let registry_url = env.registry_url();

    let version = 0;
    test_registry_inner(&env, &registry_url, contract(version));
}

#[test]
fn test_registry_v2() {
    let env = TestEnvBuilder::from_env()
        .with_electrum()
        .with_esplora()
        .with_registry_v2()
        .build();
    let registry_url = env.registry_v2_url();

    let version = 0;
    test_registry_inner(&env, &registry_url, contract(version));

    let version = 2;
    test_registry_inner(&env, &registry_url, contract(version));
}

#[test]
fn test_post_invalid_contract_version() {
    let registry = Registry::default_for_network(Network::default_regtest()).unwrap();
    let asset_id = AssetId::from_byte_array([0; 32]);
    let version = 1;

    let err = registry
        .post(&RegistryPost::new(contract(version), asset_id))
        .unwrap_err();
    assert!(matches!(err, lwk_wollet::RegistryError::InvalidVersion));
}
