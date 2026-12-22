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
    }
}

fn status_name(status: &ResourceStatus) -> &'static str {
    match status {
        ResourceStatus::Ok => "ok",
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
            implementation,
        } => json!({ "beacon": beacon, "implementation": implementation }),
        ResourceKind::RegistryBinding {
            registry,
            authority,
            name,
            value_type,
            value,
        } => json!({
            "registry": registry,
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
        } => json!({
            "safe": safe,
            "owners": owners,
            "threshold": threshold,
            "modules": modules,
            "guard": guard,
            "fallbackHandler": fallback_handler,
        }),
        ResourceKind::Timelock {
            timelock,
            min_delay,
            proposers,
            executors,
            cancellers,
        } => json!({
            "timelock": timelock,
            "minDelay": min_delay,
            "proposers": proposers,
            "executors": executors,
            "cancellers": cancellers,
        }),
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
        Live::BeaconImplementation { implementation } => {
            json!({ "implementation": plain(implementation) })
        }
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
        } => json!({
            "owners": plain(owners),
            "threshold": plain(threshold),
            "modules": plain(modules),
            "guard": plain(guard),
            "fallbackHandler": plain(fallback_handler),
        }),
        Live::Timelock {
            min_delay,
            proposers_held,
            executors_held,
            cancellers_held,
        } => json!({
            "minDelay": plain(min_delay),
            "proposersHeld": plain(proposers_held),
            "executorsHeld": plain(executors_held),
            "cancellersHeld": plain(cancellers_held),
        }),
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
