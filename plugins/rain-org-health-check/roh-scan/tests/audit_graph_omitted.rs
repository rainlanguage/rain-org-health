//! health.json carries why the scan left the dependency graph out.
//!
//! The built binary scans a stand-in org: `gh` answers from a fixed table and
//! 404s everything else, and `curl` and `timeout` fail, so nothing reaches the
//! network.

use base64::Engine;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PARTIAL: &str =
    "a partial scan drops edges to unscanned repos, which would report falsely clear ground";

struct Org {
    dir: PathBuf,
}

impl Org {
    /// Each repo's name and the soldeer package its manifest names.
    fn new(name: &str, repos: &[(&str, &str)]) -> Org {
        let dir = std::env::temp_dir().join(format!("roh-scan-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let mut list = String::new();
        let mut arms = String::new();
        for (repo, package) in repos {
            let manifest = base64::engine::general_purpose::STANDARD.encode(format!(
                "[package]\nname = \"{package}\"\nversion = \"1.0.0\"\n"
            ));
            list.push_str(&format!("{repo}\\n"));
            arms.push_str(&format!(
                "  \"api repos/org/{repo} --jq .name\") printf '%s\\n' '{repo}'; exit 0;;\n  \
                 \"api repos/org/{repo}/contents/foundry.toml --jq .content\") printf '%s\\n' '{manifest}'; exit 0;;\n"
            ));
        }
        write_exe(
            &bin.join("gh"),
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n  \"repo list \"*) printf '{list}'; exit 0;;\n{arms}esac\n\
                 echo 'gh: Not Found (HTTP 404)' >&2\nexit 1\n"
            ),
        );
        write_exe(&bin.join("curl"), "#!/bin/sh\nexit 22\n");
        write_exe(&bin.join("timeout"), "#!/bin/sh\nexit 1\n");
        Org { dir }
    }

    /// The health.json a scan of `repos` (the whole org when empty) writes.
    fn scan(&self, repos: &[&str]) -> Value {
        let out = self.dir.join("health.json");
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let status = Command::new(env!("CARGO_BIN_EXE_roh-scan"))
            .arg("scan")
            .arg("--json")
            .arg(&out)
            .args(repos)
            .env("PATH", path)
            .env("ORGS", "org")
            .env("PAR", "1")
            .env_remove("ORG")
            .env_remove("JSON_OUT")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "scan exited {status}");
        serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap()
    }
}

impl Drop for Org {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn write_exe(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_partial_scan_omits_the_graph_and_says_why() {
    let org = Org::new("partial", &[("alpha", "pkg-a"), ("beta", "pkg-b")]);
    let doc = org.scan(&["alpha"]);
    assert_eq!(doc["auditGraph"], Value::Null);
    assert_eq!(doc["auditGraphOmitted"], json!(PARTIAL));
}

#[test]
fn a_package_two_repos_publish_omits_the_graph_and_names_both() {
    let org = Org::new("duplicate", &[("alpha", "dup-pkg"), ("beta", "dup-pkg")]);
    let doc = org.scan(&[]);
    assert_eq!(doc["auditGraph"], Value::Null);
    assert_eq!(
        doc["auditGraphOmitted"],
        json!(
            "package \"dup-pkg\" is published by alpha and beta — every edge for it would target an arbitrary one"
        )
    );
}

#[test]
fn a_graph_the_scan_trusts_is_written_with_no_omission() {
    let org = Org::new("whole", &[("alpha", "pkg-a"), ("beta", "pkg-b")]);
    let doc = org.scan(&[]);
    assert_eq!(doc.get("auditGraphOmitted"), Some(&Value::Null));
    let repos: Vec<&str> = doc["auditGraph"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["repo"].as_str().unwrap())
        .collect();
    assert_eq!(repos, ["alpha", "beta"]);
}
