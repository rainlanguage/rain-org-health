//! One expected-state file as emitted by rain.deploy `LibDeclaredState.expectedStateJson`.

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredState {
    pub chain_id: u64,
    pub root_safe: String,
    pub released_records: Option<Vec<ReleasedRecord>>,
    pub safety_rules: Option<Vec<SafetyRule>>,
    pub resources: Vec<Resource>,
    pub unknown_fields: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedRecord {
    pub suite: String,
    pub deployed_address: String,
    pub bytecode_hash: String,
    pub unknown_fields: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyRule {
    pub kind: String,
    pub data: String,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Envelope,
    ReleasedRecord(usize),
    SafetyRule(usize),
    Resource(usize),
}

impl std::fmt::Display for Section {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Section::Envelope => write!(f, "the envelope"),
            Section::ReleasedRecord(index) => write!(f, "released record {index}"),
            Section::SafetyRule(index) => write!(f, "safety rule {index}"),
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
                write!(f, "{section} of the expected-state file is not a JSON object")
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
            .filter(|(key, _)| !self.read.iter().any(|read| *read == key.as_str()))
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


fn items<T>(
    list: Option<&Value>,
    field: &'static str,
    section: fn(usize) -> Section,
    item: fn(Fields<'_>) -> Result<T, Malformed>,
) -> Result<Vec<T>, DeclaredError> {
    let list = list
        .and_then(Value::as_array)
        .ok_or(DeclaredError::Malformed {
            section: Section::Envelope,
            field,
        })?;
    list.iter()
        .enumerate()
        .map(|(index, value)| {
            let fields = Fields::of(value).ok_or(DeclaredError::NotAnObject(section(index)))?;
            item(fields).map_err(|Malformed(field)| DeclaredError::Malformed {
                section: section(index),
                field,
            })
        })
        .collect()
}

fn released_record(mut fields: Fields<'_>) -> Result<ReleasedRecord, Malformed> {
    Ok(ReleasedRecord {
        suite: fields.required("suite", text)?,
        deployed_address: fields.required("deployedAddress", address)?,
        bytecode_hash: fields.required("bytecodeHash", bytes32)?,
        unknown_fields: fields.unread(),
    })
}

fn safety_rule(mut fields: Fields<'_>) -> Result<SafetyRule, Malformed> {
    Ok(SafetyRule {
        kind: fields.required("kind", text)?,
        data: fields.required("data", hex_bytes)?,
        unknown_fields: fields.unread(),
    })
}

fn resource(mut fields: Fields<'_>) -> Result<Resource, Malformed> {
    let label = fields.required("label", text)?;
    let kind_name = fields.required("kind", text)?;
    let kind = match kind_name.as_str() {
        "owner" => ResourceKind::Owner {
            target: fields.required("target", address)?,
            owner: fields.required("owner", address)?,
        },
        "two-step-owner" => ResourceKind::TwoStepOwner {
            target: fields.required("target", address)?,
            owner: fields.required("owner", address)?,
        },
        "beacon-implementation" => ResourceKind::BeaconImplementation {
            beacon: fields.required("beacon", address)?,
            implementation: fields.required("implementation", address)?,
        },
        "registry-binding" => ResourceKind::RegistryBinding {
            authority: fields.required("authority", address)?,
            name: fields.required("name", text)?,
            value_type: fields.required("valueType", text)?,
            value: fields.required("value", hex_bytes)?,
        },
        "role-set" => ResourceKind::RoleSet {
            target: fields.required("target", address)?,
            role: fields.required("role", text)?,
            role_hash: fields.required("roleHash", bytes32)?,
            members: fields.required("members", addresses)?,
        },
        "clone-initialisation" => ResourceKind::CloneInitialisation {
            target: fields.required("target", address)?,
            beacon: fields.required("beacon", address)?,
            implementation: fields.required("implementation", address)?,
            initialize_call: fields.required("initializeCall", hex_bytes)?,
        },
        "safe-policy" => ResourceKind::SafePolicy {
            safe: fields.required("safe", address)?,
            owners: fields.required("owners", addresses)?,
            threshold: fields.required("threshold", Value::as_u64)?,
            modules: fields.required("modules", addresses)?,
            guard: fields.required("guard", address)?,
            fallback_handler: fields.required("fallbackHandler", address)?,
        },
        "timelock" => ResourceKind::Timelock {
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
    let root_safe = envelope.required("rootSafe", address).map_err(in_envelope)?;
    let released_records = envelope
        .get("releasedRecords")
        .map(|list| {
            items(
                Some(list),
                "releasedRecords",
                Section::ReleasedRecord,
                released_record,
            )
        })
        .transpose()?;
    let safety_rules = envelope
        .get("safetyRules")
        .map(|list| items(Some(list), "safetyRules", Section::SafetyRule, safety_rule))
        .transpose()?;
    let resources = items(
        envelope.get("resources"),
        "resources",
        Section::Resource,
        resource,
    )?;
    Ok(DeclaredState {
        chain_id,
        root_safe,
        released_records,
        safety_rules,
        resources,
        unknown_fields: envelope.unread(),
    })
}
