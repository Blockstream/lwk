# Changelog

## Unreleased

## 0.21.0

* Deprecated `Issuance::is_confidential()`; added `Issuance::asset_is_confidential()` and `Issuance::token_is_confidential()`, use them instead.

## 0.20.0

* Update to `elements` 0.27 and `elements-miniscript` 0.5.
* Breaking: `get_genesis_hash` now returns `Option<BlockHash>` instead of `BlockHash` (all-zeros previously stood for "absent")
* Trait `Signer` has additional required method `network()`
