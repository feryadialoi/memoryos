//! `memoryos cloud import` with the real program, from both kinds of local store
//! (specs/cloud-import.md).

use std::collections::BTreeMap;

use chrono::DateTime;
use memoryos_core::RequestContext;
use memoryos_store::{Backend, Store};
use reqwest::StatusCode;
use serde_json::{json, Value};
use tempfile::TempDir;
use uuid::Uuid;

use crate::accounts::{tenant_of, Setup};
use crate::common::{assert_error, fresh_database, test_env, uuid_at, Key};
use crate::google_stub::Person;
use crate::process::{run, Output, Running};

const SCOPE: &str = "agent:a1";

/// A computer with its own server and a filled memory.
struct Computer {
    env: Vec<(String, String)>,
    server: Running,
    key: String,
    home: TempDir,
}

impl Computer {
    async fn new(backend: Backend) -> Self {
        let home = tempfile::tempdir().expect("home");
        let (url, store) = match backend {
            Backend::Postgres => (fresh_database().await, "postgres"),
            Backend::Sqlite => (
                format!("sqlite://{}/memoryos.db", home.path().display()),
                "sqlite",
            ),
        };
        let mut env = test_env(&url);
        env.push(("MEMORYOS_STORE".into(), store.into()));
        env.push(("HOME".into(), home.path().display().to_string()));
        assert!(run(&env, &["migrate"]).await.success);
        let args = "key create --tenant local --name k --scopes * --max-trust system --admin";
        let args: Vec<&str> = args.split(' ').collect();
        let made = run(&env, &args).await;
        assert!(made.success, "{}", made.stderr);
        Self {
            server: Running::start(env.clone(), &["serve"]).await,
            env,
            key: made.stdout.trim().to_owned(),
            home,
        }
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> Value {
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("method");
        let response = reqwest::Client::new()
            .request(method, format!("{}{path}", self.server.url))
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .expect("send");
        let status = response.status();
        let body = response.json().await.unwrap_or(Value::Null);
        assert!(status.is_success(), "{path} {status} {body}");
        body
    }

    async fn commit(&self, scope: &str, fact: Value) -> Uuid {
        let body = json!({"scope": scope, "source": "test", "content": "said so", "facts": [fact]});
        uuid_at(&self.call("POST", "/v1/commits", body).await, "/facts/0/id")
    }

    async fn fill(&self) -> Uuid {
        let fact = |text: &str, extra: Value| {
            let mut fact = json!({"statement": text, "predicate": "works_on",
                "subject": {"name": "Ada", "kind": "person"}});
            for (name, value) in extra.as_object().expect("extra") {
                fact[name] = value.clone();
            }
            fact
        };
        let engine = json!({"object": {"name": "The Engine", "kind": "project"}});
        let first = self
            .commit(SCOPE, fact("Ada draws The Engine", engine))
            .await;
        let next = json!({"supersedes": first});
        let second = self
            .commit(SCOPE, fact("Ada builds The Engine 机器", next))
            .await;
        let until = json!({"expires_at": "2099-01-01T00:00:00Z", "predicate": "is_on_leave"});
        let third = self.commit(SCOPE, fact("Ada is on leave", until)).await;
        let plain = json!({"predicate": "plays"});
        let fourth = self.commit(SCOPE, fact("Ada plays chess", plain)).await;
        for (version, text) in ["one", "two"].iter().enumerate() {
            let body =
                json!({"content": text, "expected_version": (version > 0).then_some(version)});
            self.call("PUT", "/v1/agents/a1/blocks/persona", body).await;
        }
        for (version, text) in ["# Plan\n\nFirst", "# Plan\n\nSecond, \"quoted\""]
            .iter()
            .enumerate()
        {
            let body = json!({"title": "Plan", "body": text, "approve": true, "expected_version": (version > 0).then_some(version)});
            self.call("PUT", &format!("/v1/pages/{SCOPE}/plan"), body)
                .await;
        }
        let source = |id: Uuid| json!({"kind": "fact", "id": id});
        let sources = [source(second), source(third), source(fourth)];
        let insight = json!({"scope": SCOPE, "level": "context", "sources": sources,
            "statement": "Ada and The Engine belong together"});
        self.call("POST", "/v1/insights", insight).await;
        self.call(
            "POST",
            "/v1/reflect/decline",
            json!({"scope": SCOPE, "topic_key": Uuid::now_v7(), "fact_set": "a".repeat(64)}),
        )
        .await;
        second
    }

    /// As `memoryos login` leaves it.
    fn log_in(&self, url: &str, admin: &Key) {
        let folder = self.home.path().join(".config/memoryos");
        std::fs::create_dir_all(&folder).expect("folder");
        let stored = json!({"url": url, "agent_key": "mos_agent", "admin_key": admin.token,
            "account": "ada@example.com"});
        std::fs::write(folder.join("credentials.json"), stored.to_string()).expect("write");
    }

    async fn import(&self) -> Output {
        run(&self.env, &["cloud", "import", "--no-open"]).await
    }

    async fn store(&self) -> Store {
        let value = |name: &str| {
            let found = self.env.iter().find(|(key, _)| key == name);
            found.expect("set").1.clone()
        };
        let backend = value("MEMORYOS_STORE").parse().expect("backend");
        Store::connect(backend, &value("DATABASE_URL"), 2)
            .await
            .expect("connect")
    }
}

/// Every row of a tenant but the audit log, in a form that does not depend on the database.
async fn rows(store: &Store, tenant: &str) -> BTreeMap<String, Vec<String>> {
    let ctx = RequestContext {
        tenant: tenant.to_owned(),
        actor: "test".into(),
    };
    let (sender, mut lines) = tokio::sync::mpsc::channel::<String>(8);
    let mut tables = BTreeMap::<String, Vec<String>>::new();
    let read = async {
        while let Some(line) = lines.recv().await {
            let line: Value = serde_json::from_str(&line).expect("json");
            if let (Some(table), Some(row)) = (line["table"].as_str(), line.get("row")) {
                let row = plain(row.clone()).to_string();
                tables.entry(table.to_owned()).or_default().push(row);
            }
        }
    };
    let (sent, ()) = tokio::join!(store.export_tenant(&ctx, sender), read);
    sent.expect("export");
    tables.remove("audit_events");
    tables.values_mut().for_each(|rows| rows.sort());
    tables
}

/// One spelling for the same moment and the same vector.
fn plain(value: Value) -> Value {
    match value {
        Value::Object(row) => row.into_iter().map(|(k, v)| (k, plain(v))).collect(),
        Value::String(text) => match DateTime::parse_from_rfc3339(&text) {
            Ok(time) => json!(time.timestamp_micros()),
            Err(_) if text.starts_with("[0") || text.starts_with("[-") => {
                let numbers = text.trim_matches(['[', ']']).split(',');
                let bits = numbers.map(|n| n.parse::<f32>().expect("number").to_bits());
                json!(bits.collect::<Vec<_>>())
            }
            Err(_) => Value::String(text),
        },
        other => other,
    }
}

struct Cloud {
    setup: Setup,
    admin: Key,
    agent: Key,
    tenant: String,
}

impl Cloud {
    async fn new() -> Self {
        Self::of(Setup::open().await).await
    }

    async fn of(setup: Setup) -> Self {
        let mut ada = setup.sign_in(&Person::named("Ada")).await;
        let (agent, admin) = setup.device(&mut ada).await;
        let tenant = tenant_of(&setup.account(&mut ada).await);
        Self {
            setup,
            admin,
            agent,
            tenant,
        }
    }

    async fn rows(&self) -> BTreeMap<String, Vec<String>> {
        let store = Store::connect(Backend::Postgres, &self.setup.server.database_url, 2);
        rows(&store.await.expect("connect"), &self.tenant).await
    }

    async fn send(&self, key: &Key, table: &str, rows: Value) -> (StatusCode, Value) {
        let body = json!({"embedding_model": memoryos_core::EMBEDDING_MODEL, "table": table,
            "rows": rows});
        let server = &self.setup.server;
        server
            .call("POST", "/v1/import", Some(key), Some(body))
            .await
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> Value {
        let server = &self.setup.server;
        let (status, body) = server
            .call(method, path, Some(&self.admin), Some(body))
            .await;
        assert!(status.is_success(), "{path} {status} {body}");
        body
    }
}

async fn moves_everything(backend: Backend) {
    let (computer, cloud) = (Computer::new(backend).await, Cloud::new().await);
    let current = computer.fill().await;
    let store = computer.store().await;
    let here = rows(&store, "local").await;
    for table in [
        "fact_mentions",
        "insight_sources",
        "page_sections",
        "reflect_declines",
    ] {
        assert!(here.contains_key(table), "nothing in {table} to move");
    }

    computer.log_in(&cloud.setup.server.url, &cloud.admin);
    let done = computer.import().await;
    assert!(done.success, "{}{}", done.stdout, done.stderr);
    assert_eq!(cloud.rows().await, here, "{}", done.stdout);
    assert_eq!(rows(&store, "local").await, here, "the import only reads");

    let query = json!({"scopes": [SCOPE], "query": "The Engine"});
    let found = |body: &Value| {
        let facts = body["facts"].as_array().expect("facts");
        facts
            .iter()
            .map(|fact| uuid_at(fact, "/fact/id"))
            .collect::<Vec<_>>()
    };
    let there = cloud.call("POST", "/v1/recall", query.clone()).await;
    let local = computer.call("POST", "/v1/recall", query).await;
    assert_eq!(found(&there), found(&local));

    // Again, after work on both sides.
    let replaced = json!({"scope": SCOPE, "source": "test", "content": "c", "facts": [
        {"statement": "Ada paints", "predicate": "works_on", "supersedes": current,
         "subject": {"name": "Ada", "kind": "person"}}]});
    cloud.call("POST", "/v1/commits", replaced).await;
    let page = json!({"title": "Plan", "body": "# Plan\n\nThird, here", "approve": true, "expected_version": 2});
    computer
        .call("PUT", &format!("/v1/pages/{SCOPE}/plan"), page)
        .await;
    let block = json!({"content": "three, there", "expected_version": 2});
    cloud
        .call("PUT", "/v1/agents/a1/blocks/persona", block)
        .await;
    let again = computer.import().await;
    assert!(again.success, "{}{}", again.stdout, again.stderr);
    assert!(
        again
            .stdout
            .contains("Kept the account's own block persona in a1"),
        "{}",
        again.stdout
    );
    let history = format!("/v1/facts/{current}");
    let fact = cloud.call("GET", &history, Value::Null).await;
    assert!(!fact["superseded_by"].is_null(), "stays replaced: {fact}");
    let page = cloud
        .call("GET", &format!("/v1/pages/{SCOPE}/plan"), Value::Null)
        .await;
    assert!(page.to_string().contains("Third, here"), "{page}");
    let block = cloud
        .call("GET", "/v1/agents/a1/blocks/persona", Value::Null)
        .await;
    assert!(block.to_string().contains("three, there"), "{block}");
}

// spec: cloud-import.R-001 cloud-import.AC-001 cloud-import.R-002 cloud-import.AC-004 cloud-import.R-007
#[tokio::test(flavor = "multi_thread")]
async fn a_postgres_memory_moves_whole_and_again() {
    moves_everything(Backend::Postgres).await;
}

// spec: cloud-import.R-001 cloud-import.AC-001 cloud-import.R-002 cloud-import.AC-004
#[tokio::test(flavor = "multi_thread")]
async fn a_sqlite_memory_moves_whole_and_again() {
    moves_everything(Backend::Sqlite).await;
}

// spec: cloud-import.R-004
#[tokio::test(flavor = "multi_thread")]
async fn what_the_account_already_names_is_not_doubled() {
    let (computer, cloud) = (Computer::new(Backend::Postgres).await, Cloud::new().await);
    computer.fill().await;
    let (known, _, _) = cloud
        .setup
        .server
        .commit_one(&cloud.agent, SCOPE, "Ada sings")
        .await;
    let page = json!({"title": "Plan", "body": "the account's", "approve": true});
    cloud
        .call("PUT", &format!("/v1/pages/{SCOPE}/plan"), page)
        .await;

    computer.log_in(&cloud.setup.server.url, &cloud.admin);
    let done = computer.import().await;
    assert!(done.success, "{}{}", done.stdout, done.stderr);
    assert!(
        done.stdout.contains("page plan in agent:a1"),
        "{}",
        done.stdout
    );
    let query = "SELECT count(*) FROM entities WHERE normalized_name = 'ada'".to_owned();
    assert_eq!(cloud.setup.count(query).await, 1);
    let query = format!(
        "SELECT count(*) FROM facts WHERE subject_id = (SELECT subject_id FROM facts WHERE id = '{known}')"
    );
    assert_eq!(cloud.setup.count(query).await, 5);
    let page = cloud
        .call("GET", &format!("/v1/pages/{SCOPE}/plan"), Value::Null)
        .await;
    assert!(page.to_string().contains("the account's"), "{page}");
}

/// The server never sees an interrupted import as such: it is one that sent fewer rows.
// spec: cloud-import.R-003 cloud-import.AC-003
#[tokio::test(flavor = "multi_thread")]
async fn an_import_continues_where_it_stopped() {
    let (computer, cloud) = (Computer::new(Backend::Postgres).await, Cloud::new().await);
    computer.fill().await;
    let store = computer.store().await;
    let here = rows(&store, "local").await;
    let ctx = RequestContext {
        tenant: "local".into(),
        actor: "test".into(),
    };
    let (sender, mut lines) = tokio::sync::mpsc::channel(1000);
    store.export_tenant(&ctx, sender).await.expect("export");
    while let Some(line) = lines.recv().await {
        let mut line: Value = serde_json::from_str(&line).expect("json");
        let Some(table) = line["table"].as_str().map(str::to_owned) else {
            continue;
        };
        if table == "fact_sources" {
            break;
        }
        if table == "facts" {
            line["row"]["superseded_by"] = Value::Null;
        }
        let (status, body) = cloud.send(&cloud.admin, &table, json!([line["row"]])).await;
        assert_eq!(status, StatusCode::OK, "{table} {body}");
    }
    computer.log_in(&cloud.setup.server.url, &cloud.admin);
    let done = computer.import().await;
    assert!(done.success, "{}{}", done.stdout, done.stderr);
    assert_eq!(cloud.rows().await, here);
}

// spec: cloud-limits.R-002
#[tokio::test(flavor = "multi_thread")]
async fn a_memory_too_big_for_an_account_is_not_sent() {
    let small = [("MEMORYOS_SIGNUP", "open"), ("MEMORYOS_MEMORY_MAX_MB", "1")];
    let cloud = Cloud::of(Setup::with(&small).await).await;
    let computer = Computer::new(Backend::Sqlite).await;
    computer.fill().await;
    for _ in 0..11 {
        let body = json!({"scope": SCOPE, "source": "test", "content": "long notes ".repeat(9_000),
            "facts": [{"statement": "Ada likes tea", "predicate": "likes",
                "subject": {"name": "Ada", "kind": "person"}}]});
        computer.call("POST", "/v1/commits", body).await;
    }
    computer.log_in(&cloud.setup.server.url, &cloud.admin);
    let refused = computer.import().await;
    assert!(!refused.success);
    let expected = "is 2 MB and an account holds 1 MB. Nothing was sent";
    assert!(refused.stderr.contains(expected), "{}", refused.stderr);
    assert!(cloud.rows().await.values().all(Vec::is_empty));
}

// spec: cloud-import.R-005 cloud-import.AC-005 cloud-import.R-006
#[tokio::test(flavor = "multi_thread")]
async fn rows_of_others_and_unknown_rows_are_refused() {
    let cloud = Cloud::new().await;
    let server = &cloud.setup.server;
    let mut bea = cloud.setup.sign_in(&Person::named("Bea")).await;
    let (bea_agent, bea) = cloud.setup.device(&mut bea).await;
    let (theirs, _, episode) = server.commit_one(&cloud.agent, SCOPE, "Ada sings").await;
    let before = cloud.rows().await;
    let fact = serde_json::from_str::<Value>(&before["facts"][0]).expect("row");
    let entity = fact["subject_id"].clone();

    // Rows as they would be sent, taken from Ada.
    let ada = Store::connect(Backend::Postgres, &server.database_url, 2)
        .await
        .expect("connect");
    let (sender, mut lines) = tokio::sync::mpsc::channel(1000);
    let ctx = RequestContext {
        tenant: cloud.tenant.clone(),
        actor: "test".into(),
    };
    ada.export_tenant(&ctx, sender).await.expect("export");
    let mut sent = BTreeMap::new();
    while let Some(line) = lines.recv().await {
        let mut line: Value = serde_json::from_str(&line).expect("json");
        if let Some(table) = line["table"].as_str().map(str::to_owned) {
            sent.insert(table, line["row"].take());
        }
    }
    let with = |table: &str, column: &str, value: Value| {
        let mut row = sent[table].clone();
        row[column] = value;
        row
    };
    let new_id = || json!(Uuid::now_v7());
    let cases = [
        ("facts", with("facts", "id", new_id()), "point at entities"),
        (
            "fact_sources",
            sent["fact_sources"].clone(),
            "point at facts",
        ),
        (
            "fact_links",
            json!({"id": theirs, "superseded_by": theirs}),
            "does not have",
        ),
        ("episodes", sent["episodes"].clone(), "already in use"),
        ("entities", with("entities", "id", entity), "already in use"),
        (
            "entities",
            with("entities", "scope", json!("everyone")),
            "scope",
        ),
        (
            "entities",
            with("entities", "color", json!("red")),
            "no column color",
        ),
        (
            "entities",
            with("entities", "embedding", json!("[1,2]")),
            "dimensions",
        ),
        (
            "facts",
            with("facts", "superseded_by", new_id()),
            "fact_links",
        ),
        ("api_keys", json!({}), "not a table"),
        ("audit_events", json!({}), "not a table"),
    ];
    for (table, row, reason) in cases {
        let (status, body) = cloud.send(&bea, table, json!([row])).await;
        assert_error(status, &body, 400, "invalid_input");
        assert!(body.to_string().contains(reason), "{table}: {body}");
    }
    let (_, state) = server.call("GET", "/v1/import", Some(&bea), None).await;
    for (table, count) in state["counts"].as_object().expect("counts") {
        assert_eq!(count, 0, "{table}");
    }
    assert_eq!(cloud.rows().await, before);
    let episode = format!("/v1/episodes/{episode}");
    assert_eq!(server.call("GET", &episode, Some(&bea), None).await.0, 404);

    // An agent's key, and a key that is no person's.
    let entities = json!([sent["entities"]]);
    let (status, body) = cloud.send(&bea_agent, "entities", entities.clone()).await;
    assert_error(status, &body, 403, "forbidden");
    let operator = server.root("agentos").await;
    let (status, body) = cloud.send(&operator, "entities", entities.clone()).await;
    assert_error(status, &body, 403, "forbidden");
    let body = json!({"embedding_model": "other", "table": "entities", "rows": entities});
    let (status, body) = server
        .call("POST", "/v1/import", Some(&bea), Some(body))
        .await;
    assert_error(status, &body, 400, "invalid_input");
}

// ---- A public address ---------------------------------------------------------------------------

// spec: cloud-import.R-008 cloud-import.AC-008 cloud-import.R-009
#[tokio::test(flavor = "multi_thread")]
async fn one_address_cannot_spend_the_budget_of_another() {
    let setup = Setup::with(&[
        ("MEMORYOS_CLIENT_IP_HEADER", "X-Real-IP"),
        ("MEMORYOS_PUBLIC_URL", "https://memory.example"),
    ])
    .await;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let get = |path: &str, from: &str| {
        http.get(format!("{}{path}", setup.server.url))
            .header("X-Real-IP", from)
            .bearer_auth(if path.starts_with("/v1") { from } else { "" })
            .send()
    };
    // 100 at once and 20 a second for tokens, 60 and 1 for sign-ins.
    for (path, answer) in [("/v1/scopes", 401), ("/auth/google/login", 303)] {
        // Many at a time: one after another, a slow machine would never be faster than the refill.
        let mut limited = false;
        for _ in 0..20 {
            let calls = (0..200).map(|_| get(path, "203.0.113.7"));
            for sent in futures_util::future::join_all(calls).await {
                let status = sent.expect("send").status();
                if status == StatusCode::TOO_MANY_REQUESTS {
                    limited = true;
                } else {
                    assert_eq!(status, answer, "{path}");
                }
            }
            if limited {
                break;
            }
        }
        assert!(limited, "{path}");
        let other = get(path, "203.0.113.8").await.expect("send");
        assert_eq!(other.status(), answer, "{path}");
        assert_eq!(
            other.headers()["strict-transport-security"],
            "max-age=31536000"
        );
    }
    let key = setup.server.root("t").await;
    let new = http
        .get(format!("{}/v1/scopes", setup.server.url))
        .header("X-Real-IP", "203.0.113.8")
        .bearer_auth(&key.token)
        .send();
    assert_eq!(new.await.expect("send").status(), StatusCode::OK);
}

/// As on a computer whose memory is older than mentions and that never ran `memoryos graph repair`.
// spec: cloud-import.R-011 cloud-import.AC-011
#[tokio::test(flavor = "multi_thread")]
async fn a_memory_that_was_never_repaired_arrives_linked() {
    let (computer, cloud) = (Computer::new(Backend::Postgres).await, Cloud::new().await);
    computer.fill().await;
    let store = computer.store().await;
    let repaired = rows(&store, "local").await;
    assert!(repaired.contains_key("fact_mentions"));

    let url = &computer.env.iter().find(|(key, _)| key == "DATABASE_URL");
    let db = sqlx::PgPool::connect(&url.expect("url").1)
        .await
        .expect("connect");
    for sql in [
        "DELETE FROM fact_mentions",
        "INSERT INTO entities (id, tenant, scope, kind, name, normalized_name, embedding, linked) \
         SELECT gen_random_uuid(), tenant, scope, 'tool', name, normalized_name, embedding, true \
         FROM entities WHERE normalized_name = 'the engine'",
    ] {
        let done = sqlx::query(sql).execute(&db).await.expect("sql");
        assert!(done.rows_affected() > 0, "{sql}");
    }

    computer.log_in(&cloud.setup.server.url, &cloud.admin);
    for _ in 0..2 {
        let done = computer.import().await;
        assert!(done.success, "{}{}", done.stdout, done.stderr);
        assert_eq!(cloud.rows().await, repaired, "{}", done.stdout);
    }
}
