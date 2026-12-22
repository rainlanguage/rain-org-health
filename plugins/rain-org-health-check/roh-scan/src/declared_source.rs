//! The expected-state files a repo publishes under `expected-state/` on its default branch.

use crate::declared::{self, DeclaredError, DeclaredState};
use crate::{gh_contents_entries, gh_raw_file, scan_repos, ContentsListing, FetchOutcome, GhApi};

pub const EXPECTED_STATE_DIR: &str = "expected-state";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclaredFileError {
    DirectoryUnlisted,
    FileMissing,
    FileUnfetched,
    Unparsed(DeclaredError),
}

impl std::fmt::Display for DeclaredFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeclaredFileError::DirectoryUnlisted => {
                write!(f, "the expected-state directory could not be listed")
            }
            DeclaredFileError::FileMissing => {
                write!(f, "the expected-state file was listed but is not there")
            }
            DeclaredFileError::FileUnfetched => {
                write!(f, "the expected-state file could not be fetched")
            }
            DeclaredFileError::Unparsed(error) => write!(f, "{error}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredFile {
    pub org: String,
    pub repo: String,
    pub path: String,
    pub state: Result<DeclaredState, DeclaredFileError>,
}

fn is_chain_file(name: &str) -> bool {
    name.strip_suffix(".json")
        .is_some_and(|stem| !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn repo_files<F: GhApi>(gh: &F, org: &str, repo: &str) -> Vec<DeclaredFile> {
    let file = |path: &str, state: Result<DeclaredState, DeclaredFileError>| DeclaredFile {
        org: org.to_string(),
        repo: repo.to_string(),
        path: path.to_string(),
        state,
    };
    match gh_contents_entries(gh, org, repo, EXPECTED_STATE_DIR) {
        ContentsListing::NotFound => Vec::new(),
        ContentsListing::Failed => {
            vec![file(
                EXPECTED_STATE_DIR,
                Err(DeclaredFileError::DirectoryUnlisted),
            )]
        }
        ContentsListing::Found(entries) => entries
            .iter()
            .filter(|(kind, _, name)| kind == "file" && is_chain_file(name))
            .map(|(_, path, _)| {
                let state = match gh_raw_file(gh, org, repo, path) {
                    FetchOutcome::Found(body) => {
                        declared::parse(&body).map_err(DeclaredFileError::Unparsed)
                    }
                    FetchOutcome::NotFound => Err(DeclaredFileError::FileMissing),
                    FetchOutcome::Failed => Err(DeclaredFileError::FileUnfetched),
                };
                file(path, state)
            })
            .collect(),
    }
}

pub(crate) fn discover<F: GhApi>(
    gh: &F,
    repos: &[(String, String)],
    par: usize,
) -> Vec<DeclaredFile> {
    scan_repos(repos.to_vec(), par, |(org, repo)| repo_files(gh, org, repo))
        .into_iter()
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_RESOURCES: &str = concat!(
        r#"{"chainId":8453,"rootSafe":"0xfd0732Dc9E303f09fCEf3a7388Ad10A83459Ec99","#,
        r#""resources":[]}"#
    );

    struct ScriptedGh(Vec<(&'static str, FetchOutcome)>);

    impl GhApi for ScriptedGh {
        fn api_jq(&self, args: &[&str]) -> FetchOutcome {
            let asked = args.iter().find(|arg| arg.starts_with("repos/")).unwrap();
            let scripted = self.0.iter().find(|(path, _)| path == asked);
            scripted
                .unwrap_or_else(|| panic!("unscripted fetch of {asked}"))
                .1
                .clone()
        }
    }

    fn found(body: &str) -> FetchOutcome {
        FetchOutcome::Found(body.to_string())
    }

    fn declared_file(
        repo: &str,
        path: &str,
        state: Result<DeclaredState, DeclaredFileError>,
    ) -> DeclaredFile {
        DeclaredFile {
            org: "some-org".to_string(),
            repo: repo.to_string(),
            path: path.to_string(),
            state,
        }
    }

    #[test]
    fn a_chain_file_is_named_by_decimal_digits_and_json() {
        for name in ["8453.json", "1.json", "0.json", "00042.json"] {
            assert!(is_chain_file(name), "{name}");
        }
        for name in [
            ".json",
            "8453",
            "8453.JSON",
            "8453.json.bak",
            "base.json",
            "0x2105.json",
            "8453 .json",
            "-1.json",
            "84.53.json",
            "",
        ] {
            assert!(!is_chain_file(name), "{name}");
        }
    }

    #[test]
    fn a_repo_without_the_directory_declares_nothing() {
        let gh = ScriptedGh(vec![(
            "repos/some-org/some.repo/contents/expected-state",
            FetchOutcome::NotFound,
        )]);
        assert_eq!(repo_files(&gh, "some-org", "some.repo"), Vec::new());
    }

    #[test]
    fn a_directory_that_could_not_be_listed_is_one_entry_with_that_error() {
        let gh = ScriptedGh(vec![(
            "repos/some-org/some.repo/contents/expected-state",
            FetchOutcome::Failed,
        )]);
        assert_eq!(
            repo_files(&gh, "some-org", "some.repo"),
            vec![declared_file(
                "some.repo",
                "expected-state",
                Err(DeclaredFileError::DirectoryUnlisted)
            )]
        );
    }

    #[test]
    fn every_listed_chain_file_is_an_entry_and_nothing_else_is_fetched() {
        let listing = [
            "dir\texpected-state/5.json\t5.json",
            "file\texpected-state/README.md\tREADME.md",
            "file\texpected-state/base.json\tbase.json",
            "file\texpected-state/8453.json\t8453.json",
            "file\texpected-state/1.json\t1.json",
            "file\texpected-state/999.json\t999.json",
            "file\texpected-state/14.json\t14.json",
            "file\texpected-state/146.json\t146.json",
        ]
        .join("\n");
        let gh = ScriptedGh(vec![
            (
                "repos/some-org/some.repo/contents/expected-state",
                found(&listing),
            ),
            (
                "repos/some-org/some.repo/contents/expected-state/8453.json",
                found(NO_RESOURCES),
            ),
            (
                "repos/some-org/some.repo/contents/expected-state/1.json",
                FetchOutcome::NotFound,
            ),
            (
                "repos/some-org/some.repo/contents/expected-state/999.json",
                FetchOutcome::Failed,
            ),
            (
                "repos/some-org/some.repo/contents/expected-state/14.json",
                found("{\"chainId\":"),
            ),
            (
                "repos/some-org/some.repo/contents/expected-state/146.json",
                found(""),
            ),
        ]);
        assert_eq!(
            repo_files(&gh, "some-org", "some.repo"),
            vec![
                declared_file(
                    "some.repo",
                    "expected-state/8453.json",
                    Ok(declared::parse(NO_RESOURCES).unwrap())
                ),
                declared_file(
                    "some.repo",
                    "expected-state/1.json",
                    Err(DeclaredFileError::FileMissing)
                ),
                declared_file(
                    "some.repo",
                    "expected-state/999.json",
                    Err(DeclaredFileError::FileUnfetched)
                ),
                declared_file(
                    "some.repo",
                    "expected-state/14.json",
                    Err(DeclaredFileError::Unparsed(DeclaredError::NotJson))
                ),
                declared_file(
                    "some.repo",
                    "expected-state/146.json",
                    Err(DeclaredFileError::Unparsed(DeclaredError::Empty))
                ),
            ]
        );
    }

    #[test]
    fn an_empty_directory_declares_nothing() {
        let gh = ScriptedGh(vec![(
            "repos/some-org/some.repo/contents/expected-state",
            found(""),
        )]);
        assert_eq!(repo_files(&gh, "some-org", "some.repo"), Vec::new());
    }

    #[test]
    fn discovery_collects_the_files_of_every_repo() {
        let gh = ScriptedGh(vec![
            (
                "repos/some-org/declares/contents/expected-state",
                found("file\texpected-state/8453.json\t8453.json"),
            ),
            (
                "repos/some-org/declares/contents/expected-state/8453.json",
                found(NO_RESOURCES),
            ),
            (
                "repos/some-org/silent/contents/expected-state",
                FetchOutcome::NotFound,
            ),
            (
                "repos/some-org/unlisted/contents/expected-state",
                FetchOutcome::Failed,
            ),
        ]);
        let repos: Vec<(String, String)> = ["declares", "silent", "unlisted"]
            .iter()
            .map(|repo| ("some-org".to_string(), repo.to_string()))
            .collect();
        let mut files = discover(&gh, &repos, 2);
        files.sort_by(|a, b| a.repo.cmp(&b.repo));
        assert_eq!(
            files,
            vec![
                declared_file(
                    "declares",
                    "expected-state/8453.json",
                    Ok(declared::parse(NO_RESOURCES).unwrap())
                ),
                declared_file(
                    "unlisted",
                    "expected-state",
                    Err(DeclaredFileError::DirectoryUnlisted)
                ),
            ]
        );
    }
}
