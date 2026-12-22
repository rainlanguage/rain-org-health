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
        implementation: String,
    },
    RegistryBinding {
        registry: String,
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
    },
    Timelock {
        timelock: String,
        min_delay: u64,
        proposers: Vec<String>,
        executors: Vec<String>,
        cancellers: Vec<String>,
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
            implementation: fields.required("implementation", address)?,
        },
        REGISTRY_BINDING => ResourceKind::RegistryBinding {
            registry: fields.required("registry", address)?,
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
        },
        TIMELOCK => ResourceKind::Timelock {
            timelock: fields.required("timelock", address)?,
            min_delay: fields.required("minDelay", Value::as_u64)?,
            proposers: fields.required("proposers", addresses)?,
            executors: fields.required("executors", addresses)?,
            cancellers: fields.required("cancellers", addresses)?,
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
                        implementation: IMPLEMENTATION.to_string(),
                    },
                ),
                resource(
                    "rain.declared-owner",
                    ResourceKind::RegistryBinding {
                        registry: "0x82b7e6FDfD25EF64b013F98e8F2c1fC1D1872eC9".to_string(),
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
                    },
                ),
                resource(
                    "timelock",
                    ResourceKind::Timelock {
                        timelock: TARGET.to_string(),
                        min_delay: 172800,
                        proposers: list(&[ROOT_SAFE, A]),
                        executors: list(&["0x0000000000000000000000000000000000000000"]),
                        cancellers: list(&[ROOT_SAFE]),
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

    #[test]
    fn an_unknown_kind_is_kept_with_every_field_raw() {
        let body = format!(
            concat!(
                r#"{{"chainId":8453,"rootSafe":"{safe}","resources":[{{"label":"impl code","#,
                r#""kind":"code","target":"{target}","codehash":"{hash}","depth":7}}]}}"#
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
                    name: "code".to_string()
                },
                unknown_fields: raw.clone(),
            }]
        );
        assert_eq!(state.resources[0].kind.name(), "code");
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
        assert_eq!(state.resources.len(), 8);
    }

    #[test]
    fn unknown_fields_are_kept_on_the_envelope_and_on_a_known_kind() {
        let mut document = every_kind();
        document["safetyRules"] = json!([{"rule": "no-eoa"}]);
        document["schema"] = json!(2);
        document["resources"][0]["pendingOwner"] = json!(A);
        document["resources"][6]["version"] = json!({"safe": "1.4.1"});
        let state = reparsed(&document).unwrap();
        let mut envelope = Map::new();
        envelope.insert("safetyRules".to_string(), json!([{"rule": "no-eoa"}]));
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
        assert_eq!(checked, 46);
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
            (2, "implementation", json!(WORD_D0)),
            (3, "registry", short.clone()),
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
            (7, "timelock", short.clone()),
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
