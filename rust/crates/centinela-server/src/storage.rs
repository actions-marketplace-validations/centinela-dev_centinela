//! Metadata-only SQLite storage for run events and GitHub webhook deliveries.

use crate::validate::ValidatedRunEvent;
use centinela_core::hash::sha256_hex;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, TransactionBehavior, params, params_from_iter};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Schema(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    Inserted,
    Duplicate,
    /// The key already belongs to an event with other content.
    Conflict,
}

#[derive(Debug, Default, Clone)]
pub struct SummaryFilter {
    pub repository_id: Option<i64>,
    pub owner_id: Option<i64>,
    pub phase: Option<String>,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryCounts {
    pub blocking: i64,
    pub maintainer: i64,
    pub suggestion: i64,
    pub new: i64,
    pub resolved: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleCount {
    pub id: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventsSummary {
    pub total_runs: i64,
    pub approved_runs: i64,
    pub total_duration_ms: i64,
    /// `None` when a run used a model without a known price, as in a run's own usage.
    pub total_usd: Option<f64>,
    pub unpriced_runs: i64,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub by_phase: BTreeMap<String, i64>,
    pub by_outcome: BTreeMap<String, i64>,
    pub counts: SummaryCounts,
    pub top_rules: Vec<RuleCount>,
}

#[derive(Debug, Clone)]
pub struct WebhookDelivery {
    pub delivery_id: String,
    pub event: String,
    pub action: Option<String>,
    pub repository_id: Option<i64>,
    pub owner_id: Option<i64>,
    pub item_number: Option<i64>,
}

pub struct Store {
    conn: Connection,
}

/// Written to `PRAGMA user_version`; raise it with every change to `SCHEMA_SQL`.
const SCHEMA_VERSION: i64 = 1;

const SCHEMA_SQL: &str = r#"
CREATE TABLE run_events (
    event_key TEXT PRIMARY KEY,
    content_sha256 TEXT NOT NULL,
    phase TEXT NOT NULL,
    kind TEXT NOT NULL,
    at TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    repository_id INTEGER,
    owner_id INTEGER,
    number INTEGER NOT NULL,
    head_sha TEXT,
    default_branch INTEGER,
    engine_version TEXT,
    engine_rules TEXT,
    author_first_time INTEGER NOT NULL,
    author_bot INTEGER NOT NULL,
    author_maintainer INTEGER NOT NULL,
    language TEXT,
    mode TEXT,
    profile TEXT,
    state TEXT,
    outcome TEXT NOT NULL,
    approved INTEGER NOT NULL,
    status_csv TEXT NOT NULL,
    blocking_count INTEGER NOT NULL,
    maintainer_count INTEGER NOT NULL,
    suggestion_count INTEGER NOT NULL,
    new_count INTEGER NOT NULL,
    resolved_count INTEGER NOT NULL,
    size_label TEXT,
    size_lines INTEGER,
    usage_input INTEGER,
    usage_output INTEGER,
    usage_cache_read INTEGER,
    usage_cache_write INTEGER,
    usage_usd REAL,
    usage_provider TEXT
);

CREATE INDEX idx_run_events_repo_phase
    ON run_events (repository_id, owner_id, phase, kind);

CREATE TABLE run_findings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_key TEXT NOT NULL REFERENCES run_events(event_key) ON DELETE CASCADE,
    rule_id TEXT NOT NULL,
    severity TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    is_new INTEGER NOT NULL
);

CREATE INDEX idx_run_findings_rule
    ON run_findings (rule_id);

CREATE INDEX idx_run_findings_event_rule
    ON run_findings (event_key, rule_id);

CREATE TABLE webhook_deliveries (
    delivery_id TEXT PRIMARY KEY,
    event TEXT NOT NULL,
    action TEXT,
    repository_id INTEGER,
    owner_id INTEGER,
    item_number INTEGER,
    received_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
"#;

/// Creates the tables in an empty database and refuses one this version did not write.
fn init_schema(conn: &mut Connection) -> Result<(), StorageError> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    let objects: i64 = tx.query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row.get(0))?;
    if version != 0 || objects > 0 {
        return Err(StorageError::Schema(format!(
            "the database has schema version {version}, not {SCHEMA_VERSION}; use another CENTINELA_DB_PATH or move the file away"
        )));
    }
    tx.execute_batch(SCHEMA_SQL)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(())
}

impl Store {
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let mut conn = Connection::open_in_memory()?;
        init_schema(&mut conn)?;
        Ok(Self { conn })
    }

    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        init_schema(&mut conn)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Ok(Self { conn })
    }

    pub fn ping(&self) -> Result<(), StorageError> {
        let val: i64 = self.conn.query_row("SELECT 1", [], |row| row.get(0))?;
        debug_assert_eq!(val, 1);
        Ok(())
    }

    /// Inserts a validated run event idempotently. An explicit key only identifies events of its own
    /// repository; without one, the event's content is the key.
    pub fn insert_run_event(
        &mut self,
        event: &ValidatedRunEvent,
        explicit_idempotency_key: Option<&str>,
    ) -> Result<(String, InsertOutcome), StorageError> {
        let content_sha256 = sha256_hex(&serde_json::to_string(event)?);
        let event_key = match explicit_idempotency_key {
            Some(k) => sha256_hex(&format!(
                "idem:{}:{}:{k}",
                event.owner_id.unwrap_or(0),
                event.repository_id.unwrap_or(0)
            )),
            None => content_sha256.clone(),
        };

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let status_csv = event.status.join(",");
        let inserted_rows = tx.execute(
            r#"
            INSERT OR IGNORE INTO run_events (
                event_key, content_sha256, phase, kind, at, duration_ms, repository_id, owner_id, number,
                head_sha, default_branch, engine_version, engine_rules,
                author_first_time, author_bot, author_maintainer,
                language, mode, profile, state, outcome, approved, status_csv,
                blocking_count, maintainer_count, suggestion_count, new_count, resolved_count,
                size_label, size_lines,
                usage_input, usage_output, usage_cache_read, usage_cache_write, usage_usd, usage_provider
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12,
                ?13, ?14, ?15,
                ?16, ?17, ?18, ?19, ?20, ?21, ?22,
                ?23, ?24, ?25, ?26, ?27,
                ?28, ?29,
                ?30, ?31, ?32, ?33, ?34, ?35, ?36
            )
            "#,
            params![
                &event_key,
                &content_sha256,
                &event.phase,
                &event.kind,
                &event.at,
                event.duration_ms,
                event.repository_id,
                event.owner_id,
                event.number,
                &event.head_sha,
                event.default_branch.map(i64::from),
                &event.engine_version,
                &event.engine_rules,
                i64::from(event.author_first_time),
                i64::from(event.author_bot),
                i64::from(event.author_maintainer),
                &event.language,
                &event.mode,
                &event.profile,
                &event.state,
                &event.outcome,
                i64::from(event.approved),
                &status_csv,
                event.blocking_count,
                event.maintainer_count,
                event.suggestion_count,
                event.new_count,
                event.resolved_count,
                &event.size_label,
                event.size_lines,
                event.usage_input,
                event.usage_output,
                event.usage_cache_read,
                event.usage_cache_write,
                event.usage_usd,
                &event.usage_provider,
            ],
        )?;
        if inserted_rows == 0 {
            let stored: String = tx.query_row(
                "SELECT content_sha256 FROM run_events WHERE event_key = ?1",
                [&event_key],
                |row| row.get(0),
            )?;
            let outcome = if stored == content_sha256 {
                InsertOutcome::Duplicate
            } else {
                InsertOutcome::Conflict
            };
            return Ok((event_key, outcome));
        }

        {
            let mut stmt = tx.prepare(
                "INSERT INTO run_findings (event_key, rule_id, severity, fingerprint, is_new) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for finding in &event.findings {
                stmt.execute(params![
                    &event_key,
                    &finding.id,
                    &finding.severity,
                    &finding.fingerprint,
                    i64::from(finding.is_new),
                ])?;
            }
        }

        tx.commit()?;
        Ok((event_key, InsertOutcome::Inserted))
    }

    pub fn summarize_events(&self, filter: &SummaryFilter) -> Result<EventsSummary, StorageError> {
        let (where_clause, filter_params) = build_summary_where(filter, "");
        let (join_where_clause, join_params) = build_summary_where(filter, "e.");

        // Read all four aggregates in one transaction snapshot so totals stay mutually consistent.
        let tx = self.conn.unchecked_transaction()?;

        let totals_sql = format!(
            r#"
            SELECT
                COUNT(*),
                TOTAL(approved),
                TOTAL(duration_ms),
                TOTAL(usage_usd),
                TOTAL(usage_input),
                TOTAL(usage_output),
                TOTAL(blocking_count),
                TOTAL(maintainer_count),
                TOTAL(suggestion_count),
                TOTAL(new_count),
                TOTAL(resolved_count),
                TOTAL(usage_input IS NOT NULL AND usage_usd IS NULL)
            FROM run_events
            {where_clause}
            "#
        );
        let (
            total_runs,
            approved_runs,
            total_duration_ms,
            raw_usd,
            total_input_tokens,
            total_output_tokens,
            blocking,
            maintainer,
            suggestion,
            new,
            resolved,
            unpriced_runs,
        ): (i64, i64, i64, f64, i64, i64, i64, i64, i64, i64, i64, i64) = {
            let mut stmt = tx.prepare(&totals_sql)?;
            stmt.query_row(params_from_iter(filter_params.iter()), |row| {
                Ok((
                    row.get(0)?,
                    saturating_total_i64(row.get::<_, f64>(1)?),
                    saturating_total_i64(row.get::<_, f64>(2)?),
                    row.get(3)?,
                    saturating_total_i64(row.get::<_, f64>(4)?),
                    saturating_total_i64(row.get::<_, f64>(5)?),
                    saturating_total_i64(row.get::<_, f64>(6)?),
                    saturating_total_i64(row.get::<_, f64>(7)?),
                    saturating_total_i64(row.get::<_, f64>(8)?),
                    saturating_total_i64(row.get::<_, f64>(9)?),
                    saturating_total_i64(row.get::<_, f64>(10)?),
                    saturating_total_i64(row.get::<_, f64>(11)?),
                ))
            })?
        };

        let mut by_phase = BTreeMap::new();
        {
            let sql = format!("SELECT phase, COUNT(*) FROM run_events {where_clause} GROUP BY phase");
            let mut ps = tx.prepare(&sql)?;
            let rows = ps.query_map(params_from_iter(filter_params.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (k, v) = row?;
                by_phase.insert(k, v);
            }
        }

        let mut by_outcome = BTreeMap::new();
        {
            let sql = format!(
                "SELECT outcome, COUNT(*) FROM run_events {where_clause} GROUP BY outcome"
            );
            let mut os = tx.prepare(&sql)?;
            let rows = os.query_map(params_from_iter(filter_params.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (k, v) = row?;
                by_outcome.insert(k, v);
            }
        }

        let mut top_rules = Vec::new();
        {
            let sql = format!(
                r#"
                SELECT f.rule_id, COUNT(*) AS cnt
                FROM run_events e
                JOIN run_findings f ON f.event_key = e.event_key
                {join_where_clause}
                GROUP BY f.rule_id
                ORDER BY cnt DESC, f.rule_id ASC
                LIMIT 20
                "#
            );
            let mut rs = tx.prepare(&sql)?;
            let rows = rs.query_map(params_from_iter(join_params.iter()), |row| {
                Ok(RuleCount {
                    id: row.get(0)?,
                    count: row.get(1)?,
                })
            })?;
            for row in rows {
                top_rules.push(row?);
            }
        }

        tx.commit()?;

        let total_usd = (unpriced_runs == 0).then(|| sanitize_total_usd(raw_usd));

        Ok(EventsSummary {
            total_runs,
            approved_runs,
            total_duration_ms,
            total_usd,
            unpriced_runs,
            total_input_tokens,
            total_output_tokens,
            by_phase,
            by_outcome,
            counts: SummaryCounts {
                blocking,
                maintainer,
                suggestion,
                new,
                resolved,
            },
            top_rules,
        })
    }

    /// Records a GitHub webhook delivery idempotently. Returns `true` when newly inserted.
    pub fn record_webhook_delivery(&self, delivery: &WebhookDelivery) -> Result<bool, StorageError> {
        let changed = self.conn.execute(
            r#"
            INSERT OR IGNORE INTO webhook_deliveries (
                delivery_id, event, action, repository_id, owner_id, item_number
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            "#,
            params![
                &delivery.delivery_id,
                &delivery.event,
                &delivery.action,
                delivery.repository_id,
                delivery.owner_id,
                delivery.item_number,
            ],
        )?;
        Ok(changed > 0)
    }
}

fn build_summary_where(filter: &SummaryFilter, alias: &str) -> (String, Vec<SqlValue>) {
    let mut clauses = Vec::new();
    let mut values = Vec::new();

    if let Some(repo_id) = filter.repository_id {
        values.push(SqlValue::Integer(repo_id));
        clauses.push(format!("{alias}repository_id = ?{}", values.len()));
    }
    if let Some(owner_id) = filter.owner_id {
        values.push(SqlValue::Integer(owner_id));
        clauses.push(format!("{alias}owner_id = ?{}", values.len()));
    }
    if let Some(ref phase) = filter.phase {
        values.push(SqlValue::Text(phase.clone()));
        clauses.push(format!("{alias}phase = ?{}", values.len()));
    }
    if let Some(ref kind) = filter.kind {
        values.push(SqlValue::Text(kind.clone()));
        clauses.push(format!("{alias}kind = ?{}", values.len()));
    }

    if clauses.is_empty() {
        (String::new(), values)
    } else {
        (format!("WHERE {}", clauses.join(" AND ")), values)
    }
}

fn saturating_total_i64(value: f64) -> i64 {
    if !value.is_finite() || value <= 0.0 {
        if value.is_sign_positive() && value.is_infinite() {
            return i64::MAX;
        }
        return 0;
    }
    if value >= i64::MAX as f64 {
        i64::MAX
    } else {
        value.round() as i64
    }
}

fn sanitize_total_usd(raw: f64) -> f64 {
    if !raw.is_finite() {
        return if raw.is_sign_positive() { f64::MAX } else { 0.0 };
    }
    if raw < 1e15 {
        format!("{raw:.6}").parse::<f64>().unwrap_or(raw)
    } else {
        raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_queries_use_repo_and_findings_indexes() {
        let store = Store::open_in_memory().unwrap();
        let filter = SummaryFilter {
            repository_id: Some(1001),
            ..Default::default()
        };
        let (where_clause, params) = build_summary_where(&filter, "");
        let (join_where, join_params) = build_summary_where(&filter, "e.");

        let explain = |sql: &str, vals: &[SqlValue]| -> Vec<String> {
            let mut stmt = store.conn.prepare(sql).unwrap();
            stmt.query_map(params_from_iter(vals.iter()), |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };

        let events_plan = explain(
            &format!("EXPLAIN QUERY PLAN SELECT COUNT(*) FROM run_events {where_clause}"),
            &params,
        );
        assert!(
            events_plan
                .iter()
                .any(|line| line.contains("idx_run_events_repo_phase")),
            "expected idx_run_events_repo_phase in plan: {events_plan:?}"
        );

        let rules_plan = explain(
            &format!(
                "EXPLAIN QUERY PLAN SELECT f.rule_id, COUNT(*) FROM run_events e JOIN run_findings f ON f.event_key = e.event_key {join_where} GROUP BY f.rule_id"
            ),
            &join_params,
        );
        assert!(
            rules_plan
                .iter()
                .any(|line| line.contains("idx_run_findings_event_rule")),
            "expected idx_run_findings_event_rule in plan: {rules_plan:?}"
        );
    }
    #[test]
    fn a_database_from_another_schema_is_refused_and_left_alone() {
        let dir = std::env::temp_dir().join(format!("centinela-schema-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, sql) in [
            ("old.db", "CREATE TABLE run_events (event_key TEXT PRIMARY KEY);"),
            ("newer.db", "PRAGMA user_version = 99;"),
        ] {
            let path = dir.join(name);
            Connection::open(&path).unwrap().execute_batch(sql).unwrap();
            let before = std::fs::read(&path).unwrap();
            let err = Store::open_file(&path).err().expect(name).to_string();
            assert!(err.contains("schema version"), "{name}: {err}");
            assert_eq!(std::fs::read(&path).unwrap(), before, "{name}");
        }

        let path = dir.join("ours.db");
        Store::open_file(&path).unwrap();
        Store::open_file(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
