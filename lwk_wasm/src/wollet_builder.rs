use std::sync::Arc;

use wasm_bindgen::prelude::*;

use crate::{Error, JsStorage, JsStoreLink, Network, Wollet, WolletDescriptor};

/// A builder for constructing [`Wollet`] instances.
#[wasm_bindgen]
pub struct WolletBuilder {
    inner: lwk_wollet::WolletBuilder,
}

impl From<lwk_wollet::WolletBuilder> for WolletBuilder {
    fn from(value: lwk_wollet::WolletBuilder) -> Self {
        Self { inner: value }
    }
}

#[wasm_bindgen]
impl WolletBuilder {
    /// Create a builder for a watch-only wallet.
    #[wasm_bindgen(constructor)]
    pub fn new(network: &Network, descriptor: &WolletDescriptor) -> Self {
        lwk_wollet::WolletBuilder::new(network.into(), descriptor.into()).into()
    }

    /// Set the threshold used to merge persisted updates during build.
    ///
    /// **Experimental**: This API may change without notice.
    ///
    /// The default is `Some(1)`, which merges updates into a single one.
    /// `None` disables merging.
    #[wasm_bindgen(js_name = withMergeThreshold)]
    pub fn with_merge_threshold(self, merge_threshold: Option<u32>) -> Self {
        self.inner
            .with_merge_threshold(merge_threshold.map(|t| t as usize))
            .into()
    }

    /// Set the wallet as "utxo only".
    ///
    /// **Experimental**: This API may change without notice.
    #[wasm_bindgen(js_name = utxoOnly)]
    pub fn utxo_only(self, utxo_only: bool) -> Self {
        self.inner.utxo_only(utxo_only).into()
    }

    /// Persist wallet updates in the given JavaScript storage object.
    ///
    /// **Experimental**: This API may change without notice.
    ///
    /// Wallet data is persisted in clear.
    ///
    /// The JS object must have `get(key)`, `put(key, value)`, and `remove(key)` methods.
    #[wasm_bindgen(js_name = withExperimentalStore)]
    pub fn with_experimental_store(self, storage: JsStorage) -> Self {
        self.inner
            .with_updates_store(Arc::new(JsStoreLink::new(storage)))
            .into()
    }

    /// Persist wallet transactions in the given JavaScript
    /// storage object.
    ///
    /// **Experimental**: This API may change without notice.
    ///
    /// The JS object must have `get(key)`, `put(key, value)`, and `remove(key)` methods.
    #[wasm_bindgen(js_name = withTxsStore)]
    pub fn with_txs_store(self, storage: JsStorage) -> Self {
        self.inner
            .with_txs_store(Arc::new(JsStoreLink::new(storage)))
            .into()
    }

    /// Set encryption for the transactions store.
    ///
    /// **Experimental**: This API may change without notice.
    ///
    /// Default: encrypted if the store is persisted.
    #[wasm_bindgen(js_name = setEncryptionTxsStore)]
    pub fn set_encryption_txs_store(self, encrypt: bool) -> Self {
        self.inner.set_encryption_txs_store(encrypt).into()
    }

    /// Build the wallet from this builder.
    pub fn build(self) -> Result<Wollet, Error> {
        Ok(self.inner.build()?.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_builder() {
        let mnemonic = crate::Mnemonic::new(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .unwrap();
        let network = Network::regtest_default();
        let signer = crate::Signer::new(&mnemonic, &network).unwrap();
        let descriptor = signer.wpkh_slip77_descriptor().unwrap();

        let wollet = WolletBuilder::new(&network, &descriptor)
            .with_merge_threshold(Some(2))
            .utxo_only(true)
            .build()
            .unwrap();

        assert_eq!(wollet.address(Some(0)).unwrap().index(), 0);
    }
}
