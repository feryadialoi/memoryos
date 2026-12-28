//! What one person may use, and how many new people a day (specs/cloud-limits.md).

use reqwest::StatusCode;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::accounts::{Browser, Setup};
use crate::common::uuid_at;
use crate::google_stub::{Flaw, Person};
use crate::teams::{ok, Human};

const OPEN: (&str, &str) = ("MEMORYOS_SIGNUP", "open");

/// 99 KB, close to the most one source text can hold.
fn chunk() -> String {
    "zanzibar notes ".repeat(6_600)
}

fn commit(scope: &str, content: &str) -> Value {
    json!({
        "scope": scope, "source": "test", "content": content,
        "facts": [{"statement": "Ada likes tea", "subject": {"name": "Ada", "kind": "person"},
                   "predicate": "likes"}],
    })
}

// spec: cloud-limits.R-001 cloud-limits.AC-001 cloud-limits.R-008
#[tokio::test(flavor = "multi_thread")]
async fn a_full_memory_can_be_read_and_emptied_but_not_added_to() {
    let setup = Setup::with(&[OPEN, ("MEMORYOS_MEMORY_MAX_MB", "1")]).await;
    let mut ada = Human::new(&setup, "Ada").await;
    let bea = Human::new(&setup, "Bea").await;
    let server = &setup.server;
    let scope = "agent:a";
    let mut episodes = Vec::new();
    let refused = loop {
        let body = commit(scope, &chunk());
        let (status, reply) = server
            .call("POST", "/v1/commits", Some(&ada.agent), Some(body))
            .await;
        if status != StatusCode::OK {
            break (status, reply);
        }
        episodes.push(uuid_at(&reply, "/episode_id"));
        assert!(episodes.len() < 20, "never full");
    };
    // So it takes about ten.
    assert!((9..=11).contains(&episodes.len()), "{}", episodes.len());
    assert_eq!(refused.0, StatusCode::FORBIDDEN, "{}", refused.1);
    assert_eq!(refused.1["error"]["code"], "memory_full");

    let state = ok(server, "GET", "/v1/import", &ada.admin, None).await;
    let fact =
        ok(server, "GET", "/v1/facts?scope=agent:a", &ada.agent, None).await["facts"][0].clone();
    let before = state["counts"].clone();
    let row = json!({"id": Uuid::now_v7(), "scope": scope, "source": "x", "trust": "agent",
        "content": "x", "metadata": {}, "occurred_at": "2026-01-01T00:00:00Z",
        "created_at": "2026-01-01T00:00:00Z"});
    let source = json!({"kind": "fact", "id": fact["id"]});
    for (method, path, body) in [
        (
            "PUT",
            "/v1/pages/agent:a/guide",
            json!({"title": "T", "body": "text"}),
        ),
        (
            "PUT",
            "/v1/agents/a/blocks/notes",
            json!({"content": "text"}),
        ),
        (
            "POST",
            "/v1/insights",
            json!({"scope": scope, "level": "context",
            "statement": "Ada and tea", "sources": [source, source]}),
        ),
        (
            "POST",
            "/v1/import",
            json!({"embedding_model": state["embedding_model"],
            "table": "episodes", "rows": [row]}),
        ),
    ] {
        let (status, reply) = server
            .call(method, path, Some(&ada.admin), Some(body))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path} {reply}");
        assert_eq!(reply["error"]["code"], "memory_full", "{path}");
    }
    let after = ok(server, "GET", "/v1/import", &ada.admin, None).await;
    assert_eq!(after["counts"], before);

    let query = json!({"scopes": [scope], "query": "tea"});
    let found = ok(server, "POST", "/v1/recall", &ada.agent, Some(query)).await;
    assert!(!found["facts"].as_array().expect("facts").is_empty());
    let export = ada.ask(&setup, "GET", "/account/export", Value::Null).await;
    assert!(export.status.is_success() && export.text.contains("\"end\""));
    let space = ada
        .ask(&setup, "GET", "/account/space", Value::Null)
        .await
        .json();
    assert!(
        space["used_bytes"].as_i64() >= space["max_bytes"].as_i64(),
        "{space}"
    );

    // Somebody else has room, and so does a team of the same person.
    let body = commit(scope, "short");
    ok(
        server,
        "POST",
        "/v1/commits",
        &bea.agent,
        Some(body.clone()),
    )
    .await;
    ada.create(&setup, "alpha").await;
    let in_team = commit("shared:team.alpha", "short");
    ok(server, "POST", "/v1/commits", &ada.agent, Some(in_team)).await;
    let team = ada
        .ask(&setup, "GET", "/account/space?team=alpha", Value::Null)
        .await
        .json();
    let used = team["used_bytes"].as_i64().expect("used");
    assert!((1..100_000).contains(&used), "{team}");
    let mut bea = bea;
    let other = bea
        .ask(&setup, "GET", "/account/space?team=alpha", Value::Null)
        .await;
    assert_eq!(other.status, StatusCode::FORBIDDEN);

    for id in &episodes[..3] {
        let path = format!("/v1/episodes/{id}/purge");
        ok(server, "POST", &path, &ada.admin, None).await;
    }
    ok(server, "POST", "/v1/commits", &ada.agent, Some(body)).await;
}

// spec: cloud-limits.R-003 cloud-limits.AC-003
#[tokio::test(flavor = "multi_thread")]
async fn the_keys_and_browsers_of_a_person_share_one_budget() {
    let setup = Setup::with(&[OPEN, ("MEMORYOS_PERSON_RPS", "5")]).await;
    let mut ada = Human::new(&setup, "Ada").await;
    let bea = Human::new(&setup, "Bea").await;
    // The budget fills up again while the test runs, so a slow machine may need more than one burst.
    // One call per burst is far below the limit: only the agent key's calls can use it up.
    let (mut admin_refused, mut browser_refused) = (false, false);
    for _ in 0..20 {
        let calls = (0..60).map(|_| {
            setup
                .server
                .call("GET", "/v1/scopes", Some(&ada.agent), None)
        });
        futures_util::future::join_all(calls).await;
        if admin_refused {
            let page = ada.ask(&setup, "GET", "/account", Value::Null).await;
            browser_refused = page.status == StatusCode::TOO_MANY_REQUESTS;
        } else {
            let (status, _) = setup
                .server
                .call("GET", "/v1/scopes", Some(&ada.admin), None)
                .await;
            admin_refused = status == StatusCode::TOO_MANY_REQUESTS;
        }
        if browser_refused {
            break;
        }
    }
    assert!(admin_refused, "the review key has a budget of its own");
    assert!(browser_refused, "the browser has a budget of its own");
    ok(&setup.server, "GET", "/v1/scopes", &bea.agent, None).await;
}

// spec: cloud-limits.R-005
#[tokio::test(flavor = "multi_thread")]
async fn a_person_owns_at_most_five_teams() {
    let setup = Setup::open().await;
    let mut ada = Human::new(&setup, "Ada").await;
    let mut bob = Human::new(&setup, "Bob").await;
    for n in 0..5 {
        ada.create(&setup, &format!("team-{n}")).await;
    }
    let sixth = json!({"name": "Six", "slug": "six"});
    let text = ada
        .refused(&setup, "POST", "/account/teams", sixth, 400)
        .await;
    assert!(text.contains("5 teams"), "{text}");
    bob.create(&setup, "bobs").await;
    let invite = bob.invite(&setup, "bobs", "member").await;
    let joined = ada
        .ask(
            &setup,
            "POST",
            "/account/invite/accept",
            json!({"invite": invite}),
        )
        .await;
    assert!(joined.status.is_success(), "{}", joined.text);
    let path = format!("/account/teams/bobs/members/{}", ada.id);
    let owner = json!({"role": "owner"});
    let text = bob.refused(&setup, "PUT", &path, owner, 400).await;
    assert!(text.contains("5 teams"), "{text}");
}

// spec: cloud-limits.R-006 cloud-limits.AC-006
#[tokio::test(flavor = "multi_thread")]
async fn open_signup_takes_a_number_of_new_people_a_day() {
    let settings = [
        OPEN,
        ("MEMORYOS_SIGNUP_PER_DAY", "2"),
        ("MEMORYOS_SIGNUP_EMAILS", "eve@example.com"),
    ];
    let setup = Setup::with(&settings).await;
    setup.sign_in(&Person::named("Ada")).await;
    let try_in = |name: &'static str| {
        let setup = &setup;
        async move {
            let person = Person::named(name);
            setup
                .try_sign_in(&mut Browser::default(), &person, Flaw::None)
                .await
                .location
        }
    };
    // Two at once for the last place.
    let (one, two) = tokio::join!(try_in("Bea"), try_in("Cy"));
    let mut last = [one, two];
    last.sort();
    assert_eq!(last, ["/", "/?signin=full"]);
    assert_eq!(try_in("Dee").await, "/?signin=full");
    assert_eq!(try_in("Eve").await, "/");
    assert_eq!(try_in("Ada").await, "/");
    assert_eq!(setup.count("SELECT count(*) FROM users".into()).await, 3);
    sqlx::query("UPDATE users SET created_at = created_at - interval '25 hours'")
        .execute(&setup.db)
        .await
        .expect("a day later");
    assert_eq!(try_in("Dee").await, "/");
}
