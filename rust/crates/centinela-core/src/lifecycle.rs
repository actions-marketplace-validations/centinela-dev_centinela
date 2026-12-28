//! Quiet-period lifecycle reminders and optional polite closing matching `src/lib/lifecycle.mjs`.

use crate::time_util::parse_iso8601_ms;
use serde_json::Value;

pub const REMINDER: &str = "<!-- centinela-reminder -->";
pub const CLOSED: &str = "<!-- centinela-closed -->";
pub const DAY_MS: i64 = 86_400_000;

/// Latest activity timestamp (epoch ms) from item creation, commits, author comments, or reopens.
pub fn last_activity(created: &str, author: &str, timeline: &[Value]) -> i64 {
    let mut latest = parse_iso8601_ms(created).unwrap_or(0);
    for event in timeline {
        let ev_type = event.get("event").and_then(Value::as_str).unwrap_or("");
        let actor = event
            .pointer("/actor/login")
            .and_then(Value::as_str)
            .or_else(|| event.pointer("/user/login").and_then(Value::as_str));
        let at = if ev_type == "committed" {
            event.pointer("/committer/date").and_then(Value::as_str)
        } else if actor == Some(author) || ev_type == "reopened" {
            event
                .get("created_at")
                .and_then(Value::as_str)
                .or_else(|| event.get("submitted_at").and_then(Value::as_str))
        } else {
            None
        };
        if let Some(ts) = at.and_then(parse_iso8601_ms)
            && ts > latest
        {
            latest = ts;
        }
    }
    latest
}

/// Decides `"remind"`, `"close"`, or `None` for an item waiting on its author.
pub fn lifecycle_action(
    now_ms: i64,
    activity_ms: i64,
    reminder_at_ms: Option<i64>,
    remind_after_days: u64,
    close_after_days: u64,
) -> Option<&'static str> {
    if remind_after_days == 0 {
        return None;
    }
    let remind_ms = (remind_after_days as i64) * DAY_MS;
    match reminder_at_ms {
        None => (now_ms - activity_ms >= remind_ms).then_some("remind"),
        Some(r) if r < activity_ms => (now_ms - activity_ms >= remind_ms).then_some("remind"),
        Some(r) => {
            let close_ms = (close_after_days as i64) * DAY_MS;
            (close_after_days > 0 && now_ms - r >= close_ms).then_some("close")
        }
    }
}

/// Returns the newest Centinela reminder timestamp from the timeline, or `None`.
pub fn reminder_at(timeline: &[Value], bot_login: Option<&str>) -> Option<i64> {
    let mut newest: Option<i64> = None;
    for event in timeline {
        if event.get("event").and_then(Value::as_str) != Some("commented") {
            continue;
        }
        let actor = event
            .pointer("/actor/login")
            .and_then(Value::as_str)
            .or_else(|| event.pointer("/user/login").and_then(Value::as_str));
        if let Some(expected) = bot_login
            && actor != Some(expected)
        {
            continue;
        }
        let body = event.get("body").and_then(Value::as_str).unwrap_or("");
        if !body.starts_with(REMINDER) {
            continue;
        }
        if let Some(ts) = event
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_iso8601_ms)
        {
            newest = Some(newest.map_or(ts, |prev| prev.max(ts)));
        }
    }
    newest
}

pub fn lifecycle_comment(
    action: &str,
    language: &str,
    author: &str,
    days: i64,
    close_after_days: u64,
    formality: &str,
) -> String {
    let marker = if action == "close" { CLOSED } else { REMINDER };
    let body = match (language == "es", formality == "tu", action) {
        (false, _, "close") => format!(
            "Closing this after {days} days without activity. Thanks for your time, @{author}! If you pick it back up, comment here and a maintainer will reopen it."
        ),
        (false, _, _) => {
            let suffix = if close_after_days > 0 {
                format!(
                    " Without activity in {close_after_days} days it will be closed, and you can always pick it up again."
                )
            } else {
                String::new()
            };
            format!(
                "Hi @{author}, this has been waiting on you for {days} days. When you have a moment, please look at the open items in the review above; if you need help, reply here.{suffix}"
            )
        }
        (true, true, "close") => format!(
            "Cerramos esto tras {days} días sin actividad. ¡Gracias por tu tiempo, @{author}! Si lo retomas, comenta aquí y un mantenedor lo reabrirá."
        ),
        (true, false, "close") => format!(
            "Cerramos esto tras {days} días sin actividad. ¡Gracias por su tiempo, @{author}! Si lo retoma, comente aquí y un mantenedor lo reabrirá."
        ),
        (true, true, _) => {
            let suffix = if close_after_days > 0 {
                format!(
                    " Si no hay actividad en {close_after_days} días, se cerrará, y siempre podrás retomarlo."
                )
            } else {
                String::new()
            };
            format!(
                "Hola, @{author}: esto lleva {days} días esperando tu respuesta. Cuando puedas, revisa los puntos abiertos de la revisión anterior; si necesitas ayuda, responde aquí.{suffix}"
            )
        }
        (true, false, _) => {
            let suffix = if close_after_days > 0 {
                format!(
                    " Si no hay actividad en {close_after_days} días, se cerrará, y siempre podrá retomarlo."
                )
            } else {
                String::new()
            };
            format!(
                "Hola, @{author}: esto lleva {days} días esperando su respuesta. Cuando pueda, revise los puntos abiertos de la revisión anterior; si necesita ayuda, responda aquí.{suffix}"
            )
        }
    };
    format!("{marker}\n{body}")
}
