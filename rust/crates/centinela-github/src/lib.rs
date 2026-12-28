//! GitHub REST/GraphQL client, Actions OIDC, Cloud reporter, and event-policy checks.

pub mod client;
pub mod cloud;
pub mod event_policy;
pub mod oidc;
pub mod registry;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GitHubError {
    #[error("centinela: a GitHub token is required")]
    MissingToken,
    #[error("centinela: invalid repository {0}")]
    InvalidRepo(String),
    #[error("centinela: {method} {url} failed with {status}: {body}")]
    Http {
        method: String,
        url: String,
        status: u16,
        body: String,
    },
    #[error("centinela: transport error: {0}")]
    Transport(String),
    #[error("centinela: decode error: {0}")]
    Decode(String),
    #[error("{0}")]
    GraphQl(String),
    #[error("{0}")]
    Oidc(String),
    #[error("{0}")]
    Cloud(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRef {
    pub owner: String,
    pub name: String,
}

impl RepoRef {
    /// Parses a strict `owner/name` repository identifier without path segments or whitespace.
    pub fn parse(input: &str) -> Result<Self, GitHubError> {
        let trimmed = input.trim();
        let mut parts = trimmed.split('/');
        let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(GitHubError::InvalidRepo(input.to_owned()));
        };
        let valid = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        if !valid(owner)
            || !valid(name)
            || owner == "."
            || owner == ".."
            || name == "."
            || name == ".."
        {
            return Err(GitHubError::InvalidRepo(input.to_owned()));
        }
        Ok(Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_repo_refs_and_rejects_traversal() {
        let repo = RepoRef::parse("centinela-dev/centinela").unwrap();
        assert_eq!(repo.owner, "centinela-dev");
        assert_eq!(repo.name, "centinela");
        assert_eq!(repo.full_name(), "centinela-dev/centinela");

        for bad in ["", "only-owner", "a/b/c", "../evil", "owner/..", "o w/n"] {
            assert!(RepoRef::parse(bad).is_err(), "expected error for {bad:?}");
        }
    }
}
