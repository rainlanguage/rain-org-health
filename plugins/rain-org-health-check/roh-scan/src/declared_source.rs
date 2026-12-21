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
