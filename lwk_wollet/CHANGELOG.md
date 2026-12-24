# Changelog

## Unreleased

## 0.22.0

* `Wollet` default `merge_threshold` is now `Some(1)` (was `None`): now by default `Wollet`'s `Update`s are merged into a single one. To support this, `WolletBuilder`'s default (unconfigured) updates store changed from `FakeStore` to `MemoryStore`.
* Breaking: `IssuanceDetails` fields are private, read them with the new getters; `asset_amount` and `token_amount` are replaced by `asset_satoshi()`, `token_satoshi()`, `asset_is_confidential()` and `token_is_confidential()`.
* `Wollet::issuances()` unblinds confidential (re)issuance amounts made by Elements Core with the wallet SLIP77 master blinding key.
* Add `ElectrumClientBuilder::socks5()` to connect to the Electrum server through a SOCKS5 proxy, e.g. Tor. The host of the server is resolved by the proxy, so `.onion` urls work.
* Add `EsploraClientBuilder::proxy()` and `WaterfallsClientBuilder::proxy()` to send the requests through a proxy, e.g. Tor with `socks5h://127.0.0.1:9050`. Not available on wasm. Enables the `socks` feature of `reqwest`.

## 0.21.0

* Breaking: `Amp2::new()` takes a `network` parameter.
* Removed `Amp2::new_testnet()`, use `Amp2::new()`; also removed old AMP2 testnet consts.
* Breaking: update the re-exported `age` crate to 0.12. Its `fl!` localization macro dependency emitted arguments in random order, making builds non-deterministic. See the [age 0.12 changelog](https://github.com/str4d/rage/blob/main/age/CHANGELOG.md) for API changes.
* Breaking: `AddressResult::new()` takes the full derivation path of the address, `None` if unknown, readable with the new `AddressResult::derivation_path()`.
* Fix `Wollet::utxos()` missing the outputs of a transaction that a merged update deletes and adds back, for example a transaction applied with `Wollet::apply_transaction`, missing from the next scan and returned by a later one. The transaction was listed but its outputs were not counted in the balance. This affected wallets with merged updates (`WolletBuilder::with_merge_threshold()` or `WolletBuilder::with_stores()`) and a non-persisted transaction store, when the persisted updates were applied again, for example on reload.

## 0.20.0

* Breaking: update to `elements` 0.27 and `elements-miniscript` 0.5. Types re-exported from `elements` changed, for example the hex helpers (`ToHex`, `FromHex`), `AssetId` and `Txid` constructors, the issuance entropy (now `AssetEntropy`) and the pegin witness.
* Breaking: `PeginInput::pegin_witness()` returns `&elements::PeginWitness` instead of `&[Vec<u8>]`. Use `pegin::pegin_witness_to_elements()` and `pegin::pegin_witness_from_elements()` to convert from and to `Vec<Vec<u8>>`.
* Breaking: `WalletTx`, `ExternalUtxo` and the AMP2 `CosignResponse` no longer implement `Serialize` and `Deserialize`, because `elements` no longer implements serde for `Transaction`, `TxOut` and `PartiallySignedTransaction`.
* Breaking: `Error::Hashes` was removed, `Error::ElementsHexFixed` was added, `Error::ElementsHex` wraps the new `elements::hex::DecodeVariableLengthBytesError`, and `Error::Unblind` holds a `Box<UnblindError>`.
* Bump MSRV to 1.91
* All registry-related code was moved to `lwk_registry`. Notes for migration:
  * Registry-related methods return `lwk_registry::Error` instead of an `lwk_wollet::Error`.
  * In order to use a blockchain client with the `fetch_with_tx` method in the `Registry`, the provided client should implement the `TxFetcher` trait or the `TxFetcherAsync` trait for asynchronous clients.
* `Update::prune()` now keeps the rangeproofs of the outputs paying to scripts introduced by the update itself (first sync of a wallet with existing transactions, newly derived addresses). Previously they were removed as if the outputs were not owned by the wallet.

## 0.19.0

* Add Waterfalls descriptor subscriptions, returning `tip`, `mempool`, `block`, and `reorg` events that callers can use as wallet rescan hints.
* Add the `electrum_oidc` feature: `TokenProvider::Blockstream` support for `ElectrumClient` (automatic OAuth2 token fetch, plus invalidate and retry once when the server denies a call with an authentication error). Not available on wasm.
* `Wollet::assets_owned()` returns all assets ever owned instead of only unspent ones.
* `Contract` no longer contains public fields. To build a `Contract` for issuance, use `Contract::builder`.
* Changed `TxBuilder::drain_lbtc_to()` to take `&Address`, return a `Result`, and validate the address network, rejecting non confidential addresses.
* Add `TxBuilder::drain_lbtc_to_explicit()`, like `drain_lbtc_to()` but for a non-confidential (explicit) address.
* `TxBuilder::add_explicit_recipient()` now validates the address network.
* `lwk_common::PsetDetails`, `lwk_common::PsetBalance`, `lwk_common::Recipient` and `lwk_common::PsetSignatures` no longer contain public fields, the fields are now read with accessors of the same name:
  * `PsetDetails`: `balance()`, `sig_details()`, `issuances()`
  * `PsetBalance`: `fees()`, `balances()`, `recipients()`
  * `Recipient`: `address()`, `asset()`, `value()`, `vout()`
  * `PsetSignatures`: `has_signature()`, `missing_signature()`
* To build these types, use `PsetDetails::new(pset, descriptor, network)`, `PsetBalance::new()`, `Recipient::new()` and `PsetSignatures::new()`.
* Add `PsetDetails::fees()`, `PsetDetails::fees_in()`, `PsetDetails::balances()` and `PsetDetails::recipients()`, forwarding to the inner `PsetBalance`.
* Esplora client: address history requests within a scan batch run concurrently, honoring `EsploraClientBuilder::concurrency` (default 1, so behavior is unchanged unless opted in).

## 0.18.0

* Remove `lwk_wollet::ElementsNetwork`, replaced with `lwk_common::Network`. Notes for migration:
  * `lwk_wollet::ElementsNetwork::genesis_block_hash()` replaced by `lwk_common::Network::genesis_hash()`;
  * `lwk_wollet::ElementsNetwork::policy_asset()` returned `AssetId`, `lwk_common::Network::policy_asset()` returns `&AssetId`;
  * `lwk_wollet::ElementsNetwork::LiquidTestnet` replaced by `lwk_common::Network::TestnetLiquid`;
  * `lwk_wollet::ElementsNetwork::ElementsRegtest {policy_asset: AssetId}` replaced by `lwk_common::Network::CustomElements(ElementsParams)`, where `ElementsParams` contains custom `policy_asset` and `genesis_hash`, and should be constructed with builder;
* Remove `lwk_common::PsetBalance::fee`, replaced with `lwk_common::PsetBalance::fees` as `HashMap<AssetId, u64>` and method `lwk_common::PsetBalance::fees_in(asset_id)` ([ELIP-0204](https://github.com/ElementsProject/ELIPs/blob/main/elip-0204.mediawiki))

## 0.17.0

* Add `WolletBuilder::utxo_only()`
* `full_scan` now fails if the `Client` is "utxo only" and the `Wollet` is not "utxo only" (or viceversa)
* Deprecated `Wollet::apply_update_no_persist()` and `Wollet::apply_transaction_no_persist()`
* Deprecated `WolletBuilder::with_store()`, use `WolletBuilder::with_stores()` or `WolletBuilder::with_updates_store()`
* change `lwk_common::Network` regtest option from `LocaltestLiquid` to `CustomElements(ElementsParams)`, where `ElementsParams` contains custom `policy_asset` and `genesis_hash`, and should be constructed with builder

## 0.16.0

There have been changes in how the wollet handle persistence.

* If you're a lwk_cli user, a lwk_wasm/lwk_node user, a lwk_bindings user using lwk_bindings::Wollet::new there are no change.

* if you're a lwk_bindings user using a custom persister:
  * removed `ForeignPersister` (trait), replacement `ForeignStore`
  * removed `ForeignPersisterLink` (concrete "trait"), replacement `ForeignStoreLink`
  * removed `Wollet::with_custom_persister()`, added `Wollet::with_custom_store()`

* if you're a lwk_wollet user:
  * removed `PersistError`
  * removed `Persister` (trait), replacement `lwk_common::Store` and `lwk_common::DynStore`
  * removed `NoPersist`, replacement `lwk_common::FakeStore`
  * removed `FsPersister`, replacement `lwk_common::FileStore` and `lwk_common::EncryptedStore`
  * removed `WolletBuilder::with_persister()`, replacement `WolletBuilder::with_store()`
  * changed `Wollet::new()`: 2nd argument is a `DynStore` instead of a "`Persister`"


* Removed `Wollet::as_ref()`, replaced with `Wollet::ct_descriptor()`
* The following methods now return a `Result`:
  * `Wollet::descriptor()`
  * `WolletDescriptor::descriptor()`
  * `WolletDescriptor::url_encoded_descriptor()`
  * `WolletDescriptor::bitcoin_descriptor_without_key_origin()`
  * `WolletDescriptor::single_bitcoin_descriptors()`
* `Wollet::transaction()`, `Wollet::transactions()`, `Wollet::transactions_paginated()` populate inputs and outputs with explicit wallet inputs and outputs
* `Wollet::transactions()`, `Wollet::transactions_paginated()` also return transactions with explicit wallet inputs or outputs
* `Wollet::txos()` returns also explicit wallet txos
