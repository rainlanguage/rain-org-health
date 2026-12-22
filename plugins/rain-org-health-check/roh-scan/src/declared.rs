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
