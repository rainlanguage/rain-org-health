//! Compares one declared resource with the live values read for it.

#![allow(dead_code)]

use crate::declared::ResourceKind;
use crate::rpc::keccak256_hex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDrift {
    pub field: &'static str,
    pub declared: String,
    pub live: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnreadReason {
    NoChain,
    RpcFailed,
    NoCode,
    Undecodable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceStatus {
    Ok,
    Drift(Vec<FieldDrift>),
    Unread(UnreadReason),
    UnknownKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    PendingOwner(String),
    UndeclaredHoldersNotChecked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub status: ResourceStatus,
    pub notes: Vec<Note>,
}

pub type Read<T> = Result<T, UnreadReason>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    pub value: String,
    pub type_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoleHolders {
    Whole(Vec<String>),
    DeclaredHeld(Vec<bool>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Live {
    Owner {
        owner: Read<String>,
    },
    TwoStepOwner {
        owner: Read<String>,
        pending_owner: Read<String>,
    },
    BeaconImplementation {
        implementation: Read<String>,
    },
    RegistryBinding {
        bound: Read<Option<Bound>>,
    },
    RoleSet {
        holders: Read<RoleHolders>,
    },
    CloneInitialisation {
        initialised: Read<bool>,
    },
    SafePolicy {
        owners: Read<Vec<String>>,
        threshold: Read<u64>,
        modules: Read<Vec<String>>,
        guard: Read<String>,
        fallback_handler: Read<String>,
    },
    Timelock {
        min_delay: Read<u64>,
        proposers_held: Read<Vec<bool>>,
        executors_held: Read<Vec<bool>>,
        cancellers_held: Read<Vec<bool>>,
    },
    Unknown,
}

const ZERO_ADDRESS: &str = "0x0000000000000000000000000000000000000000";
const NOT_HELD: &str = "not held";
const UNBOUND: &str = "unbound";

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn sorted(set: &[String]) -> Vec<String> {
    let mut lowered: Vec<String> = set.iter().map(|entry| entry.to_ascii_lowercase()).collect();
    lowered.sort();
    lowered.dedup();
    lowered
}

fn value_drift(field: &'static str, declared: &str, live: &str, drifts: &mut Vec<FieldDrift>) {
    if !same(declared, live) {
        drifts.push(FieldDrift {
            field,
            declared: declared.to_string(),
            live: live.to_string(),
        });
    }
}

fn number_drift(field: &'static str, declared: u64, live: u64, drifts: &mut Vec<FieldDrift>) {
    if declared != live {
        drifts.push(FieldDrift {
            field,
            declared: declared.to_string(),
            live: live.to_string(),
        });
    }
}

fn set_drift(
    field: &'static str,
    declared: &[String],
    live: &[String],
    drifts: &mut Vec<FieldDrift>,
) {
    if sorted(declared) != sorted(live) {
        drifts.push(FieldDrift {
            field,
            declared: declared.join(","),
            live: live.join(","),
        });
    }
}

fn held_drift(
    field: &'static str,
    declared: &[String],
    held: &[bool],
    drifts: &mut Vec<FieldDrift>,
) -> Result<(), UnreadReason> {
    if declared.len() != held.len() {
        return Err(UnreadReason::Undecodable);
    }
    for (account, holds) in declared.iter().zip(held) {
        if !holds {
            drifts.push(FieldDrift {
                field,
                declared: account.clone(),
                live: NOT_HELD.to_string(),
            });
        }
    }
    Ok(())
}

fn type_hash(value_type: &str) -> Option<String> {
    let hex: String = value_type
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    keccak256_hex(&hex)
}

fn drifts_of(
    kind: &ResourceKind,
    live: &Live,
    notes: &mut Vec<Note>,
) -> Result<Vec<FieldDrift>, UnreadReason> {
    let mut drifts = Vec::new();
    match (kind, live) {
        (ResourceKind::Owner { owner, .. }, Live::Owner { owner: read }) => {
            value_drift("owner", owner, read.as_ref().map_err(|e| *e)?, &mut drifts);
        }
        (
            ResourceKind::TwoStepOwner { owner, .. },
            Live::TwoStepOwner {
                owner: read,
                pending_owner,
            },
        ) => {
            value_drift("owner", owner, read.as_ref().map_err(|e| *e)?, &mut drifts);
            let pending = pending_owner.as_ref().map_err(|e| *e)?;
            if !same(pending, ZERO_ADDRESS) {
                notes.push(Note::PendingOwner(pending.clone()));
            }
        }
        (
            ResourceKind::BeaconImplementation { implementation, .. },
            Live::BeaconImplementation {
                implementation: read,
            },
        ) => {
            let live_implementation = read.as_ref().map_err(|e| *e)?;
            value_drift(
                "implementation",
                implementation,
                live_implementation,
                &mut drifts,
            );
        }
        (
            ResourceKind::RegistryBinding {
                value_type, value, ..
            },
            Live::RegistryBinding { bound },
        ) => match bound.as_ref().map_err(|e| *e)? {
            None => drifts.push(FieldDrift {
                field: "value",
                declared: value.clone(),
                live: UNBOUND.to_string(),
            }),
            Some(binding) => {
                let declared_hash = type_hash(value_type).ok_or(UnreadReason::Undecodable)?;
                value_drift("value", value, &binding.value, &mut drifts);
                value_drift("valueType", &declared_hash, &binding.type_hash, &mut drifts);
            }
        },
        (ResourceKind::RoleSet { members, .. }, Live::RoleSet { holders }) => {
            match holders.as_ref().map_err(|e| *e)? {
                RoleHolders::Whole(held) => set_drift("members", members, held, &mut drifts),
                RoleHolders::DeclaredHeld(held) => {
                    held_drift("members", members, held, &mut drifts)?;
                    notes.push(Note::UndeclaredHoldersNotChecked);
                }
            }
        }
        (ResourceKind::CloneInitialisation { .. }, Live::CloneInitialisation { initialised }) => {
            if !(*initialised)? {
                drifts.push(FieldDrift {
                    field: "initialised",
                    declared: true.to_string(),
                    live: false.to_string(),
                });
            }
        }
        (
            ResourceKind::SafePolicy {
                owners,
                threshold,
                modules,
                guard,
                fallback_handler,
                ..
            },
            Live::SafePolicy {
                owners: live_owners,
                threshold: live_threshold,
                modules: live_modules,
                guard: live_guard,
                fallback_handler: live_fallback_handler,
            },
        ) => {
            set_drift(
                "owners",
                owners,
                live_owners.as_ref().map_err(|e| *e)?,
                &mut drifts,
            );
            number_drift("threshold", *threshold, (*live_threshold)?, &mut drifts);
            set_drift(
                "modules",
                modules,
                live_modules.as_ref().map_err(|e| *e)?,
                &mut drifts,
            );
            value_drift(
                "guard",
                guard,
                live_guard.as_ref().map_err(|e| *e)?,
                &mut drifts,
            );
            let live_handler = live_fallback_handler.as_ref().map_err(|e| *e)?;
            value_drift(
                "fallbackHandler",
                fallback_handler,
                live_handler,
                &mut drifts,
            );
        }
        (
            ResourceKind::Timelock {
                min_delay,
                proposers,
                executors,
                cancellers,
                ..
            },
            Live::Timelock {
                min_delay: live_min_delay,
                proposers_held,
                executors_held,
                cancellers_held,
            },
        ) => {
            number_drift("minDelay", *min_delay, (*live_min_delay)?, &mut drifts);
            let proposers_read = proposers_held.as_ref().map_err(|e| *e)?;
            held_drift("proposers", proposers, proposers_read, &mut drifts)?;
            let executors_read = executors_held.as_ref().map_err(|e| *e)?;
            held_drift("executors", executors, executors_read, &mut drifts)?;
            let cancellers_read = cancellers_held.as_ref().map_err(|e| *e)?;
            held_drift("cancellers", cancellers, cancellers_read, &mut drifts)?;
        }
        _ => return Err(UnreadReason::Undecodable),
    }
    Ok(drifts)
}

pub fn check(kind: &ResourceKind, live: &Live) -> Checked {
    if matches!(kind, ResourceKind::Unknown { .. }) {
        return Checked {
            status: ResourceStatus::UnknownKind,
            notes: Vec::new(),
        };
    }
    let mut notes = Vec::new();
    let status = match drifts_of(kind, live, &mut notes) {
        Err(reason) => ResourceStatus::Unread(reason),
        Ok(drifts) if drifts.is_empty() => ResourceStatus::Ok,
        Ok(drifts) => ResourceStatus::Drift(drifts),
    };
    Checked { status, notes }
}
