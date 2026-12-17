use lending_contracts::programs::{
    asset_auth_vault::AssetAuthVault,
    issuance_factory::{IssuanceFactory, IssuanceFactoryParameters},
    program::SimplexProgram,
};
use lwk_wollet::elements::{AssetId, OutPoint, Script, Transaction, TxIn, TxOut};
use simplex::provider::SimplicityNetwork;

use super::LendingError;

pub(crate) fn check_issuance(
    txin: &TxIn,
    asset_sats: Option<u64>,
    token_sats: Option<u64>,
) -> Result<Option<AssetId>, &str> {
    let issuance = &txin.asset_issuance;

    match (asset_sats, token_sats) {
        (None, None) => {
            if !issuance.is_null() {
                return Err("input should not be an issuance input");
            }
            return Ok(None);
        }
        _ => {
            if issuance.amount.explicit() != asset_sats {
                return Err("issuance asset amount mismatch");
            }
            if issuance.inflation_keys.explicit() != token_sats {
                return Err("issuance token amount mismatch");
            }
        }
    }

    Ok(Some(txin.issuance_ids().0))
}

pub(crate) fn parse_explicit(out: &TxOut) -> Result<(AssetId, u64, Script), &str> {
    if !out.nonce.is_null()
        || !out.witness.rangeproof.is_empty()
        || !out.witness.surjection_proof.is_empty()
    {
        return Err("output is not explicit");
    }
    let asset = out.asset.explicit().ok_or("output asset is not explicit")?;
    let value = out.value.explicit().ok_or("output value is not explicit")?;
    let script = out.script_pubkey.clone();
    Ok((asset, value, script))
}

pub(crate) fn get_issuance_factory(network: &SimplicityNetwork) -> IssuanceFactory {
    let params = IssuanceFactoryParameters {
        issuing_utxos_count: 2,
        reissuance_flags: 0,
        network: *network,
    };
    IssuanceFactory::new(params)
}

pub(crate) fn get_prevout(tx: &Transaction, outpoint: OutPoint) -> Result<&TxOut, &str> {
    if outpoint.txid != tx.txid() {
        Err("input txid mismatch")?
    }

    tx.output
        .get(outpoint.vout as usize)
        .ok_or("input not found")
}

/// Verify change and fee outputs: they must not replicate any protocol script and, when
/// explicit, must only hold one of the allowed assets. Blinded outputs are skipped.
pub(crate) fn check_change_outputs<'a>(
    outputs: impl Iterator<Item = &'a TxOut>,
    forbidden_scripts: &[&Script],
    allowed_assets: &[AssetId],
) -> Result<(), &'static str> {
    for out in outputs {
        let script = &out.script_pubkey;
        if forbidden_scripts.contains(&script) || script.is_op_return() {
            return Err("unexpected change output script");
        }
        let Ok((asset, _, _)) = parse_explicit(out) else {
            continue;
        };
        if !allowed_assets.contains(&asset) {
            return Err("unexpected change output asset");
        }
    }
    Ok(())
}

/// Verify that output `vout` of `tx` is the given active vault: same asset, same script (which
/// commits to the vault parameters and `already_supplied`) and the matching amount.
pub(crate) fn verify_active_vault_output(
    tx: &Transaction,
    vout: u32,
    vault: &AssetAuthVault,
) -> Result<TxOut, LendingError> {
    let txout = tx.output.get(vout as usize).ok_or_else(|| {
        LendingError::InvalidOfferRepayment(format!(
            "vault output {vout} not found in covenant transaction"
        ))
    })?;

    let (asset, amount, script) = parse_explicit(txout)
        .map_err(|msg| LendingError::InvalidOfferRepayment(msg.to_string()))?;

    if asset != vault.get_parameters().vault_asset_id
        || amount != vault.get_already_supplied_amount()
        || script != vault.get_script_pubkey()
    {
        return Err(LendingError::InvalidOfferRepayment(format!(
            "vault output {vout} does not match the reconstructed active vault"
        )));
    }

    Ok(txout.clone())
}
