//! Typed ABI encode/decode + keccak for the on-chain reads, via alloy's `sol!`
//! macro — so calldata construction and return decoding aren't hand-rolled. The
//! curl transport + RPC fallback stay in main.rs; this module is the pure ABI
//! layer (calldata builders, return decoders, the JSON-RPC result/error split)
//! and is unit-tested against known encodings.

use alloy_primitives::{hex, keccak256, Address, FixedBytes, U256};
use alloy_sol_types::{sol, SolCall, SolError};

sol! {
    function hasRole(bytes32 role, address account) external view returns (bool);
    function getRoleMembers(bytes32 role) external view returns (address[]);
    function getRoleMember(bytes32 role, uint256 index) external view returns (address);
    function getRoleMemberCount(bytes32 role) external view returns (uint256);
    function getOwners() external view returns (address[]);
    function getThreshold() external view returns (uint256);
    function supportsInterface(bytes4 interfaceId) external view returns (bool);
    function owner() external view returns (address);
    function pendingOwner() external view returns (address);
    function implementation() external view returns (address);
    function name() external view returns (string);
    function symbol() external view returns (string);
    function decimals() external view returns (uint8);
    function asset() external view returns (address);
    function authorizer() external view returns (address);
    function appliedV5(address writer, bytes32 namespace, bytes32 migration) external view returns (uint256);
    function headV5(address writer, bytes32 namespace) external view returns (bytes32);
    function getV5(address authority, bytes32 name) external view returns (bytes memory, uint256, bytes32);
    error NameNotRegistered(address authority, bytes32 name);
    function isCertificationExpired() external view returns (bool);
    function getMinDelay() external view returns (uint256);
    function receipt() external view returns (address);
    function manager() external view returns (address);
    function VERSION() external view returns (string);
    function getModulesPaginated(address start, uint256 pageSize) external view returns (address[] array, address next);
}

/// The outcome of a `bool`-returning `eth_call` (i.e. `supportsInterface`): a
/// decoded value, an on-chain revert (the contract doesn't implement it), or an
/// undetermined result (RPC failure / malformed reply).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum CallClass {
    True,
    False,
    Reverted,
    Unknown,
}

/// keccak256 of the bytes represented by `hex_str` (with or without `0x`), as a
/// lowercase `0x…` string — Ethereum's codehash. `None` if not valid hex.
pub fn keccak256_hex(hex_str: &str) -> Option<String> {
    let bytes = hex::decode(hex_str.strip_prefix("0x").unwrap_or(hex_str)).ok()?;
    Some(format!("0x{}", hex::encode(keccak256(bytes))))
}

/// `role_id` as a lowercase `0x…` string, for publishing.
///
/// This is the value a `grantRole` / `renounceRole` calldata carries: a reviewer
/// reading a bundle sees `0x1ae915b3…`, never `DEPOSIT_ADMIN`, so the page
/// cannot help them check a transaction unless it publishes the same id.
///
/// Built on `role_id` rather than re-hashing, so the published id and the id
/// used to probe `hasRole` cannot drift apart.
pub fn role_id_hex(name: &str) -> String {
    format!("0x{}", hex::encode(role_id(name)))
}

fn to_hex(calldata: Vec<u8>) -> String {
    format!("0x{}", hex::encode(calldata))
}

fn result_bytes(result_hex: &str) -> Option<Vec<u8>> {
    hex::decode(result_hex.strip_prefix("0x").unwrap_or(result_hex)).ok()
}

// ---- calldata builders (0x-hex) ----

pub fn get_owners_calldata() -> String {
    to_hex(getOwnersCall {}.abi_encode())
}
pub fn get_threshold_calldata() -> String {
    to_hex(getThresholdCall {}.abi_encode())
}
pub fn supports_interface_calldata(interface_id: [u8; 4]) -> String {
    to_hex(
        supportsInterfaceCall {
            interfaceId: interface_id.into(),
        }
        .abi_encode(),
    )
}
pub fn owner_calldata() -> String {
    to_hex(ownerCall {}.abi_encode())
}
pub fn pending_owner_calldata() -> String {
    to_hex(pendingOwnerCall {}.abi_encode())
}
pub fn implementation_calldata() -> String {
    to_hex(implementationCall {}.abi_encode())
}
pub fn name_calldata() -> String {
    to_hex(nameCall {}.abi_encode())
}
pub fn symbol_calldata() -> String {
    to_hex(symbolCall {}.abi_encode())
}
pub fn decimals_calldata() -> String {
    to_hex(decimalsCall {}.abi_encode())
}
pub fn asset_calldata() -> String {
    to_hex(assetCall {}.abi_encode())
}
pub fn authorizer_calldata() -> String {
    to_hex(authorizerCall {}.abi_encode())
}
pub fn min_delay_calldata() -> String {
    to_hex(getMinDelayCall {}.abi_encode())
}
pub fn manager_calldata() -> String {
    to_hex(managerCall {}.abi_encode())
}
pub fn receipt_calldata() -> String {
    to_hex(receiptCall {}.abi_encode())
}
pub fn version_calldata() -> String {
    to_hex(VERSIONCall {}.abi_encode())
}
/// `None` unless `start` is an address.
pub fn get_modules_paginated_calldata(start: &str, page_size: u64) -> Option<String> {
    Some(to_hex(
        getModulesPaginatedCall {
            start: start.parse().ok()?,
            pageSize: U256::from(page_size),
        }
        .abi_encode(),
    ))
}
/// `None` unless `writer` is an address and both words are 32-byte hex.
pub fn applied_v5_calldata(writer: &str, namespace: &str, migration: &str) -> Option<String> {
    Some(to_hex(
        appliedV5Call {
            writer: writer.parse().ok()?,
            namespace: namespace.parse().ok()?,
            migration: migration.parse().ok()?,
        }
        .abi_encode(),
    ))
}
pub fn is_certification_expired_calldata() -> String {
    to_hex(isCertificationExpiredCall {}.abi_encode())
}

/// The `bytes32` role id an OpenZeppelin `AccessControl` grant is keyed by:
/// `keccak256(<ROLE NAME>)` over the name's UTF-8 bytes, exactly as the Solidity
/// `keccak256("DEPOSIT")` in the pinned grant map computes it. Deriving the id
/// from the name (rather than pinning literals) is what lets a role added to
/// that map be checked here without a code change.
pub fn role_id(name: &str) -> [u8; 32] {
    keccak256(name.as_bytes()).into()
}

/// `hasRole(<role>, <account>)` calldata. `None` when `account` is not a
/// 20-byte hex address — an unparseable address must not silently encode as
/// the zero address, which would read back as "not granted" for a grantee
/// nobody checked.
pub fn has_role_calldata(role: [u8; 32], account: &str) -> Option<String> {
    let account: Address = account.parse().ok()?;
    Some(to_hex(
        hasRoleCall {
            role: FixedBytes(role),
            account,
        }
        .abi_encode(),
    ))
}

/// `None` unless `word_hex` is exactly 32 bytes of hex.
pub fn parse_word(word_hex: &str) -> Option<[u8; 32]> {
    word_hex.parse::<FixedBytes<32>>().ok().map(|word| word.0)
}

pub fn get_role_members_calldata(role: [u8; 32]) -> String {
    to_hex(
        getRoleMembersCall {
            role: FixedBytes(role),
        }
        .abi_encode(),
    )
}

/// The ERC-165 id of OpenZeppelin `IAccessControlEnumerable`.
pub fn access_control_enumerable_interface_id() -> [u8; 4] {
    let member = getRoleMemberCall::SELECTOR;
    let count = getRoleMemberCountCall::SELECTOR;
    [
        member[0] ^ count[0],
        member[1] ^ count[1],
        member[2] ^ count[2],
        member[3] ^ count[3],
    ]
}

// ---- return decoders (from the `eth_call` result hex) ----

/// Decode a `getRoleMembers` return → the holders as lowercase `0x…`.
pub fn decode_role_members(result_hex: &str) -> Option<Vec<String>> {
    let bytes = result_bytes(result_hex)?;
    getRoleMembersCall::abi_decode_returns(&bytes, false)
        .ok()
        .map(|r| r._0.iter().map(|a| a.to_string().to_lowercase()).collect())
}

/// Decode a `getOwners()` return → the owner addresses as lowercase `0x…`.
pub fn decode_owners(result_hex: &str) -> Option<Vec<String>> {
    let bytes = result_bytes(result_hex)?;
    getOwnersCall::abi_decode_returns(&bytes, false)
        .ok()
        .map(|r| r._0.iter().map(|a| a.to_string().to_lowercase()).collect())
}

/// Decode a `uint256` return that fits a `u64` (the Safe threshold).
pub fn decode_uint(result_hex: &str) -> Option<u64> {
    let bytes = result_bytes(result_hex)?;
    getThresholdCall::abi_decode_returns(&bytes, false)
        .ok()
        .and_then(|r| r._0.try_into().ok())
}

/// Decode a single `address` return (`owner()` / `implementation()` / `asset()`)
/// as lowercase `0x…`.
pub fn decode_address(result_hex: &str) -> Option<String> {
    let bytes = result_bytes(result_hex)?;
    ownerCall::abi_decode_returns(&bytes, false)
        .ok()
        .map(|r| r._0.to_string().to_lowercase())
}

/// Decode a single `bytes32` return as lowercase `0x…`.
pub fn decode_word(result_hex: &str) -> Option<String> {
    let bytes = result_bytes(result_hex)?;
    headV5Call::abi_decode_returns(&bytes, false)
        .ok()
        .map(|r| r._0.to_string().to_lowercase())
}

pub fn decode_quantity(result_hex: &str) -> Option<u64> {
    u64::from_str_radix(result_hex.strip_prefix("0x")?, 16).ok()
}

pub fn block_tag(block: u64) -> String {
    format!("0x{block:x}")
}

/// `None` unless `writer` is an address and `namespace` is 32-byte hex.
pub fn head_v5_calldata(writer: &str, namespace: &str) -> Option<String> {
    Some(to_hex(
        headV5Call {
            writer: writer.parse().ok()?,
            namespace: namespace.parse().ok()?,
        }
        .abi_encode(),
    ))
}

/// `None` unless `authority` is an address and `name` is 32-byte hex.
pub fn get_v5_calldata(authority: &str, name: &str) -> Option<String> {
    Some(to_hex(
        getV5Call {
            authority: authority.parse().ok()?,
            name: name.parse().ok()?,
        }
        .abi_encode(),
    ))
}

/// The value a `getV5` return binds, as an address when it is one ABI-encoded
/// address word, else as raw hex.
pub fn decode_get_v5_value(result_hex: &str) -> Option<String> {
    let bytes = result_bytes(result_hex)?;
    let value = getV5Call::abi_decode_returns(&bytes, false).ok()?._0;
    match value.len() {
        32 if value[..12].iter().all(|b| *b == 0) => {
            Some(Address::from_slice(&value[12..]).to_checksum(None))
        }
        _ => Some(format!("0x{}", hex::encode(&value))),
    }
}

/// The marker a `getV5` reply carries when it reverts `NameNotRegistered`: the name is unbound.
pub const UNBOUND: &str = "unbound";

/// A `getV5` JSON-RPC reply's value: the decoded value on a result, `UNBOUND` on a `NameNotRegistered`
/// revert, `None` on anything else.
pub fn get_v5_reply_value(body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if let Some(result) = v.get("result").and_then(|r| r.as_str()) {
        return decode_get_v5_value(result);
    }
    reverted_name_not_registered(&v).then(|| UNBOUND.to_string())
}

fn reverted_name_not_registered(reply: &serde_json::Value) -> bool {
    let selector = hex::encode(NameNotRegistered::SELECTOR);
    reply
        .get("error")
        .and_then(|error| error.get("data"))
        .and_then(|data| data.as_str())
        .and_then(|data| data.strip_prefix("0x"))
        .and_then(|data| data.get(..8))
        .is_some_and(|head| head.eq_ignore_ascii_case(&selector))
}

/// Whether a `getV5` JSON-RPC reply reverted `NameNotRegistered`.
pub fn get_v5_reply_unbound(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .is_ok_and(|reply| reverted_name_not_registered(&reply))
}

/// A `getV5` return's bound value and the hash of the type it is bound as, both raw `0x…` hex.
pub fn decode_get_v5_binding(result_hex: &str) -> Option<(String, String)> {
    let bytes = result_bytes(result_hex)?;
    let bound = getV5Call::abi_decode_returns(&bytes, false).ok()?;
    Some((
        format!("0x{}", hex::encode(&bound._0)),
        format!("0x{}", hex::encode(bound._2)),
    ))
}

/// Decode a `string` return (`name()` / `symbol()`).
pub fn decode_string(result_hex: &str) -> Option<String> {
    let bytes = result_bytes(result_hex)?;
    nameCall::abi_decode_returns(&bytes, false)
        .ok()
        .map(|r| r._0)
}

/// Decode a `getModulesPaginated` return → (the page's modules, `next`), both
/// lowercase `0x…`.
pub fn decode_modules_page(result_hex: &str) -> Option<(Vec<String>, String)> {
    let bytes = result_bytes(result_hex)?;
    getModulesPaginatedCall::abi_decode_returns(&bytes, false)
        .ok()
        .map(|r| {
            (
                r.array
                    .iter()
                    .map(|a| a.to_string().to_lowercase())
                    .collect(),
                r.next.to_string().to_lowercase(),
            )
        })
}

/// Decode a `uint8` return (`decimals()`).
pub fn decode_u8(result_hex: &str) -> Option<u8> {
    let bytes = result_bytes(result_hex)?;
    decimalsCall::abi_decode_returns(&bytes, false)
        .ok()
        .map(|r| r._0)
}

/// Classify a JSON-RPC reply for a `bool`-returning call: `result` → True/False,
/// `error` (execution reverted) → Reverted, anything else → Unknown. The
/// revert-vs-failure split is the whole point (a beacon reverting on
/// `supportsInterface` is a stable "absent", not a transient failure).
pub fn classify_bool(body: &[u8]) -> CallClass {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return CallClass::Unknown;
    };
    if v.get("error").is_some() {
        return CallClass::Reverted;
    }
    match v.get("result").and_then(|r| r.as_str()) {
        Some(hex_str) => match decode_bool(hex_str) {
            Some(true) => CallClass::True,
            Some(false) => CallClass::False,
            None => CallClass::Unknown,
        },
        None => CallClass::Unknown,
    }
}

/// The `result` hex from a JSON-RPC reply (`None` on an error / malformed body).
pub fn result_hex(body: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    v.get("result")?.as_str().map(str::to_string)
}

/// EIP-1474 "limit exceeded".
pub const RPC_LIMIT_EXCEEDED: i64 = -32005;

/// `mainnet.base.org`'s per-call "25/second request limit reached".
pub const RPC_BASE_REQUEST_LIMIT: i64 = -32007;

const RPC_RATE_LIMIT_CODES: [i64; 2] = [RPC_LIMIT_EXCEEDED, RPC_BASE_REQUEST_LIMIT];

/// One call's answer inside a JSON-RPC batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchSlot {
    Result(String),
    /// Asking again may answer it.
    RateLimited,
    /// Any other error: the call's final answer.
    Failed,
    Unanswered,
}

/// Each response in a JSON-RPC BATCH, ordered by the `id` the request used —
/// `0..len` — rather than by position in the array.
///
/// A node may answer a batch in any order, and some reorder freely, so reading
/// positionally attributes one address's answer to another vault. That failure
/// is silent and it is the whole batch: every row would carry a plausible
/// address belonging to a different contract.
///
/// An error is classified by its JSON-RPC `code`, never its message. A body
/// that is not a JSON array at all — an error object, or a node that does not
/// support batching — is a refused batch, `None` overall, so the caller can
/// retry it elsewhere.
/// @param body The response body.
/// @param len How many calls the batch carried.
/// @return One slot per call, in request order; `None` if the batch was refused.
pub fn batch_result_hex(body: &[u8], len: usize) -> Option<Vec<BatchSlot>> {
    let mut out = vec![BatchSlot::Unanswered; len];
    let serde_json::Value::Array(items) = serde_json::from_slice::<serde_json::Value>(body).ok()?
    else {
        return None;
    };
    for item in items {
        let Some(id) = item.get("id").and_then(|i| i.as_u64()) else {
            continue;
        };
        let Some(slot) = out.get_mut(id as usize) else {
            continue;
        };
        *slot = match (
            item.get("result").and_then(|r| r.as_str()),
            item.get("error"),
        ) {
            (Some(r), _) => BatchSlot::Result(r.to_string()),
            (None, Some(e))
                if e.get("code")
                    .and_then(|c| c.as_i64())
                    .is_some_and(|c| RPC_RATE_LIMIT_CODES.contains(&c)) =>
            {
                BatchSlot::RateLimited
            }
            (None, _) => BatchSlot::Failed,
        };
    }
    Some(out)
}

pub fn decode_bool(result_hex: &str) -> Option<bool> {
    let bytes = result_bytes(result_hex)?;
    supportsInterfaceCall::abi_decode_returns(&bytes, false)
        .ok()
        .map(|r| r._0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certification_expiry_selector_matches_its_signature() {
        assert_eq!(is_certification_expired_calldata(), "0xf5647943");
    }

    #[test]
    fn get_v5_encodes_its_args_and_decodes_an_address_value() {
        let authority = "0x2222222222222222222222222222222222222222";
        let name = "0x3333333333333333333333333333333333333333333333333333333333333333";
        let data = get_v5_calldata(authority, name).unwrap();
        let sel =
            &keccak256_hex(&format!("0x{}", hex::encode("getV5(address,bytes32)"))).unwrap()[..10];
        assert_eq!(&data[..10], sel);
        assert!(data.ends_with(&name[2..]));
        assert_eq!(get_v5_calldata("nope", name), None);
        assert_eq!(get_v5_calldata(authority, "0x12"), None);

        let value: Address = "0x4444444444444444444444444444444444444444"
            .parse()
            .unwrap();
        let ret = |v: Vec<u8>| {
            to_hex(getV5Call::abi_encode_returns(&(
                alloy_primitives::Bytes::from(v),
                U256::from(1u64),
                FixedBytes::<32>::ZERO,
            )))
        };
        let mut word = vec![0u8; 12];
        word.extend_from_slice(value.as_slice());
        assert_eq!(
            decode_get_v5_value(&ret(word)).unwrap().to_lowercase(),
            "0x4444444444444444444444444444444444444444"
        );
        assert_eq!(decode_get_v5_value(&ret(vec![0xab])).unwrap(), "0xab");
        let mut dirty = vec![1u8; 12];
        dirty.extend_from_slice(value.as_slice());
        assert!(decode_get_v5_value(&ret(dirty)).unwrap().len() == 66);
    }

    #[test]
    fn get_v5_reply_marks_only_a_name_not_registered_revert_unbound() {
        let selector = hex::encode(NameNotRegistered::SELECTOR);
        let unbound = format!(
            r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":3,"message":"execution reverted","data":"0x{selector}{}"}}}}"#,
            "00".repeat(64)
        );
        assert_eq!(
            get_v5_reply_value(unbound.as_bytes()).as_deref(),
            Some(UNBOUND)
        );
        let other = br#"{"jsonrpc":"2.0","id":1,"error":{"code":3,"message":"execution reverted","data":"0x08c379a0"}}"#;
        assert_eq!(get_v5_reply_value(other), None);
        let bare =
            br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"execution reverted"}}"#;
        assert_eq!(get_v5_reply_value(bare), None);
        let mut word = vec![0u8; 12];
        word.extend_from_slice(&[0x44; 20]);
        let result = to_hex(getV5Call::abi_encode_returns(&(
            alloy_primitives::Bytes::from(word),
            U256::from(1u64),
            FixedBytes::<32>::ZERO,
        )));
        let ok = format!(r#"{{"jsonrpc":"2.0","id":1,"result":"{result}"}}"#);
        assert_eq!(
            get_v5_reply_value(ok.as_bytes())
                .map(|v| v.to_lowercase())
                .as_deref(),
            Some("0x4444444444444444444444444444444444444444")
        );
        assert_eq!(get_v5_reply_value(b"not json"), None);
    }

    #[test]
    fn keccak256_of_empty_is_the_known_vector() {
        assert_eq!(
            keccak256_hex("0x").unwrap(),
            "0xc5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
        );
        assert_eq!(keccak256_hex(""), keccak256_hex("0x"));
        assert_eq!(keccak256_hex("xyz"), None);
    }

    #[test]
    fn calldata_selectors_are_correct() {
        // 4-byte selectors are keccak(signature)[..4].
        assert!(get_owners_calldata().starts_with("0xa0e67e2b")); // getOwners()
        assert!(get_threshold_calldata().starts_with("0xe75235b8")); // getThreshold()
        assert!(owner_calldata().starts_with("0x8da5cb5b")); // owner()
        assert!(implementation_calldata().starts_with("0x5c60da1b")); // implementation()
        let s = supports_interface_calldata([0x01, 0xff, 0xc9, 0xa7]);
        assert!(s.starts_with("0x01ffc9a7")); // supportsInterface(bytes4) selector
                                              // the bytes4 arg is left-aligned in the 32-byte word after the selector
        assert!(s.contains("01ffc9a700000000000000000000000000000000000000000000000000000000"));
    }

    #[test]
    fn decodes_a_getowners_return() {
        // offset(0x20) | len(2) | addr1 | addr2
        let hex = "0x\
            0000000000000000000000000000000000000000000000000000000000000020\
            0000000000000000000000000000000000000000000000000000000000000002\
            0000000000000000000000004746095b1ea1a84446d34448f44e74d3d51f92f2\
            000000000000000000000000cec2cb8b8ee4000ffa3f8a7f8e0fa0a3e3dab72d";
        assert_eq!(
            decode_owners(hex).unwrap(),
            vec![
                "0x4746095b1ea1a84446d34448f44e74d3d51f92f2".to_string(),
                "0xcec2cb8b8ee4000ffa3f8a7f8e0fa0a3e3dab72d".to_string(),
            ]
        );
        assert_eq!(decode_owners("0x1234"), None);
    }

    #[test]
    fn decodes_uint_and_address() {
        let three = "0x0000000000000000000000000000000000000000000000000000000000000003";
        assert_eq!(decode_uint(three), Some(3));
        let addr = "0x000000000000000000000000e70d821f3462a074e63b42d0aac6523faae1d611";
        assert_eq!(
            decode_address(addr),
            Some("0xe70d821f3462a074e63b42d0aac6523faae1d611".to_string())
        );
    }

    #[test]
    fn classify_bool_splits_true_false_revert_unknown() {
        let t =
            br#"{"result":"0x0000000000000000000000000000000000000000000000000000000000000001"}"#;
        let f =
            br#"{"result":"0x0000000000000000000000000000000000000000000000000000000000000000"}"#;
        let rev = br#"{"error":{"code":3,"message":"execution reverted"}}"#;
        assert_eq!(classify_bool(t), CallClass::True);
        assert_eq!(classify_bool(f), CallClass::False);
        assert_eq!(classify_bool(rev), CallClass::Reverted);
        assert_eq!(classify_bool(b"not json"), CallClass::Unknown);
    }

    /// The role id is `keccak256(<NAME>)` over the name's UTF-8 bytes — the same
    /// thing `keccak256("DEPOSIT")` computes in the pinned Solidity grant map.
    /// Pinned against an INDEPENDENT keccak (a from-scratch Keccak-256, itself
    /// checked against the published `keccak256("")` and ERC-20 `Transfer` topic
    /// vectors), not against alloy re-deriving its own answer: a wrong id asks
    /// the chain about a role nobody holds and comes back a confident `false`,
    /// which is exactly the failure that reads as "the key lost its grant".
    #[test]
    fn role_ids_are_keccak_of_the_role_name() {
        let id = |n: &str| format!("0x{}", hex::encode(role_id(n)));
        assert_eq!(
            id("DEPOSIT"),
            "0x87a7811f4bfedea3d341ad165680ae306b01aaeacc205d227629cf157dd9f821"
        );
        assert_eq!(
            id("WITHDRAW"),
            "0x7a8dc26796a1e50e6e190b70259f58f6a4edd5b22280ceecc82b687b8e982869"
        );
        assert_eq!(
            id("CERTIFY"),
            "0x50a07cb25d0d864370863300b20987dfdae089abad71b607faf639d09d053391"
        );
        assert_eq!(
            id("DEPOSIT_ADMIN"),
            "0x1ae915b310cb86de75afe5db1721d474dd0a8617151f7524866025476454bc02"
        );
        // A role name that is a PREFIX of another must not share its id.
        assert_ne!(id("DEPOSIT"), id("DEPOSIT_ADMIN"));
    }

    #[test]
    fn has_role_calldata_encodes_role_then_account() {
        let cd = has_role_calldata(
            role_id("DEPOSIT"),
            "0x1c66D6708914C40239D54919320b4C48cAE3D1A9",
        )
        .unwrap();
        // selector | role word | account word (left-padded, lowercased hex)
        assert_eq!(
            cd,
            "0x91d14854\
             87a7811f4bfedea3d341ad165680ae306b01aaeacc205d227629cf157dd9f821\
             0000000000000000000000001c66d6708914c40239d54919320b4c48cae3d1a9"
        );
        // A grantee that is not an address yields no call at all — encoding it as
        // address(0) would come back `false` and read as a revoked grant.
        assert_eq!(
            has_role_calldata(role_id("DEPOSIT"), "tokenOwnerSafe"),
            None
        );
        assert_eq!(has_role_calldata(role_id("DEPOSIT"), "0xdeadbeef"), None);
    }

    /// Selector from `cast sig "appliedV5(address,bytes32,bytes32)"`.
    #[test]
    fn applied_v5_calldata_encodes_writer_namespace_then_migration() {
        let ns = format!("0x{}", "11".repeat(32));
        let id = format!("0x{}", "22".repeat(32));
        let cd =
            applied_v5_calldata("0xe70d821f3462a074e63b42d0AaC6523faAe1d611", &ns, &id).unwrap();
        assert_eq!(
            cd,
            format!(
                "0xa62f2b0e000000000000000000000000e70d821f3462a074e63b42d0aac6523faae1d611{}{}",
                "11".repeat(32),
                "22".repeat(32)
            )
        );
        assert_eq!(applied_v5_calldata("safe", &ns, &id), None);
        assert_eq!(
            applied_v5_calldata("0xe70d821f3462a074e63b42d0AaC6523faAe1d611", "0x11", &id),
            None
        );
        assert_eq!(
            applied_v5_calldata("0xe70d821f3462a074e63b42d0AaC6523faAe1d611", &ns, "0x22"),
            None
        );
    }

    /// Selector from `cast sig "headV5(address,bytes32)"`.
    #[test]
    fn head_v5_calldata_encodes_writer_then_namespace() {
        let ns = format!("0x{}", "11".repeat(32));
        assert_eq!(
            head_v5_calldata("0xe70d821f3462a074e63b42d0AaC6523faAe1d611", &ns).unwrap(),
            format!(
                "0x70eecc24000000000000000000000000e70d821f3462a074e63b42d0aac6523faae1d611{}",
                "11".repeat(32)
            )
        );
        assert_eq!(head_v5_calldata("safe", &ns), None);
        assert_eq!(
            head_v5_calldata("0xe70d821f3462a074e63b42d0AaC6523faAe1d611", "0x11"),
            None
        );
    }

    #[test]
    fn decode_word_reads_a_bytes32_return_lowercased_and_nothing_shorter() {
        assert_eq!(
            decode_word(&format!("0x{}", "AB".repeat(32))),
            Some(format!("0x{}", "ab".repeat(32)))
        );
        assert_eq!(decode_word("0x"), None);
        assert_eq!(decode_word(&format!("0x{}", "ab".repeat(31))), None);
    }

    #[test]
    fn decode_word_reads_the_leading_word_of_a_return_with_trailing_data() {
        assert_eq!(
            decode_word(&format!("0x{}{}", "ab".repeat(32), "cd".repeat(32))),
            Some(format!("0x{}", "ab".repeat(32)))
        );
    }

    #[test]
    fn decode_quantity_reads_0x_prefixed_hex() {
        assert_eq!(decode_quantity("0x0"), Some(0));
        assert_eq!(decode_quantity("0x10"), Some(16));
        assert_eq!(decode_quantity("0x1b4"), Some(436));
        assert_eq!(decode_quantity("0x1B4"), Some(436));
        assert_eq!(decode_quantity("0xffffffffffffffff"), Some(u64::MAX));
    }

    #[test]
    fn decode_quantity_is_none_without_0x_or_for_empty_oversize_or_non_hex() {
        assert_eq!(decode_quantity("10"), None);
        assert_eq!(decode_quantity(""), None);
        assert_eq!(decode_quantity("0x"), None);
        assert_eq!(decode_quantity("0x10000000000000000"), None);
        assert_eq!(decode_quantity("0x1g"), None);
    }

    #[test]
    fn block_tag_is_0x_lowercase_hex_without_leading_zeros() {
        assert_eq!(block_tag(0), "0x0");
        assert_eq!(block_tag(16), "0x10");
        assert_eq!(block_tag(436), "0x1b4");
        assert_eq!(block_tag(u64::MAX), "0xffffffffffffffff");
    }

    #[test]
    fn token_calldata_selectors_and_string_uint8_decoders() {
        assert!(name_calldata().starts_with("0x06fdde03")); // name()
        assert!(symbol_calldata().starts_with("0x95d89b41")); // symbol()
        assert!(decimals_calldata().starts_with("0x313ce567")); // decimals()
        assert!(asset_calldata().starts_with("0x38d52e0f")); // asset()
        assert!(authorizer_calldata().starts_with("0xd09edf31")); // authorizer()
        assert_eq!(
            decode_u8("0x0000000000000000000000000000000000000000000000000000000000000012"),
            Some(18)
        );
        // an ABI `string` return: offset(0x20) | len(6) | "wtNVDA" right-padded
        let s = "0x\
            0000000000000000000000000000000000000000000000000000000000000020\
            0000000000000000000000000000000000000000000000000000000000000006\
            77744e5644410000000000000000000000000000000000000000000000000000";
        assert_eq!(decode_string(s).as_deref(), Some("wtNVDA"));
    }

    /// An empty or short `eth_call` result MUST NOT decode to the zero address.
    ///
    /// A vault with no code on the chain being asked answers `0x`. Decoding
    /// that to `address(0)` would make it an owner like any other — neither the
    /// Safe nor the timelock, so `other`, which this page paints red. Every
    /// chain would then show every other chain's vaults as an unexplained
    /// owner. `None` is what makes it `unknown` instead.
    #[test]
    fn an_empty_result_is_not_the_zero_address() {
        assert_eq!(
            decode_address("0x"),
            None,
            "empty result decoded to something"
        );
        assert_eq!(
            decode_address("0x00"),
            None,
            "short result decoded to something"
        );
    }

    /// A batch MUST be read by `id`, not by position.
    ///
    /// Nodes are free to answer a batch in any order. Reading positionally
    /// attributes one contract's answer to another, which is silent and wrong
    /// for every row — a plausible address belonging to something else.
    #[test]
    fn batch_results_are_keyed_by_id_not_position() {
        let body = br#"[
            {"jsonrpc":"2.0","id":2,"result":"0xcc"},
            {"jsonrpc":"2.0","id":0,"result":"0xaa"},
            {"jsonrpc":"2.0","id":1,"result":"0xbb"}
        ]"#;
        assert_eq!(
            batch_result_hex(body, 3),
            Some(vec![
                BatchSlot::Result("0xaa".to_string()),
                BatchSlot::Result("0xbb".to_string()),
                BatchSlot::Result("0xcc".to_string())
            ])
        );
    }

    /// A per-call error MUST be `Failed` in its own slot, leaving the rest.
    #[test]
    fn a_failed_call_is_failed_without_losing_the_others() {
        let body = br#"[
            {"jsonrpc":"2.0","id":0,"error":{"code":-32000,"message":"execution reverted"}},
            {"jsonrpc":"2.0","id":1,"result":"0xbb"}
        ]"#;
        assert_eq!(
            batch_result_hex(body, 2),
            Some(vec![
                BatchSlot::Failed,
                BatchSlot::Result("0xbb".to_string())
            ])
        );
    }

    /// An id past the batch's length MUST be dropped, not panic.
    ///
    /// Ids restart per chunk, so a node echoing an id from a previous chunk —
    /// or simply a wrong one — would index past the end. `get_mut` is what
    /// keeps that a dropped answer rather than a crashed scan.
    #[test]
    fn an_out_of_range_id_is_dropped() {
        let body = br#"[
            {"jsonrpc":"2.0","id":7,"result":"0xzz"},
            {"jsonrpc":"2.0","id":1,"result":"0xbb"}
        ]"#;
        assert_eq!(
            batch_result_hex(body, 2),
            Some(vec![
                BatchSlot::Unanswered,
                BatchSlot::Result("0xbb".to_string())
            ])
        );
    }

    /// A body that is not an array MUST read as a refused batch, distinct from
    /// an array whose calls all failed, so the caller retries it elsewhere.
    #[test]
    fn a_non_array_body_is_a_refused_batch() {
        let body = br#"{"jsonrpc":"2.0","id":0,"error":{"message":"batch not supported"}}"#;
        assert_eq!(batch_result_hex(body, 2), None);
        assert_eq!(
            batch_result_hex(b"[]", 2),
            Some(vec![BatchSlot::Unanswered, BatchSlot::Unanswered])
        );
    }

    #[test]
    fn a_rate_limit_code_is_rate_limited() {
        for error in [
            r#"{"code":-32005,"message":"limit exceeded"}"#,
            r#"{"code":-32007,"message":"25/second request limit reached"}"#,
        ] {
            let body = format!(r#"[{{"jsonrpc":"2.0","id":0,"error":{error}}}]"#);
            assert_eq!(
                batch_result_hex(body.as_bytes(), 1),
                Some(vec![BatchSlot::RateLimited]),
                "{error}"
            );
        }
    }

    /// The codeless error's message says "rate limit": only the code counts.
    #[test]
    fn an_error_without_a_rate_limit_code_is_failed() {
        for error in [
            r#"{"code":3,"message":"execution reverted","data":"0x08c379a0"}"#,
            r#"{"code":-32000,"message":"execution reverted"}"#,
            r#"{"message":"rate limit"}"#,
        ] {
            let body = format!(r#"[{{"jsonrpc":"2.0","id":0,"error":{error}}}]"#);
            assert_eq!(
                batch_result_hex(body.as_bytes(), 1),
                Some(vec![BatchSlot::Failed]),
                "{error}"
            );
        }
    }

    #[test]
    fn a_result_beside_an_error_is_a_result() {
        for error in [
            r#"{"code":-32005,"message":"limit exceeded"}"#,
            r#"{"code":3,"message":"execution reverted"}"#,
        ] {
            let body = format!(r#"[{{"jsonrpc":"2.0","id":0,"result":"0xaa","error":{error}}}]"#);
            assert_eq!(
                batch_result_hex(body.as_bytes(), 1),
                Some(vec![BatchSlot::Result("0xaa".to_string())]),
                "{error}"
            );
        }
    }
}

#[cfg(test)]
mod role_id_tests {
    use super::{role_id, role_id_hex};

    /// Oracle: `cast keccak <NAME>` against the role names declared in
    /// `st0x.deploy`'s `LibAuthoriserInvariants.sol`, and the same 32 bytes
    /// that appear in the live governance bundles.
    #[test]
    fn role_id_is_keccak_of_the_name() {
        assert_eq!(
            role_id_hex("DEPOSIT_ADMIN"),
            "0x1ae915b310cb86de75afe5db1721d474dd0a8617151f7524866025476454bc02"
        );
        assert_eq!(
            role_id_hex("WITHDRAW_ADMIN"),
            "0xa0f4a7675effb97b81a0c9d5b53b44a73019f25c5ec8fda76d7c1ad3920851d3"
        );
        assert_eq!(
            role_id_hex("CERTIFY"),
            "0x50a07cb25d0d864370863300b20987dfdae089abad71b607faf639d09d053391"
        );
    }

    /// Hashing the name's hex DECODING instead of its bytes yields a different,
    /// equally plausible-looking id. `CERTIFY` is not valid hex, so that path
    /// cannot even produce a value — which is why the two helpers are separate.
    #[test]
    fn role_id_hashes_the_text_not_a_hex_decoding() {
        assert_ne!(
            role_id_hex("DEPOSIT_ADMIN"),
            super::keccak256_hex("DEPOSIT_ADMIN").unwrap_or_default()
        );
        assert!(super::keccak256_hex("CERTIFY").is_none());
    }

    /// An admin role and its action role are different ids. Collapsing them
    /// would let a reviewer match a bundle granting DEPOSIT_ADMIN against a row
    /// for DEPOSIT.
    #[test]
    fn an_admin_role_and_its_action_role_differ() {
        assert_ne!(role_id_hex("DEPOSIT"), role_id_hex("DEPOSIT_ADMIN"));
        assert_ne!(role_id("DEPOSIT"), role_id("DEPOSIT_ADMIN"));
    }
}

#[cfg(test)]
mod declared_state_read_tests {
    use super::*;

    const WORD_20: &str = "0000000000000000000000000000000000000000000000000000000000000020";
    const WORD_60: &str = "0000000000000000000000000000000000000000000000000000000000000060";
    const WORD_0: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    const WORD_1: &str = "0000000000000000000000000000000000000000000000000000000000000001";
    const WORD_2: &str = "0000000000000000000000000000000000000000000000000000000000000002";
    const WORD_A1: &str = "00000000000000000000000000000000000000000000000000000000000000a1";
    const WORD_BEEF: &str = "000000000000000000000000000000000000000000000000000000000000beef";
    const WORD_D0: &str = "00000000000000000000000000000000000000000000000000000000000000d0";
    // cast keccak address
    const ADDRESS_TYPE_HASH: &str =
        "421683f821a0574472445355be6d2b769119e8515f8376a1d7878523dfdecf7b";

    #[test]
    fn pending_owner_calldata_is_the_bare_selector() {
        // cast sig "pendingOwner()"
        assert_eq!(pending_owner_calldata(), "0xe30c3978");
    }

    #[test]
    fn parse_word_reads_exactly_32_bytes_of_hex() {
        let mut ascending = [0u8; 32];
        for (index, byte) in ascending.iter_mut().enumerate() {
            *byte = index as u8 + 1;
        }
        assert_eq!(
            parse_word("0x0102030405060708090a0b0c0d0e0f101112131415161718191A1B1C1D1E1F20"),
            Some(ascending)
        );
        assert_eq!(parse_word(&format!("0x{WORD_0}")), Some([0u8; 32]));
    }

    #[test]
    fn parse_word_is_none_for_another_length_or_non_hex() {
        assert_eq!(parse_word(&format!("0x{}", &WORD_1[2..])), None);
        assert_eq!(parse_word(&format!("0x{WORD_1}00")), None);
        assert_eq!(parse_word(&format!("0x{}zz", &WORD_1[2..])), None);
        assert_eq!(parse_word("0x"), None);
        assert_eq!(parse_word(""), None);
        assert_eq!(parse_word("MINTER"), None);
    }

    #[test]
    fn get_role_members_calldata_is_the_selector_then_the_role() {
        // cast sig "getRoleMembers(bytes32)"
        assert_eq!(
            get_role_members_calldata([0x11; 32]),
            format!("0xa3246ad3{}", "11".repeat(32))
        );
        let role = parse_word(&format!("0x{ADDRESS_TYPE_HASH}")).unwrap();
        assert_eq!(
            get_role_members_calldata(role),
            format!("0xa3246ad3{ADDRESS_TYPE_HASH}")
        );
    }

    #[test]
    fn access_control_enumerable_interface_id_is_the_erc165_id() {
        // OpenZeppelin `type(IAccessControlEnumerable).interfaceId`:
        // getRoleMember 0x9010d07c xor getRoleMemberCount 0xca15c873.
        assert_eq!(
            access_control_enumerable_interface_id(),
            [0x5a, 0x05, 0x18, 0x0f]
        );
    }

    #[test]
    fn decode_role_members_reads_an_address_array_lowercased_in_order() {
        let two = format!("0x{WORD_20}{WORD_2}{WORD_BEEF}{WORD_A1}");
        assert_eq!(
            decode_role_members(&two),
            Some(vec![
                "0x000000000000000000000000000000000000beef".to_string(),
                "0x00000000000000000000000000000000000000a1".to_string(),
            ])
        );
        let checksummed = format!(
            "0x{WORD_20}{WORD_1}000000000000000000000000fd0732Dc9E303f09fCEf3a7388Ad10A83459Ec99"
        );
        assert_eq!(
            decode_role_members(&checksummed),
            Some(vec![
                "0xfd0732dc9e303f09fcef3a7388ad10a83459ec99".to_string()
            ])
        );
    }

    #[test]
    fn decode_role_members_reads_an_empty_array_as_no_holders() {
        assert_eq!(
            decode_role_members(&format!("0x{WORD_20}{WORD_0}")),
            Some(Vec::new())
        );
    }

    #[test]
    fn decode_role_members_is_none_for_an_empty_truncated_or_non_hex_return() {
        assert_eq!(decode_role_members("0x"), None);
        assert_eq!(decode_role_members(&format!("0x{WORD_20}{WORD_2}{WORD_A1}")), None);
        assert_eq!(decode_role_members(&format!("0x{WORD_20}")), None);
        assert_eq!(decode_role_members("0xzz"), None);
    }

    fn reply_reverted_with(data: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":3,"message":"execution reverted","data":"{data}"}}}}"#
        )
    }

    #[test]
    fn get_v5_reply_unbound_is_true_for_a_name_not_registered_revert() {
        let selector = hex::encode(NameNotRegistered::SELECTOR);
        let exact = reply_reverted_with(&format!("0x{selector}{WORD_A1}{WORD_D0}"));
        assert!(get_v5_reply_unbound(exact.as_bytes()));
        let upper = reply_reverted_with(&format!("0x{}", selector.to_uppercase()));
        assert!(get_v5_reply_unbound(upper.as_bytes()));
    }

    #[test]
    fn get_v5_reply_unbound_is_false_for_every_other_reply() {
        let selector = hex::encode(NameNotRegistered::SELECTOR);
        let other_error = reply_reverted_with("0x08c379a0");
        assert!(!get_v5_reply_unbound(other_error.as_bytes()));
        let short = reply_reverted_with(&format!("0x{}", &selector[..6]));
        assert!(!get_v5_reply_unbound(short.as_bytes()));
        let unprefixed = reply_reverted_with(&selector);
        assert!(!get_v5_reply_unbound(unprefixed.as_bytes()));
        let no_data =
            br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"execution reverted"}}"#;
        assert!(!get_v5_reply_unbound(no_data));
        let result = format!(r#"{{"jsonrpc":"2.0","id":1,"result":"0x{selector}"}}"#);
        assert!(!get_v5_reply_unbound(result.as_bytes()));
        assert!(!get_v5_reply_unbound(b"not json"));
        assert!(!get_v5_reply_unbound(b""));
    }

    #[test]
    fn decode_get_v5_binding_reads_the_raw_value_and_its_type_hash() {
        let address_value =
            format!("0x{WORD_60}{WORD_1}{ADDRESS_TYPE_HASH}{WORD_20}{WORD_D0}");
        assert_eq!(
            decode_get_v5_binding(&address_value),
            Some((
                format!("0x{WORD_D0}"),
                format!("0x{ADDRESS_TYPE_HASH}")
            ))
        );
        let one_byte = format!(
            "0x{WORD_60}{WORD_0}{WORD_BEEF}{WORD_1}ab{}",
            "00".repeat(31)
        );
        assert_eq!(
            decode_get_v5_binding(&one_byte),
            Some(("0xab".to_string(), format!("0x{WORD_BEEF}")))
        );
        let empty_value = format!("0x{WORD_60}{WORD_0}{WORD_0}{WORD_0}");
        assert_eq!(
            decode_get_v5_binding(&empty_value),
            Some(("0x".to_string(), format!("0x{WORD_0}")))
        );
    }

    #[test]
    fn decode_get_v5_binding_is_none_for_an_empty_truncated_or_non_hex_return() {
        assert_eq!(decode_get_v5_binding("0x"), None);
        assert_eq!(
            decode_get_v5_binding(&format!("0x{WORD_60}{WORD_1}{ADDRESS_TYPE_HASH}{WORD_20}")),
            None
        );
        assert_eq!(decode_get_v5_binding(&format!("0x{WORD_D0}")), None);
        assert_eq!(decode_get_v5_binding("0xzz"), None);
    }
}
