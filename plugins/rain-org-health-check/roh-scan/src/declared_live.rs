//! Reads the live values each declared resource names and checks them against the declaration.

#![allow(dead_code)]

use alloy_primitives::Address;

use crate::declared::ResourceKind;
use crate::declared_check::{check, Checked, Live, Read, UnreadReason};
use crate::declared_source::DeclaredFile;
use crate::{
    code_deployed, eth_call_batch, eth_chain_id, eth_get_storage_at, rpc, rpc_session, Chain,
    Session,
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

fn answering_chain_ids() -> Vec<(Chain, u64)> {
    Chain::ALL
        .iter()
        .filter_map(|chain| eth_chain_id(rpc_session(*chain)).map(|id| (*chain, id)))
        .collect()
}

fn chain_of(chain_ids: &[(Chain, u64)], chain_id: u64) -> Option<Chain> {
    chain_ids
        .iter()
        .find(|(_, id)| *id == chain_id)
        .map(|(chain, _)| *chain)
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

fn unread(kind: &ResourceKind, reason: UnreadReason) -> Live {
    match kind {
        ResourceKind::Owner { .. } => Live::Owner { owner: Err(reason) },
        ResourceKind::TwoStepOwner { .. } => Live::TwoStepOwner {
            owner: Err(reason),
            pending_owner: Err(reason),
        },
        ResourceKind::BeaconImplementation { .. } => Live::BeaconImplementation {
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
        },
        ResourceKind::Timelock { .. } => Live::Timelock {
            min_delay: Err(reason),
            proposers_held: Err(reason),
            executors_held: Err(reason),
            cancellers_held: Err(reason),
        },
        ResourceKind::Unknown { .. } => Live::Unknown,
    }
}

fn live_of(session: Session, kind: &ResourceKind) -> Live {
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
            calls.extend(held_calls(timelock, rpc::role_id(CANCELLER_ROLE), cancellers));
            let read = answers(session, &calls);
            let (proposers_read, rest) = read[1..].split_at(proposers.len());
            let (executors_read, cancellers_read) = rest.split_at(executors.len());
            Live::Timelock {
                min_delay: decoded(&read[0], rpc::decode_uint),
                proposers_held: held(proposers_read),
                executors_held: held(executors_read),
                cancellers_held: held(cancellers_read),
            }
        }
        _ => unread(kind, UnreadReason::Undecodable),
    }
}

fn check_resource(chain: Option<Chain>, kind: &ResourceKind) -> CheckedResource {
    let live = match chain {
        Some(chain) => live_of(rpc_session(chain), kind),
        None => unread(kind, UnreadReason::NoChain),
    };
    let checked = check(kind, &live);
    CheckedResource { live, checked }
}

fn check_file(chain_ids: &[(Chain, u64)], file: DeclaredFile) -> CheckedFile {
    let chain = file
        .state
        .as_ref()
        .ok()
        .and_then(|state| chain_of(chain_ids, state.chain_id));
    let resources = match &file.state {
        Err(_) => Vec::new(),
        Ok(state) => state
            .resources
            .iter()
            .map(|resource| check_resource(chain, &resource.kind))
            .collect(),
    };
    CheckedFile {
        file,
        chain,
        resources,
    }
}

pub(crate) fn check_files(files: Vec<DeclaredFile>) -> Vec<CheckedFile> {
    let chain_ids = if files.iter().any(|file| file.state.is_ok()) {
        answering_chain_ids()
    } else {
        Vec::new()
    };
    files
        .into_iter()
        .map(|file| check_file(&chain_ids, file))
        .collect()
}
