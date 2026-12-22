//! Reads the live values each declared resource names and checks them against the declaration.

use alloy_primitives::Address;

use crate::declared::ResourceKind;
use crate::declared_check::{check, Bound, Checked, Live, Read, RoleHolders, UnreadReason};
use crate::declared_source::DeclaredFile;
use crate::{
    code_deployed, curl_json, eth_call_batch, eth_call_payload, eth_chain_id, eth_get_code,
    eth_get_storage_at, rbac, rpc, rpc_session, safe_modules, Chain, Session,
    SAFE_FALLBACK_HANDLER_SLOT, SAFE_GUARD_SLOT,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckedResource {
    pub live: Live,
    pub checked: Checked,
}

/// `resources` is index-aligned with the parsed resources; empty when the file did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckedFile {
    pub file: DeclaredFile,
    pub chain: Option<Chain>,
    pub resources: Vec<CheckedResource>,
}

type Call = (String, String);

fn asked_chain_ids() -> Vec<(Chain, Option<u64>)> {
    Chain::ALL
        .iter()
        .map(|chain| (*chain, eth_chain_id(rpc_session(*chain))))
        .collect()
}

fn chain_of(chain_ids: &[(Chain, Option<u64>)], chain_id: u64) -> Read<Chain> {
    let answering = chain_ids.iter().find(|(_, id)| *id == Some(chain_id));
    if let Some((chain, _)) = answering {
        return Ok(*chain);
    }
    if chain_ids.iter().any(|(_, id)| id.is_none()) {
        return Err(UnreadReason::RpcFailed);
    }
    Err(UnreadReason::NoChain)
}

/// rain.deploy `subgraph/networks.json` names each network's V5 ConfigRegistry.
pub(crate) fn config_registries(networks_src: &str) -> Read<Vec<(Chain, String)>> {
    rbac::parse_networks(networks_src).ok_or(UnreadReason::RegistryListUnread)?;
    Ok(rbac::config_registries(networks_src)
        .iter()
        .filter_map(|(network, address)| {
            let chain = Chain::from_network(rbac::chain_name(network)?)?;
            Some((chain, address.as_str()?.to_string()))
        })
        .collect())
}

fn registry_of(registries: &Read<Vec<(Chain, String)>>, chain: Chain) -> Read<&str> {
    let listed = registries.as_ref().map_err(|reason| *reason)?;
    listed
        .iter()
        .find(|(listed_chain, _)| *listed_chain == chain)
        .map(|(_, address)| address.as_str())
        .ok_or(UnreadReason::NoRegistry)
}

fn call(to: &str, data: Option<String>) -> Option<Call> {
    to.parse::<Address>().ok()?;
    Some((to.to_string(), data?))
}

fn empty_reply_reason(session: Session, to: &str) -> UnreadReason {
    match code_deployed(session, to) {
        Some(false) => UnreadReason::NoCode,
        Some(true) => UnreadReason::Undecodable,
        None => UnreadReason::RpcFailed,
    }
}

fn answers(session: Session, calls: &[Option<Call>]) -> Vec<Read<String>> {
    let asked: Vec<Call> = calls.iter().flatten().cloned().collect();
    let mut replies = eth_call_batch(session, &asked).into_iter();
    calls
        .iter()
        .map(|call| match call {
            None => Err(UnreadReason::Undecodable),
            Some((to, _)) => match replies.next().flatten() {
                None => Err(UnreadReason::RpcFailed),
                Some(reply) if reply.strip_prefix("0x").unwrap_or(&reply).is_empty() => {
                    Err(empty_reply_reason(session, to))
                }
                Some(reply) => Ok(reply),
            },
        })
        .collect()
}

fn decoded<T>(answer: &Read<String>, decode: impl Fn(&str) -> Option<T>) -> Read<T> {
    let reply = answer.as_ref().map_err(|reason| *reason)?;
    decode(reply).ok_or(UnreadReason::Undecodable)
}

const PROPOSER_ROLE: &str = "PROPOSER_ROLE";
const EXECUTOR_ROLE: &str = "EXECUTOR_ROLE";
const CANCELLER_ROLE: &str = "CANCELLER_ROLE";

fn held_calls(target: &str, role: [u8; 32], accounts: &[String]) -> Vec<Option<Call>> {
    accounts
        .iter()
        .map(|account| call(target, rpc::has_role_calldata(role, account)))
        .collect()
}

fn held(answers: &[Read<String>]) -> Read<Vec<bool>> {
    answers
        .iter()
        .map(|answer| decoded(answer, rpc::decode_bool))
        .collect()
}

/// OZ Initializable's ERC-7201 slot; `_initialized` is its low 8 bytes.
const INITIALIZABLE_SLOT: &str =
    "0xf0c57e16840df040f15088dc2f81fe391c3923bec73e23a9662efc9c229c6a00";

fn initialised(session: Session, target: &str) -> Read<bool> {
    if target.parse::<Address>().is_err() {
        return Err(UnreadReason::Undecodable);
    }
    let word =
        eth_get_storage_at(session, target, INITIALIZABLE_SLOT).ok_or(UnreadReason::RpcFailed)?;
    let digits = word.strip_prefix("0x").unwrap_or(&word);
    if digits.len() != 64 || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return Err(UnreadReason::Undecodable);
    }
    Ok(digits[48..].bytes().any(|digit| digit != b'0'))
}

/// rain.deploy `LibConfigRegistryRegister.nameHash`: keccak256 of the name's bytes, as a role id is.
fn name_hash(name: &str) -> String {
    rpc::role_id_hex(name)
}

fn bound(session: Session, registry: &str, authority: &str, name: &str) -> Read<Option<Bound>> {
    if registry.parse::<Address>().is_err() {
        return Err(UnreadReason::Undecodable);
    }
    let data =
        rpc::get_v5_calldata(authority, &name_hash(name)).ok_or(UnreadReason::Undecodable)?;
    let body =
        curl_json(session, &eth_call_payload(registry, &data)).ok_or(UnreadReason::RpcFailed)?;
    if rpc::get_v5_reply_unbound(&body) {
        return Ok(None);
    }
    let reply = rpc::result_hex(&body).ok_or(UnreadReason::RpcFailed)?;
    if reply.strip_prefix("0x").unwrap_or(&reply).is_empty() {
        return Err(empty_reply_reason(session, registry));
    }
    let (value, type_hash) = rpc::decode_get_v5_binding(&reply).ok_or(UnreadReason::Undecodable)?;
    Ok(Some(Bound { value, type_hash }))
}

/// A contract that reverts `supportsInterface` is read as not enumerable, as one answering false is.
fn enumerable(session: Session, target: &str) -> Read<bool> {
    if target.parse::<Address>().is_err() {
        return Err(UnreadReason::Undecodable);
    }
    let data = rpc::supports_interface_calldata(rpc::access_control_enumerable_interface_id());
    let body =
        curl_json(session, &eth_call_payload(target, &data)).ok_or(UnreadReason::RpcFailed)?;
    match rpc::classify_bool(&body) {
        rpc::CallClass::True => Ok(true),
        rpc::CallClass::False | rpc::CallClass::Reverted => Ok(false),
        rpc::CallClass::Unknown => Err(empty_reply_reason(session, target)),
    }
}

fn role_holders(
    session: Session,
    target: &str,
    role_hash: &str,
    members: &[String],
) -> Read<RoleHolders> {
    let role = rpc::parse_word(role_hash).ok_or(UnreadReason::Undecodable)?;
    if enumerable(session, target)? {
        let calls = [call(target, Some(rpc::get_role_members_calldata(role)))];
        let read = answers(session, &calls);
        return decoded(&read[0], rpc::decode_role_members).map(RoleHolders::Whole);
    }
    held(&answers(session, &held_calls(target, role, members))).map(RoleHolders::DeclaredHeld)
}

fn safe_slot(session: Session, safe: &str, slot: &str) -> Read<String> {
    if safe.parse::<Address>().is_err() {
        return Err(UnreadReason::Undecodable);
    }
    let word = eth_get_storage_at(session, safe, slot).ok_or(UnreadReason::RpcFailed)?;
    rpc::decode_address(&word).ok_or(UnreadReason::Undecodable)
}

fn code_hash_of(reply: Option<String>) -> Read<String> {
    let code = reply.ok_or(UnreadReason::RpcFailed)?;
    if code.strip_prefix("0x").unwrap_or(&code).is_empty() {
        return Err(UnreadReason::NoCode);
    }
    rpc::keccak256_hex(&code).ok_or(UnreadReason::Undecodable)
}

fn code_hash(session: Session, address: &str) -> Read<String> {
    if address.parse::<Address>().is_err() {
        return Err(UnreadReason::Undecodable);
    }
    code_hash_of(eth_get_code(session, address))
}

fn handler_code_hash(session: Session, handler: &str) -> Read<Option<String>> {
    match handler.parse::<Address>() {
        Err(_) => Err(UnreadReason::Undecodable),
        Ok(address) if address == Address::ZERO => Ok(None),
        Ok(_) => code_hash(session, handler).map(Some),
    }
}

fn safe_policy(session: Session, safe: &str, fallback_handler: &str) -> Live {
    let calls = [
        call(safe, Some(rpc::get_owners_calldata())),
        call(safe, Some(rpc::get_threshold_calldata())),
    ];
    let read = answers(session, &calls);
    Live::SafePolicy {
        owners: decoded(&read[0], rpc::decode_owners),
        threshold: decoded(&read[1], rpc::decode_uint),
        modules: safe_modules(session, safe).ok_or(UnreadReason::RpcFailed),
        guard: safe_slot(session, safe, SAFE_GUARD_SLOT),
        fallback_handler: safe_slot(session, safe, SAFE_FALLBACK_HANDLER_SLOT),
        fallback_handler_codehash: handler_code_hash(session, fallback_handler),
    }
}

fn unread(kind: &ResourceKind, reason: UnreadReason) -> Live {
    match kind {
        ResourceKind::Owner { .. } => Live::Owner { owner: Err(reason) },
        ResourceKind::TwoStepOwner { .. } => Live::TwoStepOwner {
            owner: Err(reason),
            pending_owner: Err(reason),
        },
        ResourceKind::BeaconImplementation { .. } => Live::BeaconImplementation {
            beacon_codehash: Err(reason),
            implementation: Err(reason),
        },
        ResourceKind::RegistryBinding { .. } => Live::RegistryBinding { bound: Err(reason) },
        ResourceKind::RoleSet { .. } => Live::RoleSet {
            holders: Err(reason),
        },
        ResourceKind::CloneInitialisation { .. } => Live::CloneInitialisation {
            initialised: Err(reason),
        },
        ResourceKind::SafePolicy { .. } => Live::SafePolicy {
            owners: Err(reason),
            threshold: Err(reason),
            modules: Err(reason),
            guard: Err(reason),
            fallback_handler: Err(reason),
            fallback_handler_codehash: Err(reason),
        },
        ResourceKind::Timelock { .. } => Live::Timelock {
            codehash: Err(reason),
            min_delay: Err(reason),
            proposers_held: Err(reason),
            executors_held: Err(reason),
            cancellers_held: Err(reason),
        },
        ResourceKind::Code { .. } => Live::Code {
            codehash: Err(reason),
        },
        ResourceKind::Unknown { .. } => Live::Unknown,
    }
}

fn live_of(session: Session, registry: Read<&str>, kind: &ResourceKind) -> Live {
    match kind {
        ResourceKind::Owner { target, .. } => {
            let read = answers(session, &[call(target, Some(rpc::owner_calldata()))]);
            Live::Owner {
                owner: decoded(&read[0], rpc::decode_address),
            }
        }
        ResourceKind::TwoStepOwner { target, .. } => {
            let calls = [
                call(target, Some(rpc::owner_calldata())),
                call(target, Some(rpc::pending_owner_calldata())),
            ];
            let read = answers(session, &calls);
            Live::TwoStepOwner {
                owner: decoded(&read[0], rpc::decode_address),
                pending_owner: decoded(&read[1], rpc::decode_address),
            }
        }
        ResourceKind::BeaconImplementation { beacon, .. } => {
            let calls = [call(beacon, Some(rpc::implementation_calldata()))];
            let read = answers(session, &calls);
            Live::BeaconImplementation {
                beacon_codehash: code_hash(session, beacon),
                implementation: decoded(&read[0], rpc::decode_address),
            }
        }
        ResourceKind::CloneInitialisation { target, .. } => Live::CloneInitialisation {
            initialised: initialised(session, target),
        },
        ResourceKind::Timelock {
            timelock,
            proposers,
            executors,
            cancellers,
            ..
        } => {
            let mut calls = vec![call(timelock, Some(rpc::min_delay_calldata()))];
            calls.extend(held_calls(timelock, rpc::role_id(PROPOSER_ROLE), proposers));
            calls.extend(held_calls(timelock, rpc::role_id(EXECUTOR_ROLE), executors));
            calls.extend(held_calls(
                timelock,
                rpc::role_id(CANCELLER_ROLE),
                cancellers,
            ));
            let read = answers(session, &calls);
            let (proposers_read, rest) = read[1..].split_at(proposers.len());
            let (executors_read, cancellers_read) = rest.split_at(executors.len());
            Live::Timelock {
                codehash: code_hash(session, timelock),
                min_delay: decoded(&read[0], rpc::decode_uint),
                proposers_held: held(proposers_read),
                executors_held: held(executors_read),
                cancellers_held: held(cancellers_read),
            }
        }
        ResourceKind::RegistryBinding {
            authority, name, ..
        } => Live::RegistryBinding {
            bound: registry.and_then(|registry| bound(session, registry, authority, name)),
        },
        ResourceKind::RoleSet {
            target,
            role_hash,
            members,
            ..
        } => Live::RoleSet {
            holders: role_holders(session, target, role_hash, members),
        },
        ResourceKind::SafePolicy {
            safe,
            fallback_handler,
            ..
        } => safe_policy(session, safe, fallback_handler),
        ResourceKind::Code { target, .. } => Live::Code {
            codehash: code_hash(session, target),
        },
        ResourceKind::Unknown { .. } => Live::Unknown,
    }
}

fn check_resource(
    chain: Read<Chain>,
    registries: &Read<Vec<(Chain, String)>>,
    kind: &ResourceKind,
) -> CheckedResource {
    let live = match chain {
        Ok(chain) => live_of(rpc_session(chain), registry_of(registries, chain), kind),
        Err(reason) => unread(kind, reason),
    };
    let checked = check(kind, &live);
    CheckedResource { live, checked }
}

fn check_file(
    chain_ids: &[(Chain, Option<u64>)],
    registries: &Read<Vec<(Chain, String)>>,
    file: DeclaredFile,
) -> CheckedFile {
    let (chain, resources) = match &file.state {
        Err(_) => (None, Vec::new()),
        Ok(state) => {
            let chain = chain_of(chain_ids, state.chain_id);
            let resources = state
                .resources
                .iter()
                .map(|resource| check_resource(chain, registries, &resource.kind))
                .collect();
            (chain.ok(), resources)
        }
    };
    CheckedFile {
        file,
        chain,
        resources,
    }
}

pub(crate) fn check_files(
    files: Vec<DeclaredFile>,
    registries: &Read<Vec<(Chain, String)>>,
) -> Vec<CheckedFile> {
    let chain_ids = if files.iter().any(|file| file.state.is_ok()) {
        asked_chain_ids()
    } else {
        Vec::new()
    };
    files
        .into_iter()
        .map(|file| check_file(&chain_ids, registries, file))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declared;
    use crate::declared_check::ResourceStatus;
    use crate::declared_source::DeclaredFileError;
    use serde_json::json;

    const EVERY_KIND: &str = include_str!("../testdata/declared-state-every-kind.json");
    const TARGET: &str = "0x5615dEB798BB3E4dFa0139dFa1b3D433Cc23b72f";
    const A: &str = "0x00000000000000000000000000000000000000A1";
    const ZERO: &str = "0x0000000000000000000000000000000000000000";
    const TRUE_WORD: &str = "0x0000000000000000000000000000000000000000000000000000000000000001";
    const FALSE_WORD: &str = "0x0000000000000000000000000000000000000000000000000000000000000000";

    fn file(state: Result<declared::DeclaredState, DeclaredFileError>) -> DeclaredFile {
        DeclaredFile {
            org: "some-org".to_string(),
            repo: "some.repo".to_string(),
            path: "expected-state/8453.json".to_string(),
            state,
        }
    }

    fn every_kind_and_an_unknown_one() -> DeclaredFile {
        let mut state = declared::parse(EVERY_KIND).unwrap();
        let mut unknown = state.resources[0].clone();
        unknown.kind = ResourceKind::Unknown {
            name: "code-v2".to_string(),
        };
        state.resources.push(unknown);
        file(Ok(state))
    }

    fn assert_every_read_is_unread(checked: &CheckedFile, reason: UnreadReason) {
        assert_eq!(checked.chain, None);
        assert_eq!(checked.resources.len(), 10);
        for (index, resource) in checked.resources.iter().enumerate().take(9) {
            assert_eq!(
                resource.checked,
                Checked {
                    status: ResourceStatus::Unread(reason),
                    notes: Vec::new(),
                },
                "resource {index}"
            );
        }
        assert_eq!(
            checked.resources[9],
            CheckedResource {
                live: Live::Unknown,
                checked: Checked {
                    status: ResourceStatus::UnknownKind,
                    notes: Vec::new(),
                },
            }
        );
    }

    /// rain.deploy `subgraph/networks.json` on main, byte for byte.
    const NETWORKS: &str = include_str!("../testdata/rain-deploy-subgraph-networks.json");
    const REGISTRY: &str = "0x82b7e6fdfd25ef64b013f98e8f2c1fc1d1872ec9";
    const B: &str = "0x00000000000000000000000000000000000000b2";

    fn listed() -> Read<Vec<(Chain, String)>> {
        config_registries(NETWORKS)
    }

    fn registry(chain: Chain, address: &str) -> (Chain, String) {
        (chain, address.to_string())
    }

    fn v5_config_registry(address: &str) -> serde_json::Value {
        json!({ "ConfigRegistryV5": { "address": address, "startBlock": 1 } })
    }

    fn binding(name: &str) -> serde_json::Value {
        json!({
            "label": name,
            "kind": "registry-binding",
            "authority": A,
            "name": name,
            "valueType": "address",
            "value": TRUE_WORD,
        })
    }

    fn file_on_base(resources: Vec<serde_json::Value>) -> DeclaredFile {
        let body = json!({ "chainId": 8453, "rootSafe": TARGET, "resources": resources });
        file(Ok(declared::parse(&body.to_string()).unwrap()))
    }

    fn bindings_on_base() -> DeclaredFile {
        file_on_base(vec![
            binding("some.owner.v1"),
            binding("some.beacon.v2"),
            binding("some.admin.v1"),
        ])
    }

    fn unread_binding(reason: UnreadReason) -> CheckedResource {
        CheckedResource {
            live: Live::RegistryBinding { bound: Err(reason) },
            checked: Checked {
                status: ResourceStatus::Unread(reason),
                notes: Vec::new(),
            },
        }
    }

    fn assert_every_binding_on_base_is_unread(
        registries: &Read<Vec<(Chain, String)>>,
        reason: UnreadReason,
        name: &str,
    ) {
        let base_answered = [(Chain::Ethereum, Some(1)), (Chain::Base, Some(8453))];
        let checked = check_file(&base_answered, registries, bindings_on_base());
        assert_eq!(checked.chain, Some(Chain::Base));
        assert_eq!(checked.resources, vec![unread_binding(reason); 3]);
        let document = crate::declared_json::document(&[checked]);
        let entry = &document[0];
        assert_eq!(entry["network"], json!("base"));
        for index in 0..3 {
            let resource = &entry["resources"][index];
            assert_eq!(resource["status"], json!("unread"));
            assert_eq!(resource["unread"], json!(name));
            assert_eq!(resource["live"], json!({ "binding": { "unread": name } }));
        }
    }

    #[test]
    fn the_networks_file_lists_each_network_the_scanner_has_a_chain_for_with_its_registry() {
        assert_eq!(
            config_registries(NETWORKS),
            Ok(vec![
                registry(Chain::Base, REGISTRY),
                registry(Chain::Bsc, REGISTRY),
                registry(Chain::Ethereum, REGISTRY),
                registry(Chain::HyperEvm, REGISTRY),
                registry(Chain::Robinhood, REGISTRY),
            ])
        );
    }

    #[test]
    fn each_network_is_listed_under_its_scanner_chain_with_its_own_registry() {
        let source = json!({
            "mainnet": v5_config_registry(A),
            "hyperevm": v5_config_registry(TARGET),
            "base": v5_config_registry(B),
        });
        assert_eq!(
            config_registries(&source.to_string()),
            Ok(vec![
                registry(Chain::Ethereum, &A.to_lowercase()),
                registry(Chain::HyperEvm, &TARGET.to_lowercase()),
                registry(Chain::Base, B),
            ])
        );
    }

    #[test]
    fn a_network_without_a_v5_config_registry_is_not_listed() {
        let mut networks: serde_json::Value = serde_json::from_str(NETWORKS).unwrap();
        let base = networks["base"].as_object_mut().unwrap();
        base.shift_remove("ConfigRegistryV5").unwrap();
        assert!(base.contains_key("MigrationRegistryV5"));
        networks["mainnet"] = json!({ "ConfigRegistry": { "address": A, "startBlock": 1 } });
        let registries = config_registries(&networks.to_string());
        assert_eq!(
            registries,
            Ok(vec![
                registry(Chain::Bsc, REGISTRY),
                registry(Chain::HyperEvm, REGISTRY),
                registry(Chain::Robinhood, REGISTRY),
            ])
        );
        for chain in [Chain::Base, Chain::Ethereum] {
            assert_eq!(
                registry_of(&registries, chain),
                Err(UnreadReason::NoRegistry)
            );
        }
    }

    #[test]
    fn networks_the_scanner_has_no_chain_for_are_a_read_list_naming_no_registry() {
        let source = json!({
            "arbitrum-one": v5_config_registry(A),
            "flare": v5_config_registry(B),
        });
        assert_eq!(config_registries(&source.to_string()), Ok(Vec::new()));
        assert_eq!(config_registries("{}"), Ok(Vec::new()));
    }

    #[test]
    fn a_networks_source_that_is_not_a_json_object_is_registry_list_unread() {
        let truncated = &NETWORKS[..NETWORKS.len() / 2];
        let sources = [
            "",
            " ",
            "not json",
            "404: Not Found",
            "[1]",
            "null",
            "7",
            "\"base\"",
            truncated,
        ];
        for source in sources {
            assert_eq!(
                config_registries(source),
                Err(UnreadReason::RegistryListUnread),
                "{source}"
            );
        }
    }

    #[test]
    fn a_listed_chain_reads_its_own_registry() {
        let registries = Ok(vec![
            registry(Chain::Ethereum, A),
            registry(Chain::Base, TARGET),
        ]);
        assert_eq!(registry_of(&registries, Chain::Base), Ok(TARGET));
        assert_eq!(registry_of(&registries, Chain::Ethereum), Ok(A));
        let from_file = listed();
        assert_eq!(registry_of(&from_file, Chain::HyperEvm), Ok(REGISTRY));
    }

    #[test]
    fn a_chain_the_list_does_not_name_has_no_registry() {
        let registries = Ok(vec![
            registry(Chain::Ethereum, A),
            registry(Chain::Base, TARGET),
        ]);
        assert_eq!(
            registry_of(&registries, Chain::Bsc),
            Err(UnreadReason::NoRegistry)
        );
        let from_file = listed();
        assert_eq!(
            registry_of(&from_file, Chain::ZeroG),
            Err(UnreadReason::NoRegistry)
        );
        let empty = Ok(Vec::new());
        for chain in Chain::ALL {
            assert_eq!(registry_of(&empty, chain), Err(UnreadReason::NoRegistry));
        }
    }

    #[test]
    fn an_unread_list_gives_every_chain_registry_list_unread() {
        let unread_list = config_registries("");
        for chain in Chain::ALL {
            assert_eq!(
                registry_of(&unread_list, chain),
                Err(UnreadReason::RegistryListUnread)
            );
        }
    }

    #[test]
    fn a_file_of_bindings_checked_with_an_unread_registry_list_marks_each_registry_list_unread() {
        assert_every_binding_on_base_is_unread(
            &config_registries("not json"),
            UnreadReason::RegistryListUnread,
            "registry-list-unread",
        );
    }

    #[test]
    fn a_file_of_bindings_on_a_chain_the_registry_list_lacks_marks_each_no_registry() {
        let lacking_base = Ok(vec![registry(Chain::Ethereum, REGISTRY)]);
        assert_every_binding_on_base_is_unread(
            &lacking_base,
            UnreadReason::NoRegistry,
            "no-registry",
        );
    }

    #[test]
    fn a_registry_the_file_names_on_a_binding_is_not_read_in_place_of_the_lists() {
        let mut named = binding("some.owner.v1");
        named["registry"] = json!(TARGET);
        let base_answered = [(Chain::Base, Some(8453))];
        let checked = check_file(&base_answered, &Ok(Vec::new()), file_on_base(vec![named]));
        assert_eq!(
            checked.resources,
            vec![unread_binding(UnreadReason::NoRegistry)]
        );
    }

    #[test]
    fn a_binding_in_a_file_resolved_to_no_chain_is_unread_no_chain_though_the_list_is_unread() {
        let base_not_asked = [(Chain::Ethereum, Some(1))];
        let checked = check_file(&base_not_asked, &config_registries(""), bindings_on_base());
        assert_eq!(checked.chain, None);
        assert_eq!(
            checked.resources,
            vec![unread_binding(UnreadReason::NoChain); 3]
        );
    }

    #[test]
    fn an_unknown_kind_on_a_resolved_chain_is_unknown_kind_though_the_list_is_unread() {
        let unknown = ResourceKind::Unknown {
            name: "code-v2".to_string(),
        };
        assert_eq!(
            check_resource(Ok(Chain::Base), &config_registries(""), &unknown),
            CheckedResource {
                live: Live::Unknown,
                checked: Checked {
                    status: ResourceStatus::UnknownKind,
                    notes: Vec::new(),
                },
            }
        );
    }

    #[test]
    fn a_chain_id_resolves_to_the_chain_that_answered_it() {
        let answered = [(Chain::Base, Some(8453)), (Chain::Ethereum, Some(1))];
        assert_eq!(chain_of(&answered, 1), Ok(Chain::Ethereum));
        assert_eq!(chain_of(&answered, 8453), Ok(Chain::Base));
    }

    #[test]
    fn a_chain_that_answered_the_id_is_the_chain_though_another_did_not_answer() {
        let unanswered_first = [(Chain::Ethereum, None), (Chain::Base, Some(8453))];
        assert_eq!(chain_of(&unanswered_first, 8453), Ok(Chain::Base));
        let unanswered_last = [(Chain::Base, Some(8453)), (Chain::Ethereum, None)];
        assert_eq!(chain_of(&unanswered_last, 8453), Ok(Chain::Base));
    }

    #[test]
    fn an_id_no_chain_answered_is_no_chain_when_every_chain_answered() {
        let answered = [(Chain::Base, Some(8453)), (Chain::Ethereum, Some(1))];
        assert_eq!(chain_of(&answered, 999), Err(UnreadReason::NoChain));
        assert_eq!(chain_of(&[], 8453), Err(UnreadReason::NoChain));
    }

    #[test]
    fn an_id_no_chain_answered_is_rpc_failed_when_a_chain_did_not_answer() {
        let unanswered_last = [(Chain::Ethereum, Some(1)), (Chain::Base, None)];
        assert_eq!(
            chain_of(&unanswered_last, 8453),
            Err(UnreadReason::RpcFailed)
        );
        let unanswered_first = [(Chain::Base, None), (Chain::Ethereum, Some(1))];
        assert_eq!(
            chain_of(&unanswered_first, 8453),
            Err(UnreadReason::RpcFailed)
        );
        assert_eq!(
            chain_of(&[(Chain::Base, None)], 8453),
            Err(UnreadReason::RpcFailed)
        );
    }

    #[test]
    fn a_call_needs_an_address_and_calldata() {
        assert_eq!(
            call(TARGET, Some("0x8da5cb5b".to_string())),
            Some((TARGET.to_string(), "0x8da5cb5b".to_string()))
        );
        assert_eq!(call("0x5aFE", Some("0x8da5cb5b".to_string())), None);
        assert_eq!(call("not an address", Some("0x8da5cb5b".to_string())), None);
        assert_eq!(call(TARGET, None), None);
    }

    #[test]
    fn a_reply_is_decoded_an_undecodable_one_says_so_and_an_unread_one_keeps_its_reason() {
        let reply: Read<String> = Ok(TRUE_WORD.to_string());
        assert_eq!(decoded(&reply, rpc::decode_bool), Ok(true));
        assert_eq!(decoded(&reply, rpc::decode_uint), Ok(1));
        let garbage: Read<String> = Ok("0x01".to_string());
        assert_eq!(
            decoded(&garbage, rpc::decode_bool),
            Err(UnreadReason::Undecodable)
        );
        for reason in [
            UnreadReason::NoChain,
            UnreadReason::RpcFailed,
            UnreadReason::NoCode,
            UnreadReason::Undecodable,
        ] {
            let unread: Read<String> = Err(reason);
            assert_eq!(decoded(&unread, |_| Some(true)), Err(reason));
        }
    }

    #[test]
    fn has_role_is_asked_of_the_target_once_per_declared_account_in_order() {
        let role = [0x11; 32];
        let accounts = [A.to_string(), "nope".to_string(), TARGET.to_string()];
        assert_eq!(
            held_calls(TARGET, role, &accounts),
            vec![
                Some((TARGET.to_string(), rpc::has_role_calldata(role, A).unwrap())),
                None,
                Some((
                    TARGET.to_string(),
                    rpc::has_role_calldata(role, TARGET).unwrap()
                )),
            ]
        );
        assert_eq!(held_calls(TARGET, role, &[]), Vec::new());
    }

    #[test]
    fn held_answers_decode_in_order_and_one_unread_answer_makes_the_set_unread() {
        let word = |text: &str| -> Read<String> { Ok(text.to_string()) };
        assert_eq!(
            held(&[word(TRUE_WORD), word(FALSE_WORD), word(TRUE_WORD)]),
            Ok(vec![true, false, true])
        );
        assert_eq!(held(&[]), Ok(Vec::new()));
        assert_eq!(
            held(&[word(TRUE_WORD), Err(UnreadReason::NoCode)]),
            Err(UnreadReason::NoCode)
        );
        assert_eq!(
            held(&[word("0x01"), word(TRUE_WORD)]),
            Err(UnreadReason::Undecodable)
        );
    }

    #[test]
    fn a_binding_name_hash_is_keccak_of_the_name_text() {
        // cast keccak rain.declared-owner
        assert_eq!(
            name_hash("rain.declared-owner"),
            "0x3fabbebfec2fca7e779f718a633fce3d6fc6c9a73cbbd5f7d695e6390c4164f8"
        );
    }

    #[test]
    fn a_declared_zero_fallback_handler_has_no_code_hash_on_any_chain() {
        for chain in Chain::ALL {
            assert_eq!(handler_code_hash(rpc_session(chain), ZERO), Ok(None));
        }
    }

    #[test]
    fn the_code_hash_of_text_that_is_not_an_address_is_undecodable() {
        let session = rpc_session(Chain::Base);
        let short = &TARGET[..TARGET.len() - 2];
        for text in ["", "0x", "not an address", short] {
            assert_eq!(code_hash(session, text), Err(UnreadReason::Undecodable));
            assert_eq!(
                handler_code_hash(session, text),
                Err(UnreadReason::Undecodable)
            );
        }
    }

    #[test]
    fn no_reply_to_a_code_read_is_rpc_failed() {
        assert_eq!(code_hash_of(None), Err(UnreadReason::RpcFailed));
    }

    #[test]
    fn an_empty_code_reply_is_no_code() {
        assert_eq!(
            code_hash_of(Some("0x".to_string())),
            Err(UnreadReason::NoCode)
        );
    }

    #[test]
    fn a_code_reply_is_the_keccak_of_its_bytes() {
        // cast keccak 0x6080604052348015600e575f5ffd5b00
        assert_eq!(
            code_hash_of(Some("0x6080604052348015600e575f5ffd5b00".to_string())),
            Ok("0x2937f947ea33e7bddd90386d2f48284e85f3b7ba0b6b9a64efd935a7fefc209c".to_string())
        );
    }

    #[test]
    fn all_zero_code_is_code_and_is_hashed() {
        // cast keccak 0x00
        assert_eq!(
            code_hash_of(Some("0x00".to_string())),
            Ok("0xbc36789e7a1e281436464229828f817d6612f7b477d66591ff96a9e064bcc98a".to_string())
        );
    }

    #[test]
    fn a_code_reply_that_is_not_hex_is_undecodable() {
        for reply in ["0xzz", "not hex", "0x608"] {
            assert_eq!(
                code_hash_of(Some(reply.to_string())),
                Err(UnreadReason::Undecodable)
            );
        }
    }

    #[test]
    fn with_no_chain_asked_every_resource_is_unread_no_chain() {
        let checked = check_file(&[], &listed(), every_kind_and_an_unknown_one());
        assert_every_read_is_unread(&checked, UnreadReason::NoChain);
        assert_eq!(checked.file, every_kind_and_an_unknown_one());
    }

    #[test]
    fn a_file_whose_chain_id_no_chain_answered_is_unread_no_chain_when_every_chain_answered() {
        let every_chain_answered = [
            vec![(Chain::Ethereum, Some(1))],
            vec![(Chain::Ethereum, Some(1)), (Chain::Bsc, Some(56))],
        ];
        for chain_ids in every_chain_answered {
            let checked = check_file(&chain_ids, &listed(), every_kind_and_an_unknown_one());
            assert_every_read_is_unread(&checked, UnreadReason::NoChain);
            assert_eq!(checked.file, every_kind_and_an_unknown_one());
        }
    }

    #[test]
    fn a_file_whose_chain_id_no_chain_answered_is_unread_rpc_failed_when_a_chain_did_not_answer() {
        let a_chain_unanswered = [
            vec![(Chain::Base, None)],
            vec![(Chain::Ethereum, Some(1)), (Chain::Base, None)],
            vec![(Chain::Base, None), (Chain::Ethereum, Some(1))],
        ];
        for chain_ids in a_chain_unanswered {
            let checked = check_file(&chain_ids, &listed(), every_kind_and_an_unknown_one());
            assert_every_read_is_unread(&checked, UnreadReason::RpcFailed);
            assert_eq!(checked.file, every_kind_and_an_unknown_one());
        }
    }

    fn assert_every_live_field_of_every_kind_is_unread(
        chain_ids: &[(Chain, Option<u64>)],
        reason: &str,
    ) {
        let every_kind = file(Ok(declared::parse(EVERY_KIND).unwrap()));
        let checked = check_file(chain_ids, &listed(), every_kind);
        let document = crate::declared_json::document(&[checked]);
        let entry = &document[0];
        assert_eq!(entry["chainId"], serde_json::json!(8453));
        assert_eq!(entry["network"], serde_json::json!(null));
        let unread = serde_json::json!({ "unread": reason });
        let fields: [&[&str]; 9] = [
            &["owner"],
            &["owner", "pendingOwner"],
            &["beaconCodehash", "implementation"],
            &["binding"],
            &["holders"],
            &["initialised"],
            &[
                "owners",
                "threshold",
                "modules",
                "guard",
                "fallbackHandler",
                "fallbackHandlerCodehash",
            ],
            &[
                "codehash",
                "minDelay",
                "proposersHeld",
                "executorsHeld",
                "cancellersHeld",
            ],
            &["codehash"],
        ];
        for (index, names) in fields.iter().enumerate() {
            let resource = &entry["resources"][index];
            let live: serde_json::Map<String, serde_json::Value> = names
                .iter()
                .map(|name| (name.to_string(), unread.clone()))
                .collect();
            assert_eq!(
                resource["live"].to_string(),
                serde_json::Value::Object(live).to_string()
            );
            assert_eq!(resource["status"], serde_json::json!("unread"));
            assert_eq!(resource["unread"], serde_json::json!(reason));
        }
    }

    #[test]
    fn a_file_resolved_to_no_chain_names_every_live_field_of_every_kind_unread_no_chain() {
        assert_every_live_field_of_every_kind_is_unread(&[(Chain::Ethereum, Some(1))], "no-chain");
    }

    #[test]
    fn a_file_resolved_to_rpc_failed_names_every_live_field_of_every_kind_unread_rpc_failed() {
        assert_every_live_field_of_every_kind_is_unread(
            &[(Chain::Ethereum, Some(1)), (Chain::Base, None)],
            "rpc-failed",
        );
    }

    #[test]
    fn a_file_that_did_not_parse_keeps_its_error_and_has_no_resources() {
        let errors = [
            DeclaredFileError::DirectoryUnlisted,
            DeclaredFileError::FileMissing,
            DeclaredFileError::FileUnfetched,
            DeclaredFileError::Unparsed(declared::DeclaredError::NotJson),
        ];
        let files: Vec<DeclaredFile> = errors.iter().cloned().map(|e| file(Err(e))).collect();
        let checked = check_files(files.clone(), &listed());
        assert_eq!(checked.len(), 4);
        for (checked, unparsed) in checked.iter().zip(files) {
            assert_eq!(
                checked,
                &CheckedFile {
                    file: unparsed,
                    chain: None,
                    resources: Vec::new(),
                }
            );
        }
    }
}
