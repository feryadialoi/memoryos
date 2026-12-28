//! What one person may use of a server with accounts (specs/cloud-limits.md, ADR 0013). Tenants that
//! belong to no person and no team have none of these limits.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use memoryos_accounts::{is_personal_tenant, is_team_tenant, personal_user};
use memoryos_core::RequestContext;
use memoryos_store::Store;
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use crate::config::LimitSettings;
use crate::error::{ApiError, ApiResult};
use crate::rate_limit::RateLimiter;

/// How long a request waits for the person's other ones. The hooks of an agent give up after 5
/// seconds, so a refusal must reach them before that.
const TURN_WAIT: Duration = Duration::from_secs(2);
/// People whose turns are kept. Those with nothing running are forgotten first.
const MAX_IDLE_PEOPLE: usize = 1000;

pub struct PersonLimits {
    memory_max_bytes: i64,
    parallel: usize,
    requests: RateLimiter,
    turns: Mutex<HashMap<Uuid, Arc<Semaphore>>>,
}

/// Held while a request uses a model.
pub struct Turn {
    _held: Option<OwnedSemaphorePermit>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Space {
    pub used_bytes: i64,
    pub max_bytes: i64,
}

impl PersonLimits {
    pub fn new(settings: LimitSettings) -> Self {
        Self {
            memory_max_bytes: settings.memory_max_bytes,
            parallel: settings.person_parallel,
            requests: RateLimiter::new(settings.person_rps),
            turns: Mutex::new(HashMap::new()),
        }
    }

    /// Spends one of the person's requests, whichever key or browser it came from.
    pub fn count_request(&self, person: Uuid) -> ApiResult<()> {
        self.requests
            .check(person)
            .map_err(|wait| ApiError::person_busy(wait.as_secs_f64().ceil().max(1.0) as u64))
    }

    pub async fn turn(&self, ctx: &RequestContext) -> ApiResult<Turn> {
        let Some(person) = personal_user(&ctx.tenant) else {
            return Ok(Turn { _held: None });
        };
        let turns = self.turns_of(person);
        match tokio::time::timeout(TURN_WAIT, turns.acquire_owned()).await {
            Ok(Ok(permit)) => Ok(Turn {
                _held: Some(permit),
            }),
            _ => Err(ApiError::person_busy(1)),
        }
    }

    fn turns_of(&self, person: Uuid) -> Arc<Semaphore> {
        let mut turns = self
            .turns
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if turns.len() >= MAX_IDLE_PEOPLE && !turns.contains_key(&person) {
            // A running or waiting request holds a second reference.
            turns.retain(|_, held| Arc::strong_count(held) > 1);
        }
        turns
            .entry(person)
            .or_insert_with(|| Arc::new(Semaphore::new(self.parallel)))
            .clone()
    }

    /// `None` for a memory without a limit.
    pub async fn space(&self, store: &Store, ctx: &RequestContext) -> ApiResult<Option<Space>> {
        if !is_personal_tenant(&ctx.tenant) && !is_team_tenant(&ctx.tenant) {
            return Ok(None);
        }
        Ok(Some(Space {
            used_bytes: store.memory_bytes(ctx).await?,
            max_bytes: self.memory_max_bytes,
        }))
    }

    /// Before anything is saved.
    pub async fn require_space(&self, store: &Store, ctx: &RequestContext) -> ApiResult<()> {
        match self.space(store, ctx).await? {
            Some(space) if space.used_bytes >= space.max_bytes => {
                Err(ApiError::memory_full(space.max_bytes / 1_000_000))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use memoryos_accounts::personal_tenant;

    use super::*;

    fn limits(parallel: usize) -> PersonLimits {
        PersonLimits::new(LimitSettings {
            memory_max_bytes: 1,
            person_rps: 1,
            person_parallel: parallel,
        })
    }

    fn of(tenant: String) -> RequestContext {
        RequestContext {
            tenant,
            actor: "test".into(),
        }
    }

    // spec: cloud-limits.R-004
    #[tokio::test]
    async fn a_person_waits_for_their_own_requests_and_nobody_elses() {
        let limits = limits(2);
        let ada = of(personal_tenant(Uuid::now_v7()));
        let bea = of(personal_tenant(Uuid::now_v7()));
        let first = limits.turn(&ada).await.expect("first");
        let _second = limits.turn(&ada).await.expect("second");
        let refused = limits.turn(&ada).await.err().expect("a third waits");
        assert_eq!(refused.status.as_u16(), 429);
        assert!(limits.turn(&bea).await.is_ok());
        let (third, ()) = tokio::join!(limits.turn(&ada), async {
            tokio::time::sleep(TURN_WAIT / 2).await;
            drop(first);
        });
        assert!(third.is_ok());
        let local = of("local".into());
        let mut held = Vec::new();
        for _ in 0..5 {
            held.push(limits.turn(&local).await.expect("no limit"));
        }
    }

    #[tokio::test]
    async fn idle_people_are_forgotten_and_busy_ones_are_not() {
        let limits = limits(1);
        let busy = of(personal_tenant(Uuid::now_v7()));
        let _turn = limits.turn(&busy).await.expect("turn");
        for _ in 0..MAX_IDLE_PEOPLE * 2 {
            let someone = of(personal_tenant(Uuid::now_v7()));
            limits.turn(&someone).await.expect("turn");
        }
        let turns = limits.turns.lock().expect("lock");
        assert!(turns.len() <= MAX_IDLE_PEOPLE);
        assert!(turns.contains_key(&personal_user(&busy.tenant).expect("a person")));
    }
}
