# Changelog

## Unreleased

* Added `Wollet::blindLast()`, to complete the blinding of a PSET received from a counterparty.

## 0.21.0

* Added `Amp2::isRegistered()`.
* Breaking: `Amp2::new()` takes a `network` parameter.
* Removed `Amp2::new_testnet()`, use `Amp2::new()`.
* Breaking: If a PSET has a non-default sighash, `Signer::sign()` and `SecretKey::sign()` now return an error. To sign with non-default sighashes, pass `SignOptions::allowSighashSingleAnyonecanpay()` or `SignOptions::dangerousAllowAnySighash()` to `Signer::signWithOptions()` or `SecretKey::signWithOptions()`
* Added `AddressResult::derivationPath()` and `Wollet::change()`, deprecated `Wollet::addressFullPath()` and `Wollet::addressFullPathStr()`, replacement `address(index).derivationPath()`

## 0.20.0

* Update to `elements` 0.27.
* Replaced `Amp2::elip153FromStr()` with `Amp2::elip153FromExternalSigner()`
* Renamed `Signer::keyoriginXpubFromPath()` to `Signer::deriveXpub()`
* Changed `Signer::signMessage()` to take the `DerivationPath` of the signing key

## 0.19.0

* Add Waterfalls descriptor subscription support for wasm/browser clients using `EventSource`.
* Added `DerivationPath`
* Added `Jade::getReceiveAddressSingleWithPath()`, `Jade::getReceiveAddressMultiWithPath()`, deprecated `Jade::getReceiveAddressSingle()`, `Jade::getReceiveAddressMulti()`; same for `JadeWebSocket`.
* Changed `LedgerWeb::derive_xpub()` and `Signer::keyoriginXpubFromPath()` to accept a `DerivationPath` instead of `str`.

## 0.18.0

* deprecated `PsetBalance::fee()`, replacement `PsetBalance::fees()` and `PsetBalance::fees_in(asset_id)` ([ELIP-0204](https://github.com/ElementsProject/ELIPs/blob/main/elip-0204.mediawiki)).

## 0.17.2

* `Network::to_string()` changed output for regtest variant from "ElementsRegtest { policy_asset: <32 byte hex>}" to "CustomElements(ElementsParams { policy_asset: <32 byte hex>, genesis_hash: <32 byte hex> })".

## 0.17.0

* Async constructors for `Jade`, `JadeWebSocket`, and `Amp0Connected` where deprecated due to [wasm-bindgen/wasm-bindgen#4402](https://github.com/wasm-bindgen/wasm-bindgen/pull/4402)
  * To avoid generating invalid TS code, macros `skip_typescript` was added to all of them.
  * Created static async factories `Jade.fromSerial(...)`, `JadeWebSocket.fromWebSocket(...)`, and `Amp0Connected.connect(...)` to replace deprecated constructors

## 0.16.0

* `TxOutSecrets` no longer exposes the asset blinding factor as a plain hex string in the old wasm API shape.
  * Use `assetBlindingFactor()` to get an `AssetBlindingFactor`.
  * Then call `toString()` if you need the hex form, or `toBytes()` if you need raw bytes.
* The same migration applies to `valueBlindingFactor()` and `ValueBlindingFactor`.

### Asset and Value blinding factors migration
Before:
```javascript
const assetBfHex = txOutSecrets.assetBlindingFactor();
```
After:
```javascript
const assetBfHex = txOutSecrets.assetBlindingFactor().toString();
```
