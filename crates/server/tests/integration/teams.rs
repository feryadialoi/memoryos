//! Teams: who reaches a shared memory, who runs a team, and how people join (specs/teams.md).

use std::collections::BTreeSet;

use memoryos_server::routes::served_routes;
use reqwest::StatusCode;
use serde_json::{json, Value};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use crate::accounts::{source, Browser, Reply, Setup};
use crate::common::{assert_error, statement, statements_in, uuid_at, Key, Server};
use crate::google_stub::Person;
use crate::mcp::{call_tool, tool_names};

const SECRET_WORD: &str = "zanzibar";
const TEAM: &str = "shared:team.alpha";

/// A person with one browser and one computer.
pub struct Human {
    browser: Browser,
    pub agent: Key,
    pub admin: Key,
    pub id: Uuid,
}

impl Human {
    pub async fn new(setup: &Setup, name: &str) -> Self {
        let mut browser = setup.sign_in(&Person::named(name)).await;
        let (agent, admin) = setup.device(&mut browser).await;
        let id = uuid_at(&setup.account(&mut browser).await, "/user/id");
        Self {
            browser,
            agent,
            admin,
            id,
        }
    }

    pub async fn ask(&mut self, setup: &Setup, method: &str, path: &str, body: Value) -> Reply {
        let body = (!body.is_null()).then_some(body);
        setup.page(&mut self.browser, method, path, body).await
    }

    async fn must(&mut self, setup: &Setup, method: &str, path: &str, body: Value) -> Value {
        let reply = self.ask(setup, method, path, body).await;
        assert!(reply.status.is_success(), "{method} {path} {}", reply.text);
        reply.json()
    }

    pub async fn refused(
        &mut self,
        setup: &Setup,
        method: &str,
        path: &str,
        body: Value,
        status: u16,
    ) -> String {
        let reply = self.ask(setup, method, path, body).await;
        let code = match status {
            400 => "invalid_input",
            403 => "forbidden",
            _ => "not_found",
        };
        assert_error(reply.status, &reply.json(), status, code);
        reply.text
    }

    pub async fn create(&mut self, setup: &Setup, slug: &str) {
        let body = json!({"name": slug.to_uppercase(), "slug": slug});
        self.must(setup, "POST", "/account/teams", body).await;
    }

    pub async fn invite(&mut self, setup: &Setup, slug: &str, role: &str) -> String {
        let path = format!("/account/teams/{slug}/invites");
        let made = self.must(setup, "POST", &path, json!({"role": role})).await;
        made["invite"].as_str().expect("invite").to_owned()
    }

    async fn accept(&mut self, setup: &Setup, invite: &str) {
        let body = json!({"invite": invite});
        self.must(setup, "POST", "/account/invite/accept", body)
            .await;
    }

    async fn bring(&mut self, setup: &Setup, slug: &str, role: &str, other: &mut Self) {
        let invite = self.invite(setup, slug, role).await;
        other.accept(setup, &invite).await;
    }

    async fn teams(&mut self, setup: &Setup) -> Vec<(String, String)> {
        let account = setup.account(&mut self.browser).await;
        let teams = account["teams"].as_array().expect("teams").iter();
        let text = |value: &Value| value.as_str().expect("text").to_owned();
        teams
            .map(|team| (text(&team["slug"]), text(&team["role"])))
            .collect()
    }
}

fn member_path(slug: &str, human: &Human) -> String {
    format!("/account/teams/{slug}/members/{}", human.id)
}

async fn tenant(setup: &Setup, slug: &str) -> String {
    let query = format!("SELECT id FROM teams WHERE slug = '{slug}'");
    let id: Uuid = sqlx::query_scalar(AssertSqlSafe(query))
        .fetch_one(&setup.db)
        .await
        .expect("team");
    format!("t_{}", id.simple())
}

pub async fn ok(
    server: &Server,
    method: &str,
    path: &str,
    key: &Key,
    body: impl Into<Option<Value>>,
) -> Value {
    let (status, reply) = server.call(method, path, Some(key), body.into()).await;
    assert!(status.is_success(), "{method} {path} {status} {reply}");
    reply
}

/// Saves one fact as the agent and approves it with a review key of the team.
async fn share(server: &Server, agent: &Key, admin: &Key, text: &str) -> (Uuid, Uuid) {
    let (fact, _, episode) = server.commit_one(agent, TEAM, text).await;
    let path = format!("/v1/quarantine/{fact}/approve");
    ok(server, "POST", &path, admin, None).await;
    (fact, episode)
}

/// One of everything a team's memory can hold, all with the secret word.
struct Shared {
    facts: Vec<Uuid>,
    episode: Uuid,
    entity: Uuid,
    insight: Uuid,
    held_fact: Uuid,
    held_page: Uuid,
    held_insight: Uuid,
}

async fn fill(server: &Server, owner: &Human) -> Shared {
    let mut facts = Vec::new();
    let mut episode = Uuid::nil();
    for text in [
        "Ada keeps zanzibar notes",
        "Ada walks to zanzibar",
        "zanzibar is Ada's word",
    ] {
        let (fact, from) = share(server, &owner.agent, &owner.admin, text).await;
        facts.push(fact);
        episode = from;
    }
    let fact = server.fact_json(&owner.agent, facts[0]).await;
    let page = |slug: &str| format!("/v1/pages/{TEAM}/{slug}");
    let text = json!({"title": SECRET_WORD, "body": "# zanzibar\n\nzanzibar"});
    let mut approved = text.clone();
    approved["approve"] = json!(true);
    ok(server, "PUT", &page("guide"), &owner.admin, approved).await;
    let held_page = ok(server, "PUT", &page("draft"), &owner.agent, text).await;
    let sources: Vec<Value> = facts.iter().map(source).collect();
    let insight = |level: &str, words: &str| json!({"scope": TEAM, "level": level, "statement": words, "sources": sources});
    let path = "/v1/insights";
    let body = insight("context", "Everything here is about zanzibar");
    let shown_insight = ok(server, "POST", path, &owner.agent, body).await;
    let id = uuid_at(&shown_insight, "/insight/id");
    let approve = format!("/v1/insights/quarantine/{id}/approve");
    ok(server, "POST", &approve, &owner.admin, None).await;
    let body = insight("guidance", "Always say zanzibar");
    let held_insight = ok(server, "POST", path, &owner.agent, body).await;
    let (held_fact, _, _) = server
        .commit_one(&owner.agent, TEAM, "Ada hides zanzibar here")
        .await;
    Shared {
        facts,
        episode,
        entity: uuid_at(&fact, "/subject_id"),
        insight: uuid_at(&shown_insight, "/insight/id"),
        held_fact,
        held_page: uuid_at(&held_page, "/page_id"),
        held_insight: uuid_at(&held_insight, "/insight/id"),
    }
}

/// Every row of a tenant, so that any change shows.
async fn contents(setup: &Setup, tenant: &str) -> Vec<String> {
    let mut all = Vec::new();
    for table in memoryos_store::TENANT_TABLES {
        let query =
            format!("SELECT to_jsonb(t)::text FROM {table} t WHERE tenant = '{tenant}' ORDER BY 1");
        let rows: Vec<String> = sqlx::query_scalar(AssertSqlSafe(query))
            .fetch_all(&setup.db)
            .await
            .expect("rows");
        all.extend(rows.into_iter().map(|row| format!("{table} {row}")));
    }
    all
}

/// A valid request of each route for the team's memory. `None` for a route that never touches one.
/// A new route must be added here, or [`requests`] fails.
fn request(method: &str, path: &str, m: &Shared) -> Option<(String, Value)> {
    let fact = m.facts[0];
    let sources: Vec<Value> = m.facts.iter().map(source).collect();
    let get = |path: String| Some((path, Value::Null));
    match (method, path) {
        ("GET", "/v1/scopes") => get(path.into()),
        ("GET", "/v1/facts" | "/v1/graph" | "/v1/pages") => get(format!("{path}?scope={TEAM}")),
        ("GET", "/v1/insights") => get(format!("{path}?scopes={TEAM}")),
        ("GET", "/v1/quarantine" | "/v1/pages/quarantine" | "/v1/insights/quarantine") => {
            get(format!("{path}?scopes={TEAM}"))
        }
        ("GET", "/v1/facts/{id}" | "/v1/facts/{id}/history") => {
            get(path.replace("{id}", &fact.to_string()))
        }
        ("GET", "/v1/episodes/{id}") => get(path.replace("{id}", &m.episode.to_string())),
        ("GET", "/v1/entities/{id}") => get(path.replace("{id}", &m.entity.to_string())),
        ("GET", "/v1/entities/{id}/neighbors") => {
            let path = path.replace("{id}", &m.entity.to_string());
            get(format!("{path}?scopes={TEAM}"))
        }
        ("GET", "/v1/insights/{id}") => get(path.replace("{id}", &m.insight.to_string())),
        ("GET", "/v1/pages/{scope}/{slug}" | "/v1/pages/{scope}/{slug}/versions") => {
            get(path.replace("{scope}", TEAM).replace("{slug}", "guide"))
        }
        ("POST", "/v1/recall") => Some((
            path.into(),
            json!({"scopes": [TEAM], "query": "zanzi ada notes"}),
        )),
        ("POST", "/v1/candidates") => Some((
            path.into(),
            json!({"scopes": [TEAM], "statement": "Ada keeps notes"}),
        )),
        ("POST", "/v1/commits") => Some((
            path.into(),
            json!({"scope": TEAM, "source": "t", "content": "c",
                   "facts": [statement("Ada was here", "Ada")]}),
        )),
        ("POST", "/v1/insights") => Some((
            path.into(),
            json!({"scope": TEAM, "level": "context", "statement": "Ada again",
                   "sources": sources}),
        )),
        ("POST", "/v1/insights/{id}/confirm") => Some((
            path.replace("{id}", &m.insight.to_string()),
            json!({"sources": sources}),
        )),
        ("POST", "/v1/reflect/batch") => Some((path.into(), json!({"scope": TEAM}))),
        ("POST", "/v1/reflect/decline") => Some((
            path.into(),
            json!({"scope": TEAM, "topic_key": m.entity, "fact_set": "a".repeat(64)}),
        )),
        ("PUT", "/v1/pages/{scope}/{slug}") => Some((
            path.replace("{scope}", TEAM).replace("{slug}", "new"),
            json!({"title": "t", "body": "b"}),
        )),
        ("POST", "/v1/quarantine/{id}/approve" | "/v1/quarantine/{id}/reject") => {
            Some((path.replace("{id}", &m.held_fact.to_string()), json!({})))
        }
        (
            "POST",
            "/v1/insights/quarantine/{id}/approve" | "/v1/insights/quarantine/{id}/reject",
        ) => Some((path.replace("{id}", &m.held_insight.to_string()), json!({}))),
        (
            "POST",
            "/v1/pages/quarantine/{page_id}/{version}/approve"
            | "/v1/pages/quarantine/{page_id}/{version}/reject",
        ) => Some((
            path.replace("{page_id}", &m.held_page.to_string())
                .replace("{version}", "1"),
            json!({}),
        )),
        ("POST", "/v1/insights/{id}/retire") => Some((
            path.replace("{id}", &m.insight.to_string()),
            json!({"reason": "r"}),
        )),
        ("POST", "/v1/facts/{id}/invalidate") => Some((
            path.replace("{id}", &fact.to_string()),
            json!({"reason": "r"}),
        )),
        ("DELETE", "/v1/pages/{scope}/{slug}") => Some((
            path.replace("{scope}", TEAM).replace("{slug}", "guide"),
            Value::Null,
        )),
        ("POST", "/v1/episodes/{id}/purge") => {
            Some((path.replace("{id}", &m.episode.to_string()), json!({})))
        }
        // A person's own: blocks are of an agent, `users` of the scope user:, and the last two of a
        // key and its account. The tools behind /mcp are tried one by one.
        (_, path) if path.starts_with("/v1/agents/{agent_id}/blocks") => None,
        ("DELETE", "/v1/users/{user_id}/memory" | "/v1/device") => None,
        ("GET" | "POST", "/v1/import") => None,
        ("POST", "/mcp") => None,
        _ => panic!("{method} {path} is new: say here how a stranger could try it on a team"),
    }
}

/// Reading first, then adding, then what only a reviewer may do, so the owner can run all in order.
fn requests(memory: &Shared) -> Vec<(&'static str, &'static str, String, Value)> {
    let mut all: Vec<_> = served_routes()
        .into_iter()
        .filter(|(_, _, public)| !public)
        .filter_map(|(method, path, _)| {
            let (url, body) = request(method, path, memory)?;
            Some((method, path, url, body))
        })
        .collect();
    all.sort_by_key(|(method, path, _, _)| {
        let last = ["reject", "purge", "invalidate", "retire"];
        let changes = last.iter().any(|word| path.contains(word));
        (*method == "DELETE" || changes, *method != "GET")
    });
    all
}

fn tool_calls(m: &Shared) -> Vec<(&'static str, Value)> {
    let sources: Vec<Value> = m.facts.iter().map(source).collect();
    vec![
        ("recall", json!({"scopes": [TEAM], "query": "ada notes"})),
        (
            "recall_candidates",
            json!({"scopes": [TEAM], "statement": "Ada keeps notes"}),
        ),
        (
            "commit_facts",
            json!({"scope": TEAM, "source": "t", "content": "c",
                   "facts": [statement("Ada was there", "Ada")]}),
        ),
        (
            "graph_neighbors",
            json!({"entity_id": m.entity, "scopes": [TEAM]}),
        ),
        ("page_read", json!({"scope": TEAM, "slug": "guide"})),
        ("page_list", json!({"scope": TEAM})),
        (
            "page_write",
            json!({"scope": TEAM, "slug": "other", "title": "t", "body": "b"}),
        ),
        ("reflect_batch", json!({"scope": TEAM})),
        (
            "reflect_decline",
            json!({"scope": TEAM, "topic_key": m.entity, "fact_set": "a".repeat(64)}),
        ),
        (
            "insight_write",
            json!({"scope": TEAM, "level": "context", "statement": "Ada once more",
                   "sources": sources}),
        ),
        ("insight_read", json!({"id": m.insight})),
        (
            "insight_confirm",
            json!({"id": m.insight, "sources": sources}),
        ),
        ("insight_retire", json!({"id": m.insight, "reason": "r"})),
    ]
}

/// The blocks are of an agent, never of a team.
const TOOLS_WITHOUT_A_TEAM: [&str; 2] = ["block_read", "block_replace"];

// spec: teams.R-003 teams.AC-003 teams.R-004
#[tokio::test(flavor = "multi_thread")]
async fn nobody_outside_a_team_sees_or_changes_anything_in_it() {
    let setup = Setup::open().await;
    let server = &setup.server;
    let mut ada = Human::new(&setup, "Ada").await;
    let mut removed = Human::new(&setup, "Rex").await;
    let mut rival = Human::new(&setup, "Bea").await;
    let outsider = Human::new(&setup, "Eve").await;
    ada.create(&setup, "alpha").await;
    rival.create(&setup, "beta").await;
    ada.bring(&setup, "alpha", "admin", &mut removed).await;
    let memory = fill(server, &ada).await;
    let read = format!("/v1/facts/{}", memory.facts[0]);
    ok(server, "GET", &read, &removed.agent, None).await;
    let path = member_path("alpha", &removed);
    ada.must(&setup, "DELETE", &path, Value::Null).await;

    let team = tenant(&setup, "alpha").await;
    let before = contents(&setup, &team).await;
    assert!(before.len() > 20, "{before:?}");
    let requests = requests(&memory);
    assert!(requests.len() > 25);
    for mut human in [outsider, rival, removed] {
        for (method, path, url, body) in &requests {
            let sent = (!body.is_null()).then(|| body.clone());
            for key in [&human.agent, &human.admin] {
                let (status, reply) = server.call(method, url, Some(key), sent.clone()).await;
                assert!(
                    !reply.to_string().contains(SECRET_WORD),
                    "{method} {url} {reply}"
                );
                if *path != "/v1/scopes" {
                    assert!(
                        [StatusCode::FORBIDDEN, StatusCode::NOT_FOUND].contains(&status),
                        "{method} {url} {status} {reply}"
                    );
                    // The same words as for a team that does not exist.
                    let missing = url.replace("team.alpha", "team.nobody");
                    let mut other = sent.clone();
                    if let Some(body) = &mut other {
                        *body = serde_json::from_str(
                            &body.to_string().replace("team.alpha", "team.nobody"),
                        )
                        .expect("json");
                    }
                    let (again, twin) = server.call(method, &missing, Some(key), other).await;
                    assert_eq!(status, again, "{method} {url}");
                    assert_eq!(
                        reply.to_string().replace("team.alpha", "team.nobody"),
                        twin.to_string()
                    );
                }
            }
            let page = url.replacen("/v1/", "/api/", 1);
            let reply = human.ask(&setup, method, &page, body.clone()).await;
            assert!(
                !reply.text.contains(SECRET_WORD),
                "{method} {page} {}",
                reply.text
            );
        }
        for (tool, arguments) in tool_calls(&memory) {
            for key in [&human.agent, &human.admin] {
                let (is_error, reply) = call_tool(server, key, tool, arguments.clone()).await;
                assert!(is_error, "{tool} {reply}");
                assert!(!reply.to_string().contains(SECRET_WORD), "{tool} {reply}");
            }
        }
        for (method, path, body) in [
            ("GET", "", Value::Null),
            ("DELETE", "", Value::Null),
            ("POST", "/invites", json!({"role": "member"})),
        ] {
            let path = format!("/account/teams/alpha{path}");
            human.refused(&setup, method, &path, body, 404).await;
        }
        let path = member_path("alpha", &ada);
        human
            .refused(&setup, "DELETE", &path, Value::Null, 404)
            .await;
        let body = json!({"role": "member"});
        human.refused(&setup, "PUT", &path, body, 404).await;
    }
    assert_eq!(contents(&setup, &team).await, before);

    // The same requests work for the owner. Without this, a malformed one would prove nothing.
    for (method, path, url, body) in &requests {
        // Only one of approve and reject can work on a row.
        if path.ends_with("/reject") {
            continue;
        }
        let sent = (!body.is_null()).then(|| body.clone());
        // Only an insight whose sources changed can be confirmed.
        if path.ends_with("/confirm") {
            let (status, reply) = server.call(method, url, Some(&ada.admin), sent).await;
            assert_error(status, &reply, 400, "invalid_input");
            assert!(reply.to_string().contains("is active"), "{reply}");
            continue;
        }
        ok(server, method, url, &ada.admin, sent).await;
    }
    let (_, tools) = server
        .call(
            "POST",
            "/mcp",
            Some(&ada.agent),
            Some(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
        )
        .await;
    let known: BTreeSet<String> = tool_names(&tools).into_iter().collect();
    let tried: BTreeSet<String> = tool_calls(&memory)
        .iter()
        .map(|(tool, _)| *tool)
        .chain(TOOLS_WITHOUT_A_TEAM)
        .map(str::to_owned)
        .collect();
    assert_eq!(known, tried, "a new tool must be tried by a stranger too");
}

// spec: teams.R-002 teams.AC-002 teams.R-005
#[tokio::test(flavor = "multi_thread")]
async fn a_member_recalls_their_own_and_the_teams_memory_as_one_list() {
    let setup = Setup::open().await;
    let server = &setup.server;
    let mut ada = Human::new(&setup, "Ada").await;
    let mut bob = Human::new(&setup, "Bob").await;
    ada.create(&setup, "alpha").await;
    ada.bring(&setup, "alpha", "member", &mut bob).await;
    let (_, _, _) = server
        .commit_one(&bob.agent, "agent:a1", "the harbour opens at nine")
        .await;
    let (fact, _, _) = server
        .commit_one(&bob.agent, TEAM, "the harbour closes at six")
        .await;
    let recall = json!({
        "scopes": ["agent:a1", TEAM, "shared:team.other"], "query": "the harbour",
    });
    let found = ok(server, "POST", "/v1/recall", &bob.agent, recall.clone()).await;
    assert_eq!(statements_in(&found), ["the harbour opens at nine"]);
    assert_eq!(found["scopes_skipped"], json!(["shared:team.other"]));

    let path = format!("/v1/quarantine/{fact}/approve");
    ok(server, "POST", &path, &ada.admin, None).await;
    let found = ok(server, "POST", "/v1/recall", &bob.agent, recall).await;
    let both: BTreeSet<String> = statements_in(&found).into_iter().collect();
    assert_eq!(both.len(), 2, "{found}");
    // Ada is in the team, not in Bob's memory.
    let found = server.recall_statements(&ada.agent, TEAM, "harbour").await;
    assert_eq!(found, ["the harbour closes at six"]);
    let found = server
        .recall_statements(&ada.agent, "agent:a1", "harbour")
        .await;
    assert!(found.is_empty());

    // Two memories rank as one: the better match comes first, whichever memory holds it.
    let exact = json!({"scopes": ["agent:a1", TEAM], "query": "harbour closes six"});
    let found = ok(server, "POST", "/v1/recall", &bob.agent, exact).await;
    assert_eq!(statements_in(&found)[0], "the harbour closes at six");

    let scopes = ok(server, "GET", "/v1/scopes", &bob.agent, None).await;
    let names: BTreeSet<&str> = scopes["scopes"]
        .as_array()
        .expect("scopes")
        .iter()
        .filter_map(|summary| summary["scope"].as_str())
        .collect();
    assert_eq!(names, BTreeSet::from(["agent:a1", TEAM]));
}

// spec: teams.R-005 teams.AC-005
#[tokio::test(flavor = "multi_thread")]
async fn a_member_reviews_and_deletes_nothing_even_with_a_review_key() {
    let setup = Setup::open().await;
    let server = &setup.server;
    let mut ada = Human::new(&setup, "Ada").await;
    let mut bob = Human::new(&setup, "Bob").await;
    ada.create(&setup, "alpha").await;
    ada.bring(&setup, "alpha", "member", &mut bob).await;
    let memory = fill(server, &ada).await;
    let team = tenant(&setup, "alpha").await;
    let before = contents(&setup, &team).await;

    let page = format!("/v1/pages/{TEAM}/guide");
    let write = json!({"title": "t", "body": "b", "approve": true, "expected_version": 1});
    let mut tries: Vec<(&str, String, Value)> = requests(&memory)
        .into_iter()
        .filter(|(method, path, _, _)| {
            let words = ["quarantine", "invalidate", "purge", "retire"];
            *method == "DELETE" || words.iter().any(|word| path.contains(word))
        })
        .map(|(method, _, url, body)| (method, url, body))
        .collect();
    assert_eq!(tries.len(), 13);
    tries.push(("PUT", page, write));
    for (method, url, body) in tries {
        let sent = (!body.is_null()).then(|| body.clone());
        let (status, reply) = server.call(method, &url, Some(&bob.admin), sent).await;
        assert_error(status, &reply, 403, "forbidden");
        let path = url.replacen("/v1/", "/api/", 1);
        let reply = bob.ask(&setup, method, &path, body).await;
        assert!(!reply.status.is_success(), "{method} {path}");
    }
    assert_eq!(contents(&setup, &team).await, before);

    let waiting = |scopes: Value| scopes.pointer("/scopes/0/quarantined").cloned();
    let seen = ok(server, "GET", "/v1/scopes", &bob.admin, None).await;
    assert_eq!(waiting(seen), Some(json!(0)));
    let seen = ok(server, "GET", "/v1/scopes", &ada.admin, None).await;
    assert_eq!(waiting(seen), Some(json!(1)));

    // As an admin the same key reviews, from the next request on.
    let path = member_path("alpha", &bob);
    ada.must(&setup, "PUT", &path, json!({"role": "admin"}))
        .await;
    let path = format!("/v1/quarantine/{}/approve", memory.held_fact);
    ok(server, "POST", &path, &bob.admin, None).await;
    // The agent key of an admin still does not.
    let (status, reply) = server.call("POST", &path, Some(&bob.agent), None).await;
    assert_error(status, &reply, 403, "forbidden");
}

// spec: teams.R-001 teams.R-006 teams.R-008 teams.R-011
#[tokio::test(flavor = "multi_thread")]
async fn roles_decide_who_runs_a_team_and_it_always_has_an_owner() {
    let setup = Setup::open().await;
    let mut ada = Human::new(&setup, "Ada").await;
    let mut bob = Human::new(&setup, "Bob").await;
    let mut cy = Human::new(&setup, "Cy").await;
    ada.create(&setup, "alpha").await;
    let taken = json!({"name": "Other", "slug": "alpha"});
    bob.refused(&setup, "POST", "/account/teams", taken, 400)
        .await;
    for slug in ["A", "a", "has space", "x.y"] {
        let body = json!({"name": "N", "slug": slug});
        ada.refused(&setup, "POST", "/account/teams", body, 400)
            .await;
    }
    assert_eq!(ada.teams(&setup).await, [("alpha".into(), "owner".into())]);
    ada.bring(&setup, "alpha", "admin", &mut bob).await;
    ada.bring(&setup, "alpha", "member", &mut cy).await;

    let none = Value::Null;
    let team = "/account/teams/alpha";
    let (ada_path, bob_path, cy_path) = (
        member_path("alpha", &ada),
        member_path("alpha", &bob),
        member_path("alpha", &cy),
    );
    let role = |role: &str| json!({"role": role});
    // A member runs nothing.
    let invites = format!("{team}/invites");
    cy.refused(&setup, "POST", &invites, role("member"), 403)
        .await;
    cy.refused(&setup, "DELETE", &bob_path, none.clone(), 403)
        .await;
    let seen = cy.must(&setup, "GET", team, none.clone()).await;
    assert_eq!(seen["members"].as_array().map(Vec::len), Some(3));
    assert_eq!(seen["invites"], json!([]));
    // An admin removes members, but changes no role, removes no owner and does not delete.
    bob.refused(&setup, "PUT", &cy_path, role("admin"), 403)
        .await;
    bob.refused(&setup, "DELETE", &ada_path, none.clone(), 403)
        .await;
    bob.refused(&setup, "DELETE", team, none.clone(), 403).await;
    bob.must(&setup, "DELETE", &cy_path, none.clone()).await;
    assert!(cy.teams(&setup).await.is_empty());

    // The last owner stays until there is another.
    ada.refused(&setup, "DELETE", &ada_path, none.clone(), 403)
        .await;
    ada.refused(&setup, "PUT", &ada_path, role("member"), 403)
        .await;
    let email = setup.account(&mut ada.browser).await["user"]["email"].clone();
    let text = ada
        .refused(
            &setup,
            "POST",
            "/account/delete",
            json!({"email": email}),
            400,
        )
        .await;
    assert!(text.contains("only owner of the team ALPHA"), "{text}");
    ada.must(&setup, "PUT", &bob_path, role("owner")).await;
    ada.must(&setup, "DELETE", &ada_path, none.clone()).await;
    assert!(ada.teams(&setup).await.is_empty());
    ada.must(&setup, "POST", "/account/delete", json!({"email": email}))
        .await;

    let tenant = tenant(&setup, "alpha").await;
    let log: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_events WHERE tenant = $1 ORDER BY created_at, id",
    )
    .bind(&tenant)
    .fetch_all(&setup.db)
    .await
    .expect("log");
    assert_eq!(
        log,
        [
            "team.create",
            "team.invite",
            "team.join",
            "team.invite",
            "team.join",
            "team.remove",
            "team.role",
            "team.leave"
        ]
    );
    // Deleting takes everything of the team and nothing of a member.
    let server = &setup.server;
    server.commit_one(&bob.agent, TEAM, "team fact").await;
    server.commit_one(&bob.agent, "agent:a1", "own fact").await;
    bob.must(&setup, "DELETE", team, none).await;
    for (table, rows) in setup.rows_of(&tenant).await {
        assert_eq!(rows, 0, "{table}");
    }
    let found = server
        .recall_statements(&bob.agent, "agent:a1", "fact")
        .await;
    assert_eq!(found, ["own fact"]);
}

// spec: teams.R-006
#[tokio::test(flavor = "multi_thread")]
async fn two_owners_leaving_at_once_leave_one_behind() {
    let setup = Setup::open().await;
    let mut ada = Human::new(&setup, "Ada").await;
    let mut bob = Human::new(&setup, "Bob").await;
    for round in 0..5 {
        let slug = format!("race-{round}");
        ada.create(&setup, &slug).await;
        ada.bring(&setup, &slug, "admin", &mut bob).await;
        let (ada_path, bob_path) = (member_path(&slug, &ada), member_path(&slug, &bob));
        ada.must(&setup, "PUT", &bob_path, json!({"role": "owner"}))
            .await;
        let (one, two) = tokio::join!(
            ada.ask(&setup, "DELETE", &ada_path, Value::Null),
            bob.ask(&setup, "DELETE", &bob_path, Value::Null),
        );
        let left = [one, two]
            .iter()
            .filter(|reply| reply.status.is_success())
            .count();
        assert_eq!(left, 1);
    }
}

// spec: teams.R-007 teams.AC-007
#[tokio::test(flavor = "multi_thread")]
async fn an_invite_works_once_and_only_while_it_is_open() {
    let setup = Setup::open().await;
    let mut ada = Human::new(&setup, "Ada").await;
    let mut bob = Human::new(&setup, "Bob").await;
    let mut cy = Human::new(&setup, "Cy").await;
    ada.create(&setup, "alpha").await;
    let (look, accept) = ("/account/invite/look", "/account/invite/accept");
    let body = |invite: &str| json!({"invite": invite});

    let invite = ada.invite(&setup, "alpha", "admin").await;
    let stored = setup
        .count(format!(
            "SELECT count(*) FROM team_invites WHERE token_hash = '{invite}'"
        ))
        .await;
    assert_eq!(stored, 0, "only the hash is stored");
    let seen = bob.must(&setup, "POST", look, body(&invite)).await;
    assert_eq!(
        seen,
        json!({"slug": "alpha", "name": "ALPHA", "role": "admin", "invited_by": "Ada",
               "joined": false})
    );
    assert!(bob.teams(&setup).await.is_empty(), "looking joins nothing");
    // Someone already in the team does not use it up.
    ada.accept(&setup, &invite).await;
    assert_eq!(ada.teams(&setup).await, [("alpha".into(), "owner".into())]);
    bob.accept(&setup, &invite).await;
    assert_eq!(bob.teams(&setup).await, [("alpha".into(), "admin".into())]);

    let withdrawn = ada.invite(&setup, "alpha", "member").await;
    let page = ada
        .must(&setup, "GET", "/account/teams/alpha", Value::Null)
        .await;
    let path = format!(
        "/account/teams/alpha/invites/{}",
        uuid_at(&page, "/invites/0/id")
    );
    ada.must(&setup, "DELETE", &path, Value::Null).await;

    let old = ada.invite(&setup, "alpha", "member").await;
    sqlx::query("UPDATE team_invites SET expires_at = now()")
        .execute(&setup.db)
        .await
        .expect("age");

    // Bob may not invite any more, so the link he sent ends with his role.
    let demoted = bob.invite(&setup, "alpha", "member").await;
    let path = member_path("alpha", &bob);
    ada.must(&setup, "PUT", &path, json!({"role": "member"}))
        .await;

    ada.create(&setup, "gone").await;
    let gone = ada.invite(&setup, "gone", "member").await;
    ada.must(&setup, "DELETE", "/account/teams/gone", Value::Null)
        .await;
    for (why, dead) in [
        ("used", invite.as_str()),
        ("withdrawn", &withdrawn),
        ("too old", &old),
        ("inviter demoted", &demoted),
        ("team deleted", &gone),
        ("forged", "nonsense"),
    ] {
        for path in [look, accept] {
            let reply = cy.ask(&setup, "POST", path, body(dead)).await;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{why} {path}");
        }
    }
    assert!(cy.teams(&setup).await.is_empty());

    // Two people opening one link at once: one joins.
    let shared = ada.invite(&setup, "alpha", "member").await;
    let mut dee = Human::new(&setup, "Dee").await;
    let (one, two) = tokio::join!(
        cy.ask(&setup, "POST", accept, body(&shared)),
        dee.ask(&setup, "POST", accept, body(&shared)),
    );
    let joined = [one, two]
        .iter()
        .filter(|reply| reply.status.is_success())
        .count();
    assert_eq!(joined, 1);
    let owner = json!({"role": "owner"});
    ada.refused(&setup, "POST", "/account/teams/alpha/invites", owner, 400)
        .await;
}

// spec: teams.R-010
#[tokio::test(flavor = "multi_thread")]
async fn teams_members_and_invites_are_limited() {
    let setup = Setup::open().await;
    let mut ada = Human::new(&setup, "Ada").await;
    let mut bob = Human::new(&setup, "Bob").await;
    ada.create(&setup, "alpha").await;
    let run = |sql: String| {
        let db = setup.db.clone();
        async move {
            sqlx::query(AssertSqlSafe(sql))
                .execute(&db)
                .await
                .expect("sql")
        }
    };
    run(format!(
        "INSERT INTO team_invites (id, team_id, invited_by, token_hash, role, expires_at) \
         SELECT gen_random_uuid(), t.id, '{}', 'h' || n, 'member', now() + interval '1 day' \
         FROM teams t, generate_series(1, 49) n",
        ada.id
    ))
    .await;
    let invite = ada.invite(&setup, "alpha", "member").await;
    let path = "/account/teams/alpha/invites";
    let role = json!({"role": "member"});
    ada.refused(&setup, "POST", path, role, 400).await;

    run("INSERT INTO users (id, email, display_name) \
         SELECT gen_random_uuid(), 'filler', 'filler' FROM generate_series(1, 199)"
        .into())
    .await;
    run("INSERT INTO team_members (team_id, user_id, role) \
         SELECT t.id, u.id, 'member' FROM teams t, users u WHERE u.email = 'filler'"
        .into())
    .await;
    let body = json!({"invite": invite});
    let text = bob
        .refused(&setup, "POST", "/account/invite/accept", body, 400)
        .await;
    assert!(text.contains("200 people"), "{text}");

    run(format!(
        "WITH made AS (INSERT INTO teams (id, slug, name) \
         SELECT gen_random_uuid(), 'filler-' || n, 'F' FROM generate_series(1, 50) n RETURNING id) \
         INSERT INTO team_members (team_id, user_id, role) SELECT id, '{}', 'member' FROM made",
        bob.id
    ))
    .await;
    let body = json!({"name": "One more", "slug": "one-more"});
    let text = bob
        .refused(&setup, "POST", "/account/teams", body, 400)
        .await;
    assert!(text.contains("50 teams"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_under_a_team_name_are_not_imported() {
    let setup = Setup::open().await;
    let ada = Human::new(&setup, "Ada").await;
    let state = ok(&setup.server, "GET", "/v1/import", &ada.admin, None).await;
    let body = json!({
        "embedding_model": state["embedding_model"], "table": "episodes",
        "rows": [{"scope": TEAM}],
    });
    let (status, reply) = setup
        .server
        .call("POST", "/v1/import", Some(&ada.admin), Some(body))
        .await;
    assert_error(status, &reply, 400, "invalid_input");
    assert!(reply.to_string().contains("team."), "{reply}");
}
