//! Each registry delegation st0x expected-state.json's `registryDelegates` lists, read by `eth_call` on its chain.

use serde_json::{json, Value};

use crate::expected::{
    ExpectedChain, ExpectedError, ExpectedRegistryDelegate, EXPECTED_STATE_PATH,
};
use crate::rpc;

/// `(network, calls)` in, each raw result out.
pub type Calls<'a> = &'a dyn Fn(&str, &[(String, String)]) -> Vec<Option<String>>;

/// Per network, one row per expected delegation (`approved` null where the read failed), or `unavailable` when the chain lists none.
pub fn build(chains: &[ExpectedChain], call: Calls) -> Value {
    let mut out = serde_json::Map::new();
    for chain in chains {
        let Some(delegates) = &chain.registry_delegates else {
            out.insert(
                chain.network.clone(),
                json!({ "unavailable": format!("st0x {EXPECTED_STATE_PATH} lists no registryDelegates for this chain") }),
            );
            continue;
        };
        let calls: Vec<(String, String)> = delegates
            .iter()
            .map(|d| (d.registry.clone(), calldata(d).unwrap_or_default()))
            .collect();
        let answers = call(&chain.network, &calls);
        let rows: Vec<Value> = delegates
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let approved = if calls[i].1.is_empty() {
                    None
                } else {
                    answers
                        .get(i)
                        .and_then(|a| a.as_deref())
                        .and_then(rpc::decode_bool)
                };
                json!({
                    "registry": d.registry,
                    "account": d.account,
                    "delegate": d.delegate,
                    "unscoped": d.scope.is_none(),
                    "scope": d.scope,
                    "approved": approved,
                })
            })
            .collect();
        out.insert(chain.network.clone(), Value::from(rows));
    }
    Value::Object(out)
}

/// `approvedUnscopedV5(account, delegate)` when unscoped, else `approvedV5(account, scope, delegate)`.
fn calldata(d: &ExpectedRegistryDelegate) -> Option<String> {
    match &d.scope {
        None => rpc::approved_unscoped_v5_calldata(&d.account, &d.delegate),
        Some(scope) => rpc::approved_v5_calldata(&d.account, scope, &d.delegate),
    }
}

/// The approvals map from the fetched expected state: per-network reads when it parsed, else its `unavailable` reason.
pub fn from_expected(expected: Result<&[ExpectedChain], &ExpectedError>, call: Calls) -> Value {
    match expected {
        Ok(chains) => build(chains, call),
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
    const CONFIG: &str = "0x82b7e6FDfD25EF64b013F98e8F2c1fC1D1872eC9";
    const MIGRATION: &str = "0xd708186f68D527B64c001398550627508205EE31";
    /// `cast keccak "st0x.deploy"`.
    const NS: &str = "0xd9cec8396b568ba46ea521970e5edeac9163854e75287e989c213c3e9e84bda4";
    const BASE_SAFE: &str = "0xe70d821f3462a074e63b42d0AaC6523faAe1d611";
    const BASE_TIMELOCK: &str = "0x48ba1371A78E6cC54157c63721756ab444510DB3";
    const SAFE: &str = "0x3840aeDaEc8e82f79d8F6a8F6ADCa271E13E0329";
    const TIMELOCK: &str = "0x831E4e1bB2b9a67C00b7d17F252A18a22cd0bD2B";
    /// `cast calldata "approvedUnscopedV5(address,address)" <root> <delegate>`.
    const UNSCOPED_BASE_SAFE: &str = "0x879530c5\
        0000000000000000000000000b300013cd54a8f1ac40981f80faaa18b8cc1e4c\
        000000000000000000000000e70d821f3462a074e63b42d0aac6523faae1d611";
    const UNSCOPED_SAFE: &str = "0x879530c5\
        0000000000000000000000000b300013cd54a8f1ac40981f80faaa18b8cc1e4c\
        0000000000000000000000003840aedaec8e82f79d8f6a8f6adca271e13e0329";
    /// `cast calldata "approvedV5(address,bytes32,address)" <root> <NS> <delegate>`.
    const SCOPED_BASE_TIMELOCK: &str = "0xf8e54789\
        0000000000000000000000000b300013cd54a8f1ac40981f80faaa18b8cc1e4c\
        d9cec8396b568ba46ea521970e5edeac9163854e75287e989c213c3e9e84bda4\
        00000000000000000000000048ba1371a78e6cc54157c63721756ab444510db3";
    const SCOPED_TIMELOCK: &str = "0xf8e54789\
        0000000000000000000000000b300013cd54a8f1ac40981f80faaa18b8cc1e4c\
        d9cec8396b568ba46ea521970e5edeac9163854e75287e989c213c3e9e84bda4\
        000000000000000000000000831e4e1bb2b9a67c00b7d17f252a18a22cd0bd2b";
    const TRUE: &str = "0x0000000000000000000000000000000000000000000000000000000000000001";
    const FALSE: &str = "0x0000000000000000000000000000000000000000000000000000000000000000";
    const NO_DELEGATES: &str = "st0x expected-state.json lists no registryDelegates for this chain";
    const NETWORKS: [&str; 5] = ["base", "ethereum", "bsc", "hyperevm", "robinhood"];

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../testdata/expected-state.json")).unwrap()
    }

    fn chains() -> Vec<ExpectedChain> {
        expected::parse(include_str!("../testdata/expected-state.json")).unwrap()
    }

    /// The fixture with `registryDelegates` removed from each chain in `ids`.
    fn without_delegates(ids: &[&str]) -> Vec<ExpectedChain> {
        let mut doc = fixture();
        for id in ids {
            doc.pointer_mut(&format!("/chains/{id}"))
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("registryDelegates")
                .unwrap();
        }
        expected::parse(&doc.to_string()).unwrap()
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

        fn networks(&self) -> Vec<String> {
            self.asked.borrow().iter().map(|(n, _)| n.clone()).collect()
        }
    }

    fn row(registry: &str, delegate: &str, scope: Option<&str>, approved: Value) -> Value {
        json!({
            "registry": registry,
            "account": ROOT,
            "delegate": delegate,
            "unscoped": scope.is_none(),
            "scope": scope,
            "approved": approved,
        })
    }

    fn approved(got: &Value, network: &str) -> Vec<Value> {
        got[network]
            .as_array()
            .unwrap_or_else(|| panic!("{network}: {got}"))
            .iter()
            .map(|r| r["approved"].clone())
            .collect()
    }

    fn pairs(calls: &[(&str, &str)]) -> Calls {
        calls
            .iter()
            .map(|(t, d)| (t.to_string(), d.to_string()))
            .collect()
    }

    /// Unscoped rows ask `approvedUnscopedV5`, the scoped one `approvedV5` with its scope, each on its own registry.
    #[test]
    fn reads_each_expected_delegation_with_the_call_its_scope_names() {
        let chain = Fake::new(vec![
            (MIGRATION, UNSCOPED_BASE_SAFE, Some(TRUE)),
            (MIGRATION, SCOPED_BASE_TIMELOCK, Some(FALSE)),
            (CONFIG, UNSCOPED_BASE_SAFE, Some(TRUE)),
        ]);
        let got = build(&chains(), &|n, c| chain.answer(n, c));
        assert_eq!(
            got["base"],
            json!([
                row(MIGRATION, BASE_SAFE, None, json!(true)),
                row(MIGRATION, BASE_TIMELOCK, Some(NS), json!(false)),
                row(CONFIG, BASE_SAFE, None, json!(true)),
            ])
        );
        let asked = chain.asked.borrow();
        assert_eq!(asked[0].0, "base");
        assert_eq!(
            asked[0].1,
            pairs(&[
                (MIGRATION, UNSCOPED_BASE_SAFE),
                (MIGRATION, SCOPED_BASE_TIMELOCK),
                (CONFIG, UNSCOPED_BASE_SAFE),
            ])
        );
    }

    #[test]
    fn every_expected_chain_is_read_once_on_its_own_network_with_its_own_delegates() {
        let chain = Fake::new(vec![
            (MIGRATION, UNSCOPED_BASE_SAFE, Some(TRUE)),
            (MIGRATION, SCOPED_BASE_TIMELOCK, Some(TRUE)),
            (CONFIG, UNSCOPED_BASE_SAFE, Some(TRUE)),
            (MIGRATION, UNSCOPED_SAFE, Some(TRUE)),
            (MIGRATION, SCOPED_TIMELOCK, Some(FALSE)),
            (CONFIG, UNSCOPED_SAFE, Some(FALSE)),
        ]);
        let got = build(&chains(), &|n, c| chain.answer(n, c));
        let other = json!([
            row(MIGRATION, SAFE, None, json!(true)),
            row(MIGRATION, TIMELOCK, Some(NS), json!(false)),
            row(CONFIG, SAFE, None, json!(false)),
        ]);
        assert_eq!(
            got,
            json!({
                "base": [
                    row(MIGRATION, BASE_SAFE, None, json!(true)),
                    row(MIGRATION, BASE_TIMELOCK, Some(NS), json!(true)),
                    row(CONFIG, BASE_SAFE, None, json!(true)),
                ],
                "ethereum": other,
                "bsc": other,
                "hyperevm": other,
                "robinhood": other,
            })
        );
        assert_eq!(chain.networks(), NETWORKS);
        for (network, calls) in chain.asked.borrow().iter().skip(1) {
            assert_eq!(
                calls,
                &pairs(&[
                    (MIGRATION, UNSCOPED_SAFE),
                    (MIGRATION, SCOPED_TIMELOCK),
                    (CONFIG, UNSCOPED_SAFE),
                ]),
                "{network}"
            );
        }
    }

    /// A failed, empty, short or undecodable answer is null for that row only, never false.
    #[test]
    fn an_unanswered_or_undecodable_read_is_null_for_that_row_only() {
        for bad in [None, Some("0x"), Some("0x01"), Some("0xzz")] {
            let scoped = Fake::new(vec![
                (MIGRATION, UNSCOPED_BASE_SAFE, Some(TRUE)),
                (MIGRATION, SCOPED_BASE_TIMELOCK, bad),
                (CONFIG, UNSCOPED_BASE_SAFE, Some(FALSE)),
            ]);
            let got = build(&chains(), &|n, c| scoped.answer(n, c));
            assert_eq!(
                approved(&got, "base"),
                [json!(true), Value::Null, json!(false)],
                "scoped {bad:?}"
            );
            let unscoped = Fake::new(vec![
                (MIGRATION, UNSCOPED_BASE_SAFE, Some(FALSE)),
                (MIGRATION, SCOPED_BASE_TIMELOCK, Some(TRUE)),
                (CONFIG, UNSCOPED_BASE_SAFE, bad),
            ]);
            let got = build(&chains(), &|n, c| unscoped.answer(n, c));
            assert_eq!(
                approved(&got, "base"),
                [json!(false), json!(true), Value::Null],
                "unscoped {bad:?}"
            );
        }
    }

    #[test]
    fn a_batch_answering_fewer_slots_than_asked_leaves_the_rest_null() {
        let got = build(&chains(), &|_, _| vec![Some(FALSE.to_string())]);
        for network in NETWORKS {
            assert_eq!(
                approved(&got, network),
                [json!(false), Value::Null, Value::Null],
                "{network}"
            );
        }
    }

    /// A delegation whose account, delegate or scope does not encode is never asked about as zero: its row is null.
    #[test]
    fn a_delegation_that_does_not_encode_is_null_whatever_the_chain_answers() {
        type Break = fn(&mut ExpectedRegistryDelegate);
        let cases: [(usize, Break); 4] = [
            (0, |d| d.account = "root".to_string()),
            (0, |d| d.delegate = "tokenOwnerSafe".to_string()),
            (1, |d| d.scope = Some("0x11".to_string())),
            (2, |d| d.delegate = String::new()),
        ];
        for (i, (at, broken)) in cases.into_iter().enumerate() {
            let mut cs = chains();
            let base = cs.iter_mut().find(|c| c.network == "base").unwrap();
            broken(&mut base.registry_delegates.as_mut().unwrap()[at]);
            let got = build(&cs, &|_, c| vec![Some(TRUE.to_string()); c.len()]);
            let mut want = vec![json!(true); 3];
            want[at] = Value::Null;
            assert_eq!(approved(&got, "base"), want, "case {i}");
            assert_eq!(approved(&got, "ethereum"), vec![json!(true); 3], "case {i}");
        }
    }

    #[test]
    fn a_chain_without_registry_delegates_is_unavailable_and_not_read() {
        let chain = Fake::new(vec![
            (MIGRATION, UNSCOPED_SAFE, Some(TRUE)),
            (MIGRATION, SCOPED_TIMELOCK, Some(TRUE)),
            (CONFIG, UNSCOPED_SAFE, Some(TRUE)),
        ]);
        let got = build(&without_delegates(&["8453", "56"]), &|n, c| {
            chain.answer(n, c)
        });
        assert_eq!(got["base"], json!({ "unavailable": NO_DELEGATES }));
        assert_eq!(got["bsc"], json!({ "unavailable": NO_DELEGATES }));
        for network in ["ethereum", "hyperevm", "robinhood"] {
            assert_eq!(approved(&got, network), vec![json!(true); 3], "{network}");
        }
        assert_eq!(got.as_object().unwrap().len(), 5);
        assert_eq!(chain.networks(), ["ethereum", "hyperevm", "robinhood"]);
    }

    #[test]
    fn no_chain_listing_registry_delegates_is_every_chain_unavailable_and_reads_nothing() {
        let got = build(
            &without_delegates(&["8453", "1", "56", "999", "4663"]),
            &|_, _| panic!("nothing to read"),
        );
        let want: serde_json::Map<String, Value> = NETWORKS
            .iter()
            .map(|n| (n.to_string(), json!({ "unavailable": NO_DELEGATES })))
            .collect();
        assert_eq!(got, Value::Object(want));
    }

    /// One real `expected::parse` failure per `ExpectedError` variant, with the exact
    /// `unavailable` reason it must give.
    fn failures() -> Vec<(String, &'static str)> {
        let mut renamed_null = fixture();
        *renamed_null
            .pointer_mut("/chains/1/beacons/1/renamedImplementation")
            .unwrap() = Value::Null;
        let mut partial_rename = fixture();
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
    fn from_expected_on_a_parsed_state_is_the_built_map() {
        let chain = Fake::new(vec![
            (MIGRATION, UNSCOPED_BASE_SAFE, Some(TRUE)),
            (MIGRATION, SCOPED_BASE_TIMELOCK, Some(FALSE)),
            (CONFIG, UNSCOPED_BASE_SAFE, None),
        ]);
        let cs = without_delegates(&["1", "56", "999", "4663"]);
        let got = from_expected(Ok(cs.as_slice()), &|n, c| chain.answer(n, c));
        assert_eq!(
            got["base"],
            json!([
                row(MIGRATION, BASE_SAFE, None, json!(true)),
                row(MIGRATION, BASE_TIMELOCK, Some(NS), json!(false)),
                row(CONFIG, BASE_SAFE, None, Value::Null),
            ])
        );
        assert_eq!(got, build(&cs, &|n, c| chain.answer(n, c)));
        assert_eq!(chain.networks(), ["base", "base"]);
    }

    #[test]
    fn from_expected_on_a_failed_state_is_unavailable_and_reads_nothing() {
        for (body, why) in failures() {
            let e = expected::parse(&body).unwrap_err();
            let got = from_expected(Err(&e), &|_, _| {
                panic!("read on an unusable expected state")
            });
            assert_eq!(got, json!({ "unavailable": why }), "{body:.40}");
        }
    }
}
