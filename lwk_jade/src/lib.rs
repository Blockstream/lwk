#![doc = include_str!("../README.md")]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod consts;
pub mod error;
pub mod get_receive_address;
pub mod protocol;
pub mod register_multisig;
pub mod sign_liquid_tx;

#[cfg(any(feature = "sync", feature = "asyncr"))]
mod anti_exfil;
#[cfg(feature = "asyncr")]
pub mod asyncr;
#[cfg(any(feature = "sync", feature = "asyncr"))]
mod client_common;
#[cfg(any(feature = "sync", feature = "asyncr", feature = "fuzzing"))]
mod response;
#[cfg(any(feature = "sync", feature = "asyncr"))]
mod sign_message;
#[cfg(any(feature = "sync", feature = "asyncr"))]
mod sign_pset_common;

#[cfg(feature = "test_emulator")]
mod jade_emulator;

#[cfg(feature = "test_emulator")]
pub use jade_emulator::{TestJadeEmulator, TestJadeEmulatorGuard};

#[cfg(feature = "sync")]
mod sync;

pub use consts::{BAUD_RATE, TIMEOUT};
use elements::bitcoin::bip32::DerivationPath;
pub use error::Error;

#[cfg(any(feature = "sync", feature = "asyncr"))]
use client_common::*;
#[cfg(feature = "fuzzing")]
pub use response::{fuzz_try_parse_response, FuzzParseStep};
#[cfg(any(feature = "sync", feature = "asyncr"))]
use response::{try_parse_response, ParseStep};

#[cfg(feature = "sync")]
pub use sync::Jade;

#[cfg(feature = "serial")]
pub use serialport;

pub type Result<T> = std::result::Result<T, error::Error>;

/// Vendor ID and Product ID to filter blockstream JADEs on the serial.
///
/// Note these refer to the usb serial chip not to the JADE itself, so you may have false-positive.
///
/// Note that DYI device may be filtered out by these.
///
/// Taken from reference impl <https://github.com/Blockstream/Jade/blob/f7fc4de8c3662b082c7d41e9354c4ff573f371ff/jadepy/jade_serial.py#L24>
pub const JADE_DEVICE_IDS: [(u16, u16); 6] = [
    (0x10c4, 0xea60),
    (0x1a86, 0x55d4),
    (0x0403, 0x6001),
    (0x1a86, 0x7523),
    // new
    (0x303a, 0x4001),
    (0x303a, 0x1001),
];

pub fn derivation_path_to_vec(path: &DerivationPath) -> Vec<u32> {
    path.into_iter().map(|e| (*e).into()).collect()
}

#[cfg(test)]
mod test {
    use elements::{confidential::Value, encode::serialize};

    #[test]
    fn explicit_input_value_serializes_to_jade_tx_input_format() {
        // Upstream Jade has a sign_liquid_tx fixture that passes an explicit
        // serialized input value as `value_commitment`:
        // https://github.com/Blockstream/Jade/blob/3edd8f4b03ae65d6ee38fb8620b46aad88ab341e/test_data/liquid_txn_nonconfidential_input.json#L54
        let explicit_value = serialize(&Value::Explicit(6_800_000));
        assert_eq!(explicit_value.len(), 9);
        assert_eq!(explicit_value[0], 1);
        assert_eq!(explicit_value, vec![1, 0, 0, 0, 0, 0, 103, 194, 128]);
    }
}
