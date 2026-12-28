//! Metadata-only SQLite storage for run events and GitHub webhook deliveries.

use crate::validate::ValidatedRunEvent;
use centinela_core::hash::sha256_hex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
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
    pub total_usd: f64,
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

const SCHEMA_SQL: &str = r#"
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS run_events (
    event_key TEXT PRIMARY KEY,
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

CREATE INDEX IF NOT EXISTS idx_run_events_repo_phase
    ON run_events (repository_id, owner_id, phase, kind);

CREATE TABLE IF NOT EXISTS run_findings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_key TEXT NOT NULL REFERENCES run_events(event_key) ON DELETE CASCADE,
    rule_id TEXT NOT NULL,
    severity TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    is_new INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_run_findings_rule
    ON run_findings (rule_id);

CREATE TABLE IF NOT EXISTS webhook_deliveries (
    delivery_id TEXT PRIMARY KEY,
    event TEXT NOT NULL,
    action TEXT,
    repository_id INTEGER,
    owner_id INTEGER,
    item_number INTEGER,
    received_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
"#;

impl Store {
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self { conn })
    }

    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self { conn })
    }

    pub fn ping(&self) -> Result<(), StorageError> {
        let val: i64 = self.conn.query_row("SELECT 1", [], |row| row.get(0))?;
        debug_assert_eq!(val, 1);
        Ok(())
    }

    /// Inserts a validated run event idempotently. Returns `(event_key, inserted_new)`.
    pub fn insert_run_event(
        &mut self,
        event: &ValidatedRunEvent,
        explicit_idempotency_key: Option<&str>,
    ) -> Result<(String, bool), StorageError> {
        let event_key = match explicit_idempotency_key
            .map(str::trim)
            .filter(|k| !k.is_empty() && k.len() <= 128)
        {
            Some(k) => sha256_hex(&format!("idem:{k}")),
            None => sha256_hex(&format!(
                "{}:{}:{}:{}:{}:{}:{}:{}",
                event.repository_id.unwrap_or(0),
                event.owner_id.unwrap_or(0),
                event.phase,
                event.kind,
                event.number,
                event.head_sha.as_deref().unwrap_or(""),
                event.at,
                event.outcome
            )),
        };

        let tx = self.conn.transaction()?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM run_events WHERE event_key = ?1",
                params![&event_key],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Ok((event_key, false));
        }

        let status_csv = event.status.join(",");
        tx.execute(
            r#"
            INSERT INTO run_events (
                event_key, phase, kind, at, duration_ms, repository_id, owner_id, number,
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
                ?30, ?31, ?32, ?33, ?34, ?35
            )
            "#,
            params![
                &event_key,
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
        Ok((event_key, true))
    }

    pub fn summarize_events(&self, filter: &SummaryFilter) -> Result<EventsSummary, StorageError> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT
                COUNT(*),
                COALESCE(SUM(approved), 0),
                COALESCE(SUM(duration_ms), 0),
                COALESCE(SUM(usage_usd), 0.0),
                COALESCE(SUM(usage_input), 0),
                COALESCE(SUM(usage_output), 0),
                COALESCE(SUM(blocking_count), 0),
                COALESCE(SUM(maintainer_count), 0),
                COALESCE(SUM(suggestion_count), 0),
                COALESCE(SUM(new_count), 0),
                COALESCE(SUM(resolved_count), 0)
            FROM run_events
            WHERE (?1 IS NULL OR repository_id = ?1)
              AND (?2 IS NULL OR owner_id = ?2)
              AND (?3 IS NULL OR phase = ?3)
              AND (?4 IS NULL OR kind = ?4)
            "#,
        )?;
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
        ): (i64, i64, i64, f64, i64, i64, i64, i64, i64, i64, i64) = stmt.query_row(
            params![
                filter.repository_id,
                filter.owner_id,
                filter.phase.as_deref(),
                filter.kind.as_deref(),
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                ))
            },
        )?;

        let mut by_phase = BTreeMap::new();
        {
            let mut ps = self.conn.prepare(
                r#"
                SELECT phase, COUNT(*) FROM run_events
                WHERE (?1 IS NULL OR repository_id = ?1)
                  AND (?2 IS NULL OR owner_id = ?2)
                  AND (?3 IS NULL OR phase = ?3)
                  AND (?4 IS NULL OR kind = ?4)
                GROUP BY phase
                "#,
            )?;
            let rows = ps.query_map(
                params![
                    filter.repository_id,
                    filter.owner_id,
                    filter.phase.as_deref(),
                    filter.kind.as_deref(),
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )?;
            for row in rows {
                let (k, v) = row?;
                by_phase.insert(k, v);
            }
        }

        let mut by_outcome = BTreeMap::new();
        {
            let mut os = self.conn.prepare(
                r#"
                SELECT outcome, COUNT(*) FROM run_events
                WHERE (?1 IS NULL OR repository_id = ?1)
                  AND (?2 IS NULL OR owner_id = ?2)
                  AND (?3 IS NULL OR phase = ?3)
                  AND (?4 IS NULL OR kind = ?4)
                GROUP BY outcome
                "#,
            )?;
            let rows = os.query_map(
                params![
                    filter.repository_id,
                    filter.owner_id,
                    filter.phase.as_deref(),
                    filter.kind.as_deref(),
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )?;
            for row in rows {
                let (k, v) = row?;
                by_outcome.insert(k, v);
            }
        }

        let mut top_rules = Vec::new();
        {
            let mut rs = self.conn.prepare(
                r#"
                SELECT f.rule_id, COUNT(*) AS cnt
                FROM run_findings f
                JOIN run_events e ON e.event_key = f.event_key
                WHERE (?1 IS NULL OR e.repository_id = ?1)
                  AND (?2 IS NULL OR e.owner_id = ?2)
                  AND (?3 IS NULL OR e.phase = ?3)
                  AND (?4 IS NULL OR e.kind = ?4)
                GROUP BY f.rule_id
                ORDER BY cnt DESC, f.rule_id ASC
                LIMIT 20
                "#,
            )?;
            let rows = rs.query_map(
                params![
                    filter.repository_id,
                    filter.owner_id,
                    filter.phase.as_deref(),
                    filter.kind.as_deref(),
                ],
                |row| {
                    Ok(RuleCount {
                        id: row.get(0)?,
                        count: row.get(1)?,
                    })
                },
            )?;
            for row in rows {
                top_rules.push(row?);
            }
        }

        let total_usd = format!("{raw_usd:.6}").parse::<f64>().unwrap_or(raw_usd);

        Ok(EventsSummary {
            total_runs,
            approved_runs,
            total_duration_ms,
            total_usd,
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
