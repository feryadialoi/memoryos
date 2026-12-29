#![cfg(feature = "integration-sqlite")]

#[macro_use]
#[path = "pages_shared/mod.rs"]
mod pages_shared;

#[macro_use]
#[path = "insights_shared/mod.rs"]
mod insights_shared;

use std::process::Stdio;
use std::time::{Duration, Instant};

use memoryos_core::{MemoryStore, Trust};
use memoryos_store::SqliteStore;
use reqwest::StatusCode;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::process::{Child, Command};

const BINARY: &str = env!("CARGO_BIN_EXE_memoryos");

fn database_url(directory: &TempDir) -> String {
    format!("sqlite://{}/memoryos.db", directory.path().display())
}

fn env(database_url: &str) -> Vec<(String, String)> {
    vec![
        ("MEMORYOS_STORE".to_owned(), "sqlite".to_owned()),
        ("DATABASE_URL".to_owned(), database_url.to_owned()),
        ("MEMORYOS_TEST_EMBEDDER".to_owned(), "0".to_owned()),
        ("MEMORYOS_RERANKER".to_owned(), "off".to_owned()),
    ]
}

fn command(env: &[(String, String)], args: &[&str]) -> Command {
    let mut command = Command::new(BINARY);
    command
        .env_clear()
        .envs(
            env.iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        )
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

struct Output {
    success: bool,
    stdout: String,
    stderr: String,
}

async fn run(env: &[(String, String)], args: &[&str]) -> Output {
    let output = tokio::time::timeout(Duration::from_secs(60), command(env, args).output())
        .await
        .expect("command timeout")
        .expect("run memoryos");
    Output {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

async fn create_key(env: &[(String, String)], tenant: &str) -> String {
    let output = run(
        env,
        &[
            "key",
            "create",
            "--tenant",
            tenant,
            "--name",
            "sqlite-test",
            "--scopes",
            "*",
            "--max-trust",
            "system",
            "--admin",
        ],
    )
    .await;
    assert!(output.success, "{}", output.stderr);
    output.stdout.trim().to_owned()
}

struct Running {
    child: Child,
    url: String,
    http: reqwest::Client,
}

impl Running {
    async fn start(env: &[(String, String)]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        drop(listener);
        let mut env = env.to_vec();
        env.push(("MEMORYOS_BIND".to_owned(), format!("127.0.0.1:{port}")));
        let child = command(&env, &["serve"]).spawn().expect("start memoryos");
        let running = Self {
            child,
            url: format!("http://127.0.0.1:{port}"),
            http: reqwest::Client::new(),
        };
        running.wait_for("/readyz").await;
        running
    }

    async fn wait_for(&self, path: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let response = self.http.get(format!("{}{path}", self.url)).send().await;
            if response.is_ok_and(|response| response.status().is_success()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("memoryos did not answer {path}");
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let response = self
            .http
            .request(
                method.parse().expect("method"),
                format!("{}{path}", self.url),
            )
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .expect("request");
        let status = response.status();
        let body = response.json().await.expect("JSON response");
        (status, body)
    }

    async fn stop(self) -> Output {
        let pid = self.child.id().expect("process id").to_string();
        let status = std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .expect("signal memoryos");
        assert!(status.success());
        let output = tokio::time::timeout(Duration::from_secs(40), self.child.wait_with_output())
            .await
            .expect("shutdown timeout")
            .expect("wait for memoryos");
        Output {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

fn statement(text: &str) -> Value {
    json!({
        "statement": text,
        "subject": {"name": "Ada", "kind": "person"},
        "predicate": "fact_about"
    })
}

async fn recall(server: &Running, token: &str) -> Value {
    let (status, body) = server
        .call(
            "POST",
            "/v1/recall",
            token,
            json!({"scopes": ["agent:a1"], "query": "Ada lives"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The server in this process on a fresh SQLite file. Dropping the guard stops it and removes the
/// file.
struct SqliteGuard {
    shutdown: tokio_util::sync::CancellationToken,
    _directory: TempDir,
}

impl Drop for SqliteGuard {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn sqlite() -> (pages_shared::Harness, SqliteGuard) {
    let directory = TempDir::new().expect("temporary directory");
    let url = database_url(&directory);
    let store = SqliteStore::connect(&url).await.expect("connect");
    store.migrate().await.expect("migrate");
    let env = env(&url);
    let config = memoryos_server::config::Config::from_lookup(|name| {
        env.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    })
    .expect("test configuration");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let shutdown = tokio_util::sync::CancellationToken::new();
    tokio::spawn(memoryos_server::app::serve(
        config,
        listener,
        shutdown.clone(),
    ));
    let base = format!("http://{address}");
    let http = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let health = http.get(format!("{base}/healthz")).send().await;
        if health.is_ok_and(|response| response.status().is_success()) {
            break;
        }
        assert!(Instant::now() < deadline, "the server did not come up");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let store: std::sync::Arc<dyn MemoryStore> = std::sync::Arc::new(store);
    let harness = pages_shared::Harness::new(base, store, "pages-tenant");
    (
        harness,
        SqliteGuard {
            shutdown,
            _directory: directory,
        },
    )
}

mod pages {
    use super::sqlite;

    page_scenarios!(sqlite);
}

mod insights {
    use super::sqlite;

    insight_scenarios!(sqlite);
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_migrate_and_key_administration_work_without_postgres() {
    let directory = TempDir::new().expect("temporary directory");
    let url = database_url(&directory);
    let env = env(&url);

    for _ in 0..2 {
        let output = run(&env, &["migrate"]).await;
        assert!(output.success, "{}", output.stderr);
    }

    let token = create_key(&env, "sqlite-tenant").await;
    assert!(token.starts_with("mos_"));
    let store = SqliteStore::connect(&url).await.expect("connect");
    let key = store
        .find_api_key(&memoryos_server::auth::hash_token(&token))
        .await
        .expect("find key")
        .expect("created key");
    assert_eq!(key.tenant, "sqlite-tenant");
    assert_eq!(key.max_trust, Trust::System);
    assert!(key.is_admin);

    let output = run(&env, &["key", "revoke", &key.id.to_string()]).await;
    assert!(output.success, "{}", output.stderr);
    assert!(store
        .find_api_key(&memoryos_server::auth::hash_token(&token))
        .await
        .expect("find revoked key")
        .is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite_rest_mcp_and_restart_work_without_postgres() {
    let directory = TempDir::new().expect("temporary directory");
    let url = database_url(&directory);
    let env = env(&url);
    let output = run(&env, &["migrate"]).await;
    assert!(output.success, "{}", output.stderr);
    let token = create_key(&env, "sqlite-tenant").await;

    let server = Running::start(&env).await;
    let (status, committed) = server
        .call(
            "POST",
            "/v1/commits",
            &token,
            json!({
                "scope": "agent:a1",
                "source": "chat",
                "content": "Ada lives in Bandung",
                "idempotency_key": "sqlite-restart",
                "facts": [statement("Ada lives in Bandung")]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["facts"][0]["status"], "active");

    let recalled = recall(&server, &token).await;
    assert_eq!(
        recalled["facts"][0]["fact"]["statement"], "Ada lives in Bandung",
        "{recalled}"
    );

    let (status, tools) = server
        .call(
            "POST",
            "/mcp",
            &token,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tools}");
    assert!(tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .any(|tool| tool["name"] == "commit_facts"));

    let (status, mcp_recall) = server
        .call(
            "POST",
            "/mcp",
            &token,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "recall",
                    "arguments": {"scopes": ["agent:a1"], "query": "Ada lives"}
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{mcp_recall}");
    assert_eq!(mcp_recall["result"]["isError"], false, "{mcp_recall}");
    assert!(mcp_recall["result"]["content"][0]["text"]
        .as_str()
        .expect("MCP text")
        .contains("Ada lives in Bandung"));

    let output = server.stop().await;
    assert!(output.success, "{}", output.stderr);

    let server = Running::start(&env).await;
    let recalled = recall(&server, &token).await;
    assert_eq!(
        recalled["facts"][0]["fact"]["statement"], "Ada lives in Bandung",
        "{recalled}"
    );

    let (status, replay) = server
        .call(
            "POST",
            "/v1/commits",
            &token,
            json!({
                "scope": "agent:a1",
                "source": "chat",
                "content": "Ada lives in Bandung",
                "idempotency_key": "sqlite-restart",
                "facts": [statement("Ada lives in Bandung")]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["facts"][0]["id"], committed["facts"][0]["id"]);
    let output = server.stop().await;
    assert!(output.success, "{}", output.stderr);
}

/// A server in standalone mode with one fact and one quarantined fact in the memory of this computer.
async fn standalone_server(directory: &TempDir) -> (Running, String) {
    let mut env = env(&database_url(directory));
    env.push(("MEMORYOS_STANDALONE".to_owned(), "true".to_owned()));
    let output = run(&env, &["migrate"]).await;
    assert!(output.success, "{}", output.stderr);
    let token = create_key(&env, "local").await;
    let server = Running::start(&env).await;
    let (status, committed) = server
        .call(
            "POST",
            "/v1/commits",
            &token,
            json!({
                "scope": "agent:a1",
                "source": "chat",
                "content": "Ada lives in Bandung",
                "idempotency_key": "standalone",
                "facts": [statement("Ada lives in Bandung")]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    (server, token)
}

// spec: standalone.R-001, standalone.R-004
#[tokio::test(flavor = "multi_thread")]
async fn standalone_serves_the_page_and_its_memory_without_a_sign_in() {
    let directory = TempDir::new().expect("temporary directory");
    let (server, _) = standalone_server(&directory).await;
    let page = server.http.get(&server.url).send().await.expect("page");
    assert_eq!(page.status(), StatusCode::OK);
    assert!(page
        .text()
        .await
        .expect("html")
        .contains("data-standalone>"));

    let ask = |method: &str, path: &str| {
        let method = method.parse::<reqwest::Method>().expect("method");
        let request = server
            .http
            .request(method, format!("{}{path}", server.url))
            .header("x-memoryos-ui", "page")
            .json(&json!({"query": "Ada", "scopes": ["agent:a1"]}));
        async move {
            let response = request.send().await.expect("answer");
            let status = response.status();
            (status, response.json::<Value>().await.expect("JSON"))
        }
    };
    let (status, scopes) = ask("GET", "/api/scopes").await;
    assert_eq!(status, StatusCode::OK, "{scopes}");
    assert_eq!(scopes["scopes"][0]["scope"], "agent:a1");
    let (status, found) = ask("POST", "/api/recall").await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(
        found["facts"][0]["fact"]["statement"],
        "Ada lives in Bandung"
    );
    let (status, _) = ask("GET", "/api/quarantine?scopes=agent:a1").await;
    assert_eq!(status, StatusCode::OK, "the person may review");

    // What `memoryos ui` cannot do, this page cannot either, and agents still need a key.
    let (status, _) = ask("POST", "/api/commits").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = ask("GET", "/v1/scopes").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = ask("POST", "/mcp").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    server.stop().await;
}

// spec: standalone.R-003
#[tokio::test(flavor = "multi_thread")]
async fn standalone_refuses_other_websites() {
    let directory = TempDir::new().expect("temporary directory");
    let (server, _) = standalone_server(&directory).await;
    let port = server.url.rsplit(':').next().expect("port").to_owned();
    let status = |path: &str, host: String, header: bool| {
        let mut request = server
            .http
            .get(format!("{}{path}", server.url))
            .header("host", host);
        if header {
            request = request.header("x-memoryos-ui", "page");
        }
        async move { request.send().await.expect("answer").status() }
    };
    let own = format!("localhost:{port}");
    assert_eq!(status("/", own.clone(), false).await, StatusCode::OK);
    assert_eq!(status("/api/scopes", own.clone(), true).await, 200);
    assert_eq!(status("/api/scopes", own, false).await, 403);
    let rebound = format!("evil.example:{port}");
    assert_eq!(status("/", rebound.clone(), false).await, 403);
    assert_eq!(status("/api/scopes", rebound, true).await, 403);

    let preflight = server
        .http
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/api/scopes", server.url),
        )
        .header("origin", "http://localhost:3000")
        .header("access-control-request-method", "GET")
        .header("access-control-request-headers", "x-memoryos-ui")
        .send()
        .await
        .expect("answer");
    assert_eq!(preflight.status(), StatusCode::FORBIDDEN);
    assert!(!preflight
        .headers()
        .contains_key("access-control-allow-origin"));
    server.stop().await;
}

// spec: standalone.R-001
#[tokio::test(flavor = "multi_thread")]
async fn without_standalone_mode_there_is_no_page() {
    let directory = TempDir::new().expect("temporary directory");
    let env = env(&database_url(&directory));
    let output = run(&env, &["migrate"]).await;
    assert!(output.success, "{}", output.stderr);
    let server = Running::start(&env).await;
    for path in ["/", "/app.js", "/api/scopes"] {
        let request = server.http.get(format!("{}{path}", server.url));
        let response = request.header("x-memoryos-ui", "page").send().await;
        assert_eq!(
            response.expect("answer").status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    server.stop().await;
}
