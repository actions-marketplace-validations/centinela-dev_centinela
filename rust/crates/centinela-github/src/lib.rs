//! GitHub REST/GraphQL boundary types for Centinela (HTTP transport lands in Wave 3).

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GitHubError {
    #[error("invalid repository reference {0:?}: expected owner/name")]
    InvalidRepo(String),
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
        if !valid(owner) || !valid(name) || owner == "." || owner == ".." || name == "." || name == ".." {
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
