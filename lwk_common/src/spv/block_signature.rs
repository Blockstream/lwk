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
            // Explicitly check that the hash matches the witness script (elements-miniscript does not check the witness script hash in its covenant branch)
            // https://github.com/ElementsProject/elements-miniscript/blob/180b2740fb633a8b53c2cf024f1c76662b2eb550/src/interpreter/inner.rs#L217-L220
            let Some(witness_script) = signblock_witness.last() else {
                return false;
            };
            if Script::from(witness_script.clone()).to_v0_p2wsh() != *signblockscript {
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

#[cfg(test)]
mod tests {
    use super::*;
    use elements::dynafed::Params;
    use elements::encode::deserialize;
    use elements::{BlockHash, TxMerkleNode};

    fn header_2_963_520() -> BlockHeader {
        let hex = include_str!("../../../lwk_test_util/test_data/block_header_2_963_520.hex");
        deserialize(&elements::hex::decode_to_vec(hex.trim()).unwrap()).unwrap()
    }

    fn signblockscript(header: &BlockHeader) -> Script {
        match &header.ext {
            BlockExtData::Dynafed { current, .. } => current.signblockscript().unwrap().clone(),
            BlockExtData::Proof { .. } => panic!("expected a dynafed header"),
        }
    }

    fn params_mut(header: &mut BlockHeader) -> (&mut Params, &mut Params) {
        match &mut header.ext {
            BlockExtData::Dynafed {
                current, proposed, ..
            } => (current, proposed),
            BlockExtData::Proof { .. } => panic!("expected a dynafed header"),
        }
    }

    fn witness_mut(header: &mut BlockHeader) -> &mut Vec<Vec<u8>> {
        match &mut header.ext {
            BlockExtData::Dynafed {
                signblock_witness, ..
            } => signblock_witness,
            BlockExtData::Proof { .. } => panic!("expected a dynafed header"),
        }
    }

    fn header_1() -> BlockHeader {
        let raw = include_bytes!("../../../lwk_test_util/test_data/afafbbdfc52a45e51a3b634f391f952f6bdfd14ef74b34925954b4e20d0ad639.raw");
        deserialize::<elements::Block>(raw).unwrap().header
    }

    fn challenge(header: &BlockHeader) -> Script {
        match &header.ext {
            BlockExtData::Proof { challenge, .. } => challenge.clone(),
            BlockExtData::Dynafed { .. } => panic!("expected a legacy header"),
        }
    }

    fn edit_legacy_sigs(header: &mut BlockHeader, edit: fn(&mut Vec<Vec<u8>>)) {
        let BlockExtData::Proof { solution, .. } = &mut header.ext else {
            panic!("expected a legacy header")
        };
        let mut sigs: Vec<Vec<u8>> = solution
            .instructions()
            .skip(1)
            .map(|push| match push.unwrap() {
                Instruction::PushBytes(sig) => sig.to_vec(),
                Instruction::Op(op) => panic!("unexpected {op}"),
            })
            .collect();
        edit(&mut sigs);
        let mut builder = Builder::new().push_int(0);
        for sig in sigs {
            builder = builder.push_slice(&sig);
        }
        *solution = builder.into_script();
    }

    #[test]
    fn test_verify_block_sig_dynafed() {
        let header = header_2_963_520();
        assert!(header.is_dynafed());
        assert!(verify_block_signature(&header, &signblockscript(&header)));
    }

    #[test]
    fn test_verify_block_sig_legacy() {
        let header = header_1();
        assert!(!header.is_dynafed());
        assert!(verify_block_signature(&header, &challenge(&header)));
    }

    #[test]
    fn test_verify_block_sig_dynafed_fails() {
        let header = header_2_963_520();
        let script = signblockscript(&header);

        type Tamper = fn(&mut BlockHeader);
        let cases: [(&str, Tamper); 11] = [
            ("tampered version", |h| h.version ^= 1),
            ("tampered prev blockhash", |h| {
                h.prev_blockhash = BlockHash::from_byte_array([0; 32])
            }),
            ("tampered merkle root", |h| {
                h.merkle_root = TxMerkleNode::from_byte_array([0; 32])
            }),
            ("tampered time", |h| h.time += 1),
            ("tampered height", |h| h.height += 1),
            ("tampered current params", |h| {
                let (current, _) = params_mut(h);
                *current = current.clone().into_compact().unwrap();
            }),
            ("tampered proposed params", |h| {
                let (current, proposed) = params_mut(h);
                *proposed = match proposed {
                    Params::Null => current.clone(),
                    _ => Params::Null,
                };
            }),
            ("cleared witness", |h| witness_mut(h).clear()),
            ("missing signature", |h| {
                witness_mut(h).remove(1);
            }),
            ("non ALL sighash", |h| {
                let sig = &mut witness_mut(h)[1];
                *sig.last_mut().unwrap() = EcdsaSighashType::None as u8;
            }),
            ("legacy header", |h| {
                h.ext = BlockExtData::Proof {
                    challenge: Script::new(),
                    solution: Script::new(),
                }
            }),
        ];
        for (name, tamper) in cases {
            let mut tampered = header.clone();
            tamper(&mut tampered);
            assert!(!verify_block_signature(&tampered, &script), "{name}");
        }

        // A script the witness does not commit to.
        let other = Script::new_v0_wsh(&elements::WScriptHash::from_byte_array([0; 32]));
        assert!(!verify_block_signature(&header, &other));
    }

    #[test]
    fn test_verify_block_sig_legacy_fails() {
        let header = header_1();
        let script = challenge(&header);

        let mut tampered = header.clone();
        tampered.time += 1;
        assert!(!verify_block_signature(&tampered, &script));

        type Edit = fn(&mut Vec<Vec<u8>>);
        let cases: [(&str, Edit); 3] = [
            ("missing signature", |sigs| {
                sigs.pop();
            }),
            ("signatures out of order", |sigs| sigs.swap(0, 1)),
            ("sighash byte appended", |sigs| {
                sigs[0].push(EcdsaSighashType::All as u8)
            }),
        ];
        for (name, edit) in cases {
            let mut tampered = header.clone();
            edit_legacy_sigs(&mut tampered, edit);
            assert!(!verify_block_signature(&tampered, &script), "{name}");
        }

        // A script other than the challenge.
        let other = signblockscript(&header_2_963_520());
        assert!(!verify_block_signature(&header, &other));
    }
}
