//! Root's unscoped approvals of the token-owner Safe and governance timelock
//! in both V5 registries, read by `eth_call` on every chain with a migration line.

use serde_json::{json, Value};

use crate::expected::ExpectedChain;
use crate::rpc;

pub const CONFIG_REGISTRY: &str = "0x82b7e6FDfD25EF64b013F98e8F2c1fC1D1872eC9";
pub const MIGRATION_REGISTRY: &str = "0xd708186f68D527B64c001398550627508205EE31";

/// `(network, calls)` in, each raw result out.
pub type Calls<'a> = &'a dyn Fn(&str, &[(String, String)]) -> Vec<Option<String>>;

/// Per network, one entry per registry/delegate; `approved` is null where the read failed.
pub fn build(lines: &[(String, String)], chains: &[ExpectedChain], call: Calls) -> Value {
    let mut out = serde_json::Map::new();
    for (network, root) in lines {
        let Some(chain) = chains.iter().find(|c| &c.network == network) else {
            continue;
        };
        let mut pairs = Vec::new();
        for (registry, name) in [
            (CONFIG_REGISTRY, "ConfigRegistry"),
            (MIGRATION_REGISTRY, "MigrationRegistry"),
        ] {
            for (delegate, role) in [
                (&chain.safe.address, "TOKEN_OWNER_SAFE"),
                (&chain.timelock.code.address, "GOVERNANCE_TIMELOCK"),
            ] {
                pairs.push((registry, name, delegate.clone(), role));
            }
        }
        let calls: Vec<(String, String)> = pairs
            .iter()
            .map(|(registry, _, delegate, _)| {
                (
                    registry.to_string(),
                    rpc::approved_unscoped_v5_calldata(root, delegate).unwrap_or_default(),
                )
            })
            .collect();
        let answers = call(network, &calls);
        let rows: Vec<Value> = pairs
            .iter()
            .enumerate()
            .map(|(i, (registry, name, delegate, role))| {
                let approved = if calls[i].1.is_empty() {
                    None
                } else {
                    answers
                        .get(i)
                        .and_then(|a| a.as_deref())
                        .and_then(rpc::decode_bool)
                };
                json!({
                    "registry": registry,
                    "registryName": name,
                    "root": root,
                    "delegate": delegate,
                    "role": role,
                    "approved": approved,
                })
            })
            .collect();
        out.insert(network.clone(), Value::from(rows));
    }
    Value::Object(out)
}
