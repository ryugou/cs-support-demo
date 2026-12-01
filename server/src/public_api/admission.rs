use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::{Semaphore, SemaphorePermit};

use super::Problem;

const MINUTE: Duration = Duration::from_secs(60);
const LOOKUPS_PER_MINUTE: u32 = 60;
const SIMULTANEOUS_LOOKUPS: usize = 2;

struct Lookups {
    period: Mutex<(Instant, u32)>,
    slots: Semaphore,
}

impl Lookups {
    fn new() -> Self {
        Self {
            period: Mutex::new((Instant::now(), 0)),
            slots: Semaphore::new(SIMULTANEOUS_LOOKUPS),
        }
    }

    fn reserve(&self) -> Result<SemaphorePermit<'_>, Problem> {
        let permit = self.slots.try_acquire().map_err(|_| Problem::limited(1))?;
        let mut period = self
            .period
            .lock()
            .map_err(|_| Problem::unavailable("admission"))?;
        if period.0.elapsed() >= MINUTE {
            *period = (Instant::now(), 0);
        }
        if period.1 >= LOOKUPS_PER_MINUTE {
            return Err(Problem::limited(
                MINUTE.saturating_sub(period.0.elapsed()).as_secs().max(1),
            ));
        }
        period.1 += 1;
        Ok(permit)
    }
}

pub(super) struct Admission {
    last_verified: Mutex<Option<String>>,
    known: Lookups,
    unknown: Lookups,
}

impl Admission {
    pub(super) fn new() -> Self {
        Self {
            last_verified: Mutex::new(None),
            known: Lookups::new(),
            unknown: Lookups::new(),
        }
    }

    pub(super) fn lookup(&self, hash: &str) -> Result<SemaphorePermit<'_>, Problem> {
        let known = self
            .last_verified
            .lock()
            .map_err(|_| Problem::unavailable("admission"))?
            .as_deref()
            == Some(hash);
        if known {
            self.known.reserve()
        } else {
            self.unknown.reserve()
        }
    }

    pub(super) fn verified(&self, hash: &str) -> Result<(), Problem> {
        let mut known = self
            .last_verified
            .lock()
            .map_err(|_| Problem::unavailable("admission"))?;
        if known.as_deref() != Some(hash) {
            *known = Some(hash.to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
