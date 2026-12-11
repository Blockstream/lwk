//! Clients to fetch data from the Blockchain.

#[cfg(feature = "esplora")]
use crate::Network;

use crate::{
    cache::{Height, Timestamp},
    BlindingPublicKey, Chain, Error, WolletDescriptor, EC,
};
use elements::{
    bitcoin::bip32::ChildNumber,
    confidential::{Asset, AssetBlindingFactor, Nonce, Value, ValueBlindingFactor},
    Script, TxOut, TxOutSecrets,
};
use elements::{BlockHash, OutPoint, Txid};
use serde::Deserialize;
use std::{
    collections::HashMap,
    ops::{Index, IndexMut},
};

#[cfg(not(target_arch = "wasm32"))]
pub mod blocking;

pub mod asyncr;

pub(crate) mod electrum_url;
#[cfg(feature = "esplora")]
mod waterfalls;

#[cfg(feature = "esplora")]
pub use waterfalls::{
    WaterfallsSubscriptionEvent, WaterfallsSubscriptionEventKind, WaterfallsSubscriptionTip,
    WaterfallsSubscriptionUpdate,
};

#[cfg(any(feature = "esplora", feature = "electrum_oidc"))]
pub(crate) mod http;

#[cfg(any(feature = "esplora", feature = "electrum_oidc"))]
pub(crate) mod oauth;

#[cfg(all(
    feature = "registry",
    any(
        feature = "esplora",
        all(feature = "electrum", not(target_arch = "wasm32"))
    )
))]
mod registry;

#[cfg(feature = "esplora")]
const DEFAULT_TIMEOUT: u8 = 5;

#[cfg(feature = "esplora")]
const DEFAULT_MAX_RESPONSE_SIZE: usize = 64 * 1024 * 1024;

#[cfg(feature = "esplora")]
const DEFAULT_SCAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// A builder for the [`crate::clients::asyncr::EsploraClient`] or [`crate::clients::blocking::EsploraClient`]
#[cfg(feature = "esplora")]
#[derive(Debug, Clone)]
pub struct EsploraClientBuilder {
    base_url: String,
    waterfalls: bool,
    utxo_only: bool,
    network: Network,
    headers: HashMap<String, String>,
    timeout: Option<u8>,
    concurrency: Option<usize>,
    token_provider: TokenProvider,
    max_response_size: usize,
    scan_timeout: std::time::Duration,
    #[cfg(not(target_arch = "wasm32"))]
    proxy: Option<String>,
}

/// A builder for the [`crate::clients::asyncr::WaterfallsClient`] or [`crate::clients::blocking::WaterfallsClient`]
#[cfg(feature = "esplora")]
#[derive(Debug, Clone)]
pub struct WaterfallsClientBuilder {
    inner: EsploraClientBuilder,
}

/// Provider of a token for authenticated backends (Esplora/Waterfalls REST and Electrum)
#[cfg(any(feature = "esplora", feature = "electrum"))]
#[derive(Clone)]
pub enum TokenProvider {
    /// No token is needed
    None,
    /// A static token is used
    Static(String),
    /// A token is obtained from the Blockstream API
    Blockstream {
        /// The url to get the token from
        url: String,
        /// The client ID
        client_id: String,
        /// The client secret
        client_secret: String,
    },
}

// Manual `Debug` that redacts secret material (the static token and the
// OAuth client secret) so credentials never leak into logs or error output.
#[cfg(any(feature = "esplora", feature = "electrum"))]
impl std::fmt::Debug for TokenProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenProvider::None => f.write_str("None"),
            TokenProvider::Static(_) => f.debug_tuple("Static").field(&"<redacted>").finish(),
            TokenProvider::Blockstream { url, client_id, .. } => f
                .debug_struct("Blockstream")
                .field("url", url)
                .field("client_id", client_id)
                .field("client_secret", &"<redacted>")
                .finish(),
        }
    }
}

#[cfg(feature = "esplora")]
impl EsploraClientBuilder {
    /// Create a new [`EsploraClientBuilder`]
    pub fn new(base_url: &str, network: Network) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            waterfalls: false,
            utxo_only: false,
            network,
            headers: HashMap::new(),
            timeout: Some(DEFAULT_TIMEOUT),
            concurrency: None,
            token_provider: TokenProvider::None,
            max_response_size: DEFAULT_MAX_RESPONSE_SIZE,
            scan_timeout: DEFAULT_SCAN_TIMEOUT,
            #[cfg(not(target_arch = "wasm32"))]
            proxy: None,
        }
    }

    /// If `waterfalls` is true, it expects the server support the descriptor endpoint, which avoids several roundtrips
    /// during the scan and for this reason is much faster. To achieve so, the "bitcoin descriptor" part is shared with
    /// the server. All of the address are shared with the server anyway even without the waterfalls scan, but in
    /// separate calls, and in this case future addresses cannot be derived.
    /// In both cases, the server can see transactions that are involved in the wallet but it knows nothing about the
    /// assets and amount exchanged due to the nature of confidential transactions.
    ///
    /// Prefer [`WaterfallsClientBuilder`] for new Waterfalls clients.
    #[deprecated(since = "0.18.2", note = "use WaterfallsClientBuilder instead")]
    pub fn waterfalls(mut self, waterfalls: bool) -> Self {
        self.waterfalls = waterfalls;
        self
    }

    /// Whether the client is `utxo_only`
    ///
    /// **Experimental**: this API might change without notice.
    ///
    /// if true, the client will only fetch transactions with unspent outputs.
    /// The resulting balance will be the same as a full scan, but the scan will be faster
    /// at the cost of not having the full transaciton history.
    #[deprecated(
        since = "0.18.2",
        note = "use WaterfallsClientBuilder::utxo_only instead"
    )]
    pub fn utxo_only(mut self, utxo_only: bool) -> Self {
        self.utxo_only = utxo_only;
        self
    }

    /// Set a timeout in seconds for requests
    pub fn timeout(mut self, timeout: u8) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Set the concurrency level for requests, default is 1.
    /// Concurrency can't be 0, if 0 is passed 1 will be used.
    pub fn concurrency(mut self, concurrency: usize) -> Self {
        self.concurrency = Some(concurrency.max(1)); // 0 would hang the executor
        self
    }

    /// Set the HTTP request headers for each request
    pub fn headers(mut self, headers: HashMap<String, String>) -> Self {
        self.headers = headers;
        self
    }

    /// Add a HTTP header to set on each request
    pub fn header(mut self, key: String, val: String) -> Self {
        self.headers.insert(key, val);
        self
    }

    /// Set the token provider for authenticated services
    pub fn token_provider(mut self, token: TokenProvider) -> Self {
        self.token_provider = token;
        self
    }

    /// Set the maximum size in bytes of a single response, default is 64 MiB.
    ///
    /// Requests whose response exceeds this size fail with
    /// [`crate::Error::ResponseTooLarge`].
    /// Increase it for wallets with a very large history.
    pub fn max_response_size(mut self, max_response_size: usize) -> Self {
        self.max_response_size = max_response_size;
        self
    }

    /// Set the maximum duration of a scan, default is 10 minutes.
    ///
    /// Unlike [`Self::timeout`], which applies to each request, this bounds the whole scan,
    /// including retries, backoff and downloading transactions and headers.
    /// A scan exceeding it fails with [`crate::Error::ScanTimeout`].
    /// Increase it for wallets with a very large history.
    pub fn scan_timeout(mut self, scan_timeout: std::time::Duration) -> Self {
        self.scan_timeout = scan_timeout;
        self
    }

    /// Send every request through a proxy, e.g. `socks5h://127.0.0.1:9050` for a local Tor
    /// daemon.
    ///
    /// `proxy` is the url of the proxy, with one of the schemes `socks5h`, `socks5`, `http`
    /// or `https`; an invalid one makes `build` return an error.
    ///
    /// With `socks5h://` the host of the server is sent to the proxy and resolved there,
    /// which `.onion` urls require. With `socks5://` the host is resolved locally first, so
    /// a DNS query for the server still leaves this machine.
    ///
    /// The OAuth2 token of [`TokenProvider::Blockstream`] is fetched through the proxy too.
    ///
    /// Not available on wasm, where the browser decides how a request is routed.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn proxy(mut self, proxy: &str) -> Self {
        self.proxy = Some(proxy.to_string());
        self
    }
}

#[cfg(feature = "esplora")]
impl WaterfallsClientBuilder {
    /// Create a new [`WaterfallsClientBuilder`].
    pub fn new(base_url: &str, network: Network) -> Self {
        #[allow(deprecated)]
        let inner = EsploraClientBuilder::new(base_url, network).waterfalls(true);
        Self { inner }
    }

    /// Whether the client is `utxo_only`.
    ///
    /// **Experimental**: this API might change without notice.
    ///
    /// If true, the client will only fetch transactions with unspent outputs.
    /// The resulting balance will be the same as a full scan, but the scan will be faster
    /// at the cost of not having the full transaction history.
    pub fn utxo_only(mut self, utxo_only: bool) -> Self {
        self.inner.utxo_only = utxo_only;
        self
    }

    /// Set a timeout in seconds for requests.
    pub fn timeout(mut self, timeout: u8) -> Self {
        self.inner.timeout = Some(timeout);
        self
    }

    /// Set the concurrency level for requests, default is 1.
    ///
    /// Concurrency can't be 0, if 0 is passed 1 will be used.
    pub fn concurrency(mut self, concurrency: usize) -> Self {
        self.inner.concurrency = Some(concurrency.max(1));
        self
    }

    /// Set the HTTP request headers for each request.
    pub fn headers(mut self, headers: HashMap<String, String>) -> Self {
        self.inner.headers = headers;
        self
    }

    /// Add a HTTP header to set on each request.
    pub fn header(mut self, key: String, val: String) -> Self {
        self.inner.headers.insert(key, val);
        self
    }

    /// Set the token provider for authenticated services.
    pub fn token_provider(mut self, token: TokenProvider) -> Self {
        self.inner.token_provider = token;
        self
    }

    /// Set the maximum size in bytes of a single response, default is 64 MiB.
    ///
    /// See [`EsploraClientBuilder::max_response_size`].
    pub fn max_response_size(mut self, max_response_size: usize) -> Self {
        self.inner.max_response_size = max_response_size;
        self
    }

    /// Set the maximum duration of a scan, default is 10 minutes.
    ///
    /// It also bounds the follow-up pages of addresses with many transactions.
    /// See [`EsploraClientBuilder::scan_timeout`].
    pub fn scan_timeout(mut self, scan_timeout: std::time::Duration) -> Self {
        self.inner.scan_timeout = scan_timeout;
        self
    }

    /// Send every request through a proxy, e.g. `socks5h://127.0.0.1:9050` for a local Tor
    /// daemon.
    ///
    /// See [`EsploraClientBuilder::proxy`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn proxy(mut self, proxy: &str) -> Self {
        self.inner.proxy = Some(proxy.to_string());
        self
    }
}

/// A couple of derivation indexes, for internal use (changes) and external use.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LastUnused {
    /// The internal index (for changes).
    pub internal: u32,
    /// The external index.
    pub external: u32,
}

impl Index<Chain> for LastUnused {
    type Output = u32;

    fn index(&self, index: Chain) -> &Self::Output {
        match index {
            Chain::External => &self.external,
            Chain::Internal => &self.internal,
        }
    }
}

impl IndexMut<Chain> for LastUnused {
    fn index_mut(&mut self, index: Chain) -> &mut Self::Output {
        match index {
            Chain::External => &mut self.external,
            Chain::Internal => &mut self.internal,
        }
    }
}

/// Data processed after a "get history" call
#[derive(Debug, PartialEq, Eq, Default)]
pub struct Data {
    /// The new transaction ids that are involved in the update, with the confirmation height if confirmed.
    pub txid_height: HashMap<Txid, Option<Height>>,

    /// The new scripts that are involved in the update.
    pub scripts: HashMap<Script, (Chain, ChildNumber, Option<BlindingPublicKey>)>,

    /// The last unused index for each chain.
    pub last_unused: LastUnused,

    /// The block hash of the block at the given height.
    pub height_blockhash: HashMap<Height, BlockHash>,

    /// The timestamp of the block at the given height, to be used to get the timestamp of the transaction.
    pub height_timestamp: HashMap<Height, Timestamp>,

    /// The tip of the blockchain at the time the get_history was called.
    pub tip: Option<BlockHash>,

    /// The unspent outputs of this get_history call with their script pubkeys.
    ///
    /// This is non-empty only in waterfalls UTXO only mode, where it's needed to know
    /// which outputs are unspent.
    pub unspent: Vec<(OutPoint, Script)>,
}

/// Capabilities that can be supported by a [`blocking::BlockchainBackend`]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// Can interfact with a Waterfalls data source
    Waterfalls,
}

#[derive(Debug, Clone, Deserialize)]
/// Position of a transaction involving a certain script
pub struct History {
    /// Transaction ID
    pub txid: Txid,

    /// Confirmation height of txid
    ///
    /// -1 means unconfirmed with unconfirmed parents
    ///  0 means unconfirmed with confirmed parents
    pub height: i32,

    /// The block hash of the block including the transaction, if available
    pub block_hash: Option<BlockHash>,

    /// The block hash of the block including the transaction, if available
    pub block_timestamp: Option<Timestamp>,

    /// The 1-based index of the output of the transaction. available only in utxo scan, otherwise 0.
    #[serde(default)]
    pub v: i32,
}

/// Try to unblind a transaction output using the given descriptor
pub fn try_unblind(output: &TxOut, descriptor: &WolletDescriptor) -> Result<TxOutSecrets, Error> {
    match (output.asset, output.value, output.nonce) {
        (Asset::Confidential(_), Value::Confidential(_), Nonce::Confidential(_)) => {
            let receiver_sk = descriptor
                .blinding_key_for_script(&output.script_pubkey)
                .ok_or(Error::MissingPrivateBlindingKey)?;
            let txout_secrets = output.unblind(&EC, receiver_sk)?;

            Ok(txout_secrets)
        }
        (Asset::Explicit(asset), Value::Explicit(value), _) => Ok(TxOutSecrets::new(
            asset,
            AssetBlindingFactor::zero(),
            value,
            ValueBlindingFactor::zero(),
        )),
        _ => Err(Error::Generic(
            "received unconfidential or null asset/value/nonce".into(),
        )),
    }
}

#[allow(unused)]
pub(crate) fn check_witnesses_non_empty(tx: &elements::Transaction) -> Result<(), Error> {
    if tx.input.iter().any(|e| e.witness.is_empty()) {
        return Err(Error::EmptyWitness);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /*
    use std::time::Instant;

    use crate::{
        clients::esplora_client::EsploraClient, BlockchainBackend, ElectrumClient, ElectrumUrl,
        Network,
    };

    #[test]
    #[ignore = "test with prod servers"]
    fn esplora_electrum_compare() {
        lwk_test_util::init_logging();

        let desc_str = lwk_test_util::TEST_DESCRIPTOR;

        let urls = [
            LIQUID_TESTNET_SOCKET,
            "https://blockstream.info/liquidtestnet/api",
            "https://liquid.network/liquidtestnet/api",
        ];

        let vec: Vec<Box<dyn BlockchainBackend>> = vec![
            Box::new(ElectrumClient::new(&ElectrumUrl::new(urls[0], true, true)).unwrap()),
            Box::new(EsploraClient::new(urls[1])),
            Box::new(EsploraClient::new(urls[2])),
        ];

        let mut prec = None;

        for (i, mut bb) in vec.into_iter().enumerate() {
            let tempdir = tempfile::tempdir().unwrap();
            let desc = desc_str.parse().unwrap();
            let mut wollet =
                crate::Wollet::with_fs_persist(Network::TestnetLiquid, desc, &tempdir)
                    .unwrap();

            let start = Instant::now();
            let first_update = bb.full_scan(&wollet).unwrap().unwrap();
            wollet.apply_update(first_update.clone()).unwrap();

            let balance = wollet.balance().unwrap();

            if let Some(prec) = prec.as_ref() {
                assert_eq!(&balance, prec);
            }
            prec = Some(balance);

            log::info!(
                "first run: {}: {:.2}s",
                urls[i],
                start.elapsed().as_secs_f64()
            );

            let start = Instant::now();
            let second_update = bb.full_scan(&wollet.state()).unwrap();
            if let Some(update) = second_update {
                // the tip could have been updated, checking no new tx have been found
                assert!(update.new_txs.unblinds.is_empty());
                assert!(update.scripts.is_empty());
                assert!(update.timestamps.is_empty());
                assert!(update.txid_height_new.is_empty());
                assert!(update.txid_height_delete.is_empty());
                assert_ne!(update.tip, first_update.tip);
            }
            log::info!(
                "second run: {}: {:.2}s",
                urls[i],
                start.elapsed().as_secs_f64()
            );
        }
    }
    * */
}
