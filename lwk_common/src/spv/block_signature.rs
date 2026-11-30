//! Verify the blocksigners' signature of a block header.

use elements::script::{Builder, Instruction};
use elements::secp256k1_zkp::{Message, Secp256k1};
use elements::{BlockExtData, BlockHeader, EcdsaSighashType, LockTime, Script, Sequence};
use elements_miniscript::interpreter::KeySigPair;
use elements_miniscript::{Interpreter, NoExt};

/// Checks that `header` is signed under `signblockscript`.
///
/// Supports only multisig `signblockscript` for legacy headers and P2WSH for dynafed headers.
///
/// **Experimental**: this API might change without notice.
pub fn verify_block_signature(header: &BlockHeader, signblockscript: &Script) -> bool {
    let (script_sig, witness): (Script, &[Vec<u8>]) = match &header.ext {
        BlockExtData::Dynafed {
            current,
            signblock_witness,
            ..
        } => {
            if current.signblockscript() != Some(signblockscript) {
                return false;
            }
            (Script::new(), signblock_witness)
        }
        BlockExtData::Proof {
            challenge,
            solution,
        } => {
            if challenge != signblockscript {
                return false;
            }
            match legacy_script_sig(solution) {
                Some(script_sig) => (script_sig, &[]),
                None => return false,
            }
        }
    };

    // Elements block signing doesn't satisfy timelocks, so none is made available.
    let interpreter = match Interpreter::<NoExt>::from_txdata_ext(
        signblockscript,
        &script_sig,
        witness,
        Sequence::ZERO,
        LockTime::ZERO,
    ) {
        Ok(interpreter) => interpreter,
        Err(_) => return false,
    };

    let secp = Secp256k1::verification_only();
    let msg = Message::from_digest(header.block_hash().to_byte_array());
    let verify_sig = |key_sig: &KeySigPair| match key_sig.as_ecdsa() {
        Some((pk, (sig, sighash_type))) => {
            sighash_type == EcdsaSighashType::All
                && secp.verify_ecdsa(&msg, &sig, &pk.inner).is_ok()
        }
        // Elements doesn't verify Schnorr block signatures: block proofs are checked without the taproot flag.
        // https://github.com/ElementsProject/elements/blob/acbf560ac73985ce6517c2b9f77d709ff8f5888e/src/block_proof.cpp#L41-L51
        None => false,
    };

    let mut constraints = interpreter.iter_custom(Box::new(verify_sig), None);
    constraints.all(|constraint| constraint.is_ok())
}

// Pre-dynafed signatures don't have sighash byte, so append `SIGHASH_ALL` to satisfy the interpreter.
fn legacy_script_sig(solution: &Script) -> Option<Script> {
    let pushes = match solution
        .instructions_minimal()
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(pushes) => pushes,
        Err(_) => return None,
    };
    // OP_0 <sigs>
    let [Instruction::PushBytes([]), sigs @ ..] = pushes.as_slice() else {
        return None;
    };

    let mut script_sig = Builder::new().push_int(0);
    for sig in sigs {
        let Instruction::PushBytes(sig) = sig else {
            return None;
        };
        let mut sig = sig.to_vec();
        // https://github.com/ElementsProject/elements/blob/acbf560ac73985ce6517c2b9f77d709ff8f5888e/src/script/interpreter.cpp#L297-L300
        sig.push(EcdsaSighashType::All as u8);
        script_sig = script_sig.push_slice(&sig);
    }
    Some(script_sig.into_script())
}
