//! Compares one declared resource with the live values read for it.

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
    RegistryListUnread,
    NoRegistry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceStatus {
    Ok,
    Partial,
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
        beacon_codehash: Read<String>,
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
        fallback_handler_codehash: Read<Option<String>>,
    },
    Timelock {
        codehash: Read<String>,
        min_delay: Read<u64>,
        proposers_held: Read<Vec<bool>>,
        executors_held: Read<Vec<bool>>,
        cancellers_held: Read<Vec<bool>>,
    },
    Code {
        codehash: Read<String>,
    },
    Unknown,
}

const ZERO_ADDRESS: &str = "0x0000000000000000000000000000000000000000";
const ABSENT: &str = "absent";
const UNBOUND: &str = "unbound";

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn lacking(of: &[String], within: &[String]) -> Vec<String> {
    let mut lacking: Vec<String> = Vec::new();
    for entry in of {
        let known = |set: &[String]| set.iter().any(|other| same(other, entry));
        if !known(within) && !known(&lacking) {
            lacking.push(entry.clone());
        }
    }
    lacking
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
    for account in lacking(declared, live) {
        drifts.push(FieldDrift {
            field,
            declared: account,
            live: ABSENT.to_string(),
        });
    }
    for account in lacking(live, declared) {
        drifts.push(FieldDrift {
            field,
            declared: ABSENT.to_string(),
            live: account,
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
                live: ABSENT.to_string(),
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
            ResourceKind::BeaconImplementation {
                beacon_codehash,
                implementation,
                ..
            },
            Live::BeaconImplementation {
                beacon_codehash: live_beacon_codehash,
                implementation: read,
            },
        ) => {
            let live_hash = live_beacon_codehash.as_ref().map_err(|e| *e)?;
            value_drift("beaconCodehash", beacon_codehash, live_hash, &mut drifts);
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
                fallback_handler_codehash,
                ..
            },
            Live::SafePolicy {
                owners: live_owners,
                threshold: live_threshold,
                modules: live_modules,
                guard: live_guard,
                fallback_handler: live_fallback_handler,
                fallback_handler_codehash: live_handler_codehash,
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
            if let Some(live_hash) = live_handler_codehash.as_ref().map_err(|e| *e)? {
                value_drift(
                    "fallbackHandlerCodehash",
                    fallback_handler_codehash,
                    live_hash,
                    &mut drifts,
                );
            }
        }
        (
            ResourceKind::Timelock {
                codehash,
                min_delay,
                proposers,
                executors,
                cancellers,
                ..
            },
            Live::Timelock {
                codehash: live_codehash,
                min_delay: live_min_delay,
                proposers_held,
                executors_held,
                cancellers_held,
            },
        ) => {
            let live_hash = live_codehash.as_ref().map_err(|e| *e)?;
            value_drift("codehash", codehash, live_hash, &mut drifts);
            number_drift("minDelay", *min_delay, (*live_min_delay)?, &mut drifts);
            let proposers_read = proposers_held.as_ref().map_err(|e| *e)?;
            held_drift("proposers", proposers, proposers_read, &mut drifts)?;
            let executors_read = executors_held.as_ref().map_err(|e| *e)?;
            held_drift("executors", executors, executors_read, &mut drifts)?;
            let cancellers_read = cancellers_held.as_ref().map_err(|e| *e)?;
            held_drift("cancellers", cancellers, cancellers_read, &mut drifts)?;
            notes.push(Note::UndeclaredHoldersNotChecked);
        }
        (ResourceKind::Code { codehash, .. }, Live::Code { codehash: read }) => {
            let live_hash = read.as_ref().map_err(|e| *e)?;
            value_drift("codehash", codehash, live_hash, &mut drifts);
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
        Ok(drifts) if drifts.is_empty() && notes.contains(&Note::UndeclaredHoldersNotChecked) => {
            ResourceStatus::Partial
        }
        Ok(drifts) if drifts.is_empty() => ResourceStatus::Ok,
        Ok(drifts) => ResourceStatus::Drift(drifts),
    };
    Checked { status, notes }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0x00000000000000000000000000000000000000A1";
    const B: &str = "0x00000000000000000000000000000000000000b2";
    const C: &str = "0x00000000000000000000000000000000000000C3";
    const D: &str = "0x00000000000000000000000000000000000000d4";
    const E: &str = "0x00000000000000000000000000000000000000E5";
    const TARGET: &str = "0x5615dEB798BB3E4dFa0139dFa1b3D433Cc23b72f";
    const ZERO: &str = "0x0000000000000000000000000000000000000000";
    const ROLE_HASH: &str = "0xf0887ba65ee2024ea881d91b74c2450ef19e1557f03bed3ea9f16b037cbe2dc9";
    // cast keccak address
    const ADDRESS_TYPE_HASH: &str =
        "0x421683f821a0574472445355be6d2b769119e8515f8376a1d7878523dfdecf7b";
    const VALUE: &str = "0x00000000000000000000000000000000000000000000000000000000000000d0";
    const CODE_HASH: &str = "0x27a1d2ba57971448796408b5c292bdecff7b30ec23e3a65835127a2b745f893e";
    const OTHER_CODE_HASH: &str =
        "0x1281c405d5d658e44d2e7d02ec1f2fbbddff2317d9008b27ac251181dac4cfde";
    const REASONS: [UnreadReason; 6] = [
        UnreadReason::NoChain,
        UnreadReason::RpcFailed,
        UnreadReason::NoCode,
        UnreadReason::Undecodable,
        UnreadReason::RegistryListUnread,
        UnreadReason::NoRegistry,
    ];

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| entry.to_string()).collect()
    }

    fn drift(field: &'static str, declared: &str, live: &str) -> FieldDrift {
        FieldDrift {
            field,
            declared: declared.to_string(),
            live: live.to_string(),
        }
    }

    fn checked(status: ResourceStatus) -> Checked {
        Checked {
            status,
            notes: Vec::new(),
        }
    }

    fn drifted(drifts: Vec<FieldDrift>) -> Checked {
        checked(ResourceStatus::Drift(drifts))
    }

    fn unread(reason: UnreadReason) -> Checked {
        checked(ResourceStatus::Unread(reason))
    }

    fn not_read_whole(status: ResourceStatus) -> Checked {
        Checked {
            status,
            notes: vec![Note::UndeclaredHoldersNotChecked],
        }
    }

    fn upper(address: &str) -> String {
        address.to_uppercase().replace("0X", "0x")
    }

    fn role_set_of(members: &[&str]) -> ResourceKind {
        ResourceKind::RoleSet {
            target: TARGET.to_string(),
            role: "MINTER".to_string(),
            role_hash: ROLE_HASH.to_string(),
            members: list(members),
        }
    }

    fn owner() -> ResourceKind {
        ResourceKind::Owner {
            target: TARGET.to_string(),
            owner: A.to_string(),
        }
    }

    fn two_step_owner() -> ResourceKind {
        ResourceKind::TwoStepOwner {
            target: TARGET.to_string(),
            owner: A.to_string(),
        }
    }

    fn two_step_live(owner: Read<&str>, pending_owner: Read<&str>) -> Live {
        Live::TwoStepOwner {
            owner: owner.map(str::to_string),
            pending_owner: pending_owner.map(str::to_string),
        }
    }

    fn beacon_implementation() -> ResourceKind {
        ResourceKind::BeaconImplementation {
            beacon: TARGET.to_string(),
            beacon_codehash: CODE_HASH.to_string(),
            implementation: A.to_string(),
        }
    }

    fn registry_binding() -> ResourceKind {
        ResourceKind::RegistryBinding {
            authority: A.to_string(),
            name: "rain.declared-owner".to_string(),
            value_type: "address".to_string(),
            value: VALUE.to_string(),
        }
    }

    fn bound(value: &str, type_hash: &str) -> Live {
        Live::RegistryBinding {
            bound: Ok(Some(Bound {
                value: value.to_string(),
                type_hash: type_hash.to_string(),
            })),
        }
    }

    fn role_set() -> ResourceKind {
        role_set_of(&[A, B])
    }

    fn enumerated(holders: &[&str]) -> Live {
        Live::RoleSet {
            holders: Ok(RoleHolders::Whole(list(holders))),
        }
    }

    fn declared_held(held: &[bool]) -> Live {
        Live::RoleSet {
            holders: Ok(RoleHolders::DeclaredHeld(held.to_vec())),
        }
    }

    fn clone_initialisation() -> ResourceKind {
        ResourceKind::CloneInitialisation {
            target: TARGET.to_string(),
            beacon: ZERO.to_string(),
            implementation: ZERO.to_string(),
            initialize_call: "0xfe4b84df".to_string(),
        }
    }

    fn safe_policy() -> ResourceKind {
        ResourceKind::SafePolicy {
            safe: TARGET.to_string(),
            owners: list(&[A, B]),
            threshold: 2,
            modules: list(&[C]),
            guard: ZERO.to_string(),
            fallback_handler: C.to_string(),
            fallback_handler_codehash: CODE_HASH.to_string(),
        }
    }

    struct SafeLive {
        owners: Read<Vec<String>>,
        threshold: Read<u64>,
        modules: Read<Vec<String>>,
        guard: Read<String>,
        fallback_handler: Read<String>,
        fallback_handler_codehash: Read<Option<String>>,
    }

    impl SafeLive {
        fn matching() -> Self {
            SafeLive {
                owners: Ok(list(&[A, B])),
                threshold: Ok(2),
                modules: Ok(list(&[C])),
                guard: Ok(ZERO.to_string()),
                fallback_handler: Ok(C.to_string()),
                fallback_handler_codehash: Ok(Some(CODE_HASH.to_string())),
            }
        }

        fn live(self) -> Live {
            Live::SafePolicy {
                owners: self.owners,
                threshold: self.threshold,
                modules: self.modules,
                guard: self.guard,
                fallback_handler: self.fallback_handler,
                fallback_handler_codehash: self.fallback_handler_codehash,
            }
        }
    }

    fn timelock() -> ResourceKind {
        ResourceKind::Timelock {
            timelock: TARGET.to_string(),
            codehash: CODE_HASH.to_string(),
            min_delay: 172800,
            proposers: list(&[A, B]),
            executors: list(&[ZERO]),
            cancellers: list(&[C]),
        }
    }

    fn timelock_live(
        min_delay: Read<u64>,
        proposers_held: Read<&[bool]>,
        executors_held: Read<&[bool]>,
        cancellers_held: Read<&[bool]>,
    ) -> Live {
        Live::Timelock {
            codehash: Ok(CODE_HASH.to_string()),
            min_delay,
            proposers_held: proposers_held.map(<[bool]>::to_vec),
            executors_held: executors_held.map(<[bool]>::to_vec),
            cancellers_held: cancellers_held.map(<[bool]>::to_vec),
        }
    }

    #[test]
    fn an_owner_matching_in_any_case_is_ok() {
        let live = Live::Owner {
            owner: Ok(A.to_lowercase()),
        };
        assert_eq!(check(&owner(), &live), checked(ResourceStatus::Ok));
    }

    #[test]
    fn another_owner_is_drift_naming_declared_and_live() {
        let live = Live::Owner {
            owner: Ok(B.to_string()),
        };
        assert_eq!(check(&owner(), &live), drifted(vec![drift("owner", A, B)]));
    }

    #[test]
    fn an_unread_owner_is_unread_with_its_reason() {
        for reason in REASONS {
            let live = Live::Owner { owner: Err(reason) };
            assert_eq!(check(&owner(), &live), unread(reason));
        }
    }

    #[test]
    fn a_two_step_owner_with_no_pending_owner_is_ok_without_notes() {
        let live = two_step_live(Ok(A), Ok(ZERO));
        assert_eq!(check(&two_step_owner(), &live), checked(ResourceStatus::Ok));
    }

    #[test]
    fn a_pending_owner_is_a_note_and_not_drift() {
        let live = two_step_live(Ok(A), Ok(B));
        assert_eq!(
            check(&two_step_owner(), &live),
            Checked {
                status: ResourceStatus::Ok,
                notes: vec![Note::PendingOwner(B.to_string())],
            }
        );
    }

    #[test]
    fn another_two_step_owner_is_drift_and_keeps_the_pending_owner_note() {
        let live = two_step_live(Ok(B), Ok(C));
        assert_eq!(
            check(&two_step_owner(), &live),
            Checked {
                status: ResourceStatus::Drift(vec![drift("owner", A, B)]),
                notes: vec![Note::PendingOwner(C.to_string())],
            }
        );
    }

    #[test]
    fn a_two_step_owner_is_unread_when_either_read_is() {
        for reason in REASONS {
            let no_owner = two_step_live(Err(reason), Ok(ZERO));
            assert_eq!(check(&two_step_owner(), &no_owner), unread(reason));
            let no_pending = two_step_live(Ok(A), Err(reason));
            assert_eq!(check(&two_step_owner(), &no_pending), unread(reason));
        }
    }

    #[test]
    fn a_beacon_implementation_is_ok_drift_or_unread() {
        let live = |implementation: Read<&str>| Live::BeaconImplementation {
            beacon_codehash: Ok(CODE_HASH.to_string()),
            implementation: implementation.map(str::to_string),
        };
        let kind = beacon_implementation();
        assert_eq!(
            check(&kind, &live(Ok(&A.to_uppercase().replace("0X", "0x")))),
            checked(ResourceStatus::Ok)
        );
        assert_eq!(
            check(&kind, &live(Ok(B))),
            drifted(vec![drift("implementation", A, B)])
        );
        for reason in REASONS {
            assert_eq!(check(&kind, &live(Err(reason))), unread(reason));
        }
    }

    #[test]
    fn a_binding_with_the_declared_value_and_type_is_ok() {
        let live = bound(&VALUE.to_uppercase().replace("0X", "0x"), ADDRESS_TYPE_HASH);
        assert_eq!(
            check(&registry_binding(), &live),
            checked(ResourceStatus::Ok)
        );
    }

    #[test]
    fn a_binding_with_another_value_is_value_drift() {
        let other = "0x000000000000000000000000000000000000000000000000000000000000000e";
        assert_eq!(
            check(&registry_binding(), &bound(other, ADDRESS_TYPE_HASH)),
            drifted(vec![drift("value", VALUE, other)])
        );
    }

    #[test]
    fn a_binding_bound_as_another_type_is_value_type_drift_by_type_hash() {
        assert_eq!(
            check(&registry_binding(), &bound(VALUE, ROLE_HASH)),
            drifted(vec![drift("valueType", ADDRESS_TYPE_HASH, ROLE_HASH)])
        );
    }

    #[test]
    fn an_unbound_binding_is_value_drift_against_unbound() {
        let live = Live::RegistryBinding { bound: Ok(None) };
        assert_eq!(
            check(&registry_binding(), &live),
            drifted(vec![drift("value", VALUE, "unbound")])
        );
    }

    #[test]
    fn an_unread_binding_is_unread_with_its_reason() {
        for reason in REASONS {
            let live = Live::RegistryBinding { bound: Err(reason) };
            assert_eq!(check(&registry_binding(), &live), unread(reason));
        }
    }

    #[test]
    fn an_enumerated_role_set_equal_as_a_set_is_ok_without_notes() {
        let live = enumerated(&[&B.to_uppercase().replace("0X", "0x"), &A.to_lowercase(), B]);
        assert_eq!(check(&role_set(), &live), checked(ResourceStatus::Ok));
    }

    #[test]
    fn an_enumerated_role_set_missing_a_member_is_one_drift_entry_per_missing_member() {
        assert_eq!(
            check(&role_set(), &enumerated(&[A])),
            drifted(vec![drift("members", B, "absent")])
        );
        assert_eq!(
            check(&role_set(), &enumerated(&[])),
            drifted(vec![
                drift("members", A, "absent"),
                drift("members", B, "absent"),
            ])
        );
    }

    #[test]
    fn an_enumerated_role_set_with_an_undeclared_holder_is_one_drift_entry_per_holder() {
        assert_eq!(
            check(&role_set(), &enumerated(&[A, B, C])),
            drifted(vec![drift("members", "absent", C)])
        );
        assert_eq!(
            check(&role_set(), &enumerated(&[D, A, B, C])),
            drifted(vec![
                drift("members", "absent", D),
                drift("members", "absent", C),
            ])
        );
    }

    #[test]
    fn an_enumerated_role_set_with_a_missing_and_an_undeclared_holder_reports_both() {
        assert_eq!(
            check(&role_set(), &enumerated(&[A, C])),
            drifted(vec![
                drift("members", B, "absent"),
                drift("members", "absent", C),
            ])
        );
    }

    #[test]
    fn set_drift_lists_missing_members_in_declared_order_then_undeclared_ones_in_live_order() {
        assert_eq!(
            check(&role_set_of(&[C, A, B]), &enumerated(&[E, B, D])),
            drifted(vec![
                drift("members", C, "absent"),
                drift("members", A, "absent"),
                drift("members", "absent", E),
                drift("members", "absent", D),
            ])
        );
    }

    #[test]
    fn set_members_match_in_any_case_and_a_drift_entry_keeps_the_text_as_written() {
        let live = enumerated(&[&A.to_lowercase(), &upper(B)]);
        assert_eq!(
            check(&role_set_of(&[A, C]), &live),
            drifted(vec![
                drift("members", C, "absent"),
                drift("members", "absent", &upper(B)),
            ])
        );
    }

    #[test]
    fn a_member_repeated_in_a_set_is_one_drift_entry_in_its_first_written_text() {
        let kind = role_set_of(&[&upper(B), B, A, &A.to_lowercase()]);
        let live = enumerated(&[&A.to_lowercase(), C, &C.to_lowercase(), C]);
        assert_eq!(
            check(&kind, &live),
            drifted(vec![
                drift("members", &upper(B), "absent"),
                drift("members", "absent", C),
            ])
        );
    }

    #[test]
    fn an_enumerated_empty_role_set_is_ok_only_when_nobody_holds_it() {
        let kind = role_set_of(&[]);
        assert_eq!(check(&kind, &enumerated(&[])), checked(ResourceStatus::Ok));
        assert_eq!(
            check(&kind, &enumerated(&[A])),
            drifted(vec![drift("members", "absent", A)])
        );
    }

    #[test]
    fn a_role_set_read_member_by_member_with_every_member_holding_is_partial_never_ok() {
        assert_eq!(
            check(&role_set(), &declared_held(&[true, true])),
            not_read_whole(ResourceStatus::Partial)
        );
        assert_eq!(
            check(&role_set_of(&[]), &declared_held(&[])),
            not_read_whole(ResourceStatus::Partial)
        );
    }

    #[test]
    fn a_declared_member_not_holding_the_role_is_drift_not_partial_and_keeps_the_note() {
        assert_eq!(
            check(&role_set(), &declared_held(&[false, true])),
            not_read_whole(ResourceStatus::Drift(vec![drift("members", A, "absent")]))
        );
        assert_eq!(
            check(&role_set(), &declared_held(&[false, false])),
            not_read_whole(ResourceStatus::Drift(vec![
                drift("members", A, "absent"),
                drift("members", B, "absent"),
            ]))
        );
    }

    #[test]
    fn held_answers_that_do_not_line_up_with_the_members_are_undecodable() {
        for held in [&[true][..], &[true, true, true][..], &[][..]] {
            assert_eq!(
                check(&role_set(), &declared_held(held)),
                unread(UnreadReason::Undecodable)
            );
        }
    }

    #[test]
    fn an_unread_role_set_is_unread_with_its_reason() {
        for reason in REASONS {
            let live = Live::RoleSet {
                holders: Err(reason),
            };
            assert_eq!(check(&role_set(), &live), unread(reason));
        }
    }

    #[test]
    fn a_clone_is_ok_initialised_drift_uninitialised_and_unread_otherwise() {
        let live = |initialised| Live::CloneInitialisation { initialised };
        let kind = clone_initialisation();
        assert_eq!(check(&kind, &live(Ok(true))), checked(ResourceStatus::Ok));
        assert_eq!(
            check(&kind, &live(Ok(false))),
            drifted(vec![drift("initialised", "true", "false")])
        );
        for reason in REASONS {
            assert_eq!(check(&kind, &live(Err(reason))), unread(reason));
        }
    }

    #[test]
    fn a_safe_policy_matching_with_sets_in_any_order_and_case_is_ok() {
        let live = SafeLive {
            owners: Ok(list(&[&B.to_lowercase(), &A.to_lowercase()])),
            modules: Ok(list(&[&C.to_lowercase()])),
            fallback_handler: Ok(C.to_lowercase()),
            ..SafeLive::matching()
        };
        assert_eq!(
            check(&safe_policy(), &live.live()),
            checked(ResourceStatus::Ok)
        );
    }

    #[test]
    fn each_safe_policy_field_drifts_on_its_own() {
        let owners = SafeLive {
            owners: Ok(list(&[A, C])),
            ..SafeLive::matching()
        };
        assert_eq!(
            check(&safe_policy(), &owners.live()),
            drifted(vec![
                drift("owners", B, "absent"),
                drift("owners", "absent", C),
            ])
        );
        let threshold = SafeLive {
            threshold: Ok(1),
            ..SafeLive::matching()
        };
        assert_eq!(
            check(&safe_policy(), &threshold.live()),
            drifted(vec![drift("threshold", "2", "1")])
        );
        let modules = SafeLive {
            modules: Ok(Vec::new()),
            ..SafeLive::matching()
        };
        assert_eq!(
            check(&safe_policy(), &modules.live()),
            drifted(vec![drift("modules", C, "absent")])
        );
        let guard = SafeLive {
            guard: Ok(A.to_string()),
            ..SafeLive::matching()
        };
        assert_eq!(
            check(&safe_policy(), &guard.live()),
            drifted(vec![drift("guard", ZERO, A)])
        );
        let fallback_handler = SafeLive {
            fallback_handler: Ok(ZERO.to_string()),
            ..SafeLive::matching()
        };
        assert_eq!(
            check(&safe_policy(), &fallback_handler.live()),
            drifted(vec![drift("fallbackHandler", C, ZERO)])
        );
    }

    #[test]
    fn every_drifted_safe_policy_field_is_reported_together() {
        let live = SafeLive {
            owners: Ok(list(&[A])),
            threshold: Ok(1),
            modules: Ok(list(&[A, C])),
            guard: Ok(B.to_string()),
            fallback_handler: Ok(ZERO.to_string()),
            fallback_handler_codehash: Ok(Some(OTHER_CODE_HASH.to_string())),
        };
        assert_eq!(
            check(&safe_policy(), &live.live()),
            drifted(vec![
                drift("owners", B, "absent"),
                drift("threshold", "2", "1"),
                drift("modules", "absent", A),
                drift("guard", ZERO, B),
                drift("fallbackHandler", C, ZERO),
                drift("fallbackHandlerCodehash", CODE_HASH, OTHER_CODE_HASH),
            ])
        );
    }

    #[test]
    fn safe_owners_and_modules_each_drift_per_member_missing_then_undeclared() {
        let live = SafeLive {
            owners: Ok(list(&[E, &B.to_lowercase(), D, E])),
            modules: Ok(list(&[&upper(B), A])),
            ..SafeLive::matching()
        };
        assert_eq!(
            check(&safe_policy(), &live.live()),
            drifted(vec![
                drift("owners", A, "absent"),
                drift("owners", "absent", E),
                drift("owners", "absent", D),
                drift("modules", C, "absent"),
                drift("modules", "absent", &upper(B)),
                drift("modules", "absent", A),
            ])
        );
    }

    #[test]
    fn a_safe_policy_with_any_read_unread_is_unread_even_beside_drift() {
        for reason in REASONS {
            let unread_fields = [
                SafeLive {
                    owners: Err(reason),
                    threshold: Ok(1),
                    ..SafeLive::matching()
                },
                SafeLive {
                    threshold: Err(reason),
                    owners: Ok(list(&[A])),
                    ..SafeLive::matching()
                },
                SafeLive {
                    modules: Err(reason),
                    threshold: Ok(1),
                    ..SafeLive::matching()
                },
                SafeLive {
                    guard: Err(reason),
                    threshold: Ok(1),
                    ..SafeLive::matching()
                },
                SafeLive {
                    fallback_handler: Err(reason),
                    threshold: Ok(1),
                    ..SafeLive::matching()
                },
            ];
            for live in unread_fields {
                assert_eq!(check(&safe_policy(), &live.live()), unread(reason));
            }
        }
    }

    #[test]
    fn a_timelock_with_its_delay_and_every_declared_account_holding_is_partial_never_ok() {
        let live = timelock_live(Ok(172800), Ok(&[true, true]), Ok(&[true]), Ok(&[true]));
        assert_eq!(
            check(&timelock(), &live),
            not_read_whole(ResourceStatus::Partial)
        );
    }

    #[test]
    fn a_timelock_declaring_no_accounts_is_still_partial() {
        let kind = ResourceKind::Timelock {
            timelock: TARGET.to_string(),
            codehash: CODE_HASH.to_string(),
            min_delay: 172800,
            proposers: Vec::new(),
            executors: Vec::new(),
            cancellers: Vec::new(),
        };
        let live = timelock_live(Ok(172800), Ok(&[]), Ok(&[]), Ok(&[]));
        assert_eq!(check(&kind, &live), not_read_whole(ResourceStatus::Partial));
    }

    #[test]
    fn each_timelock_field_drifts_on_its_own_as_drift_not_partial_and_keeps_the_note() {
        let delay = timelock_live(Ok(0), Ok(&[true, true]), Ok(&[true]), Ok(&[true]));
        assert_eq!(
            check(&timelock(), &delay),
            not_read_whole(ResourceStatus::Drift(vec![drift(
                "minDelay", "172800", "0"
            )]))
        );
        let proposers = timelock_live(Ok(172800), Ok(&[true, false]), Ok(&[true]), Ok(&[true]));
        assert_eq!(
            check(&timelock(), &proposers),
            not_read_whole(ResourceStatus::Drift(vec![drift("proposers", B, "absent")]))
        );
        let executors = timelock_live(Ok(172800), Ok(&[true, true]), Ok(&[false]), Ok(&[true]));
        assert_eq!(
            check(&timelock(), &executors),
            not_read_whole(ResourceStatus::Drift(vec![drift(
                "executors",
                ZERO,
                "absent"
            )]))
        );
        let cancellers = timelock_live(Ok(172800), Ok(&[true, true]), Ok(&[true]), Ok(&[false]));
        assert_eq!(
            check(&timelock(), &cancellers),
            not_read_whole(ResourceStatus::Drift(vec![drift(
                "cancellers",
                C,
                "absent"
            )]))
        );
    }

    #[test]
    fn every_drifted_timelock_field_is_reported_together() {
        let live = timelock_live(Ok(1), Ok(&[false, false]), Ok(&[false]), Ok(&[false]));
        assert_eq!(
            check(&timelock(), &live),
            not_read_whole(ResourceStatus::Drift(vec![
                drift("minDelay", "172800", "1"),
                drift("proposers", A, "absent"),
                drift("proposers", B, "absent"),
                drift("executors", ZERO, "absent"),
                drift("cancellers", C, "absent"),
            ]))
        );
    }

    #[test]
    fn a_timelock_with_any_read_unread_is_unread_even_beside_drift() {
        let held: Read<&[bool]> = Ok(&[true]);
        let two: Read<&[bool]> = Ok(&[false, true]);
        for reason in REASONS {
            for live in [
                timelock_live(Err(reason), two, held, held),
                timelock_live(Ok(0), Err(reason), held, held),
                timelock_live(Ok(0), two, Err(reason), held),
                timelock_live(Ok(0), two, held, Err(reason)),
            ] {
                assert_eq!(check(&timelock(), &live), unread(reason));
            }
        }
    }

    #[test]
    fn timelock_held_answers_that_do_not_line_up_are_undecodable() {
        let held: Read<&[bool]> = Ok(&[true]);
        let two: Read<&[bool]> = Ok(&[true, true]);
        for live in [
            timelock_live(Ok(172800), held, held, held),
            timelock_live(Ok(172800), two, two, held),
            timelock_live(Ok(172800), two, held, Ok(&[])),
        ] {
            assert_eq!(check(&timelock(), &live), unread(UnreadReason::Undecodable));
        }
    }

    #[test]
    fn an_unknown_kind_is_unknown_kind_whatever_was_read() {
        let kind = ResourceKind::Unknown {
            name: "code".to_string(),
        };
        let owner_read = Live::Owner {
            owner: Ok(A.to_string()),
        };
        for live in [Live::Unknown, owner_read] {
            assert_eq!(check(&kind, &live), checked(ResourceStatus::UnknownKind));
        }
    }

    #[test]
    fn live_values_of_another_kind_are_undecodable() {
        let owner_read = Live::Owner {
            owner: Ok(A.to_string()),
        };
        for kind in [
            two_step_owner(),
            beacon_implementation(),
            registry_binding(),
            role_set(),
            clone_initialisation(),
            safe_policy(),
            timelock(),
        ] {
            assert_eq!(check(&kind, &owner_read), unread(UnreadReason::Undecodable));
        }
        assert_eq!(
            check(&owner(), &Live::Unknown),
            unread(UnreadReason::Undecodable)
        );
    }
    fn code() -> ResourceKind {
        ResourceKind::Code {
            target: TARGET.to_string(),
            codehash: CODE_HASH.to_string(),
        }
    }

    fn code_live(codehash: Read<&str>) -> Live {
        Live::Code {
            codehash: codehash.map(str::to_string),
        }
    }

    fn timelock_with_hash(codehash: Read<&str>) -> Live {
        Live::Timelock {
            codehash: codehash.map(str::to_string),
            min_delay: Ok(172800),
            proposers_held: Ok(vec![true, true]),
            executors_held: Ok(vec![true]),
            cancellers_held: Ok(vec![true]),
        }
    }

    fn beacon_with_hash(beacon_codehash: Read<&str>) -> Live {
        Live::BeaconImplementation {
            beacon_codehash: beacon_codehash.map(str::to_string),
            implementation: Ok(A.to_string()),
        }
    }

    fn safe_with_handler_hash(hash: Read<Option<&str>>) -> Live {
        SafeLive {
            fallback_handler_codehash: hash.map(|read| read.map(str::to_string)),
            ..SafeLive::matching()
        }
        .live()
    }

    #[test]
    fn a_code_hash_matching_in_any_case_is_ok() {
        for hash in [CODE_HASH.to_string(), upper(CODE_HASH)] {
            assert_eq!(
                check(&code(), &code_live(Ok(&hash))),
                checked(ResourceStatus::Ok)
            );
        }
    }

    #[test]
    fn another_code_hash_is_one_drift_on_codehash() {
        assert_eq!(
            check(&code(), &code_live(Ok(OTHER_CODE_HASH))),
            drifted(vec![drift("codehash", CODE_HASH, OTHER_CODE_HASH)])
        );
    }

    #[test]
    fn an_unread_code_hash_makes_the_code_resource_unread_with_its_reason() {
        for reason in REASONS {
            assert_eq!(check(&code(), &code_live(Err(reason))), unread(reason));
        }
    }

    #[test]
    fn a_timelock_code_hash_matching_in_any_case_is_no_drift() {
        for hash in [CODE_HASH.to_string(), upper(CODE_HASH)] {
            assert_eq!(
                check(&timelock(), &timelock_with_hash(Ok(&hash))),
                not_read_whole(ResourceStatus::Partial)
            );
        }
    }

    #[test]
    fn another_timelock_code_hash_is_one_drift_on_codehash() {
        assert_eq!(
            check(&timelock(), &timelock_with_hash(Ok(OTHER_CODE_HASH))),
            not_read_whole(ResourceStatus::Drift(vec![drift(
                "codehash",
                CODE_HASH,
                OTHER_CODE_HASH
            )]))
        );
    }

    #[test]
    fn an_unread_timelock_code_hash_makes_the_timelock_unread_with_its_reason() {
        for reason in REASONS {
            assert_eq!(
                check(&timelock(), &timelock_with_hash(Err(reason))),
                unread(reason)
            );
        }
    }

    #[test]
    fn a_beacon_code_hash_matching_in_any_case_is_ok() {
        for hash in [CODE_HASH.to_string(), upper(CODE_HASH)] {
            assert_eq!(
                check(&beacon_implementation(), &beacon_with_hash(Ok(&hash))),
                checked(ResourceStatus::Ok)
            );
        }
    }

    #[test]
    fn another_beacon_code_hash_is_one_drift_on_beacon_codehash() {
        assert_eq!(
            check(
                &beacon_implementation(),
                &beacon_with_hash(Ok(OTHER_CODE_HASH))
            ),
            drifted(vec![drift("beaconCodehash", CODE_HASH, OTHER_CODE_HASH)])
        );
    }

    #[test]
    fn an_unread_beacon_code_hash_makes_the_beacon_unread_with_its_reason() {
        for reason in REASONS {
            assert_eq!(
                check(&beacon_implementation(), &beacon_with_hash(Err(reason))),
                unread(reason)
            );
        }
    }

    #[test]
    fn a_fallback_handler_code_hash_matching_in_any_case_is_ok() {
        for hash in [CODE_HASH.to_string(), upper(CODE_HASH)] {
            assert_eq!(
                check(&safe_policy(), &safe_with_handler_hash(Ok(Some(&hash)))),
                checked(ResourceStatus::Ok)
            );
        }
    }

    #[test]
    fn another_fallback_handler_code_hash_is_one_drift_on_fallback_handler_codehash() {
        assert_eq!(
            check(
                &safe_policy(),
                &safe_with_handler_hash(Ok(Some(OTHER_CODE_HASH)))
            ),
            drifted(vec![drift(
                "fallbackHandlerCodehash",
                CODE_HASH,
                OTHER_CODE_HASH
            )])
        );
    }

    #[test]
    fn an_unread_fallback_handler_code_hash_makes_the_safe_unread_with_its_reason() {
        for reason in REASONS {
            assert_eq!(
                check(&safe_policy(), &safe_with_handler_hash(Err(reason))),
                unread(reason)
            );
        }
    }

    #[test]
    fn no_live_fallback_handler_code_hash_compares_nothing_whatever_is_declared() {
        let mut other = safe_policy();
        if let ResourceKind::SafePolicy {
            fallback_handler_codehash,
            ..
        } = &mut other
        {
            *fallback_handler_codehash = OTHER_CODE_HASH.to_string();
        }
        for kind in [safe_policy(), other] {
            assert_eq!(
                check(&kind, &safe_with_handler_hash(Ok(None))),
                checked(ResourceStatus::Ok)
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod generated_output_tests {
    use super::*;
    use crate::declared::{self, Resource};

    /// rain.deploy's generator output over st0x.deploy's production state, byte for byte.
    const BASE: &str =
        include_str!("../testdata/st0x-deploy-base-8453-generated-expected-state.json");
    const ETHEREUM: &str =
        include_str!("../testdata/st0x-deploy-ethereum-1-generated-expected-state.json");
    // cast keccak address
    const ADDRESS_TYPE_HASH: &str =
        "0x421683f821a0574472445355be6d2b769119e8515f8376a1d7878523dfdecf7b";
    // cast keccak "(address,address)"
    const ADDRESS_PAIR_TYPE_HASH: &str =
        "0x1c26cc857181b0d5447fe135eb1d78bac5608df479a1aca05feebb9f88952b3b";

    fn resources(body: &str) -> Vec<Resource> {
        declared::parse(body).unwrap().resources
    }

    /// Live reads equal to what `kind` declares, its role set read whole or member by member.
    pub(crate) fn matching(kind: &ResourceKind, enumerated: bool) -> Live {
        match kind {
            ResourceKind::Owner { owner, .. } => Live::Owner {
                owner: Ok(owner.clone()),
            },
            ResourceKind::BeaconImplementation {
                beacon_codehash,
                implementation,
                ..
            } => Live::BeaconImplementation {
                beacon_codehash: Ok(beacon_codehash.clone()),
                implementation: Ok(implementation.clone()),
            },
            ResourceKind::RegistryBinding {
                value_type, value, ..
            } => Live::RegistryBinding {
                bound: Ok(Some(Bound {
                    value: value.clone(),
                    type_hash: match value_type.as_str() {
                        "address" => ADDRESS_TYPE_HASH,
                        "(address,address)" => ADDRESS_PAIR_TYPE_HASH,
                        other => panic!("the generated files hold no {other} binding"),
                    }
                    .to_string(),
                })),
            },
            ResourceKind::CloneInitialisation { .. } => Live::CloneInitialisation {
                initialised: Ok(true),
            },
            ResourceKind::RoleSet { members, .. } => Live::RoleSet {
                holders: Ok(if enumerated {
                    RoleHolders::Whole(members.clone())
                } else {
                    RoleHolders::DeclaredHeld(vec![true; members.len()])
                }),
            },
            ResourceKind::SafePolicy {
                owners,
                threshold,
                modules,
                guard,
                fallback_handler,
                fallback_handler_codehash,
                ..
            } => Live::SafePolicy {
                owners: Ok(owners.clone()),
                threshold: Ok(*threshold),
                modules: Ok(modules.clone()),
                guard: Ok(guard.clone()),
                fallback_handler: Ok(fallback_handler.clone()),
                fallback_handler_codehash: Ok(Some(fallback_handler_codehash.clone())),
            },
            ResourceKind::Timelock {
                codehash,
                min_delay,
                proposers,
                executors,
                cancellers,
                ..
            } => Live::Timelock {
                codehash: Ok(codehash.clone()),
                min_delay: Ok(*min_delay),
                proposers_held: Ok(vec![true; proposers.len()]),
                executors_held: Ok(vec![true; executors.len()]),
                cancellers_held: Ok(vec![true; cancellers.len()]),
            },
            ResourceKind::Code { codehash, .. } => Live::Code {
                codehash: Ok(codehash.clone()),
            },
            other => panic!("the generated files hold no {}", other.name()),
        }
    }

    fn clean() -> Checked {
        Checked {
            status: ResourceStatus::Ok,
            notes: Vec::new(),
        }
    }

    fn not_read_whole() -> Checked {
        Checked {
            status: ResourceStatus::Partial,
            notes: vec![Note::UndeclaredHoldersNotChecked],
        }
    }

    fn tally(body: &str, enumerated: bool) -> [usize; 5] {
        let mut counts = [0; 5];
        for resource in resources(body) {
            let checked = check(&resource.kind, &matching(&resource.kind, enumerated));
            let slot = match checked.status {
                ResourceStatus::Ok => 0,
                ResourceStatus::Partial => 1,
                ResourceStatus::Drift(_) => 2,
                ResourceStatus::Unread(_) => 3,
                ResourceStatus::UnknownKind => 4,
            };
            counts[slot] += 1;
        }
        counts
    }

    #[test]
    fn a_generated_resource_other_than_the_timelock_is_ok_without_notes_when_the_chain_matches_it()
    {
        for (body, count) in [(BASE, 27), (ETHEREUM, 17)] {
            let others: Vec<Resource> = resources(body)
                .into_iter()
                .filter(|resource| !matches!(resource.kind, ResourceKind::Timelock { .. }))
                .collect();
            assert_eq!(others.len(), count);
            for resource in others {
                assert_eq!(
                    check(&resource.kind, &matching(&resource.kind, true)),
                    clean(),
                    "{}",
                    resource.label
                );
            }
        }
    }

    #[test]
    fn a_generated_timelock_the_chain_matches_is_partial_with_the_one_note() {
        for body in [BASE, ETHEREUM] {
            let timelocks: Vec<Resource> = resources(body)
                .into_iter()
                .filter(|resource| matches!(resource.kind, ResourceKind::Timelock { .. }))
                .collect();
            assert_eq!(timelocks.len(), 1);
            for enumerated in [true, false] {
                assert_eq!(
                    check(
                        &timelocks[0].kind,
                        &matching(&timelocks[0].kind, enumerated)
                    ),
                    not_read_whole()
                );
            }
        }
    }

    #[test]
    fn a_generated_role_set_held_by_each_declared_member_but_not_enumerated_is_partial_with_the_one_note(
    ) {
        for (body, count) in [(BASE, 14), (ETHEREUM, 4)] {
            let role_sets: Vec<Resource> = resources(body)
                .into_iter()
                .filter(|resource| matches!(resource.kind, ResourceKind::RoleSet { .. }))
                .collect();
            assert_eq!(role_sets.len(), count);
            for resource in role_sets {
                assert_eq!(
                    check(&resource.kind, &matching(&resource.kind, false)),
                    not_read_whole(),
                    "{}",
                    resource.label
                );
            }
        }
    }

    #[test]
    fn generated_resources_the_chain_matches_are_ok_or_partial_and_never_drift_unread_or_unknown() {
        assert_eq!(tally(BASE, true), [27, 1, 0, 0, 0]);
        assert_eq!(tally(BASE, false), [13, 15, 0, 0, 0]);
        assert_eq!(tally(ETHEREUM, true), [17, 1, 0, 0, 0]);
        assert_eq!(tally(ETHEREUM, false), [13, 5, 0, 0, 0]);
    }
}
