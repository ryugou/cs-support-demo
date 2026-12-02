use std::collections::HashMap;

use axum::http::{header, StatusCode};
use serde::{Deserialize, Serialize};

use super::{
    cloud::Cloud,
    conversation::{Turn, CONTINUATION_LIFETIME},
    Problem,
};
use crate::cloud_run::read_bounded;

const PER_MINUTE: u32 = 12;
const PER_VISITOR_MINUTE: u32 = 5;
const PER_DAY: u32 = 300;
const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_DAY: i64 = 86_400;
const MAX_ATTEMPTS: usize = 3;
const COUNTER_BYTES: usize = 128 * 1024;

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Usage {
    minute: i64,
    day: i64,
    minute_count: u32,
    day_count: u32,
    accepted: HashMap<String, i64>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    visitors: HashMap<String, u32>,
}

impl Usage {
    fn reserve(&mut self, turn: &Turn, now: i64, visitor: Option<&str>) -> Result<(), Problem> {
        let minute = now.div_euclid(SECONDS_PER_MINUTE);
        let day = now.div_euclid(SECONDS_PER_DAY);
        if self.minute > minute || self.day > day {
            return Err(Problem::limited(1));
        }
        self.accepted.retain(|_, expires_at| *expires_at > now);
        if self.accepted.contains_key(&turn.request)
            || turn
                .previous
                .as_ref()
                .is_some_and(|id| self.accepted.contains_key(id))
        {
            return Err(Problem(
                StatusCode::CONFLICT,
                "turn_already_submitted",
                None,
            ));
        }
        if day != self.day {
            self.day = day;
            self.day_count = 0;
        }
        if self.minute != minute {
            self.minute = minute;
            self.minute_count = 0;
            self.visitors.clear();
        }
        for (used, limit, period) in [
            (self.day_count, PER_DAY, SECONDS_PER_DAY),
            (self.minute_count, PER_MINUTE, SECONDS_PER_MINUTE),
        ] {
            if used >= limit {
                return Err(Problem::limited((period - now.rem_euclid(period)) as u64));
            }
        }
        let until = now
            .checked_add(CONTINUATION_LIFETIME)
            .ok_or_else(|| Problem::unavailable("clock"))?;
        if let Some(visitor) = visitor {
            let used = self.visitors.entry(visitor.to_owned()).or_default();
            if *used >= PER_VISITOR_MINUTE {
                return Err(Problem::limited(
                    (SECONDS_PER_MINUTE - now.rem_euclid(SECONDS_PER_MINUTE)) as u64,
                ));
            }
            *used += 1;
        }
        for key in std::iter::once(&turn.request).chain(turn.previous.iter()) {
            self.accepted.insert(key.clone(), until);
        }
        self.minute_count += 1;
        self.day_count += 1;
        Ok(())
    }
}

impl Cloud {
    pub(super) async fn reserve(
        &self,
        project: &str,
        turn: &Turn,
        now: i64,
        visitor: Option<&str>,
    ) -> Result<(), Problem> {
        let token = self.access().await?;
        let prefix = if visitor.is_some() { "ui/" } else { "" };
        let url = self
            .storage
            .join(&format!("{prefix}{project}.json"))
            .map_err(|_| Problem::unavailable("quota"))?;
        for _ in 0..MAX_ATTEMPTS {
            let response = self
                .client
                .get(url.clone())
                .bearer_auth(&token)
                .header(header::CACHE_CONTROL, "no-cache")
                .send()
                .await
                .map_err(|_| Problem::unavailable("quota"))?;
            let (mut usage, generation) = match response.status() {
                StatusCode::NOT_FOUND => (Usage::default(), 0),
                StatusCode::OK => {
                    let generation = response
                        .headers()
                        .get("x-goog-generation")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .filter(|v| *v > 0)
                        .ok_or_else(|| Problem::unavailable("quota"))?;
                    let bytes = read_bounded(response, COUNTER_BYTES)
                        .await
                        .map_err(|_| Problem::unavailable("quota"))?;
                    (
                        serde_json::from_slice(&bytes)
                            .map_err(|_| Problem::unavailable("quota"))?,
                        generation,
                    )
                }
                StatusCode::TOO_MANY_REQUESTS => return Err(Problem::limited(1)),
                _ => return Err(Problem::unavailable("quota")),
            };
            usage.reserve(turn, now, visitor)?;
            let updated = self
                .client
                .put(url.clone())
                .bearer_auth(&token)
                .header("x-goog-if-generation-match", generation)
                .header(header::CACHE_CONTROL, "no-store")
                .json(&usage)
                .send()
                .await
                .map_err(|_| Problem::unavailable("quota"))?;
            match updated.status() {
                status if status.is_success() => return Ok(()),
                StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT => continue,
                StatusCode::TOO_MANY_REQUESTS => return Err(Problem::limited(1)),
                _ => return Err(Problem::unavailable("quota")),
            }
        }
        Err(Problem::limited(1))
    }
}

#[cfg(test)]
mod tests;
