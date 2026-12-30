//! Async GitHub REST + GraphQL client mirroring `src/lib/github.mjs`.

use crate::{GitHubError, RepoRef};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use regex::Regex;
use reqwest::Method;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;
use std::time::Duration;

pub const DEFAULT_API_BASE: &str = "https://api.github.com";

/// Percent-encodes a string matching JavaScript's `encodeURIComponent`.
pub fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unreserved {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0f));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

fn encode_path_segments(path: &str) -> String {
    path.split('/')
        .map(encode_uri_component)
        .collect::<Vec<_>>()
        .join("/")
}

fn next_link_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"<([^>]+)>;\s*rel="next""#).expect("valid link regex"))
}

/// Joins a thread's root comment with its latest replies so reply checks see recent notes
/// on threads longer than one page.
pub fn with_thread_comments(mut thread: Value) -> Value {
    let Some(obj) = thread.as_object_mut() else {
        return thread;
    };
    let root = obj.remove("root");
    let recent = obj.remove("recent");

    let first = root
        .as_ref()
        .and_then(|v| v.get("nodes"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .cloned();
    let first_id = first.as_ref().and_then(|c| c.get("databaseId")).cloned();

    let mut nodes: Vec<Value> = Vec::new();
    if let Some(f) = first {
        nodes.push(f);
    }
    if let Some(arr) = recent
        .as_ref()
        .and_then(|v| v.get("nodes"))
        .and_then(Value::as_array)
    {
        for item in arr {
            if first_id.is_some() && item.get("databaseId") == first_id.as_ref() {
                continue;
            }
            nodes.push(item.clone());
        }
    }
    obj.insert("comments".to_owned(), json!({ "nodes": nodes }));
    thread
}

#[derive(Debug, Clone, Default)]
pub struct RequestOptions<'a> {
    pub body: Option<Value>,
    pub accept: Option<&'a str>,
    pub allow: &'a [u16],
}

#[derive(Debug, Clone)]
pub struct ApiResponse {
    pub status: u16,
    pub data: Value,
    pub link: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GitHubClient {
    token: String,
    repo: RepoRef,
    status_context: String,
    api_base: String,
    http: reqwest::Client,
}

impl GitHubClient {
    pub fn new(
        token: impl Into<String>,
        repo: &str,
        status_context: impl Into<String>,
    ) -> Result<Self, GitHubError> {
        Self::with_base_url(token, repo, status_context, DEFAULT_API_BASE)
    }

    pub fn with_base_url(
        token: impl Into<String>,
        repo: &str,
        status_context: impl Into<String>,
        api_base: impl Into<String>,
    ) -> Result<Self, GitHubError> {
        let token = token.into();
        if token.is_empty() {
            return Err(GitHubError::MissingToken);
        }
        let repo = RepoRef::parse(repo)?;
        let api_base = api_base.into().trim_end_matches('/').to_owned();
        let http = reqwest::Client::builder()
            .build()
            .map_err(|e| GitHubError::Transport(e.to_string()))?;
        Ok(Self {
            token,
            repo,
            status_context: status_context.into(),
            api_base,
            http,
        })
    }

    pub fn repo(&self) -> &RepoRef {
        &self.repo
    }

    /// GitHub Enterprise Server has REST at `/api/v3` and GraphQL at `/api/graphql`.
    fn graphql_url(&self) -> String {
        let root = self.api_base.strip_suffix("/v3").unwrap_or(&self.api_base);
        format!("{root}/graphql")
    }

    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub async fn request(
        &self,
        method: Method,
        path: &str,
        opts: RequestOptions<'_>,
    ) -> Result<ApiResponse, GitHubError> {
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            path.to_owned()
        } else {
            let expanded = path.replace("{repo}", &format!("repos/{}", self.repo.full_name()));
            format!("{}{}", self.api_base, expanded)
        };

        let accept = opts.accept.unwrap_or("application/vnd.github+json");
        let mut req = self
            .http
            .request(method.clone(), &url)
            .header("authorization", format!("Bearer {}", self.token))
            .header("accept", accept)
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "centinela")
            .timeout(Duration::from_secs(20));

        if let Some(body) = opts.body {
            req = req
                .header("content-type", "application/json")
                .body(serde_json::to_string(&body).map_err(|e| GitHubError::Decode(e.to_string()))?);
        }

        let response = req
            .send()
            .await
            .map_err(|e| GitHubError::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let link = response
            .headers()
            .get("link")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);

        if opts.allow.contains(&status) {
            return Ok(ApiResponse {
                status,
                data: Value::Null,
                link: None,
            });
        }
        if !(200..300).contains(&status) {
            let text = response.text().await.unwrap_or_default();
            return Err(GitHubError::Http {
                method: method.as_str().to_owned(),
                url,
                status,
                body: text,
            });
        }

        let data = if status == 204 {
            Value::Null
        } else if accept.contains("raw") {
            Value::String(
                response
                    .text()
                    .await
                    .map_err(|e| GitHubError::Decode(e.to_string()))?,
            )
        } else {
            response
                .json::<Value>()
                .await
                .map_err(|e| GitHubError::Decode(e.to_string()))?
        };

        Ok(ApiResponse { status, data, link })
    }

    pub async fn paginate(&self, path: &str, limit: usize) -> Result<Vec<Value>, GitHubError> {
        let mut items: Vec<Value> = Vec::new();
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut next: Option<String> = Some(format!("{path}{sep}per_page=100"));

        while let Some(current) = next {
            if items.len() >= limit {
                break;
            }
            let res = self
                .request(Method::GET, &current, RequestOptions::default())
                .await?;
            if let Some(arr) = res.data.as_array() {
                items.extend(arr.iter().cloned());
            }
            next = res
                .link
                .as_deref()
                .and_then(|l| next_link_re().captures(l))
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().to_owned());
        }
        Ok(items)
    }

    pub async fn pull(&self, number: u64) -> Result<Value, GitHubError> {
        Ok(self
            .request(
                Method::GET,
                &format!("/{{repo}}/pulls/{number}"),
                RequestOptions::default(),
            )
            .await?
            .data)
    }

    pub async fn issue(&self, number: u64) -> Result<Value, GitHubError> {
        Ok(self
            .request(
                Method::GET,
                &format!("/{{repo}}/issues/{number}"),
                RequestOptions::default(),
            )
            .await?
            .data)
    }

    pub async fn pull_files(&self, number: u64) -> Result<Vec<Value>, GitHubError> {
        self.paginate(&format!("/{{repo}}/pulls/{number}/files"), 3000)
            .await
    }

    pub async fn pull_commits(&self, number: u64) -> Result<Vec<Value>, GitHubError> {
        self.paginate(&format!("/{{repo}}/pulls/{number}/commits"), 250)
            .await
    }

    pub async fn comments(&self, number: u64) -> Result<Vec<Value>, GitHubError> {
        self.paginate(&format!("/{{repo}}/issues/{number}/comments"), 3000)
            .await
    }

    pub async fn repo_issue_comments(
        &self,
        since: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>, GitHubError> {
        let mut path = "/{repo}/issues/comments?sort=created&direction=asc".to_owned();
        if let Some(s) = since.filter(|s| !s.is_empty()) {
            path.push_str("&since=");
            path.push_str(&encode_uri_component(s));
        }
        self.paginate(&path, limit).await
    }

    pub async fn review_comments(&self, number: u64) -> Result<Vec<Value>, GitHubError> {
        self.paginate(&format!("/{{repo}}/pulls/{number}/comments"), 3000)
            .await
    }

    pub async fn repo_review_comments(
        &self,
        since: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>, GitHubError> {
        let mut path = "/{repo}/pulls/comments?sort=updated&direction=desc".to_owned();
        if let Some(s) = since.filter(|s| !s.is_empty()) {
            path.push_str("&since=");
            path.push_str(&encode_uri_component(s));
        }
        self.paginate(&path, limit).await
    }

    pub async fn reviews(&self, number: u64) -> Result<Vec<Value>, GitHubError> {
        self.paginate(&format!("/{{repo}}/pulls/{number}/reviews"), 3000)
            .await
    }

    pub async fn create_review(&self, number: u64, review: Value) -> Result<ApiResponse, GitHubError> {
        self.request(
            Method::POST,
            &format!("/{{repo}}/pulls/{number}/reviews"),
            RequestOptions {
                body: Some(review),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn reply_to_review_comment(
        &self,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> Result<ApiResponse, GitHubError> {
        self.request(
            Method::POST,
            &format!("/{{repo}}/pulls/{number}/comments/{comment_id}/replies"),
            RequestOptions {
                body: Some(json!({ "body": body })),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn review_threads(&self, number: u64) -> Result<Vec<Value>, GitHubError> {
        let query = r#"query($owner: String!, $name: String!, $number: Int!) {
        repository(owner: $owner, name: $name) {
          pullRequest(number: $number) {
            reviewThreads(first: 100) {
              nodes {
                id
                isResolved
                isOutdated
                path
                line
                originalLine
                root: comments(first: 1) {
                  nodes { databaseId body url createdAt author { login } }
                }
                recent: comments(last: 10) {
                  nodes { databaseId body url createdAt author { login } }
                }
              }
            }
          }
        }
      }"#;
        let res = self
            .request(
                Method::POST,
                &self.graphql_url(),
                RequestOptions {
                    body: Some(json!({
                        "query": query,
                        "variables": {
                            "owner": self.repo.owner,
                            "name": self.repo.name,
                            "number": number,
                        }
                    })),
                    allow: &[403],
                    ..Default::default()
                },
            )
            .await?;
        let nodes = res
            .data
            .pointer("/data/repository/pullRequest/reviewThreads/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(nodes.into_iter().map(with_thread_comments).collect())
    }

    pub async fn resolve_review_thread(&self, thread_id: &str) -> Result<bool, GitHubError> {
        let mutation = r#"mutation($threadId: ID!) {
        resolveReviewThread(input: { threadId: $threadId }) { thread { isResolved } }
      }"#;
        let res = self
            .request(
                Method::POST,
                &self.graphql_url(),
                RequestOptions {
                    body: Some(json!({
                        "query": mutation,
                        "variables": { "threadId": thread_id }
                    })),
                    allow: &[403],
                    ..Default::default()
                },
            )
            .await?;
        if let Some(errors) = res.data.get("errors").and_then(Value::as_array)
            && !errors.is_empty()
        {
            let joined = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(GitHubError::GraphQl(joined));
        }
        Ok(res
            .data
            .pointer("/data/resolveReviewThread/thread/isResolved")
            .and_then(Value::as_bool)
            == Some(true))
    }

    pub async fn resolve_review_thread_for_comment(
        &self,
        number: u64,
        comment_id: u64,
    ) -> Result<bool, GitHubError> {
        let threads = self.review_threads(number).await?;
        let target = threads.iter().find(|t| {
            t.get("isResolved").and_then(Value::as_bool) != Some(true)
                && t.pointer("/comments/nodes")
                    .and_then(Value::as_array)
                    .is_some_and(|nodes| {
                        nodes
                            .iter()
                            .any(|c| c.get("databaseId").and_then(Value::as_u64) == Some(comment_id))
                    })
        });
        let Some(thread_id) = target.and_then(|t| t.get("id")).and_then(Value::as_str) else {
            return Ok(false);
        };
        self.resolve_review_thread(thread_id).await
    }

    pub async fn reactions(
        &self,
        comment_id: u64,
        review_comment: bool,
    ) -> Result<Vec<Value>, GitHubError> {
        let path = if review_comment {
            format!("/{{repo}}/pulls/comments/{comment_id}/reactions")
        } else {
            format!("/{{repo}}/issues/comments/{comment_id}/reactions")
        };
        self.paginate(&path, 100).await
    }

    pub async fn commit_tree(&self, sha: &str) -> Result<String, GitHubError> {
        let data = self
            .request(
                Method::GET,
                &format!("/{{repo}}/git/commits/{sha}"),
                RequestOptions::default(),
            )
            .await?
            .data;
        data.pointer("/tree/sha")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .ok_or_else(|| GitHubError::Decode("missing commit tree.sha".to_owned()))
    }

    pub async fn collaborator_permission(&self, login: &str) -> Result<Option<String>, GitHubError> {
        let res = self
            .request(
                Method::GET,
                &format!(
                    "/{{repo}}/collaborators/{}/permission",
                    encode_uri_component(login)
                ),
                RequestOptions {
                    allow: &[403, 404],
                    ..Default::default()
                },
            )
            .await?;
        Ok(res
            .data
            .get("permission")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned))
    }

    pub async fn repository(&self) -> Result<Value, GitHubError> {
        Ok(self
            .request(Method::GET, "/{repo}", RequestOptions::default())
            .await?
            .data)
    }

    pub async fn compare(&self, base: &str, head: &str) -> Result<Option<Value>, GitHubError> {
        let res = self
            .request(
                Method::GET,
                &format!(
                    "/{{repo}}/compare/{}...{}",
                    encode_uri_component(base),
                    encode_uri_component(head)
                ),
                RequestOptions {
                    allow: &[404],
                    ..Default::default()
                },
            )
            .await?;
        Ok(if res.data.is_null() {
            None
        } else {
            Some(res.data)
        })
    }

    pub async fn check_runs(&self, sha: &str) -> Result<Vec<Value>, GitHubError> {
        let res = self
            .request(
                Method::GET,
                &format!("/{{repo}}/commits/{sha}/check-runs?per_page=100"),
                RequestOptions {
                    allow: &[404, 422],
                    ..Default::default()
                },
            )
            .await?;
        Ok(res
            .data
            .get("check_runs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    pub async fn check_run_annotations(
        &self,
        check_run_id: u64,
        limit: usize,
    ) -> Result<Vec<Value>, GitHubError> {
        let res = self
            .request(
                Method::GET,
                &format!(
                    "/{{repo}}/check-runs/{check_run_id}/annotations?per_page={}",
                    limit.min(50)
                ),
                RequestOptions {
                    allow: &[403, 404, 422],
                    ..Default::default()
                },
            )
            .await?;
        Ok(res.data.as_array().cloned().unwrap_or_default())
    }

    pub async fn path_commits(
        &self,
        file_path: &str,
        git_ref: &str,
        limit: usize,
    ) -> Result<Vec<Value>, GitHubError> {
        let mut qs = vec![format!("per_page={}", limit.min(30))];
        if !file_path.is_empty() {
            qs.push(format!("path={}", encode_uri_component(file_path)));
        }
        if !git_ref.is_empty() {
            qs.push(format!("sha={}", encode_uri_component(git_ref)));
        }
        let res = self
            .request(
                Method::GET,
                &format!("/{{repo}}/commits?{}", qs.join("&")),
                RequestOptions {
                    allow: &[403, 404, 422],
                    ..Default::default()
                },
            )
            .await?;
        Ok(res.data.as_array().cloned().unwrap_or_default())
    }

    pub async fn open_pulls(&self, limit: usize) -> Result<Vec<Value>, GitHubError> {
        self.paginate(
            "/{repo}/pulls?state=open&sort=updated&direction=desc",
            limit,
        )
        .await
    }

    pub async fn closed_pulls(&self, limit: usize) -> Result<Vec<Value>, GitHubError> {
        self.paginate(
            "/{repo}/pulls?state=closed&sort=updated&direction=desc",
            limit,
        )
        .await
    }

    pub async fn tree(&self, git_ref: &str) -> Result<Vec<String>, GitHubError> {
        let data = self
            .request(
                Method::GET,
                &format!("/{{repo}}/git/trees/{git_ref}?recursive=1"),
                RequestOptions::default(),
            )
            .await?
            .data;
        Ok(data
            .get("tree")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|e| e.get("type").and_then(Value::as_str) == Some("blob"))
                    .filter_map(|e| e.get("path").and_then(Value::as_str).map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn list_dir(&self, dir_path: &str, git_ref: &str) -> Result<Vec<Value>, GitHubError> {
        let clean = dir_path.trim_matches('/');
        let suffix = if clean.is_empty() {
            String::new()
        } else {
            format!("/{}", encode_path_segments(clean))
        };
        let res = self
            .request(
                Method::GET,
                &format!("/{{repo}}/contents{suffix}?ref={git_ref}"),
                RequestOptions {
                    allow: &[404],
                    ..Default::default()
                },
            )
            .await?;
        let Some(arr) = res.data.as_array() else {
            return Ok(Vec::new());
        };
        Ok(arr
            .iter()
            .map(|entry| {
                json!({
                    "name": entry.get("name").cloned().unwrap_or(Value::Null),
                    "path": entry.get("path").cloned().unwrap_or(Value::Null),
                    "type": entry.get("type").cloned().unwrap_or(Value::Null),
                })
            })
            .collect())
    }

    /// Reads a raw file strictly at the supplied `git_ref` (e.g. `pr.base.sha`).
    pub async fn file_at(&self, path: &str, git_ref: &str) -> Result<Option<String>, GitHubError> {
        let encoded = encode_path_segments(path);
        let res = self
            .request(
                Method::GET,
                &format!("/{{repo}}/contents/{encoded}?ref={git_ref}"),
                RequestOptions {
                    accept: Some("application/vnd.github.raw+json"),
                    allow: &[404],
                    ..Default::default()
                },
            )
            .await?;
        Ok(res.data.as_str().map(ToOwned::to_owned))
    }

    pub async fn external_file_at(
        &self,
        owner_repo: &str,
        file_path: &str,
        git_ref: &str,
    ) -> Result<Option<String>, GitHubError> {
        self.external_file(owner_repo, file_path, git_ref, &[403, 404])
            .await
    }

    /// Errors unless the repository and ref can be read. GitHub also answers 404 for a private
    /// repository the token cannot see, so a missing file alone proves nothing.
    pub async fn check_external_ref(&self, owner_repo: &str, git_ref: &str) -> Result<(), GitHubError> {
        let parsed = RepoRef::parse(owner_repo)?;
        let url = format!(
            "{}/repos/{}/contents?ref={}",
            self.api_base,
            parsed.full_name(),
            encode_uri_component(git_ref)
        );
        self.request(Method::GET, &url, RequestOptions::default()).await?;
        Ok(())
    }

    /// Like `external_file_at`, but a denied read is an error and only a 404 is `None`.
    pub async fn external_file_to_update(
        &self,
        owner_repo: &str,
        file_path: &str,
        git_ref: &str,
    ) -> Result<Option<String>, GitHubError> {
        self.external_file(owner_repo, file_path, git_ref, &[404])
            .await
    }

    async fn external_file(
        &self,
        owner_repo: &str,
        file_path: &str,
        git_ref: &str,
        allow: &[u16],
    ) -> Result<Option<String>, GitHubError> {
        let Ok(parsed) = RepoRef::parse(owner_repo) else {
            return Ok(None);
        };
        let encoded = encode_path_segments(file_path);
        let res = self
            .request(
                Method::GET,
                &format!(
                    "{}/repos/{}/contents/{encoded}?ref={}",
                    self.api_base,
                    parsed.full_name(),
                    encode_uri_component(git_ref)
                ),
                RequestOptions {
                    accept: Some("application/vnd.github.raw+json"),
                    allow,
                    ..Default::default()
                },
            )
            .await?;
        Ok(res.data.as_str().map(ToOwned::to_owned))
    }

    pub async fn external_tree(
        &self,
        owner_repo: &str,
        git_ref: &str,
    ) -> Result<Vec<String>, GitHubError> {
        let Ok(parsed) = RepoRef::parse(owner_repo) else {
            return Ok(Vec::new());
        };
        let res = self
            .request(
                Method::GET,
                &format!(
                    "{}/repos/{}/git/trees/{}?recursive=1",
                    self.api_base,
                    parsed.full_name(),
                    encode_uri_component(git_ref)
                ),
                RequestOptions {
                    allow: &[403, 404],
                    ..Default::default()
                },
            )
            .await?;
        Ok(res
            .data
            .get("tree")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|e| e.get("type").and_then(Value::as_str) == Some("blob"))
                    .filter_map(|e| e.get("path").and_then(Value::as_str).map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn search_code(&self, query: &str, limit: usize) -> Result<Vec<Value>, GitHubError> {
        let q = format!("{query} repo:{}", self.repo.full_name());
        let res = self
            .request(
                Method::GET,
                &format!(
                    "{}/search/code?q={}&per_page={}",
                    self.api_base,
                    encode_uri_component(&q),
                    limit.min(20)
                ),
                RequestOptions {
                    allow: &[403, 422],
                    ..Default::default()
                },
            )
            .await?;
        Ok(res
            .data
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        json!({
                            "path": item.get("path").cloned().unwrap_or(Value::Null),
                            "sha": item.get("sha").cloned().unwrap_or(Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn search_issues(&self, query: &str, limit: usize) -> Result<Vec<Value>, GitHubError> {
        let q = format!("{query} repo:{}", self.repo.full_name());
        let res = self
            .request(
                Method::GET,
                &format!(
                    "{}/search/issues?q={}&per_page={}",
                    self.api_base,
                    encode_uri_component(&q),
                    limit.min(20)
                ),
                RequestOptions {
                    allow: &[403, 422],
                    ..Default::default()
                },
            )
            .await?;
        Ok(res
            .data
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        let pr = item.get("pull_request");
                        let merged_at = pr
                            .and_then(|p| p.get("merged_at"))
                            .filter(|v| !v.is_null())
                            .cloned()
                            .unwrap_or(Value::Null);
                        let body_slice: String = item
                            .get("body")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .chars()
                            .take(300)
                            .collect();
                        json!({
                            "number": item.get("number").cloned().unwrap_or(Value::Null),
                            "title": item.get("title").cloned().unwrap_or(Value::Null),
                            "state": item.get("state").cloned().unwrap_or(Value::Null),
                            "isPr": pr.is_some_and(|v| !v.is_null()),
                            "merged": !merged_at.is_null(),
                            "merged_at": merged_at,
                            "body": body_slice,
                            "url": item.get("html_url").cloned().unwrap_or(Value::Null),
                            "created_at": item.get("created_at").cloned().unwrap_or(Value::Null),
                            "closed_at": item.get("closed_at").cloned().unwrap_or(Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn upsert_repo_file(
        &self,
        target_repo: Option<&str>,
        file_path: &str,
        content: &str,
        branch: &str,
        message: &str,
    ) -> Result<ApiResponse, GitHubError> {
        let target = match target_repo {
            Some(r) => RepoRef::parse(r)?.full_name(),
            None => self.repo.full_name(),
        };
        let encoded = encode_path_segments(file_path);
        let existing = self
            .request(
                Method::GET,
                &format!(
                    "{}/repos/{target}/contents/{encoded}?ref={}",
                    self.api_base,
                    encode_uri_component(branch)
                ),
                RequestOptions {
                    allow: &[404],
                    ..Default::default()
                },
            )
            .await?;
        let mut body = Map::new();
        body.insert("message".to_owned(), json!(message));
        body.insert("content".to_owned(), json!(BASE64.encode(content.as_bytes())));
        body.insert("branch".to_owned(), json!(branch));
        if let Some(sha) = existing.data.get("sha").and_then(Value::as_str) {
            body.insert("sha".to_owned(), json!(sha));
        }
        self.request(
            Method::PUT,
            &format!("{}/repos/{target}/contents/{encoded}", self.api_base),
            RequestOptions {
                body: Some(Value::Object(body)),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn ensure_branch(
        &self,
        target_repo: Option<&str>,
        branch: &str,
        from: &str,
    ) -> Result<Value, GitHubError> {
        let target = match target_repo {
            Some(r) => RepoRef::parse(r)?.full_name(),
            None => self.repo.full_name(),
        };
        let existing = self
            .request(
                Method::GET,
                &format!(
                    "{}/repos/{target}/git/ref/heads/{}",
                    self.api_base,
                    encode_uri_component(branch)
                ),
                RequestOptions {
                    allow: &[404],
                    ..Default::default()
                },
            )
            .await?;
        if !existing.data.is_null() {
            return Ok(existing.data);
        }
        let base = self
            .request(
                Method::GET,
                &format!(
                    "{}/repos/{target}/git/ref/heads/{}",
                    self.api_base,
                    encode_uri_component(from)
                ),
                RequestOptions::default(),
            )
            .await?;
        let sha = base
            .data
            .pointer("/object/sha")
            .and_then(Value::as_str)
            .ok_or_else(|| GitHubError::Decode("missing base branch object.sha".to_owned()))?;
        Ok(self
            .request(
                Method::POST,
                &format!("{}/repos/{target}/git/refs", self.api_base),
                RequestOptions {
                    body: Some(json!({
                        "ref": format!("refs/heads/{branch}"),
                        "sha": sha,
                    })),
                    ..Default::default()
                },
            )
            .await?
            .data)
    }

    pub async fn open_or_update_pull(
        &self,
        target_repo: Option<&str>,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<Value, GitHubError> {
        let parsed = match target_repo {
            Some(r) => RepoRef::parse(r)?,
            None => self.repo.clone(),
        };
        let target = parsed.full_name();
        let existing = self
            .request(
                Method::GET,
                &format!(
                    "{}/repos/{target}/pulls?state=open&head={}",
                    self.api_base,
                    encode_uri_component(&format!("{}:{head}", parsed.owner))
                ),
                RequestOptions::default(),
            )
            .await?;
        if let Some(open_num) = existing
            .data
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|p| p.get("number"))
            .and_then(Value::as_u64)
        {
            return Ok(self
                .request(
                    Method::PATCH,
                    &format!("{}/repos/{target}/pulls/{open_num}", self.api_base),
                    RequestOptions {
                        body: Some(json!({ "title": title, "body": body })),
                        ..Default::default()
                    },
                )
                .await?
                .data);
        }
        Ok(self
            .request(
                Method::POST,
                &format!("{}/repos/{target}/pulls", self.api_base),
                RequestOptions {
                    body: Some(json!({
                        "title": title,
                        "body": body,
                        "head": head,
                        "base": base,
                    })),
                    ..Default::default()
                },
            )
            .await?
            .data)
    }

    pub async fn upsert_comment(
        &self,
        number: u64,
        existing_id: Option<u64>,
        body: &str,
    ) -> Result<ApiResponse, GitHubError> {
        if let Some(id) = existing_id {
            let patched = self
                .request(
                    Method::PATCH,
                    &format!("/{{repo}}/issues/comments/{id}"),
                    RequestOptions {
                        body: Some(json!({ "body": body })),
                        allow: &[403, 404],
                        ..Default::default()
                    },
                )
                .await?;
            if !patched.data.is_null() {
                return Ok(patched);
            }
        }
        self.comment(number, body).await
    }

    pub async fn open_items(&self) -> Result<Vec<Value>, GitHubError> {
        self.paginate("/{repo}/issues?state=open&sort=created&direction=desc", 100)
            .await
    }

    pub async fn timeline(&self, number: u64) -> Result<Vec<Value>, GitHubError> {
        self.paginate(&format!("/{{repo}}/issues/{number}/timeline"), 1000)
            .await
    }

    pub async fn waiting_on(&self, label: &str) -> Result<Vec<Value>, GitHubError> {
        self.paginate(
            &format!(
                "/{{repo}}/issues?state=open&labels={}",
                encode_uri_component(label)
            ),
            500,
        )
        .await
    }

    pub async fn react(&self, comment_id: u64, content: &str) -> Result<ApiResponse, GitHubError> {
        self.request(
            Method::POST,
            &format!("/{{repo}}/issues/comments/{comment_id}/reactions"),
            RequestOptions {
                body: Some(json!({ "content": content })),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn comment(&self, number: u64, body: &str) -> Result<ApiResponse, GitHubError> {
        self.request(
            Method::POST,
            &format!("/{{repo}}/issues/{number}/comments"),
            RequestOptions {
                body: Some(json!({ "body": body })),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn create_review_comment(
        &self,
        number: u64,
        body: Value,
    ) -> Result<ApiResponse, GitHubError> {
        self.request(
            Method::POST,
            &format!("/{{repo}}/pulls/{number}/comments"),
            RequestOptions {
                body: Some(body),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn close(
        &self,
        number: u64,
        is_pull: bool,
        reason: &str,
    ) -> Result<ApiResponse, GitHubError> {
        let body = if is_pull {
            json!({ "state": "closed" })
        } else {
            json!({ "state": "closed", "state_reason": reason })
        };
        self.request(
            Method::PATCH,
            &format!("/{{repo}}/issues/{number}"),
            RequestOptions {
                body: Some(body),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn set_status(
        &self,
        sha: &str,
        state: &str,
        description: &str,
    ) -> Result<ApiResponse, GitHubError> {
        let truncated: String = description.chars().take(140).collect();
        self.request(
            Method::POST,
            &format!("/{{repo}}/statuses/{sha}"),
            RequestOptions {
                body: Some(json!({
                    "state": state,
                    "context": self.status_context,
                    "description": truncated,
                })),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn ensure_label(&self, name: &str, color: &str) -> Result<ApiResponse, GitHubError> {
        self.request(
            Method::POST,
            "/{repo}/labels",
            RequestOptions {
                body: Some(json!({ "name": name, "color": color })),
                allow: &[422],
                ..Default::default()
            },
        )
        .await
    }

    pub async fn add_labels(
        &self,
        number: u64,
        labels: &[String],
    ) -> Result<ApiResponse, GitHubError> {
        self.request(
            Method::POST,
            &format!("/{{repo}}/issues/{number}/labels"),
            RequestOptions {
                body: Some(json!({ "labels": labels })),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn remove_label(&self, number: u64, name: &str) -> Result<ApiResponse, GitHubError> {
        self.request(
            Method::DELETE,
            &format!("/{{repo}}/issues/{number}/labels/{}", encode_uri_component(name)),
            RequestOptions {
                allow: &[404],
                ..Default::default()
            },
        )
        .await
    }
}
