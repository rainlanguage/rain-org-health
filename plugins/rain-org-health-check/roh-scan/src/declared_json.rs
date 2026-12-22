//! The `declaredState` section of `health.json`: every checked expected-state file as JSON.

use serde_json::{json, Value};

use crate::declared::{DeclaredError, Resource, ResourceKind, Section};
use crate::declared_check::{
    Bound, FieldDrift, Live, Note, Read, ResourceStatus, RoleHolders, UnreadReason,
};
use crate::declared_live::{CheckedFile, CheckedResource};
use crate::declared_source::DeclaredFileError;
use crate::Chain;

fn unread_reason(reason: UnreadReason) -> &'static str {
    match reason {
        UnreadReason::NoChain => "no-chain",
        UnreadReason::RpcFailed => "rpc-failed",
        UnreadReason::NoCode => "no-code",
        UnreadReason::Undecodable => "undecodable",
        UnreadReason::RegistryListUnread => "registry-list-unread",
        UnreadReason::NoRegistry => "no-registry",
    }
}

fn status_name(status: &ResourceStatus) -> &'static str {
    match status {
        ResourceStatus::Ok => "ok",
        ResourceStatus::Partial => "partial",
        ResourceStatus::Drift(_) => "drift",
        ResourceStatus::Unread(_) => "unread",
        ResourceStatus::UnknownKind => "unknown-kind",
    }
}

fn parse_error_json(error: &DeclaredError) -> Value {
    let (reason, section, field) = match error {
        DeclaredError::Empty => ("empty", None, None),
        DeclaredError::NotJson => ("not-json", None, None),
        DeclaredError::NotAnObject(section) => ("not-an-object", Some(*section), None),
        DeclaredError::Malformed { section, field } => ("malformed", Some(*section), Some(*field)),
    };
    let (section_name, resource_index) = match section {
        None => (None, None),
        Some(Section::Envelope) => (Some("envelope"), None),
        Some(Section::Resource(index)) => (Some("resource"), Some(index)),
    };
    json!({
        "reason": reason,
        "section": section_name,
        "resourceIndex": resource_index,
        "field": field,
    })
}

fn file_error_json(error: &DeclaredFileError) -> Value {
    let (reason, parse) = match error {
        DeclaredFileError::DirectoryUnlisted => ("directory-unlisted", Value::Null),
        DeclaredFileError::FileMissing => ("file-missing", Value::Null),
        DeclaredFileError::FileUnfetched => ("file-unfetched", Value::Null),
        DeclaredFileError::Unparsed(error) => ("unparsed", parse_error_json(error)),
    };
    json!({
        "reason": reason,
        "parse": parse,
        "message": error.to_string(),
    })
}

fn declared_json(kind: &ResourceKind) -> Value {
    match kind {
        ResourceKind::Owner { target, owner } | ResourceKind::TwoStepOwner { target, owner } => {
            json!({ "target": target, "owner": owner })
        }
        ResourceKind::BeaconImplementation {
            beacon,
            beacon_codehash,
            implementation,
        } => json!({
            "beacon": beacon,
            "beaconCodehash": beacon_codehash,
            "implementation": implementation,
        }),
        ResourceKind::RegistryBinding {
            authority,
            name,
            value_type,
            value,
        } => json!({
            "authority": authority,
            "name": name,
            "valueType": value_type,
            "value": value,
        }),
        ResourceKind::RoleSet {
            target,
            role,
            role_hash,
            members,
        } => json!({
            "target": target,
            "role": role,
            "roleHash": role_hash,
            "members": members,
        }),
        ResourceKind::CloneInitialisation {
            target,
            beacon,
            implementation,
            initialize_call,
        } => json!({
            "target": target,
            "beacon": beacon,
            "implementation": implementation,
            "initializeCall": initialize_call,
        }),
        ResourceKind::SafePolicy {
            safe,
            owners,
            threshold,
            modules,
            guard,
            fallback_handler,
            fallback_handler_codehash,
        } => json!({
            "safe": safe,
            "owners": owners,
            "threshold": threshold,
            "modules": modules,
            "guard": guard,
            "fallbackHandler": fallback_handler,
            "fallbackHandlerCodehash": fallback_handler_codehash,
        }),
        ResourceKind::Timelock {
            timelock,
            codehash,
            min_delay,
            proposers,
            executors,
            cancellers,
        } => json!({
            "timelock": timelock,
            "codehash": codehash,
            "minDelay": min_delay,
            "proposers": proposers,
            "executors": executors,
            "cancellers": cancellers,
        }),
        ResourceKind::Code { target, codehash } => {
            json!({ "target": target, "codehash": codehash })
        }
        ResourceKind::Unknown { .. } => json!({}),
    }
}

fn read_json<T>(read: &Read<T>, value: impl Fn(&T) -> Value) -> Value {
    match read {
        Ok(read) => json!({ "read": value(read) }),
        Err(reason) => json!({ "unread": unread_reason(*reason) }),
    }
}

fn plain<T: Clone + Into<Value>>(read: &Read<T>) -> Value {
    read_json(read, |value| value.clone().into())
}

fn binding_json(bound: &Option<Bound>) -> Value {
    match bound {
        None => Value::Null,
        Some(bound) => json!({ "value": bound.value, "typeHash": bound.type_hash }),
    }
}

fn holders_json(holders: &RoleHolders) -> Value {
    match holders {
        RoleHolders::Whole(members) => json!({ "enumerated": true, "members": members }),
        RoleHolders::DeclaredHeld(held) => json!({ "enumerated": false, "declaredHeld": held }),
    }
}

fn live_json(live: &Live) -> Value {
    match live {
        Live::Owner { owner } => json!({ "owner": plain(owner) }),
        Live::TwoStepOwner {
            owner,
            pending_owner,
        } => json!({
            "owner": plain(owner),
            "pendingOwner": plain(pending_owner),
        }),
        Live::BeaconImplementation {
            beacon_codehash,
            implementation,
        } => json!({
            "beaconCodehash": plain(beacon_codehash),
            "implementation": plain(implementation),
        }),
        Live::RegistryBinding { bound } => json!({ "binding": read_json(bound, binding_json) }),
        Live::RoleSet { holders } => json!({ "holders": read_json(holders, holders_json) }),
        Live::CloneInitialisation { initialised } => {
            json!({ "initialised": plain(initialised) })
        }
        Live::SafePolicy {
            owners,
            threshold,
            modules,
            guard,
            fallback_handler,
            fallback_handler_codehash,
        } => json!({
            "owners": plain(owners),
            "threshold": plain(threshold),
            "modules": plain(modules),
            "guard": plain(guard),
            "fallbackHandler": plain(fallback_handler),
            "fallbackHandlerCodehash": plain(fallback_handler_codehash),
        }),
        Live::Timelock {
            codehash,
            min_delay,
            proposers_held,
            executors_held,
            cancellers_held,
        } => json!({
            "codehash": plain(codehash),
            "minDelay": plain(min_delay),
            "proposersHeld": plain(proposers_held),
            "executorsHeld": plain(executors_held),
            "cancellersHeld": plain(cancellers_held),
        }),
        Live::Code { codehash } => json!({ "codehash": plain(codehash) }),
        Live::Unknown => json!({}),
    }
}

fn drift_json(drift: &FieldDrift) -> Value {
    json!({
        "field": drift.field,
        "declared": drift.declared,
        "live": drift.live,
    })
}

fn note_json(note: &Note) -> Value {
    match note {
        Note::PendingOwner(account) => json!({ "note": "pending-owner", "account": account }),
        Note::UndeclaredHoldersNotChecked => {
            json!({ "note": "undeclared-holders-not-checked", "account": null })
        }
    }
}

fn resource_json(resource: &Resource, checked: &CheckedResource) -> Value {
    let status = &checked.checked.status;
    let drift: Vec<Value> = match status {
        ResourceStatus::Drift(drifts) => drifts.iter().map(drift_json).collect(),
        _ => Vec::new(),
    };
    let unread = match status {
        ResourceStatus::Unread(reason) => Some(unread_reason(*reason)),
        _ => None,
    };
    let notes: Vec<Value> = checked.checked.notes.iter().map(note_json).collect();
    json!({
        "label": resource.label,
        "kind": resource.kind.name(),
        "status": status_name(status),
        "declared": declared_json(&resource.kind),
        "unknownFields": resource.unknown_fields,
        "live": live_json(&checked.live),
        "drift": drift,
        "unread": unread,
        "notes": notes,
    })
}

fn file_json(checked: &CheckedFile) -> Value {
    let file = &checked.file;
    let state = file.state.as_ref().ok();
    let resources: Vec<Value> = state.map_or_else(Vec::new, |state| {
        state
            .resources
            .iter()
            .zip(&checked.resources)
            .map(|(resource, checked)| resource_json(resource, checked))
            .collect()
    });
    let unknown_fields = state
        .map(|state| state.unknown_fields.clone())
        .unwrap_or_default();
    json!({
        "org": file.org,
        "repo": file.repo,
        "source": file.path,
        "chainId": state.map(|state| state.chain_id),
        "network": checked.chain.map(Chain::network),
        "rootSafe": state.map(|state| state.root_safe.as_str()),
        "error": file.state.as_ref().err().map(file_error_json),
        "unknownFields": unknown_fields,
        "resources": resources,
    })
}

pub(crate) fn document(files: &[CheckedFile]) -> Value {
    Value::Array(files.iter().map(file_json).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declared;
    use crate::declared_check::check;
    use crate::declared_source::DeclaredFile;

    const EVERY_KIND: &str = include_str!("../testdata/declared-state-every-kind.json");
    const BEACON_CODEHASH: &str =
        "0x00000000000000000000000000000000000000000000000000000000000000bc";
    const HANDLER_CODEHASH: &str =
        "0x00000000000000000000000000000000000000000000000000000000000000fc";
    const TIMELOCK_CODEHASH: &str =
        "0x000000000000000000000000000000000000000000000000000000000000007c";
    const TARGET: &str = "0x5615dEB798BB3E4dFa0139dFa1b3D433Cc23b72f";
    const ROOT_SAFE: &str = "0x0000000000000000000000000000000000005aFE";
    const A: &str = "0x00000000000000000000000000000000000000A1";
    const B: &str = "0x00000000000000000000000000000000000000b2";
    const D0: &str = "0x00000000000000000000000000000000000000d0";
    const BEACON: &str = "0x00000000000000000000000000000000000000Be";
    const IMPLEMENTATION: &str = "0x000000000000000000000000000000000000001a";
    const ZERO: &str = "0x0000000000000000000000000000000000000000";
    const CODEHASH: &str = "0x421683f821a0574472445355be6d2b769119e8515f8376a1d7878523dfdecf7b";

    fn file(path: &str, state: Result<declared::DeclaredState, DeclaredFileError>) -> DeclaredFile {
        DeclaredFile {
            org: "some-org".to_string(),
            repo: "some.repo".to_string(),
            path: path.to_string(),
            state,
        }
    }

    fn checked_file(body: &str, chain: Option<Chain>, lives: Vec<Live>) -> CheckedFile {
        let state = declared::parse(body).unwrap();
        assert_eq!(state.resources.len(), lives.len());
        let resources = state
            .resources
            .iter()
            .zip(lives)
            .map(|(resource, live)| CheckedResource {
                checked: check(&resource.kind, &live),
                live,
            })
            .collect();
        CheckedFile {
            file: file("expected-state/8453.json", Ok(state)),
            chain,
            resources,
        }
    }

    fn every_kind_resource(index: usize, live: Live) -> Value {
        let state = declared::parse(EVERY_KIND).unwrap();
        let resource = &state.resources[index];
        let checked = check(&resource.kind, &live);
        resource_json(resource, &CheckedResource { live, checked })
    }

    fn text(value: &str) -> Read<String> {
        Ok(value.to_string())
    }

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| entry.to_string()).collect()
    }

    #[test]
    fn an_ok_a_drifted_an_unread_and_an_unknown_kind_resource_are_this_json() {
        let body = format!(
            concat!(
                r#"{{"chainId":8453,"rootSafe":"{safe}","resources":["#,
                r#"{{"label":"vault","kind":"owner","target":"{target}","owner":"{safe}"}},"#,
                r#"{{"label":"beacon","kind":"beacon-implementation","beacon":"{beacon}","#,
                r#""beaconCodehash":"0x00000000000000000000000000000000000000000000000000000000000000bc","#,
                r#""implementation":"{implementation}"}},"#,
                r#"{{"label":"token","kind":"two-step-owner","target":"{target}","owner":"{d0}"}},"#,
                r#"{{"label":"impl code","kind":"code-v2","target":"{target}","codehash":"{hash}"}}"#,
                r#"]}}"#
            ),
            safe = ROOT_SAFE,
            target = TARGET,
            beacon = BEACON,
            implementation = IMPLEMENTATION,
            d0 = D0,
            hash = CODEHASH
        );
        let lives = vec![
            Live::Owner {
                owner: text(&ROOT_SAFE.to_lowercase()),
            },
            Live::BeaconImplementation {
                beacon_codehash: text(BEACON_CODEHASH),
                implementation: text(B),
            },
            Live::TwoStepOwner {
                owner: Err(UnreadReason::RpcFailed),
                pending_owner: text(ZERO),
            },
            Live::Unknown,
        ];
        let expected = json!([{
            "org": "some-org",
            "repo": "some.repo",
            "source": "expected-state/8453.json",
            "chainId": 8453,
            "network": "base",
            "rootSafe": ROOT_SAFE,
            "error": null,
            "unknownFields": {},
            "resources": [
                {
                    "label": "vault",
                    "kind": "owner",
                    "status": "ok",
                    "declared": { "target": TARGET, "owner": ROOT_SAFE },
                    "unknownFields": {},
                    "live": { "owner": { "read": ROOT_SAFE.to_lowercase() } },
                    "drift": [],
                    "unread": null,
                    "notes": [],
                },
                {
                    "label": "beacon",
                    "kind": "beacon-implementation",
                    "status": "drift",
                    "declared": {
                        "beacon": BEACON,
                        "beaconCodehash": BEACON_CODEHASH,
                        "implementation": IMPLEMENTATION,
                    },
                    "unknownFields": {},
                    "live": {
                        "beaconCodehash": { "read": BEACON_CODEHASH },
                        "implementation": { "read": B },
                    },
                    "drift": [
                        { "field": "implementation", "declared": IMPLEMENTATION, "live": B },
                    ],
                    "unread": null,
                    "notes": [],
                },
                {
                    "label": "token",
                    "kind": "two-step-owner",
                    "status": "unread",
                    "declared": { "target": TARGET, "owner": D0 },
                    "unknownFields": {},
                    "live": {
                        "owner": { "unread": "rpc-failed" },
                        "pendingOwner": { "read": ZERO },
                    },
                    "drift": [],
                    "unread": "rpc-failed",
                    "notes": [],
                },
                {
                    "label": "impl code",
                    "kind": "code-v2",
                    "status": "unknown-kind",
                    "declared": {},
                    "unknownFields": { "target": TARGET, "codehash": CODEHASH },
                    "live": {},
                    "drift": [],
                    "unread": null,
                    "notes": [],
                },
            ],
        }]);
        let files = [checked_file(&body, Some(Chain::Base), lives)];
        assert_eq!(document(&files).to_string(), expected.to_string());
    }

    #[test]
    fn a_file_that_failed_to_parse_is_an_entry_with_its_typed_error() {
        let mut document_value: Value = serde_json::from_str(EVERY_KIND).unwrap();
        document_value["resources"][4]["roleHash"] = json!("0x12");
        let error = declared::parse(&document_value.to_string()).unwrap_err();
        let files = [CheckedFile {
            file: file(
                "expected-state/1.json",
                Err(DeclaredFileError::Unparsed(error)),
            ),
            chain: None,
            resources: Vec::new(),
        }];
        let expected = json!([{
            "org": "some-org",
            "repo": "some.repo",
            "source": "expected-state/1.json",
            "chainId": null,
            "network": null,
            "rootSafe": null,
            "error": {
                "reason": "unparsed",
                "parse": {
                    "reason": "malformed",
                    "section": "resource",
                    "resourceIndex": 4,
                    "field": "roleHash",
                },
                "message":
                    "resource 4 of the expected-state file has a missing or malformed roleHash",
            },
            "unknownFields": {},
            "resources": [],
        }]);
        assert_eq!(document(&files).to_string(), expected.to_string());
    }

    #[test]
    fn every_file_error_has_its_own_reason_parse_detail_and_message() {
        let no_parse = |reason: &str, message: &str| json!({ "reason": reason, "parse": null, "message": message });
        let unparsed = |reason: &str, section: Value, field: Value, message: &str| {
            json!({
                "reason": "unparsed",
                "parse": {
                    "reason": reason,
                    "section": section,
                    "resourceIndex": null,
                    "field": field,
                },
                "message": message,
            })
        };
        let cases = [
            (
                DeclaredFileError::DirectoryUnlisted,
                no_parse(
                    "directory-unlisted",
                    "the expected-state directory could not be listed",
                ),
            ),
            (
                DeclaredFileError::FileMissing,
                no_parse(
                    "file-missing",
                    "the expected-state file was listed but is not there",
                ),
            ),
            (
                DeclaredFileError::FileUnfetched,
                no_parse(
                    "file-unfetched",
                    "the expected-state file could not be fetched",
                ),
            ),
            (
                DeclaredFileError::Unparsed(DeclaredError::Empty),
                unparsed(
                    "empty",
                    json!(null),
                    json!(null),
                    "the expected-state file is empty",
                ),
            ),
            (
                DeclaredFileError::Unparsed(DeclaredError::NotJson),
                unparsed(
                    "not-json",
                    json!(null),
                    json!(null),
                    "the expected-state file is not valid JSON",
                ),
            ),
            (
                DeclaredFileError::Unparsed(DeclaredError::NotAnObject(Section::Envelope)),
                unparsed(
                    "not-an-object",
                    json!("envelope"),
                    json!(null),
                    "the envelope of the expected-state file is not a JSON object",
                ),
            ),
            (
                DeclaredFileError::Unparsed(DeclaredError::Malformed {
                    section: Section::Envelope,
                    field: "rootSafe",
                }),
                unparsed(
                    "malformed",
                    json!("envelope"),
                    json!("rootSafe"),
                    "the envelope of the expected-state file has a missing or malformed rootSafe",
                ),
            ),
        ];
        for (error, expected) in cases {
            let files = [CheckedFile {
                file: file("expected-state", Err(error)),
                chain: None,
                resources: Vec::new(),
            }];
            let entry = &document(&files)[0];
            assert_eq!(entry["error"].to_string(), expected.to_string());
            assert_eq!(entry["resources"], json!([]));
        }
        let not_an_object = file_error_json(&DeclaredFileError::Unparsed(
            DeclaredError::NotAnObject(Section::Resource(3)),
        ));
        assert_eq!(
            not_an_object["parse"].to_string(),
            json!({
                "reason": "not-an-object",
                "section": "resource",
                "resourceIndex": 3,
                "field": null,
            })
            .to_string()
        );
    }

    #[test]
    fn every_unread_reason_has_its_own_name() {
        let names = [
            (UnreadReason::NoChain, "no-chain"),
            (UnreadReason::RpcFailed, "rpc-failed"),
            (UnreadReason::NoCode, "no-code"),
            (UnreadReason::Undecodable, "undecodable"),
            (UnreadReason::RegistryListUnread, "registry-list-unread"),
            (UnreadReason::NoRegistry, "no-registry"),
        ];
        for (reason, name) in names {
            let resource = every_kind_resource(0, Live::Owner { owner: Err(reason) });
            assert_eq!(resource["unread"], json!(name));
            assert_eq!(resource["live"], json!({ "owner": { "unread": name } }));
        }
    }

    #[test]
    fn a_binding_unread_for_want_of_a_registry_names_that_reason_as_its_binding_read() {
        let reasons = [
            (UnreadReason::RegistryListUnread, "registry-list-unread"),
            (UnreadReason::NoRegistry, "no-registry"),
        ];
        for (reason, name) in reasons {
            let resource = every_kind_resource(3, Live::RegistryBinding { bound: Err(reason) });
            assert_eq!(resource["status"], json!("unread"));
            assert_eq!(resource["unread"], json!(name));
            assert_eq!(resource["live"], json!({ "binding": { "unread": name } }));
            assert_eq!(resource["drift"], json!([]));
        }
    }

    fn binding_file(registry: Option<&str>) -> String {
        let mut binding = json!({
            "label": "rain.declared-owner",
            "kind": "registry-binding",
            "authority": A,
            "name": "rain.declared-owner",
            "valueType": "address",
            "value": format!("0x{}d0", "00".repeat(31)),
        });
        if let Some(registry) = registry {
            binding["registry"] = json!(registry);
        }
        json!({ "chainId": 8453, "rootSafe": ROOT_SAFE, "resources": [binding] }).to_string()
    }

    #[test]
    fn a_binding_is_declared_as_its_authority_name_value_type_and_value() {
        let lives = vec![Live::RegistryBinding { bound: Ok(None) }];
        let files = [checked_file(&binding_file(None), Some(Chain::Base), lives)];
        let resource = &document(&files)[0]["resources"][0];
        assert_eq!(
            resource["declared"].to_string(),
            json!({
                "authority": A,
                "name": "rain.declared-owner",
                "valueType": "address",
                "value": format!("0x{}d0", "00".repeat(31)),
            })
            .to_string()
        );
        assert_eq!(resource["unknownFields"], json!({}));
    }

    #[test]
    fn a_registry_a_file_wrote_on_a_binding_is_an_unknown_field_not_a_declared_one() {
        let lives = vec![Live::RegistryBinding { bound: Ok(None) }];
        let with_registry = [checked_file(
            &binding_file(Some(TARGET)),
            None,
            lives.clone(),
        )];
        let without = [checked_file(&binding_file(None), None, lives)];
        let resource = &document(&with_registry)[0]["resources"][0];
        assert_eq!(resource["unknownFields"], json!({ "registry": TARGET }));
        assert_eq!(
            resource["declared"].to_string(),
            document(&without)[0]["resources"][0]["declared"].to_string()
        );
    }

    #[test]
    fn a_pending_owner_is_a_note_naming_the_account() {
        let live = Live::TwoStepOwner {
            owner: text(D0),
            pending_owner: text(A),
        };
        let resource = every_kind_resource(1, live);
        assert_eq!(resource["status"], json!("ok"));
        assert_eq!(
            resource["notes"].to_string(),
            json!([{ "note": "pending-owner", "account": A }]).to_string()
        );
    }

    #[test]
    fn a_binding_is_its_value_and_type_hash_or_null_when_unbound() {
        let word = format!("0x{}d0", "00".repeat(31));
        let bound = Live::RegistryBinding {
            bound: Ok(Some(Bound {
                value: word.clone(),
                type_hash: CODEHASH.to_string(),
            })),
        };
        let resource = every_kind_resource(3, bound);
        assert_eq!(resource["status"], json!("ok"));
        assert_eq!(
            resource["live"].to_string(),
            json!({ "binding": { "read": { "value": word, "typeHash": CODEHASH } } }).to_string()
        );
        let unbound = every_kind_resource(3, Live::RegistryBinding { bound: Ok(None) });
        assert_eq!(unbound["live"], json!({ "binding": { "read": null } }));
        assert_eq!(
            unbound["drift"].to_string(),
            json!([{ "field": "value", "declared": word, "live": "unbound" }]).to_string()
        );
    }

    #[test]
    fn role_holders_say_whether_the_set_was_enumerated() {
        let whole = Live::RoleSet {
            holders: Ok(RoleHolders::Whole(list(&[A, B]))),
        };
        let resource = every_kind_resource(4, whole);
        assert_eq!(resource["status"], json!("drift"));
        assert_eq!(
            resource["live"].to_string(),
            json!({ "holders": { "read": { "enumerated": true, "members": [A, B] } } }).to_string()
        );
        assert_eq!(resource["notes"], json!([]));
        let declared_held = Live::RoleSet {
            holders: Ok(RoleHolders::DeclaredHeld(vec![true, true, true])),
        };
        let resource = every_kind_resource(4, declared_held);
        assert_eq!(resource["status"], json!("partial"));
        assert_eq!(
            resource["live"].to_string(),
            json!({
                "holders": { "read": { "enumerated": false, "declaredHeld": [true, true, true] } }
            })
            .to_string()
        );
        assert_eq!(
            resource["notes"].to_string(),
            json!([{ "note": "undeclared-holders-not-checked", "account": null }]).to_string()
        );
    }

    #[test]
    fn clone_safe_policy_and_timelock_reads_are_plain_values() {
        let clone = every_kind_resource(
            5,
            Live::CloneInitialisation {
                initialised: Ok(false),
            },
        );
        assert_eq!(clone["live"], json!({ "initialised": { "read": false } }));
        assert_eq!(
            clone["drift"].to_string(),
            json!([{ "field": "initialised", "declared": "true", "live": "false" }]).to_string()
        );
        let safe = every_kind_resource(
            6,
            Live::SafePolicy {
                owners: Ok(list(&[A])),
                threshold: Ok(1),
                modules: Ok(Vec::new()),
                guard: text(ZERO),
                fallback_handler: Err(UnreadReason::NoCode),
                fallback_handler_codehash: Ok(Some(HANDLER_CODEHASH.to_string())),
            },
        );
        assert_eq!(
            safe["live"].to_string(),
            json!({
                "owners": { "read": [A] },
                "threshold": { "read": 1 },
                "modules": { "read": [] },
                "guard": { "read": ZERO },
                "fallbackHandler": { "unread": "no-code" },
                "fallbackHandlerCodehash": { "read": HANDLER_CODEHASH },
            })
            .to_string()
        );
        assert_eq!(safe["status"], json!("unread"));
        assert_eq!(safe["drift"], json!([]));
        let timelock = every_kind_resource(
            7,
            Live::Timelock {
                codehash: Ok(TIMELOCK_CODEHASH.to_string()),
                min_delay: Ok(172800),
                proposers_held: Ok(vec![true, false]),
                executors_held: Ok(vec![true]),
                cancellers_held: Ok(vec![true]),
            },
        );
        assert_eq!(
            timelock["live"].to_string(),
            json!({
                "codehash": { "read": TIMELOCK_CODEHASH },
                "minDelay": { "read": 172800 },
                "proposersHeld": { "read": [true, false] },
                "executorsHeld": { "read": [true] },
                "cancellersHeld": { "read": [true] },
            })
            .to_string()
        );
        assert_eq!(
            timelock["drift"].to_string(),
            json!([{ "field": "proposers", "declared": A, "live": "absent" }]).to_string()
        );
    }

    fn code_resource(live: Live) -> Value {
        let body = format!(
            concat!(
                r#"{{"chainId":8453,"rootSafe":"{safe}","resources":["#,
                r#"{{"label":"impl code","kind":"code","target":"{target}","codehash":"{hash}"}}"#,
                r#"]}}"#
            ),
            safe = ROOT_SAFE,
            target = TARGET,
            hash = CODEHASH
        );
        let state = declared::parse(&body).unwrap();
        let resource = &state.resources[0];
        let checked = check(&resource.kind, &live);
        resource_json(resource, &CheckedResource { live, checked })
    }

    #[test]
    fn a_code_resource_is_its_declared_target_and_code_hash_and_the_code_hash_read() {
        let code = code_resource(Live::Code {
            codehash: text(CODEHASH),
        });
        assert_eq!(code["label"], json!("impl code"));
        assert_eq!(code["kind"], json!("code"));
        assert_eq!(
            code["declared"].to_string(),
            json!({ "target": TARGET, "codehash": CODEHASH }).to_string()
        );
        assert_eq!(code["live"], json!({ "codehash": { "read": CODEHASH } }));
        assert_eq!(code["status"], json!("ok"));
        assert_eq!(code["drift"], json!([]));
        let drifted = code_resource(Live::Code {
            codehash: text(HANDLER_CODEHASH),
        });
        assert_eq!(
            drifted["live"],
            json!({ "codehash": { "read": HANDLER_CODEHASH } })
        );
        assert_eq!(drifted["status"], json!("drift"));
        assert_eq!(
            drifted["drift"].to_string(),
            json!([{ "field": "codehash", "declared": CODEHASH, "live": HANDLER_CODEHASH }])
                .to_string()
        );
    }

    #[test]
    fn a_safe_declaring_no_fallback_handler_has_a_null_live_handler_code_hash_and_is_ok() {
        let mut emitted: Value = serde_json::from_str(EVERY_KIND).unwrap();
        emitted["resources"][6]["fallbackHandler"] = json!(ZERO);
        let state = declared::parse(&emitted.to_string()).unwrap();
        let resource = &state.resources[6];
        let ResourceKind::SafePolicy {
            owners,
            threshold,
            modules,
            guard,
            ..
        } = &resource.kind
        else {
            panic!("resource 6 is not the safe policy");
        };
        let live = Live::SafePolicy {
            owners: Ok(owners.clone()),
            threshold: Ok(*threshold),
            modules: Ok(modules.clone()),
            guard: Ok(guard.clone()),
            fallback_handler: text(ZERO),
            fallback_handler_codehash: Ok(None),
        };
        let checked = check(&resource.kind, &live);
        let safe = resource_json(resource, &CheckedResource { live, checked });
        assert_eq!(safe["declared"]["fallbackHandler"], json!(ZERO));
        assert_eq!(
            safe["live"]["fallbackHandlerCodehash"],
            json!({ "read": null })
        );
        assert_eq!(safe["status"], json!("ok"));
        assert_eq!(safe["drift"], json!([]));
    }

    #[test]
    fn a_code_hash_that_was_not_read_is_its_unread_reason_on_every_kind_that_has_one() {
        let reasons = [
            (UnreadReason::NoChain, "no-chain"),
            (UnreadReason::RpcFailed, "rpc-failed"),
            (UnreadReason::NoCode, "no-code"),
            (UnreadReason::Undecodable, "undecodable"),
        ];
        for (reason, name) in reasons {
            let unread = json!({ "unread": name });
            let beacon = every_kind_resource(
                2,
                Live::BeaconImplementation {
                    beacon_codehash: Err(reason),
                    implementation: text(IMPLEMENTATION),
                },
            );
            let safe = every_kind_resource(
                6,
                Live::SafePolicy {
                    owners: Ok(list(&[A])),
                    threshold: Ok(1),
                    modules: Ok(Vec::new()),
                    guard: text(ZERO),
                    fallback_handler: text(ZERO),
                    fallback_handler_codehash: Err(reason),
                },
            );
            let timelock = every_kind_resource(
                7,
                Live::Timelock {
                    codehash: Err(reason),
                    min_delay: Ok(172800),
                    proposers_held: Ok(vec![true, true]),
                    executors_held: Ok(vec![true]),
                    cancellers_held: Ok(vec![true]),
                },
            );
            let code = code_resource(Live::Code {
                codehash: Err(reason),
            });
            let hashes = [
                (&beacon, "beaconCodehash"),
                (&safe, "fallbackHandlerCodehash"),
                (&timelock, "codehash"),
                (&code, "codehash"),
            ];
            for (resource, field) in hashes {
                assert_eq!(resource["live"][field], unread, "{field}");
                assert_eq!(resource["status"], json!("unread"), "{field}");
                assert_eq!(resource["unread"], json!(name), "{field}");
            }
            assert_eq!(code["live"], json!({ "codehash": unread }));
        }
    }

    #[test]
    fn a_resource_not_read_whole_and_not_drifted_has_the_status_partial() {
        let not_checked = json!([{ "note": "undeclared-holders-not-checked", "account": null }]);
        let role_set = every_kind_resource(
            4,
            Live::RoleSet {
                holders: Ok(RoleHolders::DeclaredHeld(vec![true, true, true])),
            },
        );
        let timelock = every_kind_resource(
            7,
            Live::Timelock {
                codehash: Ok(TIMELOCK_CODEHASH.to_string()),
                min_delay: Ok(172800),
                proposers_held: Ok(vec![true, true]),
                executors_held: Ok(vec![true]),
                cancellers_held: Ok(vec![true]),
            },
        );
        for resource in [role_set, timelock] {
            assert_eq!(resource["status"], json!("partial"));
            assert_eq!(resource["drift"], json!([]));
            assert_eq!(resource["unread"], json!(null));
            assert_eq!(resource["notes"].to_string(), not_checked.to_string());
        }
    }

    #[test]
    fn a_drifted_resource_not_read_whole_has_the_status_drift_and_keeps_its_note() {
        let not_checked = json!([{ "note": "undeclared-holders-not-checked", "account": null }]);
        let role_set = every_kind_resource(
            4,
            Live::RoleSet {
                holders: Ok(RoleHolders::DeclaredHeld(vec![true, false, true])),
            },
        );
        assert_eq!(role_set["status"], json!("drift"));
        assert_eq!(
            role_set["drift"].to_string(),
            json!([{ "field": "members", "declared": B, "live": "absent" }]).to_string()
        );
        assert_eq!(role_set["notes"].to_string(), not_checked.to_string());
        let timelock = every_kind_resource(
            7,
            Live::Timelock {
                codehash: Ok(TIMELOCK_CODEHASH.to_string()),
                min_delay: Ok(0),
                proposers_held: Ok(vec![true, true]),
                executors_held: Ok(vec![false]),
                cancellers_held: Ok(vec![true]),
            },
        );
        assert_eq!(timelock["status"], json!("drift"));
        assert_eq!(
            timelock["drift"].to_string(),
            json!([
                { "field": "minDelay", "declared": "172800", "live": "0" },
                { "field": "executors", "declared": ZERO, "live": "absent" },
            ])
            .to_string()
        );
        assert_eq!(timelock["notes"].to_string(), not_checked.to_string());
    }

    #[test]
    fn a_drifted_set_is_one_drift_entry_per_member_missing_ones_then_undeclared_ones() {
        let emitted: Value = serde_json::from_str(EVERY_KIND).unwrap();
        let written = |index: usize, field: &str, member: usize| -> String {
            let members = &emitted["resources"][index][field];
            members[member].as_str().unwrap().to_string()
        };
        let role_set = every_kind_resource(
            4,
            Live::RoleSet {
                holders: Ok(RoleHolders::Whole(list(&[
                    D0,
                    &B.to_uppercase().replace("0X", "0x"),
                ]))),
            },
        );
        assert_eq!(role_set["status"], json!("drift"));
        assert_eq!(
            role_set["drift"].to_string(),
            json!([
                { "field": "members", "declared": A, "live": "absent" },
                { "field": "members", "declared": written(4, "members", 2), "live": "absent" },
                { "field": "members", "declared": "absent", "live": D0 },
            ])
            .to_string()
        );
        assert_eq!(role_set["notes"], json!([]));
        let safe_written = &emitted["resources"][6];
        let safe = every_kind_resource(
            6,
            Live::SafePolicy {
                owners: Ok(list(&[&A.to_lowercase(), D0])),
                threshold: Ok(2),
                modules: Ok(list(&[&written(6, "modules", 1), BEACON])),
                guard: text(safe_written["guard"].as_str().unwrap()),
                fallback_handler: text(safe_written["fallbackHandler"].as_str().unwrap()),
                fallback_handler_codehash: Ok(Some(HANDLER_CODEHASH.to_string())),
            },
        );
        assert_eq!(safe["status"], json!("drift"));
        assert_eq!(
            safe["drift"].to_string(),
            json!([
                { "field": "owners", "declared": written(6, "owners", 1), "live": "absent" },
                { "field": "owners", "declared": "absent", "live": D0 },
                { "field": "modules", "declared": written(6, "modules", 0), "live": "absent" },
                { "field": "modules", "declared": "absent", "live": BEACON },
            ])
            .to_string()
        );
        assert_eq!(safe["notes"], json!([]));
    }

    #[test]
    fn every_declared_field_of_every_kind_is_echoed_as_the_file_wrote_it() {
        let emitted: Value = serde_json::from_str(EVERY_KIND).unwrap();
        let state = declared::parse(EVERY_KIND).unwrap();
        for (index, resource) in state.resources.iter().enumerate() {
            let mut written = emitted["resources"][index].as_object().unwrap().clone();
            let label = written.shift_remove("label").unwrap();
            let kind = written.shift_remove("kind").unwrap();
            let json = every_kind_resource(index, Live::Unknown);
            assert_eq!(json["label"], label);
            assert_eq!(json["kind"], kind);
            assert_eq!(
                json["declared"].to_string(),
                Value::Object(written).to_string()
            );
            assert_eq!(declared_json(&resource.kind), json["declared"]);
        }
    }

    #[test]
    fn unknown_fields_of_the_file_and_of_a_resource_are_carried_raw() {
        let mut emitted: Value = serde_json::from_str(EVERY_KIND).unwrap();
        emitted["extra"] = json!([{ "inner": "value" }]);
        emitted["resources"][0]["pendingOwner"] = json!(A);
        let lives = vec![Live::Unknown; 9];
        let files = [checked_file(&emitted.to_string(), None, lives)];
        let entry = &document(&files)[0];
        assert_eq!(
            entry["unknownFields"],
            json!({ "extra": [{ "inner": "value" }] })
        );
        assert_eq!(
            entry["resources"][0]["unknownFields"],
            json!({ "pendingOwner": A })
        );
        assert_eq!(entry["resources"][1]["unknownFields"], json!({}));
    }

    #[test]
    fn no_files_is_an_empty_array() {
        assert_eq!(document(&[]).to_string(), "[]");
    }
}

#[cfg(test)]
mod generated_output_tests {
    use super::*;
    use crate::declared;
    use crate::declared_check::check;
    use crate::declared_check::generated_output_tests::matching;
    use crate::declared_source::DeclaredFile;

    /// rain.deploy's generator output over st0x.deploy's production state, byte for byte.
    const BASE: &str =
        include_str!("../testdata/st0x-deploy-base-8453-generated-expected-state.json");
    /// The page fixture `test/dashboard.test.js` renders.
    const BASE_DOCUMENT: &str =
        include_str!("../testdata/st0x-deploy-base-8453-declared-state-document.json");
    const SALT: &str =
        include_str!("../testdata/salt-deploy-ethereum-1-generated-expected-state.json");
    const SALT_DOCUMENT: &str =
        include_str!("../testdata/salt-deploy-ethereum-1-declared-state-document.json");

    fn file_the_chain_matches(
        generated: &str,
        repo: &str,
        path: &str,
        chain: Chain,
    ) -> CheckedFile {
        let state = declared::parse(generated).unwrap();
        let resources = state
            .resources
            .iter()
            .map(|resource| {
                let live = matching(&resource.kind, false);
                CheckedResource {
                    checked: check(&resource.kind, &live),
                    live,
                }
            })
            .collect();
        CheckedFile {
            file: DeclaredFile {
                org: "S01-Issuer".to_string(),
                repo: repo.to_string(),
                path: path.to_string(),
                state: Ok(state),
            },
            chain: Some(chain),
            resources,
        }
    }

    #[test]
    fn the_base_generated_file_the_chain_matches_is_written_as_the_document_the_page_test_renders()
    {
        assert_eq!(
            document(&[file_the_chain_matches(
                BASE,
                "st0x.deploy",
                "expected-state/8453.json",
                Chain::Base
            )])
            .to_string(),
            BASE_DOCUMENT
        );
    }

    #[test]
    fn the_salt_generated_file_the_chain_matches_is_written_as_the_document_the_page_test_renders()
    {
        assert_eq!(
            document(&[file_the_chain_matches(
                SALT,
                "salt.deploy",
                "expected-state/1.json",
                Chain::Ethereum
            )])
            .to_string(),
            SALT_DOCUMENT
        );
    }
}
