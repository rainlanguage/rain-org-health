//! Root's unscoped approvals of the token-owner Safe and governance timelock
//! in both V5 registries, read by `eth_call` on every chain with a migration line.

use serde_json::{json, Value};

use crate::expected::{ExpectedChain, ExpectedError, EXPECTED_STATE_PATH};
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

/// The approvals map from the fetched expected state: per-network reads when it parsed, else its `unavailable` reason.
pub fn from_expected(
    lines: &[(String, String)],
    expected: Result<&[ExpectedChain], &ExpectedError>,
    call: Calls,
) -> Value {
    match expected {
        Ok(chains) => build(lines, chains, call),
        Err(e) => unavailable(e),
    }
}

/// The approvals map when expected-state.json is unusable; the page shows `unavailable` as the "not checked" reason.
pub fn unavailable(e: &ExpectedError) -> Value {
    let why = match e {
        ExpectedError::Empty => format!("st0x {EXPECTED_STATE_PATH} could not be fetched"),
        ExpectedError::NotJson
        | ExpectedError::UnsupportedVersion(_)
        | ExpectedError::NoChains
        | ExpectedError::Malformed { .. }
        | ExpectedError::PartialRename { .. } => {
            format!("st0x {EXPECTED_STATE_PATH} could not be parsed: {e}")
        }
    };
    json!({ "unavailable": why })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expected;
    use std::cell::RefCell;

    const ROOT: &str = "0x0b300013CD54a8F1aC40981f80FaaA18b8Cc1E4c";
    const OTHER_ROOT: &str = "0x1111111111111111111111111111111111111111";
    const CONFIG: &str = "0x82b7e6FDfD25EF64b013F98e8F2c1fC1D1872eC9";
    const MIGRATION: &str = "0xd708186f68D527B64c001398550627508205EE31";
    const BASE_SAFE: &str = "0xe70d821f3462a074e63b42d0AaC6523faAe1d611";
    const BASE_TIMELOCK: &str = "0x48ba1371A78E6cC54157c63721756ab444510DB3";
    const ETH_SAFE: &str = "0x3840aeDaEc8e82f79d8F6a8F6ADCa271E13E0329";
    const ETH_TIMELOCK: &str = "0x831E4e1bB2b9a67C00b7d17F252A18a22cd0bD2B";
    /// `cast calldata "approvedUnscopedV5(address,address)" <root> <delegate>`.
    const ROOT_BASE_SAFE: &str = "0x879530c5\
        0000000000000000000000000b300013cd54a8f1ac40981f80faaa18b8cc1e4c\
        000000000000000000000000e70d821f3462a074e63b42d0aac6523faae1d611";
    const ROOT_BASE_TIMELOCK: &str = "0x879530c5\
        0000000000000000000000000b300013cd54a8f1ac40981f80faaa18b8cc1e4c\
        00000000000000000000000048ba1371a78e6cc54157c63721756ab444510db3";
    const OTHER_ETH_SAFE: &str = "0x879530c5\
        0000000000000000000000001111111111111111111111111111111111111111\
        0000000000000000000000003840aedaec8e82f79d8f6a8f6adca271e13e0329";
    const OTHER_ETH_TIMELOCK: &str = "0x879530c5\
        0000000000000000000000001111111111111111111111111111111111111111\
        000000000000000000000000831e4e1bb2b9a67c00b7d17f252a18a22cd0bd2b";
    const TRUE: &str = "0x0000000000000000000000000000000000000000000000000000000000000001";
    const FALSE: &str = "0x0000000000000000000000000000000000000000000000000000000000000000";

    fn chains() -> Vec<ExpectedChain> {
        expected::parse(include_str!("../testdata/expected-state.json")).unwrap()
    }

    fn line(network: &str, root: &str) -> (String, String) {
        (network.to_string(), root.to_string())
    }

    /// One batch as `(to, data)` pairs.
    type Calls = Vec<(String, String)>;

    /// Answers each call from `table` by `(to, data)`; a call it does not hold gets no answer.
    struct Fake {
        table: Vec<(&'static str, &'static str, Option<&'static str>)>,
        asked: RefCell<Vec<(String, Calls)>>,
    }

    impl Fake {
        fn new(table: Vec<(&'static str, &'static str, Option<&'static str>)>) -> Self {
            Fake {
                table,
                asked: RefCell::new(Vec::new()),
            }
        }

        fn answer(&self, network: &str, calls: &[(String, String)]) -> Vec<Option<String>> {
            self.asked
                .borrow_mut()
                .push((network.to_string(), calls.to_vec()));
            calls
                .iter()
                .map(|(to, data)| {
                    self.table
                        .iter()
                        .find(|(t, d, _)| t == to && d == data)
                        .and_then(|(_, _, a)| a.map(str::to_string))
                })
                .collect()
        }
    }

    fn row(
        registry: &str,
        name: &str,
        root: &str,
        delegate: &str,
        role: &str,
        approved: Value,
    ) -> Value {
        json!({
            "registry": registry,
            "registryName": name,
            "root": root,
            "delegate": delegate,
            "role": role,
            "approved": approved,
        })
    }

    #[test]
    fn asks_each_registry_for_roots_approval_of_the_safe_and_the_timelock() {
        let chain = Fake::new(vec![
            (CONFIG, ROOT_BASE_SAFE, Some(TRUE)),
            (CONFIG, ROOT_BASE_TIMELOCK, Some(FALSE)),
            (MIGRATION, ROOT_BASE_SAFE, Some(TRUE)),
            (MIGRATION, ROOT_BASE_TIMELOCK, Some(FALSE)),
        ]);
        let got = build(&[line("base", ROOT)], &chains(), &|n, c| chain.answer(n, c));
        assert_eq!(
            got,
            json!({
                "base": [
                    row(CONFIG, "ConfigRegistry", ROOT, BASE_SAFE, "TOKEN_OWNER_SAFE", json!(true)),
                    row(CONFIG, "ConfigRegistry", ROOT, BASE_TIMELOCK, "GOVERNANCE_TIMELOCK", json!(false)),
                    row(MIGRATION, "MigrationRegistry", ROOT, BASE_SAFE, "TOKEN_OWNER_SAFE", json!(true)),
                    row(MIGRATION, "MigrationRegistry", ROOT, BASE_TIMELOCK, "GOVERNANCE_TIMELOCK", json!(false)),
                ]
            })
        );
        let asked = chain.asked.borrow();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].0, "base");
        assert_eq!(
            asked[0].1,
            [
                (CONFIG, ROOT_BASE_SAFE),
                (CONFIG, ROOT_BASE_TIMELOCK),
                (MIGRATION, ROOT_BASE_SAFE),
                (MIGRATION, ROOT_BASE_TIMELOCK),
            ]
            .map(|(t, d)| (t.to_string(), d.to_string()))
        );
    }

    #[test]
    fn each_network_takes_its_own_root_safe_and_timelock() {
        let chain = Fake::new(vec![
            (CONFIG, ROOT_BASE_SAFE, Some(TRUE)),
            (CONFIG, ROOT_BASE_TIMELOCK, Some(TRUE)),
            (MIGRATION, ROOT_BASE_SAFE, Some(TRUE)),
            (MIGRATION, ROOT_BASE_TIMELOCK, Some(TRUE)),
            (CONFIG, OTHER_ETH_SAFE, Some(FALSE)),
            (CONFIG, OTHER_ETH_TIMELOCK, Some(TRUE)),
            (MIGRATION, OTHER_ETH_SAFE, Some(TRUE)),
            (MIGRATION, OTHER_ETH_TIMELOCK, Some(FALSE)),
        ]);
        let got = build(
            &[line("ethereum", OTHER_ROOT), line("base", ROOT)],
            &chains(),
            &|n, c| chain.answer(n, c),
        );
        assert_eq!(
            got,
            json!({
                "base": [
                    row(CONFIG, "ConfigRegistry", ROOT, BASE_SAFE, "TOKEN_OWNER_SAFE", json!(true)),
                    row(CONFIG, "ConfigRegistry", ROOT, BASE_TIMELOCK, "GOVERNANCE_TIMELOCK", json!(true)),
                    row(MIGRATION, "MigrationRegistry", ROOT, BASE_SAFE, "TOKEN_OWNER_SAFE", json!(true)),
                    row(MIGRATION, "MigrationRegistry", ROOT, BASE_TIMELOCK, "GOVERNANCE_TIMELOCK", json!(true)),
                ],
                "ethereum": [
                    row(CONFIG, "ConfigRegistry", OTHER_ROOT, ETH_SAFE, "TOKEN_OWNER_SAFE", json!(false)),
                    row(CONFIG, "ConfigRegistry", OTHER_ROOT, ETH_TIMELOCK, "GOVERNANCE_TIMELOCK", json!(true)),
                    row(MIGRATION, "MigrationRegistry", OTHER_ROOT, ETH_SAFE, "TOKEN_OWNER_SAFE", json!(true)),
                    row(MIGRATION, "MigrationRegistry", OTHER_ROOT, ETH_TIMELOCK, "GOVERNANCE_TIMELOCK", json!(false)),
                ]
            })
        );
        let networks: Vec<String> = chain
            .asked
            .borrow()
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        assert_eq!(networks, ["ethereum", "base"]);
    }

    /// A failed, empty, short or missing answer is null for that pair only, never false.
    #[test]
    fn an_unanswered_or_undecodable_read_is_null_for_that_pair_only() {
        for bad in [None, Some("0x"), Some("0x01"), Some("0xzz")] {
            let chain = Fake::new(vec![
                (CONFIG, ROOT_BASE_SAFE, Some(FALSE)),
                (CONFIG, ROOT_BASE_TIMELOCK, bad),
                (MIGRATION, ROOT_BASE_SAFE, Some(TRUE)),
                (MIGRATION, ROOT_BASE_TIMELOCK, Some(FALSE)),
            ]);
            let got = build(&[line("base", ROOT)], &chains(), &|n, c| chain.answer(n, c));
            let approved: Vec<Value> = got["base"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["approved"].clone())
                .collect();
            assert_eq!(
                approved,
                [json!(false), Value::Null, json!(true), json!(false)],
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_batch_answering_fewer_slots_than_asked_leaves_the_rest_null() {
        let got = build(&[line("base", ROOT)], &chains(), &|_, _| {
            vec![Some(TRUE.to_string()), Some(FALSE.to_string())]
        });
        let approved: Vec<Value> = got["base"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["approved"].clone())
            .collect();
        assert_eq!(
            approved,
            [json!(true), json!(false), Value::Null, Value::Null]
        );
    }

    /// A delegate that is not an address is never asked about as address(0): its rows are null.
    #[test]
    fn a_delegate_that_does_not_encode_is_null_whatever_the_chain_answers() {
        let mut cs = chains();
        let base = cs.iter_mut().find(|c| c.network == "base").unwrap();
        base.safe.address = "tokenOwnerSafe".to_string();
        let got = build(&[line("base", ROOT)], &cs, &|_, c| {
            vec![Some(TRUE.to_string()); c.len()]
        });
        let approved: Vec<(Value, Value)> = got["base"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["delegate"].clone(), r["approved"].clone()))
            .collect();
        assert_eq!(
            approved,
            [
                (json!("tokenOwnerSafe"), Value::Null),
                (json!(BASE_TIMELOCK), json!(true)),
                (json!("tokenOwnerSafe"), Value::Null),
                (json!(BASE_TIMELOCK), json!(true)),
            ]
        );
    }

    #[test]
    fn a_root_that_does_not_encode_is_null_in_every_row() {
        let got = build(&[line("base", "root")], &chains(), &|_, c| {
            vec![Some(FALSE.to_string()); c.len()]
        });
        let rows = got["base"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|r| r["approved"].is_null()), "{got}");
    }

    /// The network named on a migration line with no expected-state chain has no entry and no read.
    #[test]
    fn a_line_network_without_an_expected_chain_has_no_entry_and_is_not_read() {
        let chain = Fake::new(vec![]);
        let got = build(
            &[line("zerog", ROOT), line("base", ROOT)],
            &chains(),
            &|n, c| chain.answer(n, c),
        );
        let keys: Vec<&String> = got.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["base"]);
        let networks: Vec<String> = chain
            .asked
            .borrow()
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        assert_eq!(networks, ["base"]);
    }

    #[test]
    fn no_lines_is_an_empty_map() {
        assert_eq!(
            build(&[], &chains(), &|_, _| panic!("nothing to read")),
            json!({})
        );
    }

    /// One real `expected::parse` failure per `ExpectedError` variant, with the exact
    /// `unavailable` reason it must give.
    fn failures() -> Vec<(String, &'static str)> {
        let mut renamed_null: Value =
            serde_json::from_str(include_str!("../testdata/expected-state.json")).unwrap();
        *renamed_null
            .pointer_mut("/chains/1/beacons/1/renamedImplementation")
            .unwrap() = Value::Null;
        let mut partial_rename: Value =
            serde_json::from_str(include_str!("../testdata/expected-state.json")).unwrap();
        partial_rename
            .pointer_mut("/chains/1")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("renameMigration")
            .unwrap();
        vec![
            (String::new(), "st0x expected-state.json could not be fetched"),
            (
                "{".to_string(),
                "st0x expected-state.json could not be parsed: expected-state.json is not valid JSON",
            ),
            (
                r#"{"chains": {}}"#.to_string(),
                "st0x expected-state.json could not be parsed: expected-state.json has schema version none, this scanner reads 1",
            ),
            (
                r#"{"version": 2, "chains": {}}"#.to_string(),
                "st0x expected-state.json could not be parsed: expected-state.json has schema version 2, this scanner reads 1",
            ),
            (
                r#"{"version": 1, "chains": {}}"#.to_string(),
                "st0x expected-state.json could not be parsed: expected-state.json lists no chains",
            ),
            (
                renamed_null.to_string(),
                "st0x expected-state.json could not be parsed: expected-state.json chain 1 has a missing or malformed beacons[].renamedImplementation",
            ),
            (
                partial_rename.to_string(),
                "st0x expected-state.json could not be parsed: expected-state.json chain 1 has some rename fields but no renameMigration; they are all-or-nothing",
            ),
        ]
    }

    #[test]
    fn the_failures_cover_every_expected_error_variant() {
        let variants: Vec<&str> = failures()
            .iter()
            .map(|(body, _)| match expected::parse(body).unwrap_err() {
                ExpectedError::Empty => "Empty",
                ExpectedError::NotJson => "NotJson",
                ExpectedError::UnsupportedVersion(None) => "UnsupportedVersion(None)",
                ExpectedError::UnsupportedVersion(Some(_)) => "UnsupportedVersion(Some)",
                ExpectedError::NoChains => "NoChains",
                ExpectedError::Malformed { .. } => "Malformed",
                ExpectedError::PartialRename { .. } => "PartialRename",
            })
            .collect();
        assert_eq!(
            variants,
            [
                "Empty",
                "NotJson",
                "UnsupportedVersion(None)",
                "UnsupportedVersion(Some)",
                "NoChains",
                "Malformed",
                "PartialRename",
            ]
        );
    }

    /// A blank body was never fetched; any other failure is a parse error carrying its
    /// message. Either way one `unavailable` string and no network key.
    #[test]
    fn unavailable_words_a_blank_body_as_unfetched_and_any_other_failure_as_unparsed() {
        for (body, why) in failures() {
            let e = expected::parse(&body).unwrap_err();
            assert_eq!(unavailable(&e), json!({ "unavailable": why }), "{body:.40}");
        }
    }

    #[test]
    fn from_expected_on_a_parsed_state_is_builds_map() {
        let chain = Fake::new(vec![
            (CONFIG, ROOT_BASE_SAFE, Some(TRUE)),
            (CONFIG, ROOT_BASE_TIMELOCK, Some(FALSE)),
            (MIGRATION, ROOT_BASE_SAFE, Some(TRUE)),
            (MIGRATION, ROOT_BASE_TIMELOCK, None),
        ]);
        let lines = [line("base", ROOT), line("zerog", ROOT)];
        let cs = chains();
        let got = from_expected(&lines, Ok(cs.as_slice()), &|n, c| chain.answer(n, c));
        assert_eq!(
            got,
            json!({
                "base": [
                    row(CONFIG, "ConfigRegistry", ROOT, BASE_SAFE, "TOKEN_OWNER_SAFE", json!(true)),
                    row(CONFIG, "ConfigRegistry", ROOT, BASE_TIMELOCK, "GOVERNANCE_TIMELOCK", json!(false)),
                    row(MIGRATION, "MigrationRegistry", ROOT, BASE_SAFE, "TOKEN_OWNER_SAFE", json!(true)),
                    row(MIGRATION, "MigrationRegistry", ROOT, BASE_TIMELOCK, "GOVERNANCE_TIMELOCK", Value::Null),
                ]
            })
        );
        assert_eq!(got, build(&lines, &cs, &|n, c| chain.answer(n, c)));
        let networks: Vec<String> = chain
            .asked
            .borrow()
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        assert_eq!(networks, ["base", "base"]);
    }

    #[test]
    fn from_expected_on_a_failed_state_is_unavailable_and_reads_nothing() {
        for (body, why) in failures() {
            let e = expected::parse(&body).unwrap_err();
            let got = from_expected(&[line("base", ROOT)], Err(&e), &|_, _| {
                panic!("read on an unusable expected state")
            });
            assert_eq!(got, json!({ "unavailable": why }), "{body:.40}");
        }
    }
}
