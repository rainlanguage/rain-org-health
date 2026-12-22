//! One expected-state file as emitted by rain.deploy `LibDeclaredState.expectedStateJson`.

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredState {
    pub chain_id: u64,
    pub root_safe: String,
    pub resources: Vec<Resource>,
    pub unknown_fields: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub label: String,
    pub kind: ResourceKind,
    pub unknown_fields: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceKind {
    Owner {
        target: String,
        owner: String,
    },
    TwoStepOwner {
        target: String,
        owner: String,
    },
    BeaconImplementation {
        beacon: String,
        beacon_codehash: String,
        implementation: String,
    },
    RegistryBinding {
        authority: String,
        name: String,
        value_type: String,
        value: String,
    },
    RoleSet {
        target: String,
        role: String,
        role_hash: String,
        members: Vec<String>,
    },
    CloneInitialisation {
        target: String,
        beacon: String,
        implementation: String,
        initialize_call: String,
    },
    SafePolicy {
        safe: String,
        owners: Vec<String>,
        threshold: u64,
        modules: Vec<String>,
        guard: String,
        fallback_handler: String,
        fallback_handler_codehash: String,
    },
    Timelock {
        timelock: String,
        codehash: String,
        min_delay: u64,
        proposers: Vec<String>,
        executors: Vec<String>,
        cancellers: Vec<String>,
    },
    Code {
        target: String,
        codehash: String,
    },
    Unknown {
        name: String,
    },
}

const OWNER: &str = "owner";
const TWO_STEP_OWNER: &str = "two-step-owner";
const BEACON_IMPLEMENTATION: &str = "beacon-implementation";
const REGISTRY_BINDING: &str = "registry-binding";
const ROLE_SET: &str = "role-set";
const CLONE_INITIALISATION: &str = "clone-initialisation";
const SAFE_POLICY: &str = "safe-policy";
const TIMELOCK: &str = "timelock";
const CODE: &str = "code";

impl ResourceKind {
    pub fn name(&self) -> &str {
        match self {
            ResourceKind::Owner { .. } => OWNER,
            ResourceKind::TwoStepOwner { .. } => TWO_STEP_OWNER,
            ResourceKind::BeaconImplementation { .. } => BEACON_IMPLEMENTATION,
            ResourceKind::RegistryBinding { .. } => REGISTRY_BINDING,
            ResourceKind::RoleSet { .. } => ROLE_SET,
            ResourceKind::CloneInitialisation { .. } => CLONE_INITIALISATION,
            ResourceKind::SafePolicy { .. } => SAFE_POLICY,
            ResourceKind::Timelock { .. } => TIMELOCK,
            ResourceKind::Code { .. } => CODE,
            ResourceKind::Unknown { name } => name,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Envelope,
    Resource(usize),
}

impl std::fmt::Display for Section {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Section::Envelope => write!(f, "the envelope"),
            Section::Resource(index) => write!(f, "resource {index}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclaredError {
    Empty,
    NotJson,
    NotAnObject(Section),
    Malformed {
        section: Section,
        field: &'static str,
    },
}

impl std::fmt::Display for DeclaredError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeclaredError::Empty => write!(f, "the expected-state file is empty"),
            DeclaredError::NotJson => write!(f, "the expected-state file is not valid JSON"),
            DeclaredError::NotAnObject(section) => {
                write!(
                    f,
                    "{section} of the expected-state file is not a JSON object"
                )
            }
            DeclaredError::Malformed { section, field } => write!(
                f,
                "{section} of the expected-state file has a missing or malformed {field}"
            ),
        }
    }
}

struct Malformed(&'static str);

struct Fields<'a> {
    object: &'a Map<String, Value>,
    read: Vec<&'static str>,
}

impl<'a> Fields<'a> {
    fn of(value: &'a Value) -> Option<Self> {
        value.as_object().map(|object| Fields {
            object,
            read: Vec::new(),
        })
    }

    fn get(&mut self, field: &'static str) -> Option<&'a Value> {
        self.read.push(field);
        self.object.get(field)
    }

    fn required<T>(
        &mut self,
        field: &'static str,
        read: fn(&Value) -> Option<T>,
    ) -> Result<T, Malformed> {
        self.get(field).and_then(read).ok_or(Malformed(field))
    }

    fn unread(self) -> Map<String, Value> {
        self.object
            .iter()
            .filter(|(key, _)| !self.read.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

fn hex_bytes(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let digits = text.strip_prefix("0x")?;
    if digits.len() % 2 == 0 && digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(text.to_string())
    } else {
        None
    }
}

fn address(value: &Value) -> Option<String> {
    hex_bytes(value).filter(|hex| hex.len() == 42)
}

fn bytes32(value: &Value) -> Option<String> {
    hex_bytes(value).filter(|hex| hex.len() == 66)
}

fn addresses(value: &Value) -> Option<Vec<String>> {
    value.as_array()?.iter().map(address).collect()
}

fn resource_list(list: Option<&Value>) -> Result<Vec<Resource>, DeclaredError> {
    let list = list
        .and_then(Value::as_array)
        .ok_or(DeclaredError::Malformed {
            section: Section::Envelope,
            field: "resources",
        })?;
    list.iter()
        .enumerate()
        .map(|(index, value)| {
            let section = Section::Resource(index);
            let fields = Fields::of(value).ok_or(DeclaredError::NotAnObject(section))?;
            resource(fields).map_err(|Malformed(field)| DeclaredError::Malformed { section, field })
        })
        .collect()
}

fn resource(mut fields: Fields<'_>) -> Result<Resource, Malformed> {
    let label = fields.required("label", text)?;
    let kind_name = fields.required("kind", text)?;
    let kind = match kind_name.as_str() {
        OWNER => ResourceKind::Owner {
            target: fields.required("target", address)?,
            owner: fields.required("owner", address)?,
        },
        TWO_STEP_OWNER => ResourceKind::TwoStepOwner {
            target: fields.required("target", address)?,
            owner: fields.required("owner", address)?,
        },
        BEACON_IMPLEMENTATION => ResourceKind::BeaconImplementation {
            beacon: fields.required("beacon", address)?,
            beacon_codehash: fields.required("beaconCodehash", bytes32)?,
            implementation: fields.required("implementation", address)?,
        },
        REGISTRY_BINDING => ResourceKind::RegistryBinding {
            authority: fields.required("authority", address)?,
            name: fields.required("name", text)?,
            value_type: fields.required("valueType", text)?,
            value: fields.required("value", hex_bytes)?,
        },
        ROLE_SET => ResourceKind::RoleSet {
            target: fields.required("target", address)?,
            role: fields.required("role", text)?,
            role_hash: fields.required("roleHash", bytes32)?,
            members: fields.required("members", addresses)?,
        },
        CLONE_INITIALISATION => ResourceKind::CloneInitialisation {
            target: fields.required("target", address)?,
            beacon: fields.required("beacon", address)?,
            implementation: fields.required("implementation", address)?,
            initialize_call: fields.required("initializeCall", hex_bytes)?,
        },
        SAFE_POLICY => ResourceKind::SafePolicy {
            safe: fields.required("safe", address)?,
            owners: fields.required("owners", addresses)?,
            threshold: fields.required("threshold", Value::as_u64)?,
            modules: fields.required("modules", addresses)?,
            guard: fields.required("guard", address)?,
            fallback_handler: fields.required("fallbackHandler", address)?,
            fallback_handler_codehash: fields.required("fallbackHandlerCodehash", bytes32)?,
        },
        TIMELOCK => ResourceKind::Timelock {
            timelock: fields.required("timelock", address)?,
            codehash: fields.required("codehash", bytes32)?,
            min_delay: fields.required("minDelay", Value::as_u64)?,
            proposers: fields.required("proposers", addresses)?,
            executors: fields.required("executors", addresses)?,
            cancellers: fields.required("cancellers", addresses)?,
        },
        CODE => ResourceKind::Code {
            target: fields.required("target", address)?,
            codehash: fields.required("codehash", bytes32)?,
        },
        other => ResourceKind::Unknown {
            name: other.to_string(),
        },
    };
    Ok(Resource {
        label,
        kind,
        unknown_fields: fields.unread(),
    })
}

pub fn parse(body: &str) -> Result<DeclaredState, DeclaredError> {
    if body.trim().is_empty() {
        return Err(DeclaredError::Empty);
    }
    let document: Value = serde_json::from_str(body).map_err(|_| DeclaredError::NotJson)?;
    let mut envelope =
        Fields::of(&document).ok_or(DeclaredError::NotAnObject(Section::Envelope))?;
    let in_envelope = |Malformed(field)| DeclaredError::Malformed {
        section: Section::Envelope,
        field,
    };
    let chain_id = envelope
        .required("chainId", Value::as_u64)
        .map_err(in_envelope)?;
    let root_safe = envelope
        .required("rootSafe", address)
        .map_err(in_envelope)?;
    let resources = resource_list(envelope.get("resources"))?;
    Ok(DeclaredState {
        chain_id,
        root_safe,
        resources,
        unknown_fields: envelope.unread(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The eight kinds as rain.deploy `expectedStateJson` and each kind's `emitJson` write them.
    const EVERY_KIND: &str = include_str!("../testdata/declared-state-every-kind.json");
    const TARGET: &str = "0x5615dEB798BB3E4dFa0139dFa1b3D433Cc23b72f";
    const ROOT_SAFE: &str = "0x0000000000000000000000000000000000005aFE";
    const A: &str = "0x00000000000000000000000000000000000000A1";
    const BEACON: &str = "0x00000000000000000000000000000000000000Be";
    const IMPLEMENTATION: &str = "0x000000000000000000000000000000000000001a";
    const WORD_D0: &str = "0x00000000000000000000000000000000000000000000000000000000000000d0";
    const BEACON_CODEHASH: &str =
        "0x00000000000000000000000000000000000000000000000000000000000000bc";
    const HANDLER_CODEHASH: &str =
        "0x00000000000000000000000000000000000000000000000000000000000000fc";
    const CODE_CODEHASH: &str =
        "0x00000000000000000000000000000000000000000000000000000000000000cc";
    const TIMELOCK_CODEHASH: &str =
        "0x000000000000000000000000000000000000000000000000000000000000007c";

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| entry.to_string()).collect()
    }

    fn resource(label: &str, kind: ResourceKind) -> Resource {
        Resource {
            label: label.to_string(),
            kind,
            unknown_fields: Map::new(),
        }
    }

    fn malformed(section: Section, field: &'static str) -> Result<DeclaredState, DeclaredError> {
        Err(DeclaredError::Malformed { section, field })
    }

    fn every_kind() -> Value {
        serde_json::from_str(EVERY_KIND).unwrap()
    }

    fn reparsed(document: &Value) -> Result<DeclaredState, DeclaredError> {
        parse(&document.to_string())
    }

    #[test]
    fn every_kind_parses_as_rain_deploy_emits_it() {
        let expected = DeclaredState {
            chain_id: 8453,
            root_safe: ROOT_SAFE.to_string(),
            resources: vec![
                resource(
                    "vault \"main\"",
                    ResourceKind::Owner {
                        target: TARGET.to_string(),
                        owner: ROOT_SAFE.to_string(),
                    },
                ),
                resource(
                    "token",
                    ResourceKind::TwoStepOwner {
                        target: TARGET.to_string(),
                        owner: "0x00000000000000000000000000000000000000d0".to_string(),
                    },
                ),
                resource(
                    "beacon",
                    ResourceKind::BeaconImplementation {
                        beacon: BEACON.to_string(),
                        beacon_codehash: BEACON_CODEHASH.to_string(),
                        implementation: IMPLEMENTATION.to_string(),
                    },
                ),
                resource(
                    "rain.declared-owner",
                    ResourceKind::RegistryBinding {
                        authority: "0x00000000000000000000000000000000000A11cE".to_string(),
                        name: "rain.declared-owner".to_string(),
                        value_type: "address".to_string(),
                        value: WORD_D0.to_string(),
                    },
                ),
                resource(
                    "minters",
                    ResourceKind::RoleSet {
                        target: TARGET.to_string(),
                        role: "a\"b".to_string(),
                        role_hash:
                            "0xf0887ba65ee2024ea881d91b74c2450ef19e1557f03bed3ea9f16b037cbe2dc9"
                                .to_string(),
                        members: list(&[
                            A,
                            "0x00000000000000000000000000000000000000b2",
                            "0x00000000000000000000000000000000000000C3",
                        ]),
                    },
                ),
                resource(
                    "clone",
                    ResourceKind::CloneInitialisation {
                        target: TARGET.to_string(),
                        beacon: BEACON.to_string(),
                        implementation: IMPLEMENTATION.to_string(),
                        initialize_call: format!("0xfe4b84df{}07", "00".repeat(31)),
                    },
                ),
                resource(
                    "root safe",
                    ResourceKind::SafePolicy {
                        safe: TARGET.to_string(),
                        owners: list(&[A, "0x00000000000000000000000000000000000000B1"]),
                        threshold: 2,
                        modules: list(&[
                            "0x0000000000000000000000000000000000001001",
                            "0x0000000000000000000000000000000000001002",
                        ]),
                        guard: "0x000000000000000000000000000000000000bEEF".to_string(),
                        fallback_handler: "0xfd0732Dc9E303f09fCEf3a7388Ad10A83459Ec99".to_string(),
                        fallback_handler_codehash: HANDLER_CODEHASH.to_string(),
                    },
                ),
                resource(
                    "timelock",
                    ResourceKind::Timelock {
                        timelock: TARGET.to_string(),
                        codehash: TIMELOCK_CODEHASH.to_string(),
                        min_delay: 172800,
                        proposers: list(&[ROOT_SAFE, A]),
                        executors: list(&["0x0000000000000000000000000000000000000000"]),
                        cancellers: list(&[ROOT_SAFE]),
                    },
                ),
                resource(
                    "implementation.code",
                    ResourceKind::Code {
                        target: IMPLEMENTATION.to_string(),
                        codehash: CODE_CODEHASH.to_string(),
                    },
                ),
            ],
            unknown_fields: Map::new(),
        };
        assert_eq!(parse(EVERY_KIND), Ok(expected));
    }

    #[test]
    fn a_parsed_kind_is_named_as_the_file_names_it() {
        let state = parse(EVERY_KIND).unwrap();
        let names: Vec<&str> = state.resources.iter().map(|r| r.kind.name()).collect();
        assert_eq!(
            names,
            [
                "owner",
                "two-step-owner",
                "beacon-implementation",
                "registry-binding",
                "role-set",
                "clone-initialisation",
                "safe-policy",
                "timelock",
                "code",
            ]
        );
    }

    #[test]
    fn a_file_with_no_resources_parses_to_none() {
        let body = format!(r#"{{"chainId":31337,"rootSafe":"{ROOT_SAFE}","resources":[]}}"#);
        assert_eq!(
            parse(&body),
            Ok(DeclaredState {
                chain_id: 31337,
                root_safe: ROOT_SAFE.to_string(),
                resources: Vec::new(),
                unknown_fields: Map::new(),
            })
        );
    }

    #[test]
    fn empty_members_modules_and_role_lists_and_empty_bytes_parse() {
        let mut document = every_kind();
        document["resources"][3]["value"] = json!("0x");
        document["resources"][4]["members"] = json!([]);
        document["resources"][5]["initializeCall"] = json!("0x");
        document["resources"][6]["modules"] = json!([]);
        document["resources"][7]["minDelay"] = json!(0);
        for role in ["proposers", "executors", "cancellers"] {
            document["resources"][7][role] = json!([]);
        }
        let state = reparsed(&document).unwrap();
        assert!(matches!(
            &state.resources[3].kind,
            ResourceKind::RegistryBinding { value, .. } if value == "0x"
        ));
        assert!(matches!(
            &state.resources[4].kind,
            ResourceKind::RoleSet { members, .. } if members.is_empty()
        ));
        assert!(matches!(
            &state.resources[5].kind,
            ResourceKind::CloneInitialisation { initialize_call, .. } if initialize_call == "0x"
        ));
        assert!(matches!(
            &state.resources[6].kind,
            ResourceKind::SafePolicy { modules, .. } if modules.is_empty()
        ));
        assert!(matches!(
            &state.resources[7].kind,
            ResourceKind::Timelock { min_delay: 0, proposers, executors, cancellers, .. }
                if proposers.is_empty() && executors.is_empty() && cancellers.is_empty()
        ));
    }

    fn binding_document() -> Value {
        json!({
            "chainId": 8453,
            "rootSafe": ROOT_SAFE,
            "resources": [{
                "label": "rain.declared-owner",
                "kind": "registry-binding",
                "authority": A,
                "name": "rain.declared-owner",
                "valueType": "address",
                "value": WORD_D0,
            }],
        })
    }

    fn binding() -> ResourceKind {
        ResourceKind::RegistryBinding {
            authority: A.to_string(),
            name: "rain.declared-owner".to_string(),
            value_type: "address".to_string(),
            value: WORD_D0.to_string(),
        }
    }

    #[test]
    fn a_binding_naming_no_registry_parses_to_its_authority_name_type_and_value() {
        let state = reparsed(&binding_document()).unwrap();
        assert_eq!(
            state.resources,
            vec![resource("rain.declared-owner", binding())]
        );
    }

    #[test]
    fn a_registry_key_on_a_binding_is_kept_raw_as_an_unknown_field_whatever_it_holds() {
        for registry in [json!(TARGET), json!("0x5aFE"), json!(7), json!(null)] {
            let mut document = binding_document();
            document["resources"][0]["registry"] = registry.clone();
            let mut kept = Map::new();
            kept.insert("registry".to_string(), registry);
            assert_eq!(
                reparsed(&document).map(|state| state.resources),
                Ok(vec![Resource {
                    label: "rain.declared-owner".to_string(),
                    kind: binding(),
                    unknown_fields: kept,
                }])
            );
        }
    }

    #[test]
    fn a_binding_missing_any_of_its_four_fields_is_malformed_naming_it() {
        for field in ["authority", "name", "valueType", "value"] {
            let mut without = binding_document();
            without["resources"][0]
                .as_object_mut()
                .unwrap()
                .shift_remove(field);
            assert_eq!(reparsed(&without), malformed(Section::Resource(0), field));
        }
    }

    fn code_document() -> Value {
        json!({
            "chainId": 8453,
            "rootSafe": ROOT_SAFE,
            "resources": [
                { "label": "impl code", "kind": "code", "target": TARGET, "codehash": WORD_D0 },
            ],
        })
    }

    #[test]
    fn a_code_resource_parses_to_its_target_and_code_hash() {
        let state = reparsed(&code_document()).unwrap();
        assert_eq!(
            state.resources,
            vec![resource(
                "impl code",
                ResourceKind::Code {
                    target: TARGET.to_string(),
                    codehash: WORD_D0.to_string(),
                },
            )]
        );
        assert_eq!(state.resources[0].kind.name(), "code");
    }

    #[test]
    fn a_code_resource_missing_or_malformed_in_either_field_is_malformed_naming_it() {
        for (field, bad) in [("target", json!(WORD_D0)), ("codehash", json!(A))] {
            let mut without = code_document();
            without["resources"][0]
                .as_object_mut()
                .unwrap()
                .shift_remove(field);
            let mut wrong = code_document();
            wrong["resources"][0][field] = bad;
            for document in [without, wrong] {
                assert_eq!(reparsed(&document), malformed(Section::Resource(0), field));
            }
        }
    }

    #[test]
    fn an_unknown_kind_is_kept_with_every_field_raw() {
        let body = format!(
            concat!(
                r#"{{"chainId":8453,"rootSafe":"{safe}","resources":[{{"label":"impl code","#,
                r#""kind":"code-v2","target":"{target}","codehash":"{hash}","depth":7}}]}}"#
            ),
            safe = ROOT_SAFE,
            target = TARGET,
            hash = WORD_D0
        );
        let mut raw = Map::new();
        raw.insert("target".to_string(), json!(TARGET));
        raw.insert("codehash".to_string(), json!(WORD_D0));
        raw.insert("depth".to_string(), json!(7));
        let state = parse(&body).unwrap();
        assert_eq!(
            state.resources,
            vec![Resource {
                label: "impl code".to_string(),
                kind: ResourceKind::Unknown {
                    name: "code-v2".to_string()
                },
                unknown_fields: raw.clone(),
            }]
        );
        assert_eq!(state.resources[0].kind.name(), "code-v2");
        let kept: Vec<&String> = state.resources[0].unknown_fields.keys().collect();
        assert_eq!(kept, ["target", "codehash", "depth"]);
    }

    #[test]
    fn an_unknown_kind_does_not_fail_on_fields_a_known_kind_would_refuse() {
        let mut document = every_kind();
        document["resources"][0]["kind"] = json!("owner-v2");
        document["resources"][0]["target"] = json!(5);
        let state = reparsed(&document).unwrap();
        assert_eq!(
            state.resources[0].kind,
            ResourceKind::Unknown {
                name: "owner-v2".to_string()
            }
        );
        assert_eq!(state.resources[0].unknown_fields["target"], json!(5));
        assert_eq!(state.resources[0].unknown_fields["owner"], json!(ROOT_SAFE));
        assert_eq!(state.resources.len(), 9);
    }

    #[test]
    fn unknown_fields_are_kept_on_the_envelope_and_on_a_known_kind() {
        let mut document = every_kind();
        document["extra"] = json!([{"inner": "value"}]);
        document["schema"] = json!(2);
        document["resources"][0]["pendingOwner"] = json!(A);
        document["resources"][6]["version"] = json!({"safe": "1.4.1"});
        let state = reparsed(&document).unwrap();
        let mut envelope = Map::new();
        envelope.insert("extra".to_string(), json!([{"inner": "value"}]));
        envelope.insert("schema".to_string(), json!(2));
        assert_eq!(state.unknown_fields, envelope);
        let mut owner = Map::new();
        owner.insert("pendingOwner".to_string(), json!(A));
        assert_eq!(state.resources[0].unknown_fields, owner);
        let mut safe = Map::new();
        safe.insert("version".to_string(), json!({"safe": "1.4.1"}));
        assert_eq!(state.resources[6].unknown_fields, safe);
        assert_eq!(state.resources[1].unknown_fields, Map::new());
        let known = parse(EVERY_KIND).unwrap();
        for (with_unknown, plain) in state.resources.iter().zip(&known.resources) {
            assert_eq!(with_unknown.kind, plain.kind);
        }
    }

    #[test]
    fn an_empty_or_blank_file_is_empty() {
        for body in ["", " ", "\n\t \n"] {
            assert_eq!(parse(body), Err(DeclaredError::Empty));
        }
    }

    #[test]
    fn a_file_that_is_not_json_is_not_json() {
        let truncated = &EVERY_KIND[..EVERY_KIND.len() / 2];
        for body in ["not json", "{\"chainId\":", "{'chainId':1}", truncated] {
            assert_eq!(parse(body), Err(DeclaredError::NotJson));
        }
    }

    #[test]
    fn a_document_that_is_not_an_object_names_the_envelope() {
        for body in ["[]", "8453", "\"owner\"", "null", "true"] {
            assert_eq!(
                parse(body),
                Err(DeclaredError::NotAnObject(Section::Envelope))
            );
        }
    }

    #[test]
    fn a_resource_that_is_not_an_object_names_its_index() {
        for (index, entry) in [(0, json!("owner")), (2, json!([])), (7, json!(null))] {
            let mut document = every_kind();
            document["resources"][index] = entry;
            assert_eq!(
                reparsed(&document),
                Err(DeclaredError::NotAnObject(Section::Resource(index)))
            );
        }
    }

    #[test]
    fn a_missing_envelope_field_is_malformed_naming_it() {
        for field in ["chainId", "rootSafe", "resources"] {
            let mut document = every_kind();
            document.as_object_mut().unwrap().shift_remove(field);
            let error = reparsed(&document).unwrap_err();
            assert!(
                matches!(
                    error,
                    DeclaredError::Malformed { section: Section::Envelope, field: named }
                        if named == field
                ),
                "{field}: {error:?}"
            );
        }
    }

    #[test]
    fn a_malformed_envelope_value_is_malformed_naming_its_field() {
        let cases = [
            ("chainId", json!("8453")),
            ("chainId", json!(-1)),
            ("chainId", json!(8453.5)),
            ("chainId", json!(null)),
            ("rootSafe", json!("0x5aFE")),
            ("rootSafe", json!(&ROOT_SAFE[2..])),
            ("rootSafe", json!(format!("{ROOT_SAFE}00"))),
            ("rootSafe", json!(ROOT_SAFE.replace("5aFE", "5aGE"))),
            ("rootSafe", json!(null)),
            ("resources", json!({})),
            ("resources", json!("owner")),
            ("resources", json!(null)),
        ];
        for (field, value) in cases {
            let mut document = every_kind();
            document[field] = value.clone();
            let error = reparsed(&document).unwrap_err();
            assert!(
                matches!(
                    error,
                    DeclaredError::Malformed { section: Section::Envelope, field: named }
                        if named == field
                ),
                "{field} = {value}: {error:?}"
            );
        }
    }

    #[test]
    fn every_emitted_field_of_every_kind_is_required() {
        let document = every_kind();
        let resources = document["resources"].as_array().unwrap();
        let mut checked = 0;
        for (index, resource) in resources.iter().enumerate() {
            for field in resource.as_object().unwrap().keys() {
                let mut without = document.clone();
                without["resources"][index]
                    .as_object_mut()
                    .unwrap()
                    .shift_remove(field);
                let error = reparsed(&without).unwrap_err();
                assert!(
                    matches!(
                        &error,
                        DeclaredError::Malformed { section: Section::Resource(at), field: named }
                            if *at == index && named == field
                    ),
                    "resource {index} without {field}: {error:?}"
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 52);
    }

    #[test]
    fn a_malformed_resource_value_is_malformed_naming_resource_and_field() {
        let short = json!("0x5aFE");
        let cases = [
            (0, "label", json!(5)),
            (0, "kind", json!(["owner"])),
            (0, "target", short.clone()),
            (0, "target", json!(&TARGET[2..])),
            (0, "target", json!(TARGET.replace("5615", "56zz"))),
            (0, "owner", json!(null)),
            (1, "target", json!(format!("{TARGET}00"))),
            (1, "owner", json!(7)),
            (2, "beacon", short.clone()),
            (2, "beaconCodehash", json!(A)),
            (2, "beaconCodehash", json!(format!("{WORD_D0}00"))),
            (2, "implementation", json!(WORD_D0)),
            (3, "authority", json!("rain")),
            (3, "name", json!(1)),
            (3, "valueType", json!(null)),
            (3, "value", json!("0x0d0")),
            (3, "value", json!("d0")),
            (3, "value", json!("0xzz")),
            (4, "target", short.clone()),
            (4, "role", json!(7)),
            (4, "roleHash", json!(A)),
            (4, "roleHash", json!(format!("{WORD_D0}00"))),
            (4, "members", json!(A)),
            (4, "members", json!([A, "0x12"])),
            (4, "members", json!([7])),
            (5, "target", short.clone()),
            (5, "beacon", json!(null)),
            (5, "implementation", short.clone()),
            (5, "initializeCall", json!("0xfe4b84d")),
            (5, "initializeCall", json!(7)),
            (6, "safe", short.clone()),
            (6, "owners", json!([WORD_D0])),
            (6, "threshold", json!("2")),
            (6, "threshold", json!(-1)),
            (6, "threshold", json!(1.5)),
            (6, "modules", json!({})),
            (6, "guard", json!("")),
            (6, "fallbackHandler", short.clone()),
            (6, "fallbackHandlerCodehash", json!(A)),
            (6, "fallbackHandlerCodehash", json!(7)),
            (7, "timelock", short.clone()),
            (7, "codehash", json!(A)),
            (7, "codehash", json!(null)),
            (7, "minDelay", json!("172800")),
            (7, "proposers", json!([null])),
            (7, "executors", json!("0x")),
            (7, "cancellers", json!([short])),
        ];
        for (index, field, value) in cases {
            let mut document = every_kind();
            document["resources"][index][field] = value.clone();
            let error = reparsed(&document).unwrap_err();
            assert!(
                matches!(
                    &error,
                    DeclaredError::Malformed { section: Section::Resource(at), field: named }
                        if *at == index && *named == field
                ),
                "resource {index} {field} = {value}: {error:?}"
            );
        }
    }

    #[test]
    fn the_first_malformed_resource_is_the_one_named() {
        let mut document = every_kind();
        document["resources"][5]["target"] = json!(null);
        document["resources"][2]["beacon"] = json!(null);
        assert_eq!(
            reparsed(&document),
            malformed(Section::Resource(2), "beacon")
        );
    }

    #[test]
    fn errors_read_as_the_section_and_field_at_fault() {
        let texts = [
            (DeclaredError::Empty, "the expected-state file is empty"),
            (
                DeclaredError::NotJson,
                "the expected-state file is not valid JSON",
            ),
            (
                DeclaredError::NotAnObject(Section::Envelope),
                "the envelope of the expected-state file is not a JSON object",
            ),
            (
                DeclaredError::NotAnObject(Section::Resource(3)),
                "resource 3 of the expected-state file is not a JSON object",
            ),
            (
                DeclaredError::Malformed {
                    section: Section::Envelope,
                    field: "chainId",
                },
                "the envelope of the expected-state file has a missing or malformed chainId",
            ),
            (
                DeclaredError::Malformed {
                    section: Section::Resource(0),
                    field: "roleHash",
                },
                "resource 0 of the expected-state file has a missing or malformed roleHash",
            ),
        ];
        for (error, text) in texts {
            assert_eq!(error.to_string(), text);
        }
    }
}

#[cfg(test)]
mod generated_output_tests {
    use super::*;

    /// rain.deploy's generator output over st0x.deploy's production state, byte for byte.
    const BASE: &str =
        include_str!("../testdata/st0x-deploy-base-8453-generated-expected-state.json");
    const ETHEREUM: &str =
        include_str!("../testdata/st0x-deploy-ethereum-1-generated-expected-state.json");

    const SALT: &str =
        include_str!("../testdata/salt-deploy-ethereum-1-generated-expected-state.json");
    const ZERO: &str = "0x0000000000000000000000000000000000000000";
    const BASE_ROOT_SAFE: &str = "0xe70d821f3462a074e63b42d0AaC6523faAe1d611";
    const BASE_TIMELOCK: &str = "0x48ba1371A78E6cC54157c63721756ab444510DB3";
    const ETHEREUM_ROOT_SAFE: &str = "0x3840aeDaEc8e82f79d8F6a8F6ADCa271E13E0329";
    const ETHEREUM_TIMELOCK: &str = "0x831E4e1bB2b9a67C00b7d17F252A18a22cd0bD2B";
    const SAFE_OWNERS: [&str; 8] = [
        "0x90ce917cC920C1d8BedFc5a78aE6518c99336f17",
        "0xAAC066bf8999a234Ecf9c88C2D696055F8A7448E",
        "0x4746095B1Ea1A84446d34448f44e74D3d51f92F2",
        "0xceC2cb8B8EE4000FFA3F8a7f8E0Fa0A3E3DAb72d",
        "0x8D5901d8aE48101B59400235ad8614A2e0510466",
        "0xC1C89b7f5448F447d59f920456A9610f6b2544bC",
        "0xAB92b327c97A6E7461cBd76E2a789E5e106FF87e",
        "0x5CCd3cE683b66ff271DDB8915fF528b8fcFa23c2",
    ];
    const FALLBACK_HANDLER: &str = "0xfd0732Dc9E303f09fCEf3a7388Ad10A83459Ec99";
    const HANDLER_HASH: &str = "0x7c6007a5d711cea8dfd5d91f5940ec29c7f200fe511eb1fc1397b367af3c42f9";
    const TIMELOCK_HASH: &str =
        "0xb6234401d5b271d66957815831adcde1e66f80a4c7a9d01881c7eecb70e96993";
    const BEACON_HASH: &str = "0x8e95867e52db417944afd90f3b6c3c980962831e8a944e7f6958ba8f8cc10630";
    const ORCHESTRATOR_BEACON_HASH: &str =
        "0x448cd06335de9e79ecdc51aa7c6647926860a1976f407de6f79f363b85ccaf2b";
    const ORCHESTRATOR_BEACON: &str = "0xb9DCd744b0413Dff0EDC70A5B229c7aa03734613";
    const ORCHESTRATOR: &str = "0x3A7387a484d87Aa8bBA45E98AAB401Ce4FBF03E2";
    const AUTHORITY: &str = "0x0b300013CD54a8F1aC40981f80FaaA18b8Cc1E4c";

    const ON_BOTH_CHAINS: [(&str, &str); 18] = [
        ("root-safe", "safe-policy"),
        ("governance-timelock", "timelock"),
        ("receipt-beacon", "beacon-implementation"),
        ("receipt-beacon.owner", "owner"),
        ("receipt-vault-beacon", "beacon-implementation"),
        ("receipt-vault-beacon.owner", "owner"),
        ("wrapped-token-vault-beacon", "beacon-implementation"),
        ("wrapped-token-vault-beacon.owner", "owner"),
        ("orchestrator-beacon", "beacon-implementation"),
        ("orchestrator-beacon.owner", "owner"),
        ("st0x.beacon-initial-owner.v1", "registry-binding"),
        ("st0x.orchestrator-beacon.v2", "registry-binding"),
        ("st0x.orchestrator-initial-admin.v1", "registry-binding"),
        ("st0x.authoriser-initial-admin.v1", "registry-binding"),
        ("orchestrator.DEFAULT_ADMIN_ROLE", "role-set"),
        ("orchestrator.EMERGENCY", "role-set"),
        ("orchestrator.MINT", "role-set"),
        ("orchestrator.BURN", "role-set"),
    ];
    const ON_BASE_ONLY: [(&str, &str); 10] = [
        ("authoriser.DEPOSIT_ADMIN", "role-set"),
        ("authoriser.WITHDRAW_ADMIN", "role-set"),
        ("authoriser.CERTIFY_ADMIN", "role-set"),
        ("authoriser.CONFISCATE_SHARES_ADMIN", "role-set"),
        ("authoriser.CONFISCATE_RECEIPT_ADMIN", "role-set"),
        ("authoriser.SCHEDULE_CORPORATE_ACTION_ADMIN", "role-set"),
        ("authoriser.CANCEL_CORPORATE_ACTION_ADMIN", "role-set"),
        ("authoriser.DEPOSIT", "role-set"),
        ("authoriser.WITHDRAW", "role-set"),
        ("authoriser.CERTIFY", "role-set"),
    ];
    const VARIANTS: [&str; 10] = [
        "safe-policy",
        "timelock",
        "beacon-implementation",
        "owner",
        "registry-binding",
        "role-set",
        "two-step-owner",
        "clone-initialisation",
        "code",
        "unknown kind",
    ];

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| entry.to_string()).collect()
    }

    fn resource(label: &str, kind: ResourceKind) -> Resource {
        Resource {
            label: label.to_string(),
            kind,
            unknown_fields: Map::new(),
        }
    }

    fn variant(kind: &ResourceKind) -> &'static str {
        match kind {
            ResourceKind::Owner { .. } => "owner",
            ResourceKind::TwoStepOwner { .. } => "two-step-owner",
            ResourceKind::BeaconImplementation { .. } => "beacon-implementation",
            ResourceKind::RegistryBinding { .. } => "registry-binding",
            ResourceKind::RoleSet { .. } => "role-set",
            ResourceKind::CloneInitialisation { .. } => "clone-initialisation",
            ResourceKind::SafePolicy { .. } => "safe-policy",
            ResourceKind::Timelock { .. } => "timelock",
            ResourceKind::Code { .. } => "code",
            ResourceKind::Unknown { .. } => "unknown kind",
        }
    }

    fn labels_and_variants(state: &DeclaredState) -> Vec<(&str, &'static str)> {
        state
            .resources
            .iter()
            .map(|resource| (resource.label.as_str(), variant(&resource.kind)))
            .collect()
    }

    fn count_per_variant(state: &DeclaredState) -> Vec<usize> {
        VARIANTS
            .iter()
            .map(|name| {
                state
                    .resources
                    .iter()
                    .filter(|resource| variant(&resource.kind) == *name)
                    .count()
            })
            .collect()
    }

    fn code_hashes(state: &DeclaredState) -> Vec<(&str, &str)> {
        state
            .resources
            .iter()
            .filter_map(|resource| {
                let hash = match &resource.kind {
                    ResourceKind::SafePolicy {
                        fallback_handler_codehash,
                        ..
                    } => fallback_handler_codehash,
                    ResourceKind::Timelock { codehash, .. } => codehash,
                    ResourceKind::BeaconImplementation {
                        beacon_codehash, ..
                    } => beacon_codehash,
                    ResourceKind::Code { codehash, .. } => codehash,
                    _ => return None,
                };
                Some((resource.label.as_str(), hash.as_str()))
            })
            .collect()
    }

    fn root_safe_policy(safe: &str) -> Resource {
        resource(
            "root-safe",
            ResourceKind::SafePolicy {
                safe: safe.to_string(),
                owners: list(&SAFE_OWNERS),
                threshold: 3,
                modules: Vec::new(),
                guard: ZERO.to_string(),
                fallback_handler: FALLBACK_HANDLER.to_string(),
                fallback_handler_codehash: HANDLER_HASH.to_string(),
            },
        )
    }

    fn governance_timelock(timelock: &str, root_safe: &str) -> Resource {
        resource(
            "governance-timelock",
            ResourceKind::Timelock {
                timelock: timelock.to_string(),
                codehash: TIMELOCK_HASH.to_string(),
                min_delay: 172800,
                proposers: list(&[root_safe]),
                executors: list(&[ZERO]),
                cancellers: list(&[root_safe]),
            },
        )
    }

    #[test]
    fn the_base_generated_file_parses_to_its_chain_and_root_safe_with_nothing_unknown_beside_them()
    {
        let state = parse(BASE).unwrap();
        assert_eq!(state.chain_id, 8453);
        assert_eq!(state.root_safe, BASE_ROOT_SAFE);
        assert_eq!(state.unknown_fields, Map::new());
    }

    #[test]
    fn the_ethereum_generated_file_parses_to_its_chain_and_root_safe_with_nothing_unknown_beside_them(
    ) {
        let state = parse(ETHEREUM).unwrap();
        assert_eq!(state.chain_id, 1);
        assert_eq!(state.root_safe, ETHEREUM_ROOT_SAFE);
        assert_eq!(state.unknown_fields, Map::new());
    }

    #[test]
    fn the_base_generated_file_keeps_its_28_resources_in_emitted_order_each_a_known_kind() {
        let state = parse(BASE).unwrap();
        assert_eq!(state.resources.len(), 28);
        assert_eq!(
            labels_and_variants(&state),
            [ON_BOTH_CHAINS.as_slice(), ON_BASE_ONLY.as_slice()].concat()
        );
        assert_eq!(count_per_variant(&state), [1, 1, 4, 4, 4, 14, 0, 0, 0, 0]);
    }

    #[test]
    fn the_ethereum_generated_file_keeps_its_18_resources_in_emitted_order_each_a_known_kind() {
        let state = parse(ETHEREUM).unwrap();
        assert_eq!(state.resources.len(), 18);
        assert_eq!(labels_and_variants(&state), ON_BOTH_CHAINS);
        assert_eq!(count_per_variant(&state), [1, 1, 4, 4, 4, 4, 0, 0, 0, 0]);
    }

    #[test]
    fn no_resource_of_a_generated_file_has_an_unknown_field() {
        for body in [BASE, ETHEREUM, SALT] {
            let state = parse(body).unwrap();
            for resource in &state.resources {
                assert_eq!(resource.unknown_fields, Map::new(), "{}", resource.label);
            }
        }
    }

    #[test]
    fn each_code_hash_of_a_generated_file_is_typed_on_its_own_resource() {
        for body in [BASE, ETHEREUM] {
            let state = parse(body).unwrap();
            assert_eq!(
                code_hashes(&state),
                [
                    ("root-safe", HANDLER_HASH),
                    ("governance-timelock", TIMELOCK_HASH),
                    ("receipt-beacon", BEACON_HASH),
                    ("receipt-vault-beacon", BEACON_HASH),
                    ("wrapped-token-vault-beacon", BEACON_HASH),
                    ("orchestrator-beacon", ORCHESTRATOR_BEACON_HASH),
                ]
            );
        }
    }

    #[test]
    fn one_base_resource_of_each_kind_parses_every_field_it_declares() {
        let state = parse(BASE).unwrap();
        assert_eq!(state.resources[0], root_safe_policy(BASE_ROOT_SAFE));
        assert_eq!(
            state.resources[1],
            governance_timelock(BASE_TIMELOCK, BASE_ROOT_SAFE)
        );
        assert_eq!(
            state.resources[2],
            resource(
                "receipt-beacon",
                ResourceKind::BeaconImplementation {
                    beacon: "0x86e93c39B095be0B0054C8488E26466Ee027D79a".to_string(),
                    beacon_codehash: BEACON_HASH.to_string(),
                    implementation: "0xB092f127Bd44F19BFa96e78dB4BeaF1066D2914E".to_string(),
                },
            )
        );
        assert_eq!(
            state.resources[3],
            resource(
                "receipt-beacon.owner",
                ResourceKind::Owner {
                    target: "0x86e93c39B095be0B0054C8488E26466Ee027D79a".to_string(),
                    owner: BASE_TIMELOCK.to_string(),
                },
            )
        );
        assert_eq!(
            state.resources[10],
            resource(
                "st0x.beacon-initial-owner.v1",
                ResourceKind::RegistryBinding {
                    authority: AUTHORITY.to_string(),
                    name: "st0x.beacon-initial-owner.v1".to_string(),
                    value_type: "address".to_string(),
                    value: "0x00000000000000000000000048ba1371a78e6cc54157c63721756ab444510db3"
                        .to_string(),
                },
            )
        );
        assert_eq!(
            state.resources[25],
            resource(
                "authoriser.DEPOSIT",
                ResourceKind::RoleSet {
                    target: "0x315b16faa6eE413faBCa877d3851B3818369f0cD".to_string(),
                    role: "DEPOSIT".to_string(),
                    role_hash: "0x87a7811f4bfedea3d341ad165680ae306b01aaeacc205d227629cf157dd9f821"
                        .to_string(),
                    members: list(&[BASE_ROOT_SAFE, ORCHESTRATOR]),
                },
            )
        );
    }

    #[test]
    fn one_ethereum_resource_of_each_kind_parses_every_field_it_declares() {
        let state = parse(ETHEREUM).unwrap();
        assert_eq!(state.resources[0], root_safe_policy(ETHEREUM_ROOT_SAFE));
        assert_eq!(
            state.resources[1],
            governance_timelock(ETHEREUM_TIMELOCK, ETHEREUM_ROOT_SAFE)
        );
        assert_eq!(
            state.resources[8],
            resource(
                "orchestrator-beacon",
                ResourceKind::BeaconImplementation {
                    beacon: ORCHESTRATOR_BEACON.to_string(),
                    beacon_codehash: ORCHESTRATOR_BEACON_HASH.to_string(),
                    implementation: "0x1c3a4D12F88Bd39303Bb8510C6c1fa8Ad37A4b72".to_string(),
                },
            )
        );
        assert_eq!(
            state.resources[9],
            resource(
                "orchestrator-beacon.owner",
                ResourceKind::Owner {
                    target: ORCHESTRATOR_BEACON.to_string(),
                    owner: ETHEREUM_TIMELOCK.to_string(),
                },
            )
        );
        assert_eq!(
            state.resources[11],
            resource(
                "st0x.orchestrator-beacon.v2",
                ResourceKind::RegistryBinding {
                    authority: AUTHORITY.to_string(),
                    name: "st0x.orchestrator-beacon.v2".to_string(),
                    value_type: "address".to_string(),
                    value: "0x000000000000000000000000b9dcd744b0413dff0edc70a5b229c7aa03734613"
                        .to_string(),
                },
            )
        );
        assert_eq!(
            state.resources[16],
            resource(
                "orchestrator.MINT",
                ResourceKind::RoleSet {
                    target: ORCHESTRATOR.to_string(),
                    role: "MINT".to_string(),
                    role_hash: "0xfdf81848136595c31bb5f76217767372bc4bf906663038eb38381131ea27ecba"
                        .to_string(),
                    members: list(&["0x3d0CD66EFA66c05d86c3d4316B03eAE87ab9E8aE"]),
                },
            )
        );
    }
    #[test]
    fn the_salt_generated_file_parses_to_19_resources_with_its_code_resource_typed() {
        let state = parse(SALT).unwrap();
        assert_eq!(state.chain_id, 1);
        assert_eq!(state.root_safe, ETHEREUM_ROOT_SAFE);
        assert_eq!(state.unknown_fields, Map::new());
        assert_eq!(state.resources.len(), 19);
        assert_eq!(count_per_variant(&state), [0, 0, 2, 2, 5, 8, 0, 1, 1, 0]);
        assert_eq!(
            state.resources[6],
            resource(
                "authoriser-clone.code",
                ResourceKind::Code {
                    target: "0x26E49563Ef2B3156bE7880984F21c72e0282A693".to_string(),
                    codehash: "0x27a1d2ba57971448796408b5c292bdecff7b30ec23e3a65835127a2b745f893e"
                        .to_string(),
                },
            )
        );
    }
}
