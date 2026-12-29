// SPDX-License-Identifier: GPL-3.0-or-later

//! Checking what a server sent back.

use std::fmt;

use serde_json::Value;

use crate::catalogue::Server;
use crate::plan::{RunInfo, civil_days};

/// Why a reply is not usable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyError {
    /// A 200 reply that is not GRIB.
    NotGrib,
    /// A web page instead of a forecast: a Wi-Fi sign-in page, say, or
    /// NOMADS turning down a bad request.
    WebPage,
    /// The server's own plain-text reason (HTTP 400), at most 300 characters.
    ServerSaid(String),
    /// HTTP 403 or 429: stop, name the source, do not retry.
    Refused(Server),
    /// Any other HTTP status.
    Http(u16),
    /// `/models` is not what was expected.
    BadModelsReply(String),
    /// `/models` does not list the model.
    ModelMissing(String),
    /// `/models` marks the model `outdated`.
    ModelOutdated(String),
}

impl fmt::Display for ReplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReplyError::NotGrib => write!(f, "the server did not send a GRIB file"),
            ReplyError::WebPage => write!(f, "the server sent a web page"),
            ReplyError::ServerSaid(t) => f.write_str(t),
            ReplyError::Refused(s) => {
                write!(
                    f,
                    "{} refused the request (too many requests?); try again later",
                    s.host()
                )
            }
            ReplyError::Http(c) => write!(f, "the server answered HTTP {c}"),
            ReplyError::BadModelsReply(why) => write!(f, "could not read the model list: {why}"),
            ReplyError::ModelMissing(m) => write!(f, "the server does not list {m}"),
            ReplyError::ModelOutdated(m) => write!(f, "{m} is out of date on the server"),
        }
    }
}

impl std::error::Error for ReplyError {}

/// True for a web page where a forecast or a list was asked for: what a
/// Wi-Fi that wants a sign-in gives. A limit on requests and a server fault
/// often come as pages too, and are not this.
pub fn is_web_page(status: u16, body_start: &[u8]) -> bool {
    let start = body_start
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(body_start)
        .trim_ascii_start();
    let has = |tag: &str| {
        start
            .get(..tag.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(tag.as_bytes()))
    };
    // 511 says "sign in to the network" and nothing else.
    status == 511
        || matches!(status, 200 | 401 | 403 | 407)
            && ["<!doctype html", "<html", "<head"].into_iter().any(has)
}

/// Checks the status and the first bytes of a reply from `server`.
///
/// 200 must start with `GRIB`. 400 gives the server's text. 403 and 429 name the source.
pub fn check_reply(server: Server, status: u16, body_start: &[u8]) -> Result<(), ReplyError> {
    match status {
        200 if body_start.starts_with(b"GRIB") => Ok(()),
        _ if is_web_page(status, body_start) => Err(ReplyError::WebPage),
        200 => Err(ReplyError::NotGrib),
        400 => {
            let text = String::from_utf8_lossy(body_start);
            Err(ReplyError::ServerSaid(
                text.trim().chars().take(300).collect(),
            ))
        }
        403 | 429 => Err(ReplyError::Refused(server)),
        other => Err(ReplyError::Http(other)),
    }
}

/// Reads grib.bosun.io `/models` and gives the latest run of `model`.
/// Refuses a model whose status is `outdated`.
pub fn latest_run(models_json: &str, model: &str) -> Result<RunInfo, ReplyError> {
    let bad = |why: &str| ReplyError::BadModelsReply(why.into());
    let value: Value =
        serde_json::from_str(models_json).map_err(|e| ReplyError::BadModelsReply(e.to_string()))?;
    let list = match &value {
        Value::Array(a) => a,
        Value::Object(o) => o
            .get("models")
            .and_then(Value::as_array)
            .ok_or_else(|| bad("no model list"))?,
        _ => return Err(bad("no model list")),
    };
    let entry = list
        .iter()
        .find(|e| e.get("name").and_then(Value::as_str) == Some(model))
        .ok_or_else(|| ReplyError::ModelMissing(model.into()))?;
    if entry.get("status").and_then(Value::as_str) == Some("outdated") {
        return Err(ReplyError::ModelOutdated(model.into()));
    }
    let lastrun = entry.get("lastrun");
    // "0000000000" means the server has no run of this model at all.
    if lastrun.and_then(Value::as_str) == Some("0000000000") {
        return Err(ReplyError::ModelOutdated(model.into()));
    }
    let run_ms = lastrun
        .and_then(parse_time_ms)
        .ok_or_else(|| bad("no readable lastrun"))?;
    let max_hours = entry.get("maxlength").and_then(|v| match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    });
    Ok(RunInfo {
        run_ms,
        max_hours: max_hours.and_then(|m| u32::try_from(m).ok()),
    })
}

/// ISO 8601 text (`2026-12-22T00:00:00Z`, `2026-12-22 00:00`) or a Unix time in seconds
/// or milliseconds, to UTC milliseconds.
fn parse_time_ms(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => {
            let x = n.as_i64()?;
            Some(if x.abs() < 100_000_000_000 {
                x * 1000
            } else {
                x
            })
        }
        Value::String(s) => {
            let s = s.trim();
            // grib.bosun.io writes the run as YYYYMMDDHH (UTC); RTOFS, a daily run,
            // as YYYYMMDD (00 UTC).
            if matches!(s.len(), 8 | 10) && s.bytes().all(|c| c.is_ascii_digit()) {
                let hour = if s.len() == 10 { &s[8..10] } else { "00" };
                return parse_iso(&format!(
                    "{}-{}-{}T{hour}:00:00Z",
                    &s[0..4],
                    &s[4..6],
                    &s[6..8],
                ));
            }
            if let Ok(x) = s.parse::<i64>() {
                return Some(if x.abs() < 100_000_000_000 {
                    x * 1000
                } else {
                    x
                });
            }
            parse_iso(s)
        }
        _ => None,
    }
}

fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let digits = |from: usize, len: usize| -> Option<i64> {
        let part = s.get(from..from + len)?;
        if part.bytes().all(|c| c.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, mo, d) = (digits(0, 4)?, digits(5, 2)?, digits(8, 2)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let (mut h, mut mi, mut sec) = (0, 0, 0);
    if b.len() >= 13 && (b[10] == b'T' || b[10] == b' ') {
        h = digits(11, 2)?;
        if b.len() >= 16 && b[13] == b':' {
            mi = digits(14, 2)?;
            if b.len() >= 19 && b[16] == b':' {
                sec = digits(17, 2)?;
            }
        }
    }
    if h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    Some((civil_days(y, mo as u32, d as u32) * 86_400 + h * 3600 + mi * 60 + sec) * 1000)
}
