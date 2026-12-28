//! Async GitHub Actions event-policy verifier over `GitHubClient`.

use crate::GitHubError;
use crate::client::{GitHubClient, RequestOptions, encode_uri_component};
use centinela_core::event_policy::{policy_covers_workflow, workflow_events};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const EVENT_POLICY_DOCS: &str =
    "https://github.com/centinela-dev/centinela#public-repositories-allow-pull_request_target";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventPolicyCheck {
    pub name: String,
    pub status: String,
    pub detail: String,
}

fn json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn policy_label(policy: &Value) -> String {
    let raw = policy
        .get("name")
        .and_then(|v| v.as_str().map(ToOwned::to_owned))
        .or_else(|| {
            policy.get("id").and_then(|v| {
                v.as_str()
                    .map(ToOwned::to_owned)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            })
        })
        .unwrap_or_default();
    json_quote(&raw)
}

fn http_failure_detail(err: &GitHubError) -> String {
    match err {
        GitHubError::Http { status, .. } => format!("GitHub answered HTTP {status}"),
        _ => "`gh api` failed".to_owned(),
    }
}

/// Checks whether a public repository's Actions event policies allow `pull_request_target`
/// and every other trigger used by `workflow_rel`.
pub async fn check_event_policy(
    client: &GitHubClient,
    workflow_rel: &str,
    workflow_text: &str,
) -> Option<EventPolicyCheck> {
    let name = "event-policy".to_owned();
    let events = workflow_events(workflow_text);
    if !events.iter().any(|e| e == "pull_request_target") {
        return None;
    }
    let see = format!("See {EVENT_POLICY_DOCS}");

    let meta = match client.repository().await {
        Ok(m) => m,
        Err(err) => {
            return Some(EventPolicyCheck {
                name,
                status: "warn".to_owned(),
                detail: format!(
                    "could not read the repository ({}; pass --repo owner/name), so whether GitHub blocks pull_request_target is unknown. {see}",
                    http_failure_detail(&err)
                ),
            });
        }
    };

    let repo = meta
        .get("full_name")
        .and_then(Value::as_str)
        .unwrap_or("the repository");
    let visibility = meta.get("visibility").and_then(Value::as_str);
    if visibility != Some("public") {
        return match visibility {
            Some(vis) => Some(EventPolicyCheck {
                name,
                status: "ok".to_owned(),
                detail: format!(
                    "{repo} is {vis}; GitHub blocks pull_request_target by default only in public repositories."
                ),
            }),
            None => Some(EventPolicyCheck {
                name,
                status: "warn".to_owned(),
                detail: format!(
                    "could not determine the visibility of {repo}, so whether GitHub blocks pull_request_target is unknown. {see}"
                ),
            }),
        };
    }

    let mut problems: Vec<String> = Vec::new();
    let mut allowed_by: Vec<String> = Vec::new();

    match client
        .request(
            Method::GET,
            "/{repo}/actions/policies?per_page=100",
            RequestOptions::default(),
        )
        .await
    {
        Err(err) => {
            problems.push(format!(
                "could not read the Actions policies of {repo} ({}; reading them needs admin access), so whether pull_request_target is allowed is unknown",
                http_failure_detail(&err)
            ));
        }
        Ok(res) => {
            let list = res.data;
            let Some(policies) = list.get("policies").and_then(Value::as_array) else {
                problems.push(format!(
                    "unexpected Actions policies response from {repo}, so whether pull_request_target is allowed is unknown"
                ));
                return Some(finish_event_policy(client, workflow_rel, &see, problems, allowed_by, repo).await);
            };
            if let Some(total) = list.get("total_count").and_then(Value::as_u64)
                && (total as usize) > policies.len()
            {
                problems.push(format!(
                    "read {} of {total} Actions policies, so whether another one restricts {workflow_rel} is unknown",
                    policies.len()
                ));
            }
            let mut unreadable: Vec<String> = Vec::new();
            for summary in policies
                .iter()
                .filter(|p| p.get("enforcement").and_then(Value::as_str) == Some("active"))
            {
                let policy = if summary.get("rules").and_then(Value::as_array).is_some() {
                    summary.clone()
                } else {
                    let id_str = summary
                        .get("id")
                        .and_then(|v| {
                            v.as_str()
                                .map(ToOwned::to_owned)
                                .or_else(|| v.as_i64().map(|n| n.to_string()))
                        })
                        .unwrap_or_default();
                    match client
                        .request(
                            Method::GET,
                            &format!(
                                "/{{repo}}/actions/policies/{}",
                                encode_uri_component(&id_str)
                            ),
                            RequestOptions::default(),
                        )
                        .await
                    {
                        Err(err) => {
                            unreadable.push(format!(
                                "{} ({})",
                                policy_label(summary),
                                http_failure_detail(&err)
                            ));
                            continue;
                        }
                        Ok(detail_res) => {
                            if !detail_res.data.is_object() {
                                unreadable
                                    .push(format!("{} (unexpected response)", policy_label(summary)));
                                continue;
                            }
                            detail_res.data
                        }
                    }
                };
                if !policy_covers_workflow(&policy, workflow_rel) {
                    continue;
                }
                let allow_lists: Vec<Vec<String>> = policy
                    .get("rules")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|r| {
                        r.get("type").and_then(Value::as_str) == Some("restrict_action_events")
                    })
                    .filter_map(|r| {
                        r.pointer("/parameters/allowed_events")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToOwned::to_owned)
                                    .collect::<Vec<_>>()
                            })
                    })
                    .collect();
                if allow_lists.is_empty() {
                    continue;
                }
                if allow_lists
                    .iter()
                    .all(|allowed| allowed.iter().any(|e| e == "pull_request_target"))
                {
                    allowed_by.push(policy_label(&policy));
                }
                let missing: Vec<String> = events
                    .iter()
                    .filter(|ev| {
                        allow_lists
                            .iter()
                            .any(|allowed| !allowed.iter().any(|a| a == *ev))
                    })
                    .map(|ev| format!("`{ev}`"))
                    .collect();
                if !missing.is_empty() {
                    problems.push(format!(
                        "policy {} does not list {}, so those runs of {workflow_rel} are blocked too (it must list every event the workflow uses)",
                        policy_label(&policy),
                        missing.join(", ")
                    ));
                }
            }
            if !unreadable.is_empty() {
                problems.push(format!("could not read policy {}", unreadable.join(", ")));
            } else if allowed_by.is_empty() {
                problems.push(format!(
                    "{repo} is public and no active Actions policy allows pull_request_target for {workflow_rel}, so GitHub blocks pull request reviews"
                ));
            }
        }
    }

    Some(finish_event_policy(client, workflow_rel, &see, problems, allowed_by, repo).await)
}

async fn finish_event_policy(
    client: &GitHubClient,
    workflow_rel: &str,
    see: &str,
    mut problems: Vec<String>,
    allowed_by: Vec<String>,
    repo: &str,
) -> EventPolicyCheck {
    let mut runs_note = String::new();
    let basename = workflow_rel.rsplit('/').next().unwrap_or(workflow_rel);
    match client
        .request(
            Method::GET,
            &format!(
                "/{{repo}}/actions/workflows/{}/runs?event=pull_request_target&per_page=20",
                encode_uri_component(basename)
            ),
            RequestOptions::default(),
        )
        .await
    {
        Ok(res) => {
            let latest = res
                .data
                .get("workflow_runs")
                .and_then(Value::as_array)
                .and_then(|runs| {
                    runs.iter()
                        .find(|r| r.get("status").and_then(Value::as_str) == Some("completed"))
                });
            if let Some(run) = latest
                && run.get("conclusion").and_then(Value::as_str) == Some("startup_failure")
            {
                let created = run
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let date: String = created.chars().take(10).collect();
                let when = format!(
                    "latest pull_request_target run ({date}) ended in startup_failure"
                );
                if !problems.is_empty() {
                    problems.push(format!("the {when}, which may mean GitHub blocked it"));
                } else {
                    runs_note = format!(
                        " The {when}; if GitHub blocked it, edit the pull request description to start a new run."
                    );
                }
            }
        }
        Err(GitHubError::Http { status: 404, .. }) => {}
        Err(err) => {
            runs_note = format!(" Recent runs not checked ({}).", http_failure_detail(&err));
        }
    }

    if !problems.is_empty() {
        return EventPolicyCheck {
            name: "event-policy".to_owned(),
            status: "warn".to_owned(),
            detail: format!("{}.{runs_note} {see}", problems.join("; ")),
        };
    }

    EventPolicyCheck {
        name: "event-policy".to_owned(),
        status: "ok".to_owned(),
        detail: format!(
            "{repo} is public and policy {} allows pull_request_target for {workflow_rel}.{runs_note} Organization policies were not checked.",
            allowed_by.join(", ")
        ),
    }
}
