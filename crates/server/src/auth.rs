//! Bearer tokens and scope patterns (SPEC section 6).

use std::net::{IpAddr, Ipv4Addr};

use axum::extract::{Request, State};
use axum::http::header::AUTHORIZATION;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use memoryos_accounts::token::random_secret;
use memoryos_accounts::{
    all_scopes, is_personal_tenant, is_team_scope, is_team_tenant, personal_user, Membership, Role,
    SignedIn,
};
use memoryos_core::{ApiKey, MemoryStore, RequestContext, Scope, Trust};
use uuid::Uuid;

use crate::app::AppState;
use crate::client_address::ClientAddress;
use crate::error::{ApiError, ApiResult};

const TOKEN_PREFIX: &str = "mos_";
const MAX_SCOPES_PER_REQUEST: usize = 50;

/// `mos_` and 43 url-safe characters from 32 random bytes.
pub fn generate_token() -> Result<String, String> {
    random_secret().map(key_token)
}

/// The token of an API key around its random part.
pub fn key_token(secret: String) -> String {
    format!("{TOKEN_PREFIX}{secret}")
}

/// Lowercase hex SHA-256, the only form of a token that is stored.
pub use memoryos_accounts::token::hash as hash_token;

/// `*` allows all, a trailing `*` matches a prefix, and anything else must be equal.
pub fn pattern_matches(pattern: &str, scope: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => scope.starts_with(prefix),
        None => pattern == scope,
    }
}

/// For `key create`: `*`, `<kind>:*`, `<kind>:<prefix>*`, or an exact scope. A typo here would
/// otherwise create a key that silently matches nothing.
pub fn validate_pattern(pattern: &str) -> Result<(), String> {
    if pattern == "*" {
        return Ok(());
    }
    let candidate = match pattern.strip_suffix('*') {
        Some(prefix) if prefix.ends_with(':') => format!("{prefix}x"),
        Some(prefix) => prefix.to_owned(),
        None => pattern.to_owned(),
    };
    candidate
        .parse::<Scope>()
        .map(|_| ())
        .map_err(|_| format!("invalid scope pattern: {pattern}"))
}

/// What a request may list, after `Caller::select_scopes`: every scope it covers is one the key
/// allows.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ScopeSelection {
    pub exact: Vec<Scope>,
    pub prefixes: Vec<String>,
}

impl ScopeSelection {
    /// The exact scopes, and those of `held` that a prefix covers. The key must still allow each.
    pub fn covering(self, memory: &Caller, held: Vec<Scope>) -> Vec<Scope> {
        let mut exact = self.exact;
        for scope in held {
            let name = scope.to_string();
            let covered = self.prefixes.iter().any(|prefix| name.starts_with(prefix));
            if covered && !exact.contains(&scope) {
                exact.push(scope);
            }
        }
        exact.retain(|scope| memory.may_read(scope));
        exact
    }
}

/// Adds the overlap of the prefix `wanted` and one key pattern. Returns whether there is one.
fn narrow(wanted: &str, pattern: &str, selection: &mut ScopeSelection) -> ApiResult<bool> {
    match pattern.strip_suffix('*') {
        Some(allowed) if allowed.starts_with(wanted) => {
            selection.prefixes.push(allowed.to_owned());
            Ok(true)
        }
        Some(allowed) if wanted.starts_with(allowed) => {
            selection.prefixes.push(wanted.to_owned());
            Ok(true)
        }
        None if pattern.starts_with(wanted) => {
            let scope = pattern.parse::<Scope>().map_err(ApiError::from)?;
            selection.exact.push(scope);
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// The authenticated key in one memory. Every check of SPEC section 6 goes through here.
///
/// A person's key also reaches the memories of their teams (specs/teams.md). `key` and `ctx` are for
/// the person's own memory, and each entry of `teams` is the same key inside one team, with the
/// rights of that person's role. [`Caller::within`] picks by scope and [`Caller::memories`] lists
/// all, so an operation runs its checks and its queries in one memory at a time.
#[derive(Debug, Clone)]
pub struct Caller {
    pub key: ApiKey,
    pub ctx: RequestContext,
    teams: Vec<Caller>,
}

/// The scopes of a request by the memory that holds them.
#[derive(Debug)]
pub struct SplitScopes<'a> {
    /// Never empty, and no list in it is.
    pub parts: Vec<(&'a Caller, Vec<Scope>)>,
    /// Teams the person is not in. A project file can name one, and everything else in the request
    /// is still answered.
    pub skipped: Vec<Scope>,
}

impl Caller {
    pub fn new(key: ApiKey) -> Self {
        let ctx = RequestContext {
            tenant: key.tenant.clone(),
            actor: format!("key:{}", key.id),
        };
        Self {
            key,
            ctx,
            teams: Vec::new(),
        }
    }

    /// Adds the teams this key's patterns allow. Only what the person's role permits is kept of the
    /// key's rights.
    pub fn with_teams(mut self, user: Uuid, memberships: Vec<Membership>) -> Self {
        for membership in memberships {
            let scope = membership.scope().to_string();
            let allowed = |pattern: &String| pattern_matches(pattern, &scope);
            if !self.key.scopes.iter().any(allowed) {
                continue;
            }
            let reviews = membership.role >= Role::Admin;
            let tenant = membership.tenant();
            self.teams.push(Self {
                ctx: RequestContext {
                    tenant: tenant.clone(),
                    // The person and not the key, so a reviewer can see who wrote something.
                    actor: format!("user:{user}"),
                },
                key: ApiKey {
                    id: self.key.id,
                    tenant,
                    name: self.key.name.clone(),
                    scopes: vec![scope],
                    max_trust: if reviews {
                        self.key.max_trust
                    } else {
                        self.key.max_trust.min(Trust::Agent)
                    },
                    is_admin: self.key.is_admin && reviews,
                },
                teams: Vec::new(),
            });
        }
        self
    }

    /// This caller in their own memory, then in each team.
    pub fn memories(&self) -> impl Iterator<Item = &Caller> {
        std::iter::once(self).chain(&self.teams)
    }

    /// The caller in the memory that holds `scope`, a scope the request names. A team that does not
    /// exist and one the person is not in get the same answer.
    pub fn within(&self, scope: &Scope) -> ApiResult<&Caller> {
        if let Some(memory) = self.memories().find(|memory| memory.allows(scope)) {
            return Ok(memory);
        }
        Err(ApiError::forbidden(if self.is_team_only(scope) {
            format!("you are not in a team with the space {scope}")
        } else {
            format!("this key does not allow scope {scope}")
        }))
    }

    /// In a person's memory, `shared:team.*` always means a team. Elsewhere it is a scope like any.
    fn is_team_only(&self, scope: &Scope) -> bool {
        is_personal_tenant(&self.ctx.tenant) && is_team_scope(scope)
    }

    /// Groups the scopes a search names. A team the person is not in is left out, unless nothing else
    /// is named.
    pub fn split(&self, scopes: &[Scope]) -> ApiResult<SplitScopes<'_>> {
        require_scope_count(scopes.len())?;
        let mut parts: Vec<(&Caller, Vec<Scope>)> = Vec::new();
        let mut skipped = Vec::new();
        let mut refusal = None;
        for scope in scopes {
            let memory = match self.within(scope) {
                Ok(memory) => memory,
                Err(error) if self.is_team_only(scope) => {
                    skipped.push(scope.clone());
                    refusal = Some(error);
                    continue;
                }
                Err(error) => return Err(error),
            };
            match parts
                .iter_mut()
                .find(|(known, _)| known.ctx.tenant == memory.ctx.tenant)
            {
                Some((_, held)) => held.push(scope.clone()),
                None => parts.push((memory, vec![scope.clone()])),
            }
        }
        match refusal {
            Some(refusal) if parts.is_empty() => Err(refusal),
            _ => Ok(SplitScopes { parts, skipped }),
        }
    }

    /// A person in their browser: the rights `memoryos ui` has with the admin key of `memoryos setup`,
    /// in their own tenant.
    pub fn signed_in(signed_in: &SignedIn) -> Self {
        let tenant = signed_in.user.tenant();
        Self {
            teams: Vec::new(),
            ctx: RequestContext {
                tenant: tenant.clone(),
                actor: format!("user:{}", signed_in.user.id),
            },
            key: ApiKey {
                id: signed_in.session_id,
                tenant,
                name: "browser".into(),
                scopes: all_scopes(),
                max_trust: Trust::System,
                is_admin: true,
            },
        }
    }

    /// The person at this computer in standalone mode: the rights `memoryos ui` has with the admin key
    /// of `memoryos setup`, on the same memory.
    pub fn standalone() -> Self {
        Self {
            teams: Vec::new(),
            ctx: RequestContext {
                tenant: memoryos_hooks::LOCAL_TENANT.into(),
                actor: "browser".into(),
            },
            key: ApiKey {
                id: Uuid::nil(),
                tenant: memoryos_hooks::LOCAL_TENANT.into(),
                name: "browser".into(),
                scopes: all_scopes(),
                max_trust: Trust::System,
                is_admin: true,
            },
        }
    }

    fn allows(&self, scope: &Scope) -> bool {
        if self.is_team_only(scope) {
            return false;
        }
        let scope = scope.to_string();
        self.key
            .scopes
            .iter()
            .any(|pattern| pattern_matches(pattern, &scope))
    }

    /// For a request that may name patterns: what each memory may list. An exact scope is checked as
    /// `within` does, and its memory must allow `needed`. A pattern is narrowed to its overlap with
    /// the key's patterns, so `user:*` from a key limited to `user:a` covers `user:a` alone, and it
    /// covers only the memories that allow `needed`. A pattern with no overlap is refused.
    pub fn select_scopes(
        &self,
        requested: &[String],
        needed: impl Fn(&Caller) -> ApiResult<()>,
    ) -> ApiResult<Vec<(&Caller, ScopeSelection)>> {
        require_scope_count(requested.len())?;
        let mut selections: Vec<(&Caller, ScopeSelection)> = self
            .memories()
            .map(|memory| (memory, ScopeSelection::default()))
            .collect();
        for item in requested {
            validate_pattern(item).map_err(ApiError::invalid_input)?;
            let Some(wanted) = item.strip_suffix('*') else {
                let scope = item.parse::<Scope>().map_err(ApiError::from)?;
                let memory = self.within(&scope)?;
                needed(memory)?;
                for (known, selection) in &mut selections {
                    if known.ctx.tenant == memory.ctx.tenant {
                        selection.exact.push(scope.clone());
                    }
                }
                continue;
            };
            let mut overlaps = false;
            for (memory, selection) in &mut selections {
                if needed(memory).is_err() {
                    continue;
                }
                for pattern in &memory.key.scopes {
                    overlaps |= narrow(wanted, pattern, selection)?;
                }
            }
            if !overlaps {
                return Err(ApiError::forbidden(format!(
                    "this key does not allow any scope matching {item}"
                )));
            }
        }
        selections.retain(|(_, selection)| *selection != ScopeSelection::default());
        Ok(selections)
    }

    /// Whether the key may read a row in this scope.
    pub fn may_read(&self, scope: &Scope) -> bool {
        self.allows(scope)
    }

    /// For a row loaded by id: a mismatch looks the same as an id that does not exist.
    pub fn require_visible(&self, scope: &Scope) -> ApiResult<()> {
        if self.allows(scope) {
            Ok(())
        } else {
            Err(ApiError::not_found())
        }
    }

    pub fn require_admin(&self) -> ApiResult<()> {
        if self.key.is_admin {
            Ok(())
        } else if is_team_tenant(&self.ctx.tenant) {
            Err(ApiError::forbidden(
                "this needs a review key of an owner or admin of the team",
            ))
        } else {
            Err(ApiError::forbidden("this operation requires an admin key"))
        }
    }
}

fn require_scope_count(count: usize) -> ApiResult<()> {
    if (1..=MAX_SCOPES_PER_REQUEST).contains(&count) {
        Ok(())
    } else {
        Err(ApiError::invalid_input(format!(
            "scopes must have 1 to {MAX_SCOPES_PER_REQUEST} entries, got {count}"
        )))
    }
}

/// Resolves the token on every request, so a revocation applies at once.
pub async fn authenticate(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    // Owned, because a request is not `Sync` and so cannot be borrowed across the lookup.
    let token = bearer_token(&request).map(str::to_owned);
    let address = client_address(&request);
    let caller = match resolve(&state, address, token).await {
        Ok(caller) => caller,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = count_request(&state, &caller) {
        return error.into_response();
    }
    request.extensions_mut().insert(caller);
    next.run(request).await
}

/// A person's keys share one budget. Any other key has its own.
fn count_request(state: &AppState, caller: &Caller) -> ApiResult<()> {
    if let (Some(limits), Some(person)) = (&state.limits, personal_user(&caller.ctx.tenant)) {
        return limits.count_request(person);
    }
    state
        .limiter
        .check(caller.key.id)
        .map_err(|wait| ApiError::rate_limited(wait.as_secs_f64().ceil().max(1.0) as u64))
}

/// Unknown only where no connection was made, as in a test of the router alone.
pub fn client_address(request: &Request) -> IpAddr {
    request
        .extensions()
        .get::<ClientAddress>()
        .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |address| address.0)
}

async fn resolve(state: &AppState, address: IpAddr, token: Option<String>) -> ApiResult<Caller> {
    let token = token.ok_or_else(ApiError::unauthorized)?;
    let hash = hash_token(&token);
    state.failed_auth.check(address, &hash).map_err(|wait| {
        ApiError::too_many_failed_tokens(wait.as_secs_f64().ceil().max(1.0) as u64)
    })?;
    match state.services.store.find_api_key(&hash).await? {
        Some(key) => {
            state.failed_auth.succeeded(&hash);
            with_memberships(state, Caller::new(key)).await
        }
        None => {
            state.failed_auth.failed(address);
            Err(ApiError::unauthorized())
        }
    }
}

/// Reads the teams of the person this caller stands for, on every request, so leaving a team or being
/// removed applies at once.
pub async fn with_memberships(state: &AppState, caller: Caller) -> ApiResult<Caller> {
    let (Some(web), Some(user)) = (&state.accounts, personal_user(&caller.ctx.tenant)) else {
        return Ok(caller);
    };
    let memberships = web.accounts.memberships(user).await?;
    Ok(caller.with_teams(user, memberships))
}

fn bearer_token(request: &Request) -> Option<&str> {
    let value = request.headers().get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn select(key: &[&str], requested: &[&str]) -> ApiResult<ScopeSelection> {
        let requested: Vec<String> = requested.iter().map(|s| (*s).to_owned()).collect();
        let caller = caller(key);
        let mut selections = caller.select_scopes(&requested, |_| Ok(()))?;
        assert_eq!(selections.len(), 1);
        Ok(selections.remove(0).1)
    }

    fn selection(exact: &[&str], prefixes: &[&str]) -> ScopeSelection {
        ScopeSelection {
            exact: exact.iter().map(|s| s.parse().expect("scope")).collect(),
            prefixes: prefixes.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn a_wildcard_narrows_to_what_the_key_allows() {
        let cases: [(&[&str], &str, ScopeSelection); 7] = [
            (&["user:a"], "user:*", selection(&["user:a"], &[])),
            (&["user:a"], "*", selection(&["user:a"], &[])),
            (&["user:a*"], "user:*", selection(&[], &["user:a"])),
            (&["user:*"], "user:a*", selection(&[], &["user:a"])),
            (&["user:*"], "user:*", selection(&[], &["user:"])),
            (&["*"], "user:*", selection(&[], &["user:"])),
            (&["*"], "*", selection(&[], &[""])),
        ];
        for (key, requested, expected) in cases {
            assert_eq!(select(key, &[requested]).expect(requested), expected);
        }
    }

    #[test]
    fn a_wildcard_with_no_overlap_is_refused() {
        for (key, requested) in [
            (&["user:a"][..], "user:b*"),
            (&["user:a"][..], "agent:*"),
            (&["user:a*"][..], "user:b*"),
            (&["user:a"][..], "user:ab*"),
        ] {
            assert!(select(key, &[requested]).is_err(), "{requested}");
        }
    }

    #[test]
    fn exact_scopes_are_still_checked() {
        assert_eq!(
            select(&["user:*"], &["user:a"]).expect("allowed"),
            selection(&["user:a"], &[])
        );
        assert!(select(&["user:a"], &["user:b"]).is_err());
    }

    #[test]
    fn a_malformed_pattern_is_invalid_and_the_count_is_limited() {
        for bad in ["team:*", "us*er:a", "user:a*b", "user:a**", "use*", ""] {
            assert!(select(&["*"], &[bad]).is_err(), "{bad:?}");
        }
        assert!(select(&["*"], &[]).is_err());
        assert!(select(&["*"], &vec!["user:a"; 51]).is_err());
    }

    fn caller(scopes: &[&str]) -> Caller {
        Caller::new(ApiKey {
            id: Uuid::now_v7(),
            tenant: "t".into(),
            name: "n".into(),
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            max_trust: Trust::Agent,
            is_admin: false,
        })
    }

    #[test]
    fn token_has_the_documented_shape_and_hash() {
        let token = generate_token().expect("token");
        assert_eq!(token.len(), 4 + 43);
        assert!(token.starts_with("mos_"));
        assert!(token[4..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_ne!(generate_token().expect("token"), token);
        // Known answer for SHA-256("abc").
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn patterns_match_all_prefix_and_exact() {
        assert!(pattern_matches("*", "user:a"));
        assert!(pattern_matches("user:*", "user:a"));
        assert!(!pattern_matches("user:*", "agent:a"));
        assert!(!pattern_matches("user:*", "users:a"));
        assert!(pattern_matches("user:a", "user:a"));
        assert!(!pattern_matches("user:a", "user:ab"));
        assert!(pattern_matches("user:a*", "user:ab"));
    }

    #[test]
    fn create_refuses_patterns_that_could_never_match() {
        for good in ["*", "user:*", "shared:team-*", "agent:a.b"] {
            assert!(validate_pattern(good).is_ok(), "{good}");
        }
        for bad in ["", "user", "team:*", "user:a b", "us*", "user:*x"] {
            assert!(validate_pattern(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn named_scope_is_403_and_loaded_row_is_404() {
        let key = caller(&["user:a"]);
        let other = Scope::user("b");
        assert!(key.within(&Scope::user("a")).is_ok());
        assert_eq!(
            key.within(&other).err().map(|e| e.status.as_u16()),
            Some(403)
        );
        assert_eq!(
            key.require_visible(&other).err().map(|e| e.status.as_u16()),
            Some(404)
        );
    }

    #[test]
    fn scope_lists_must_have_1_to_50_entries() {
        let key = caller(&["*"]);
        assert!(key.split(&[]).is_err());
        let fifty: Vec<Scope> = (0..50).map(|i| Scope::user(format!("u{i}"))).collect();
        assert!(key.split(&fifty).is_ok());
        let many: Vec<Scope> = (0..51).map(|i| Scope::user(format!("u{i}"))).collect();
        assert_eq!(key.split(&many).err().map(|e| e.status.as_u16()), Some(400));
    }

    #[test]
    fn one_forbidden_scope_refuses_the_whole_list() {
        let key = caller(&["user:a"]);
        let scopes = [Scope::user("a"), Scope::user("b")];
        assert_eq!(
            key.split(&scopes).err().map(|e| e.status.as_u16()),
            Some(403)
        );
    }

    fn in_teams(scopes: &[&str], admin: bool, teams: &[(&str, Role)]) -> Caller {
        let mut key = caller(scopes).key;
        let user = Uuid::now_v7();
        key.tenant = memoryos_accounts::personal_tenant(user);
        key.is_admin = admin;
        key.max_trust = if admin { Trust::System } else { Trust::Agent };
        let memberships = teams.iter().map(|(slug, role)| Membership {
            team_id: Uuid::now_v7(),
            slug: (*slug).to_owned(),
            name: (*slug).to_owned(),
            role: *role,
        });
        Caller::new(key).with_teams(user, memberships.collect())
    }

    #[test]
    fn a_team_scope_is_answered_by_the_teams_memory_with_the_rights_of_the_role() {
        let key = in_teams(&["*"], true, &[("a", Role::Member), ("b", Role::Admin)]);
        let member = key.within(&Scope::shared("team.a")).expect("in a");
        assert!(member.ctx.tenant.starts_with("t_"));
        assert!(!member.key.is_admin);
        assert_eq!(member.key.max_trust, Trust::Agent);
        let admin = key.within(&Scope::shared("team.b")).expect("in b");
        assert!(admin.key.is_admin);
        assert_ne!(admin.ctx.tenant, member.ctx.tenant);
        let own = key.within(&Scope::shared("ops")).expect("own");
        assert_eq!(own.ctx.tenant, key.ctx.tenant);
        assert!(key.within(&Scope::shared("team.c")).is_err());
        assert!(
            !key.may_read(&Scope::shared("team.a")),
            "not its own memory"
        );
    }

    #[test]
    fn an_agent_key_of_a_team_owner_reviews_nothing() {
        let key = in_teams(&["*"], false, &[("a", Role::Owner)]);
        let team = key.within(&Scope::shared("team.a")).expect("in a");
        assert!(!team.key.is_admin);
        assert_eq!(team.key.max_trust, Trust::Agent);
    }

    #[test]
    fn a_key_limited_to_other_scopes_does_not_reach_the_team() {
        let key = in_teams(&["agent:*"], true, &[("a", Role::Owner)]);
        assert!(key.within(&Scope::shared("team.a")).is_err());
        assert_eq!(key.memories().count(), 1);
    }

    #[test]
    fn a_search_skips_a_team_the_person_is_not_in_unless_it_is_all_they_ask() {
        let key = in_teams(&["*"], false, &[("a", Role::Member)]);
        let scopes = ["agent:x", "shared:team.a", "shared:team.b", "user:y"];
        let scopes: Vec<Scope> = scopes.iter().map(|s| s.parse().expect("scope")).collect();
        let split = key.split(&scopes).expect("split");
        assert_eq!(split.skipped, [Scope::shared("team.b")]);
        let sizes: Vec<usize> = split.parts.iter().map(|(_, scopes)| scopes.len()).collect();
        assert_eq!(sizes, [2, 1]);
        assert!(key.split(&[Scope::shared("team.b")]).is_err());
    }

    #[test]
    fn a_pattern_covers_only_the_teams_the_caller_reviews() {
        let key = in_teams(&["*"], true, &[("a", Role::Member), ("b", Role::Admin)]);
        let select = |item: &str| key.select_scopes(&[item.to_owned()], Caller::require_admin);
        assert_eq!(select("shared:*").expect("own and b").len(), 2);
        assert_eq!(select("shared:team.b").expect("b").len(), 1);
        assert!(select("shared:team.a").is_err());
        assert!(select("shared:team.c").is_err());
    }

    #[test]
    fn without_accounts_a_team_scope_is_like_any_other() {
        let key = caller(&["*"]);
        let team = Scope::shared("team.a");
        assert_eq!(key.within(&team).expect("own").ctx.tenant, "t");
    }
}
