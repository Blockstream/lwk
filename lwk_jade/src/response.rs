use serde::Deserialize;

use crate::{error::ErrorDetails, protocol, Error, Result};

/// Id Jade replies with when it cannot recover the id of the request it is rejecting.
///
/// Set by `jade_process_reject_message_ex`
const UNMATCHED_REQUEST_ID: &str = "00";

/// Outcome of trying to decode a message out of the bytes read so far.
pub(crate) enum ParseStep<T> {
    Incomplete,
    Mine(Result<protocol::Response<T>>),
    Skip { consumed: usize },
}

/// Fuzzing view of a Jade response parsing step.
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuzzParseStep {
    /// More bytes are needed to decode a complete CBOR value.
    Incomplete,
    /// The decoded value belongs to the expected request, or is malformed.
    Mine,
    /// The decoded value should be skipped before parsing the remaining bytes.
    Skip {
        /// Number of bytes consumed by the skipped CBOR value.
        consumed: usize,
    },
}

/// Parse one Jade response for fuzzing without exposing the internal response type.
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub fn fuzz_try_parse_response(reader: &[u8], expected_id: &str) -> FuzzParseStep {
    match try_parse_response::<serde_cbor::Value>(reader, expected_id) {
        ParseStep::Incomplete => FuzzParseStep::Incomplete,
        ParseStep::Mine(_) => FuzzParseStep::Mine,
        ParseStep::Skip { consumed } => FuzzParseStep::Skip { consumed },
    }
}

/// Read the `id` of a message, if it has a usable one.
fn message_id(value: &serde_cbor::Value) -> Option<&str> {
    let serde_cbor::Value::Map(map) = value else {
        return None;
    };
    match map.get(&serde_cbor::Value::Text("id".to_string())) {
        Some(serde_cbor::Value::Text(id)) => Some(id),
        _ => None,
    }
}

/// Read the `error` of a message, if it has one.
fn message_error(value: &serde_cbor::Value) -> Option<&serde_cbor::Value> {
    let serde_cbor::Value::Map(map) = value else {
        return None;
    };
    map.get(&serde_cbor::Value::Text("error".to_string()))
}

/// Decode the first message in `reader`, given the id of the request waiting for an answer.
pub(crate) fn try_parse_response<T>(reader: &[u8], expected_id: &str) -> ParseStep<T>
where
    T: std::fmt::Debug + serde::de::DeserializeOwned,
{
    let mut deserializer = serde_cbor::Deserializer::from_slice(reader);
    let value = match serde_cbor::Value::deserialize(&mut deserializer) {
        Ok(value) => value,
        Err(e) => {
            return if e.is_eof() {
                ParseStep::Incomplete
            } else {
                ParseStep::Mine(Err(Error::SerdeCbor(e)))
            };
        }
    };
    let consumed = deserializer.byte_offset();

    log::debug!(
        "\n<---\t{:?}\n\t({} bytes) {}",
        &value,
        consumed,
        hex::encode(&reader[..consumed])
    );

    let Some(id) = message_id(&value) else {
        log::warn!("Skipping message without an id: {value:?}");
        return ParseStep::Skip { consumed };
    };

    if id == UNMATCHED_REQUEST_ID {
        let Some(details) = message_error(&value) else {
            log::warn!("Skipping message with id {UNMATCHED_REQUEST_ID} and no error: {value:?}");
            return ParseStep::Skip { consumed };
        };
        return ParseStep::Mine(Err(
            match serde_cbor::value::from_value::<ErrorDetails>(details.clone()) {
                Ok(details) => Error::JadeError(details),
                Err(e) => Error::SerdeCbor(e),
            },
        ));
    }

    if id != expected_id {
        log::warn!("Skipping stale response, expected id {expected_id}, got {id}");
        return ParseStep::Skip { consumed };
    }

    match serde_cbor::value::from_value::<protocol::Response<T>>(value) {
        Ok(response) => ParseStep::Mine(Ok(response)),
        Err(e) => {
            log::warn!("The value returned is a valid CBOR, but our structs doesn't map it correctly: {e:?}");
            ParseStep::Mine(Err(Error::SerdeCbor(e)))
        }
    }
}

#[cfg(test)]
mod test {
    use super::{try_parse_response, ParseStep, UNMATCHED_REQUEST_ID};

    fn response(id: &str, result: &str) -> crate::protocol::Response<String> {
        crate::protocol::Response {
            id: id.to_string(),
            result: Some(result.to_string()),
            error: None,
            seqnum: None,
            seqlen: None,
        }
    }

    #[test]
    fn try_parse_response_with_two_messages_in_the_buffer() {
        let mut buf = serde_cbor::to_vec(&response("1", "first")).unwrap();
        buf.extend_from_slice(&serde_cbor::to_vec(&response("2", "second")).unwrap());

        match try_parse_response::<String>(&buf, "1") {
            ParseStep::Mine(parsed) => {
                let parsed = parsed.unwrap();
                assert_eq!(parsed.id, "1");
                assert_eq!(parsed.result.as_deref(), Some("first"));
            }
            _ => panic!("two concatenated messages must not look like an incomplete one"),
        }
    }

    #[test]
    fn try_parse_response_skips_a_message_without_id() {
        let log = serde_cbor::to_vec(&serde_json::json!({"log": "boot"})).unwrap();

        let ParseStep::Skip { consumed } = try_parse_response::<String>(&log, "1") else {
            panic!("a message without an id must be skipped")
        };
        assert_eq!(consumed, log.len());
    }

    fn reject(id: &str) -> Vec<u8> {
        serde_cbor::to_vec(&serde_json::json!({
            "id": id,
            "error": {"code": -32600, "message": "Invalid RPC Request message", "data": "4096"}
        }))
        .unwrap()
    }

    #[test]
    fn try_parse_response_returns_the_unmatched_request_error() {
        let ParseStep::Mine(parsed) =
            try_parse_response::<String>(&reject(UNMATCHED_REQUEST_ID), "1")
        else {
            panic!("an error about the request we just sent must not be skipped")
        };
        assert_eq!(
            parsed.unwrap_err().to_string(),
            "Jade Error: Error code: -32600 - message: Invalid RPC Request message"
        );
    }

    #[test]
    fn try_parse_response_returns_a_matching_error_without_result() {
        let ParseStep::Mine(parsed) = try_parse_response::<String>(&reject("1"), "1") else {
            panic!("an error matching the request must be returned")
        };
        let response = parsed.unwrap();
        assert_eq!(response.id, "1");
        assert!(response.result.is_none());
        assert_eq!(
            response.error.unwrap().to_string(),
            "Error code: -32600 - message: Invalid RPC Request message"
        );
    }

    #[test]
    fn try_parse_response_skips_an_error_for_another_request() {
        let other = reject("2");

        let ParseStep::Skip { consumed } = try_parse_response::<String>(&other, "1") else {
            panic!("an error carrying another id must be skipped")
        };
        assert_eq!(consumed, other.len());
    }

    #[test]
    fn try_parse_response_skips_an_unmatched_message_without_an_error() {
        let odd =
            serde_cbor::to_vec(&serde_json::json!({"id": "00", "result": "unexpected"})).unwrap();

        let ParseStep::Skip { consumed } = try_parse_response::<String>(&odd, "1") else {
            panic!("id 00 without an error is not an answer for us")
        };
        assert_eq!(consumed, odd.len());
    }

    #[cfg(feature = "fuzzing")]
    #[test]
    fn fuzz_parse_step_preserves_skipped_byte_count() {
        let log = serde_cbor::to_vec(&serde_json::json!({"log": "boot"})).unwrap();
        assert_eq!(
            super::fuzz_try_parse_response(&log, "1"),
            super::FuzzParseStep::Skip {
                consumed: log.len()
            }
        );
    }
}
