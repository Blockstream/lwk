use crate::descriptor::{Chain, WolletDescriptor};
use crate::elements::{BlockHash, OutPoint, Script, Transaction, TxOutSecrets, Txid};
use crate::update::{default_blockheader, Update};
use crate::{BlindingPublicKey, Error};
use elements::bitcoin::bip32::ChildNumber;
use lwk_common::{DynStore, MemoryStore};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub const BATCH_SIZE: u32 = 20;
pub type Height = u32;
pub type Timestamp = u32;

const TXIDS_KEY: &str = "wollet:txids";
const CANNOT_UNBLIND_TXIDS_KEY: &str = "wollet:cannot_unblind_txids";

fn tx_key(txid: &Txid) -> String {
    format!("wollet:tx:{}", txid)
}

/// Height used to order txs, unconfirmed txs (`None`) are considered above any confirmed tx.
fn height_sort_key(height: Option<Height>) -> Height {
    height.unwrap_or(Height::MAX)
}

/// `Cache` is a cache of wallet data, like wallet transactions.
/// It is fully reconstructable from the CT Descriptor and the blockchain.
pub struct Cache {
    /// Store for all wallet transactions
    txs_store: Arc<dyn DynStore>,

    /// all txids in txs_store
    txids: HashSet<Txid>,

    /// contains all my script up to an empty batch of BATCHSIZE
    pub paths: HashMap<Script, (Chain, ChildNumber)>,

    /// inverse of `paths`, with the blinding public key for each script
    pub scripts: HashMap<(Chain, ChildNumber), (Script, Option<BlindingPublicKey>)>,

    /// contains only my wallet txs with the relative heights (None if unconfirmed)
    heights: HashMap<Txid, Option<Height>>,

    /// txids sorted by height descending, then txid descending (unconfirmed first)
    sorted_txids: Vec<Txid>,

    /// Wallet unspent outpoints and their script pubkeys
    unspent: HashMap<OutPoint, Script>,

    /// unblinded values
    unblinded: HashMap<OutPoint, TxOutSecrets>,

    /// txids of wallet txs where none of the wallet-owned inputs or outputs could be
    /// unblinded, i.e. `unblinded` has no entry for any of their relevant outpoints.
    ///
    /// Such transactions carry no balance information and are excluded by default from
    /// [`crate::Wollet::txs()`].
    cannot_unblind_txids: HashSet<Txid>,

    /// height and hash of tip of the blockchain
    pub tip: (Height, BlockHash),

    /// Contains the time of blocks at the given height. There are only heights containinig wallet txs
    pub timestamps: HashMap<Height, Timestamp>,

    /// last unused index for external addresses for current descriptor
    pub last_unused_external: AtomicU32,

    /// last unused index for internal addresses (changes) for current descriptor
    pub last_unused_internal: AtomicU32,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            txs_store: Arc::new(MemoryStore::default()),
            txids: HashSet::default(),
            paths: HashMap::default(),
            scripts: HashMap::default(),
            heights: HashMap::default(),
            sorted_txids: vec![],
            unspent: HashMap::new(),
            unblinded: HashMap::default(),
            cannot_unblind_txids: HashSet::default(),
            tip: (0, BlockHash::from_byte_array([0; 32])),
            last_unused_internal: 0.into(),
            last_unused_external: 0.into(),
            timestamps: HashMap::default(),
        }
    }
}

impl std::hash::Hash for Cache {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let mut vec: Vec<_> = self.all_txids().iter().collect();
        vec.sort();
        vec.hash(state);

        let mut vec: Vec<_> = self.paths.iter().collect();
        vec.sort();
        vec.hash(state);

        // We don't hash the blinding public key for backward compatibility reasons
        let mut vec: Vec<_> = self.scripts.iter().map(|(k, v)| (k, &v.0)).collect();
        vec.sort();
        vec.hash(state);

        let mut vec: Vec<_> = self.heights.iter().collect();
        vec.sort();
        vec.hash(state);

        let mut vec: Vec<_> = self.unblinded.iter().collect();
        vec.sort_by_key(|kv| kv.0);
        vec.hash(state);

        self.tip.hash(state);

        let mut vec: Vec<_> = self.timestamps.iter().collect();
        vec.sort();
        vec.hash(state);

        self.last_unused_external
            .load(Ordering::Relaxed)
            .hash(state);

        self.last_unused_internal
            .load(Ordering::Relaxed)
            .hash(state);
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Default, Debug)]
pub struct ScriptBatch {
    pub cached: bool,
    #[allow(clippy::type_complexity)]
    pub value: Vec<(Script, (Chain, ChildNumber, Option<BlindingPublicKey>))>,
}

impl Cache {
    pub fn new(txs_store: Arc<dyn DynStore>) -> Self {
        Self {
            txs_store,
            ..Self::default()
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn get_script_batch(
        &self,
        batch: u32,
        descriptor: &WolletDescriptor,
        ext_int: Chain,
    ) -> Result<ScriptBatch, Error> {
        let mut result = ScriptBatch {
            cached: true,
            ..Default::default()
        };

        // For Spks, return all scripts in batch 0, empty for subsequent batches
        if let Some(count) = descriptor.spk_count() {
            if batch > 0 {
                return Ok(result);
            }
            for j in 0..count as u32 {
                let child = ChildNumber::from_normal_idx(j)?;
                let (script, blinding_pubkey, cached) =
                    self.get_or_derive(Chain::External, child, descriptor)?;
                result.cached = cached;
                result
                    .value
                    .push((script, (Chain::External, child, blinding_pubkey)));
            }
            return Ok(result);
        }

        let start = batch * BATCH_SIZE;
        let end = start + BATCH_SIZE;
        for j in start..end {
            let child = ChildNumber::from_normal_idx(j)?;
            let (script, blinding_pubkey, cached) =
                self.get_or_derive(ext_int, child, descriptor)?;
            result.cached = cached;
            result
                .value
                .push((script, (ext_int, child, blinding_pubkey)));
        }

        Ok(result)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn get_or_derive(
        &self,
        ext_int: Chain,
        child: ChildNumber,
        descriptor: &WolletDescriptor,
    ) -> Result<(Script, Option<BlindingPublicKey>, bool), Error> {
        let opt_script = self.scripts.get(&(ext_int, child));
        let (script, blinding_pubkey, cached) = match opt_script {
            Some((script, blinding_pubkey)) => (script.clone(), *blinding_pubkey, true),
            None => {
                let (script, blinding_pubkey) =
                    descriptor.derive_script_and_blinding_key(ext_int, child)?;
                (script, blinding_pubkey, false)
            }
        };
        Ok((script, blinding_pubkey, cached))
    }

    pub fn sorted_txids(&self) -> impl Iterator<Item = (&Txid, &Option<Height>)> {
        self.sorted_txids.iter().map(|txid| {
            let height = self.heights.get(txid).unwrap_or(&None);
            (txid, height)
        })
    }

    pub fn unspent(&self) -> &HashMap<OutPoint, Script> {
        &self.unspent
    }

    pub fn tx_height(&self, txid: &Txid) -> Option<&Option<Height>> {
        self.heights.get(txid)
    }

    pub fn heights(&self) -> &HashMap<Txid, Option<Height>> {
        &self.heights
    }

    pub fn all_txs(&self) -> impl Iterator<Item = (Txid, Transaction)> + '_ {
        self.all_txids()
            .iter()
            .filter_map(|&txid| self.tx(&txid).map(|tx| (txid, tx)))
    }

    pub fn tx(&self, txid: &Txid) -> Option<Transaction> {
        // TODO: return result to handle the case where the store errors
        let bytes = self.txs_store.get(&tx_key(txid)).ok()??;
        elements::encode::deserialize(&bytes).ok()
    }

    /// Return the transaction from the in-memory `txs` slice when available, and
    /// fall back to the cache/store otherwise.
    ///
    /// This avoids hitting `self.tx()` for transactions downloaded in the current
    /// update, which can be more expensive when it reads from disk. The fallback is
    /// still required because some callers pass txids for already-known
    /// transactions, for example when only their confirmation height changed.
    pub(crate) fn tx_as_fallback(
        &self,
        txid: &Txid,
        txs: &[(Txid, Transaction)],
    ) -> Option<Transaction> {
        // Usually txs is small thus we do a linear search instead of building an HashMap
        txs.iter()
            .find(|(candidate, _)| candidate == txid)
            .map(|(_, tx)| tx.clone())
            .or_else(|| self.tx(txid))
    }

    fn outpoint_script(&self, outpoint: &OutPoint, txs: &[(Txid, Transaction)]) -> Option<Script> {
        self.tx_as_fallback(&outpoint.txid, txs).and_then(|tx| {
            tx.output
                .get(outpoint.vout as usize)
                .map(|txout| txout.script_pubkey.clone())
        })
    }

    pub fn all_txids(&self) -> &HashSet<Txid> {
        &self.txids
    }

    pub fn add_txids_from_txs_store(&mut self) {
        let txids: HashSet<Txid> = self
            .txs_store
            .get(TXIDS_KEY)
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| s.parse().ok())
            .collect();
        self.txids.extend(txids);
    }

    /// Load the "cannot unblind" txids computed in previous sessions.
    ///
    /// This is a single store read of a persisted snapshot (see [`Self::persist_cannot_unblind`]),
    /// as opposed to recomputing it by fetching every transaction from `txs_store`.
    pub fn add_cannot_unblind_from_store(&mut self) {
        let txids: HashSet<Txid> = self
            .txs_store
            .get(CANNOT_UNBLIND_TXIDS_KEY)
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| s.parse().ok())
            .collect();
        self.cannot_unblind_txids.extend(txids);
    }

    /// Persist the current "cannot unblind" txids snapshot, so it can be loaded back with
    /// [`Self::add_cannot_unblind_from_store`] without recomputing it from `txs_store`.
    fn persist_cannot_unblind(&self) -> Result<(), Error> {
        let txids = serde_json::to_vec(
            &self
                .cannot_unblind_txids
                .iter()
                .map(|t| t.to_string())
                .collect::<Vec<_>>(),
        )
        .map_err(Error::from)?;
        self.txs_store
            .put(CANNOT_UNBLIND_TXIDS_KEY, &txids)
            .map_err(Error::StoreError)
    }

    pub fn txs_store_is_persisted(&self) -> bool {
        self.txs_store.is_persisted()
    }

    fn rebuild_sorted_txids(&mut self) {
        let mut sorted: Vec<Txid> = self.heights.keys().cloned().collect();
        sorted.sort_by(|a, b| {
            // cannot panic here, sorted is heights keys
            let ha = height_sort_key(self.heights[a]);
            let hb = height_sort_key(self.heights[b]);
            hb.cmp(&ha).then(b.cmp(a))
        });
        self.sorted_txids = sorted;
    }

    /// Outpoints spent by the known txs (in `heights` but not in `skip`) with a
    /// `height_sort_key` of `min_key` or above.
    ///
    /// A spending tx cannot confirm before the tx it spends, so to check the outputs of a tx
    /// only the txs at its height or above, and the unconfirmed ones, need to be read.
    /// `sorted_txids` is ordered by descending height with unconfirmed txs first, so the
    /// iteration stops at the first lower tx. `Height::MIN` reads all the known txs. This
    /// requires `sorted_txids` to be rebuilt after `heights` is updated.
    fn spent_by_known_txs(
        &self,
        min_key: Height,
        skip: &HashSet<&Txid>,
        txs: &[(Txid, Transaction)],
    ) -> HashSet<OutPoint> {
        self.sorted_txids
            .iter()
            .take_while(|txid| {
                height_sort_key(self.heights.get(*txid).copied().flatten()) >= min_key
            })
            .filter(|txid| !skip.contains(txid))
            .filter_map(|txid| self.tx_as_fallback(txid, txs))
            .flat_map(|tx| tx.input.into_iter().map(|i| i.previous_output))
            .collect()
    }

    fn update_unspent(
        &mut self,
        txid_height_new: &[(Txid, Option<u32>)],
        deleted_txids: &[Txid],
        new_txs: &[(Txid, Transaction)],
        known_txids: &HashSet<Txid>,
        readded_unconfirmed: &HashSet<Txid>,
    ) {
        let txids_new: HashSet<&Txid> = txid_height_new.iter().map(|(txid, _)| txid).collect();

        let mut outputs_new: Vec<(OutPoint, Script)> = self
            .unblinded
            .keys()
            .filter(|op| txids_new.contains(&op.txid))
            // Do not (re)add new outputs from txs already known (e.g. height-only change)
            .filter(|op| !known_txids.contains(&op.txid))
            .filter_map(|op| {
                self.outpoint_script(op, new_txs)
                    .map(|script| (*op, script))
            })
            .filter(|(_, script)| self.paths.contains_key(script))
            .collect();

        // A tx that is new to `heights` can have outputs already spent by a known tx, for example
        // when it comes back after being deleted by a previous update, or when its spending tx
        // was found first. Inputs of the txs in this update are removed below.
        //
        // Scans can read servers that are at different heights, so a tx can be reported
        // unconfirmed while its spending tx is cached as confirmed, which is then not read.
        // - For a tx coming back unconfirmed, all the known txs are read.
        // - The unspent outputs of known txs in this update, for example whose height changed,
        //   are checked again, so that an output added with an inconsistent height is removed
        //   once a scan reports its height.
        let known_in_update: HashSet<&Txid> = txids_new
            .iter()
            .copied()
            .filter(|txid| known_txids.contains(*txid))
            .collect();
        let known_unspent: Vec<OutPoint> = if known_in_update.is_empty() {
            Vec::new()
        } else {
            self.unspent
                .keys()
                .filter(|op| known_in_update.contains(&op.txid))
                .copied()
                .collect()
        };
        let min_key = if outputs_new
            .iter()
            .any(|(op, _)| readded_unconfirmed.contains(&op.txid))
        {
            Some(Height::MIN)
        } else {
            outputs_new
                .iter()
                .map(|(op, _)| op)
                .chain(known_unspent.iter())
                .map(|op| height_sort_key(self.heights.get(&op.txid).copied().flatten()))
                .min()
        };
        if let Some(min_key) = min_key {
            let spent = self.spent_by_known_txs(min_key, &txids_new, new_txs);
            outputs_new.retain(|(op, _)| !spent.contains(op));
            self.unspent.retain(|op, _| !spent.contains(op));
        }

        let inputs_new: HashSet<OutPoint> = txids_new
            .iter()
            .filter_map(|txid| self.tx_as_fallback(txid, new_txs))
            .flat_map(|tx| tx.input.into_iter().map(|i| i.previous_output))
            .collect();

        let inputs_to_restore: Vec<(OutPoint, Script)> = deleted_txids
            .iter()
            // Merged updates can still carry the full transaction in `new_txs` even
            // when the resulting update marks its txid as deleted.
            .filter_map(|txid| self.tx_as_fallback(txid, new_txs))
            .flat_map(|tx| tx.input.into_iter().map(|i| i.previous_output))
            .filter(|op| self.unblinded.contains_key(op))
            .filter_map(|op| {
                self.outpoint_script(&op, new_txs)
                    .map(|script| (op, script))
            })
            .filter(|(_, script)| self.paths.contains_key(script))
            .collect();

        // Add outputs of new txs
        self.unspent.extend(outputs_new);
        // Add inputs of deleted txs (they are utxos now)
        self.unspent.extend(inputs_to_restore);
        // Remove inputs of new txs (they are spent now)
        self.unspent.retain(|o, _| !inputs_new.contains(o));
        // Remove outputs of deleted txs (after adding inputs, so that an output spent
        // by another deleted tx does not remain in unspent)
        self.unspent
            .retain(|o, _| deleted_txids.iter().all(|txid| txid != &o.txid));
    }

    fn update_unspent_from_snapshot(
        &mut self,
        unspent: &[(OutPoint, Script)],
        txs: &[(Txid, Transaction)],
    ) {
        let unspent = unspent
            .iter()
            // As in `update_unspent`, an output that cannot be unblinded (e.g. sent to a wallet
            // script with another blinding key) is not a wallet utxo.
            .filter(|(op, _)| self.unblinded.contains_key(op))
            .filter_map(|(op, script)| {
                self.unspent
                    .get(op)
                    .cloned()
                    .or_else(|| {
                        if script.is_empty() {
                            None
                        } else {
                            Some(script.clone())
                        }
                    })
                    .or_else(|| self.outpoint_script(op, txs))
                    .map(|script| (*op, script))
            })
            .collect();
        self.unspent = unspent;
    }

    fn update_heights(&mut self, new: &[(Txid, Option<u32>)], to_delete: &[Txid]) {
        self.heights.retain(|k, _| !to_delete.contains(k));
        self.heights.extend(new.iter().copied());
    }

    /// Set whether `tx` cannot be unblinded, i.e. none of its outputs nor the previous
    /// outputs of its inputs have an entry in `self.unblinded`.
    ///
    /// Returns whether this actually changed `self.cannot_unblind_txids`.
    fn set_cannot_unblind(&mut self, txid: &Txid, tx: &Transaction) -> bool {
        let has_unblinded = (0..tx.output.len()).any(|vout| {
            self.unblinded
                .contains_key(&OutPoint::new(*txid, vout as u32))
        }) || tx
            .input
            .iter()
            .any(|i| self.unblinded.contains_key(&i.previous_output));
        if has_unblinded {
            self.cannot_unblind_txids.remove(txid)
        } else {
            self.cannot_unblind_txids.insert(*txid)
        }
    }

    /// Update the "cannot unblind" txids using only the given `txs`, without touching
    /// `txs_store` for reads, and persist the resulting snapshot if it changed.
    ///
    /// This is called on every applied update, including when replaying persisted updates
    /// on wallet restore. In that case `txs` is empty, since the transactions are not
    /// carried by the update once they've already been persisted (see
    /// [`crate::update::UpdatesPersister::persist`]) and this is a no-op: restore instead
    /// loads the up to date snapshot in one shot via [`Self::add_cannot_unblind_from_store`],
    /// which avoids a `txs_store` read per transaction.
    fn update_cannot_unblind(&mut self, txs: &[(Txid, Transaction)]) -> Result<(), Error> {
        let mut changed = false;
        for (txid, tx) in txs {
            changed |= self.set_cannot_unblind(txid, tx);
        }
        if changed {
            self.persist_cannot_unblind()?;
        }
        Ok(())
    }

    /// Recompute the "cannot unblind" status of the given `txids`, fetching each transaction
    /// from the store, and persist the resulting snapshot if it changed.
    ///
    /// Used after unblinding info changes outside of the normal update flow, e.g.
    /// [`crate::Wollet::reunblind()`]. Unlike [`Self::update_cannot_unblind`] this does hit
    /// `txs_store`, which is fine since callers of this already scan every wallet transaction.
    pub(crate) fn refresh_cannot_unblind(
        &mut self,
        txids: impl IntoIterator<Item = Txid>,
    ) -> Result<(), Error> {
        let mut changed = false;
        for txid in txids {
            if let Some(tx) = self.tx(&txid) {
                changed |= self.set_cannot_unblind(&txid, &tx);
            }
        }
        if changed {
            self.persist_cannot_unblind()?;
        }
        Ok(())
    }

    /// Whether `txid` cannot be unblinded, i.e. none of its wallet-owned inputs or outputs
    /// could be unblinded.
    pub fn cannot_unblind(&self, txid: &Txid) -> bool {
        self.cannot_unblind_txids.contains(txid)
    }

    fn extend_all_txs(&mut self, txs: &[(Txid, Transaction)]) -> Result<(), Error> {
        for (txid, tx) in txs {
            self.txs_store
                .put(&tx_key(txid), &elements::encode::serialize(tx))
                .map_err(Error::StoreError)?;
            self.txids.insert(*txid);
        }
        if !txs.is_empty() {
            // TODO: order keys
            let txids =
                serde_json::to_vec(&self.txids.iter().map(|t| t.to_string()).collect::<Vec<_>>())
                    .map_err(Error::from)?;
            self.txs_store
                .put(TXIDS_KEY, &txids)
                .map_err(Error::StoreError)?;
        }
        Ok(())
    }

    /// Advance the last unused indexes according to `update`.
    ///
    /// Must be called after `paths` and the txs have been updated.
    fn update_last_unused(&mut self, update: &Update) {
        if update.version >= 4 {
            self.last_unused_external
                .fetch_max(update.last_unused.external, Ordering::Relaxed);
            self.last_unused_internal
                .fetch_max(update.last_unused.internal, Ordering::Relaxed);
        } else {
            let mut last_used_internal = None;
            let mut last_used_external = None;
            // Also include deleted txids: a tx that was seen and then deleted (e.g. a phantom tx
            // applied locally but not confirmed on-chain) should still count as having used its
            // addresses so those addresses are not reused. This matters for merged updates where
            // phantom txids are removed from txid_height_new but still appear in txid_height_delete.
            let txids_for_last_used: Vec<Txid> = update
                .txid_height_new
                .iter()
                .map(|(t, _)| *t)
                .chain(update.txid_height_delete.iter().copied())
                .collect();
            for txid in txids_for_last_used {
                if let Some(tx) = self.tx_as_fallback(&txid, &update.new_txs.txs) {
                    for output in tx.output.iter() {
                        if let Some((ext_int, ChildNumber::Normal { index })) =
                            self.paths.get(&output.script_pubkey)
                        {
                            match ext_int {
                                Chain::External => match last_used_external {
                                    None => last_used_external = Some(index),
                                    Some(last) if index > last => last_used_external = Some(index),
                                    _ => {}
                                },
                                Chain::Internal => match last_used_internal {
                                    None => last_used_internal = Some(index),
                                    Some(last) if index > last => last_used_internal = Some(index),
                                    _ => {}
                                },
                            }
                        }
                    }
                }
            }
            if let Some(last_used_external) = last_used_external {
                self.last_unused_external
                    .fetch_max(last_used_external + 1, Ordering::Relaxed);
            }
            if let Some(last_used_internal) = last_used_internal {
                self.last_unused_internal
                    .fetch_max(last_used_internal + 1, Ordering::Relaxed);
            }
        }
    }

    /// Apply an update, already validated by the caller.
    ///
    /// `scripts` are the `update` scripts with the missing blinding public keys filled in.
    pub fn update(
        &mut self,
        update: &Update,
        scripts: Vec<(Chain, ChildNumber, Script, Option<BlindingPublicKey>)>,
        utxo_only: bool,
    ) -> Result<(), Error> {
        // TODO: cleanup this functions
        let Update {
            version,
            wollet_status: _, // checked by the caller
            new_txs,
            txid_height_new,
            txid_height_delete,
            timestamps,
            scripts_with_blinding_pubkey: _, // see `scripts`
            tip,
            unspent,
            last_unused: _, // see `update_last_unused`
        } = update;
        let txs = &new_txs.txs;
        // Unlike client delta updates, a persisted v5 update is a snapshot
        let use_unspent_snapshot = *version >= 5;

        if *tip != default_blockheader() {
            self.tip = (tip.height, tip.block_hash());
        }
        self.extend_unblinded(new_txs.unblinds.iter().copied());
        for (chain, child, script, blinding_pubkey) in scripts {
            self.paths.insert(script.clone(), (chain, child));
            self.scripts
                .insert((chain, child), (script, blinding_pubkey));
        }

        // Txs coming back unconfirmed after a previous update deleted them, they are still in the
        // txs store. A server reporting a tx as confirmed has seen its block, so the spending tx
        // is at that height or above, while one reporting it as unconfirmed can be behind the
        // cached spending tx.
        let readded_unconfirmed: HashSet<Txid> = txid_height_new
            .iter()
            .filter(|(txid, height)| {
                height.is_none() && !self.heights.contains_key(txid) && self.txids.contains(txid)
            })
            .map(|(txid, _)| *txid)
            .collect();
        self.extend_all_txs(txs)?;
        // Txids known before this update, so `update_unspent` can distinguish new
        // txs from txs whose height only changed.
        let known_txids: HashSet<Txid> = self.heights.keys().cloned().collect();
        self.update_heights(txid_height_new, txid_height_delete);
        // A snapshot must reconstruct txids without transaction payloads, which are
        // already available in the txs store.
        if use_unspent_snapshot {
            self.txids.extend(txid_height_delete);
            self.txids
                .extend(txid_height_new.iter().map(|(txid, _)| *txid));
        }
        self.update_cannot_unblind(txs)?;
        self.rebuild_sorted_txids();
        if use_unspent_snapshot || utxo_only {
            self.update_unspent_from_snapshot(unspent, txs);
        } else {
            self.update_unspent(
                txid_height_new,
                txid_height_delete,
                txs,
                &known_txids,
                &readded_unconfirmed,
            );
        }
        self.timestamps.extend(timestamps.iter().copied());
        self.update_last_unused(update);
        Ok(())
    }

    pub fn get_unblinded(&self, outpoint: &OutPoint) -> Option<&TxOutSecrets> {
        self.unblinded.get(outpoint)
    }

    pub fn all_unblinded(&self) -> &HashMap<OutPoint, TxOutSecrets> {
        &self.unblinded
    }

    pub fn extend_unblinded(
        &mut self,
        unblinded: impl IntoIterator<Item = (OutPoint, TxOutSecrets)>,
    ) {
        self.unblinded.extend(unblinded);
    }
}

#[cfg(test)]
mod tests {
    use crate::update::{default_blockheader, DownloadTxResult, Update};
    use crate::{cache::Cache, WolletDescriptor};
    use elements::{Address, AddressParams, Transaction, Txid};
    use elements_miniscript::ConfidentialDescriptor;
    use std::{
        collections::hash_map::DefaultHasher,
        convert::TryInto,
        hash::{Hash, Hasher},
        str::FromStr,
    };
    use tempfile::TempDir;

    #[test]
    fn test_address_derivation() {
        let tempdir = TempDir::new().unwrap();
        let mut dir = tempdir.path().to_path_buf();
        dir.push("store");
        let xpub = "tpubDD7tXK8KeQ3YY83yWq755fHY2JW8Ha8Q765tknUM5rSvjPcGWfUppDFMpQ1ScziKfW3ZNtZvAD7M3u7bSs7HofjTD3KP3YxPK7X6hwV8Rk2";
        let master_blinding_key =
            "9c8e4f05c7711a98c838be228bcb84924d4570ca53f35fa1c793e58841d47023";
        let checksum = "8w7cjcha";
        let desc_str = format!("ct(slip77({master_blinding_key}),elwpkh({xpub}/*))#{checksum}");
        let desc = ConfidentialDescriptor::<_>::from_str(&desc_str).unwrap();
        let desc: WolletDescriptor = desc.try_into().unwrap();
        let addr1 = desc.address(0, &AddressParams::LIQUID_TESTNET).unwrap();

        let cache = Cache::default();

        let x = cache
            .get_script_batch(
                0,
                &desc.as_single_descriptors().unwrap()[0],
                crate::descriptor::Chain::External,
            )
            .unwrap();
        assert_eq!(format!("{:?}", x.value[0]), "(Script(OP_0 OP_PUSHBYTES_20 d11ef9e68385138627b09d52d6fe12662d049224), (External, Normal { index: 0 }, Some(PublicKey(0525054b498a69342d90750ed5e8f91cb6fb4da48735fd7011fdbcfc0e8edee1f0a30ed1e5c1d730e281b73f70f02dec2cbe20d0ac864d3d3d6942a02d66c6e3))))");
        assert_ne!(x.value[0], x.value[1]);
        let addr2 = Address::from_script(
            &x.value[0].0,
            x.value[0].1 .2,
            &AddressParams::LIQUID_TESTNET,
        )
        .unwrap();
        assert_eq!(addr1, addr2)
    }

    #[test]
    fn test_cache_hash() {
        let mut cache = Cache::default();
        let mut hasher = DefaultHasher::new();
        cache.hash(&mut hasher);
        assert_eq!(11565483422739161174, hasher.finish());

        cache.heights.insert(Txid::from_byte_array([0; 32]), None);
        let mut hasher = DefaultHasher::new();
        cache.hash(&mut hasher);
        assert_eq!(12004253425667158821, hasher.finish());

        // TODO test other fields change the hash
    }

    #[test]
    fn test_v5_restore_keeps_deleted_txids() {
        let tx = Transaction {
            version: 2,
            lock_time: elements::LockTime::ZERO,
            input: vec![],
            output: vec![],
        };
        let txid = tx.txid();
        let update = |version, txs, txid_height_new, txid_height_delete| Update {
            version,
            wollet_status: 0,
            new_txs: DownloadTxResult {
                txs,
                unblinds: vec![],
            },
            txid_height_new,
            txid_height_delete,
            timestamps: vec![],
            scripts_with_blinding_pubkey: vec![],
            tip: default_blockheader(),
            unspent: vec![],
            last_unused: Default::default(),
        };
        let add = update(4, vec![(txid, tx)], vec![(txid, None)], vec![]);
        let delete = update(4, vec![], vec![], vec![txid]);
        let mut live = Cache::default();
        live.update(&add, vec![], false).unwrap();
        live.update(&delete, vec![], false).unwrap();

        assert!(live.all_txids().contains(&txid));

        // A merged persisted update may only mention a historical transaction in
        // `txid_height_delete`. The transaction is still present in the txs store,
        // so restoring the authoritative v5 snapshot must reconstruct its txid.
        let mut restored = Cache::default();
        let snapshot = update(5, vec![], vec![], vec![txid]);
        restored.update(&snapshot, vec![], false).unwrap();

        assert_eq!(live.all_txids(), restored.all_txids());
    }

    #[test]
    fn test_output_spent_by_known_tx_is_not_unspent() {
        use crate::descriptor::Chain;
        use elements::bitcoin::bip32::ChildNumber;
        use elements::confidential::{AssetBlindingFactor, ValueBlindingFactor};
        use elements::{AssetId, OutPoint, Script, TxIn, TxOut, TxOutSecrets};

        let script = Script::from(vec![0x51]);
        // A pays one output to a wallet script.
        let a = Transaction {
            version: 2,
            lock_time: elements::LockTime::ZERO,
            input: vec![],
            output: vec![TxOut {
                script_pubkey: script.clone(),
                ..Default::default()
            }],
        };
        let a_txid = a.txid();
        let a0 = OutPoint::new(a_txid, 0);
        // B spends A:0.
        let b = Transaction {
            version: 2,
            lock_time: elements::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: a0,
                ..Default::default()
            }],
            output: vec![],
        };
        let b_txid = b.txid();
        let secrets = TxOutSecrets::new(
            AssetId::from_byte_array([1u8; 32]),
            AssetBlindingFactor::zero(),
            1000,
            ValueBlindingFactor::zero(),
        );

        // (new txids with heights, deleted txids, downloaded txs)
        type Step = (
            Vec<(Txid, Option<u32>)>,
            Vec<Txid>,
            Vec<(Txid, Transaction)>,
        );
        let a_seen =
            |height| -> Step { (vec![(a_txid, height)], vec![], vec![(a_txid, a.clone())]) };
        let a_back = |height| -> Step { (vec![(a_txid, height)], vec![], vec![]) };
        let b_seen =
            |height| -> Step { (vec![(b_txid, height)], vec![], vec![(b_txid, b.clone())]) };
        let a_missing: Step = (vec![], vec![a_txid], vec![]);
        // C is an unrelated wallet tx.
        let c = Transaction {
            version: 2,
            lock_time: elements::LockTime::ZERO,
            input: vec![],
            output: vec![],
        };
        let c_seen = |height| -> Step {
            (
                vec![(c.txid(), height)],
                vec![],
                vec![(c.txid(), c.clone())],
            )
        };

        let cases: Vec<(&str, Vec<Step>, bool)> = vec![
            (
                // A drops out of the history for one scan while B stays, then comes back.
                "re-added tx, confirmed spender",
                vec![
                    a_seen(Some(100)),
                    b_seen(Some(101)),
                    a_missing.clone(),
                    a_back(Some(100)),
                ],
                false,
            ),
            (
                "re-added tx, unconfirmed spender",
                vec![
                    a_seen(Some(100)),
                    b_seen(None),
                    a_missing.clone(),
                    a_back(Some(100)),
                ],
                false,
            ),
            (
                // B is found first, through another wallet script, then A is found.
                "first seen tx, already known spender",
                vec![b_seen(Some(101)), a_seen(Some(100))],
                false,
            ),
            (
                "first seen tx, already known spender in the same block",
                vec![b_seen(Some(100)), a_seen(Some(100))],
                false,
            ),
            (
                // A comes back from a server that has not seen block 101 yet, while a previous
                // scan cached B at 101.
                "re-added tx reported unconfirmed, spender confirmed",
                vec![
                    a_seen(None),
                    b_seen(None),
                    (vec![(b_txid, Some(101))], vec![a_txid], vec![]),
                    a_back(None),
                ],
                false,
            ),
            (
                "re-added tx reported unconfirmed, spender confirmed below the last block",
                vec![
                    a_seen(None),
                    b_seen(None),
                    (vec![(b_txid, Some(101))], vec![a_txid], vec![]),
                    c_seen(Some(102)),
                    a_back(None),
                ],
                false,
            ),
            (
                // A is first reported by a server that has not seen block 101 yet, then with its
                // height.
                "first seen tx reported unconfirmed, then confirmed",
                vec![b_seen(Some(101)), a_seen(None), a_back(Some(101))],
                false,
            ),
            (
                "re-added tx, no spender",
                vec![a_seen(Some(100)), a_missing, a_back(Some(100))],
                true,
            ),
        ];

        for (name, steps, expected_unspent) in cases {
            let mut cache = Cache::default();
            cache
                .paths
                .insert(script.clone(), (Chain::External, ChildNumber::from(0)));
            cache.extend_unblinded([(a0, secrets)]);
            for (txid_height_new, txid_height_delete, txs) in steps {
                let update = Update {
                    // A delta update, not a v5 snapshot, so that `update_unspent` is used.
                    version: 4,
                    wollet_status: 0,
                    new_txs: DownloadTxResult {
                        txs,
                        unblinds: vec![],
                    },
                    txid_height_new,
                    txid_height_delete,
                    timestamps: vec![],
                    scripts_with_blinding_pubkey: vec![],
                    tip: default_blockheader(),
                    unspent: vec![],
                    last_unused: Default::default(),
                };
                cache.update(&update, vec![], false).unwrap();
            }
            assert_eq!(
                cache.unspent().contains_key(&a0),
                expected_unspent,
                "{name}"
            );
        }
    }
}
