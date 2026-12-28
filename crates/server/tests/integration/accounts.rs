//! Google sign-in, sessions, devices and the end of an account, against a stand-in for Google
//! (specs/accounts.md).

use memoryos_accounts::token::pkce_challenge;
use memoryos_server::routes::served_routes;
use reqwest::header::{CONTENT_SECURITY_POLICY, COOKIE, LOCATION, SET_COOKIE};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::common::{assert_error, uuid_at, Key, Server};
use crate::google_stub::{Flaw, GoogleStub, Person, CLIENT_ID, CLIENT_SECRET};

const SECRET_WORD: &str = "zanzibar";
const VERIFIER: &str = "vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvv";
const STATE: &str = "sssssssssssssssssssssssssssssssssssssssssss";

pub struct Setup {
    google: GoogleStub,
    pub server: Server,
    http: reqwest::Client,
    pub db: PgPool,
}

/// One browser's cookies.
#[derive(Default, Clone)]
pub struct Browser {
    cookies: Vec<(String, String)>,
}

pub struct Reply {
    pub status: StatusCode,
    pub location: String,
    cookies: Vec<String>,
    csp: String,
    pub text: String,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }
}

impl Setup {
    pub async fn open() -> Self {
        Self::with(&[("MEMORYOS_SIGNUP", "open")]).await
    }

    pub async fn with(extra: &[(&str, &str)]) -> Self {
        let google = GoogleStub::start("127.0.0.1:0").await;
        let mut env = vec![
            ("MEMORYOS_PUBLIC_URL", "http://localhost:6366"),
            ("MEMORYOS_GOOGLE_CLIENT_ID", CLIENT_ID),
            ("MEMORYOS_GOOGLE_CLIENT_SECRET", CLIENT_SECRET),
            ("MEMORYOS_OIDC_ISSUER", google.url.as_str()),
            // A test asks faster than a person. `extra` can set it lower.
            ("MEMORYOS_PERSON_RPS", "1000"),
        ];
        env.extend_from_slice(extra);
        let server = Server::start_with(&env).await;
        let db = PgPool::connect(&server.database_url).await.expect("db");
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client");
        Self {
            google,
            server,
            http,
            db,
        }
    }

    async fn send(&self, browser: &mut Browser, request: reqwest::RequestBuilder) -> Reply {
        let cookies: Vec<String> = browser
            .cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let response = request
            .header(COOKIE, cookies.join("; "))
            .send()
            .await
            .expect("send");
        let headers = response.headers().clone();
        let text = |name| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        let set: Vec<String> = headers
            .get_all(SET_COOKIE)
            .iter()
            .map(|value| value.to_str().expect("cookie").to_owned())
            .collect();
        for cookie in &set {
            let pair = cookie.split(';').next().expect("pair");
            let (name, value) = pair.split_once('=').expect("name and value");
            browser.cookies.retain(|(known, _)| known != name);
            if !value.is_empty() {
                browser.cookies.push((name.to_owned(), value.to_owned()));
            }
        }
        Reply {
            status: response.status(),
            location: text(LOCATION),
            csp: text(CONTENT_SECURITY_POLICY),
            cookies: set,
            text: response.text().await.expect("body"),
        }
    }

    pub async fn get(&self, browser: &mut Browser, path: &str) -> Reply {
        let request = self.http.get(format!("{}{path}", self.server.url));
        self.send(browser, request).await
    }

    /// As the page calls it, with its header.
    pub async fn page(
        &self,
        browser: &mut Browser,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Reply {
        let method = Method::from_bytes(method.as_bytes()).expect("method");
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.server.url))
            .header("X-MemoryOS-UI", "page");
        if let Some(body) = body {
            request = request.json(&body);
        }
        self.send(browser, request).await
    }

    /// Leaves for Google and returns its address.
    async fn leave(&self, browser: &mut Browser) -> String {
        let reply = self.get(browser, "/auth/google/login").await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.text);
        reply.location
    }

    async fn come_back(&self, browser: &mut Browser, (code, state): (String, String)) -> Reply {
        self.get(
            browser,
            &format!("/auth/google/callback?code={code}&state={state}"),
        )
        .await
    }

    pub async fn try_sign_in(&self, browser: &mut Browser, person: &Person, flaw: Flaw) -> Reply {
        let google = self.leave(browser).await;
        let back = self.google.agree(&google, person, flaw);
        self.come_back(browser, back).await
    }

    pub async fn sign_in(&self, person: &Person) -> Browser {
        let mut browser = Browser::default();
        let reply = self.try_sign_in(&mut browser, person, Flaw::None).await;
        assert_eq!(reply.location, "/", "{}", reply.text);
        browser
    }

    pub async fn account(&self, browser: &mut Browser) -> Value {
        let reply = self.page(browser, "GET", "/account", None).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
        reply.json()
    }

    async fn approve(&self, browser: &mut Browser, port: &str) -> Reply {
        let request = self
            .http
            .post(format!("{}/auth/cli/authorize", self.server.url))
            .form(&[
                ("port", port),
                ("code_challenge", &pkce_challenge(VERIFIER)),
                ("state", STATE),
                ("device", "Test <Mac>"),
            ]);
        self.send(browser, request).await
    }

    /// The code `memoryos login` receives.
    async fn device_code(&self, browser: &mut Browser) -> String {
        let reply = self.approve(browser, "45678").await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.text);
        let back = reqwest::Url::parse(&reply.location).expect("location");
        assert_eq!(back.host_str(), Some("127.0.0.1"));
        assert_eq!(back.port(), Some(45678));
        let value = |wanted: &str| {
            back.query_pairs()
                .find(|(name, _)| name == wanted)
                .map(|(_, value)| value.into_owned())
                .expect("in the address")
        };
        assert_eq!(value("state"), STATE);
        value("code")
    }

    async fn collect(&self, code: &str, verifier: &str) -> (StatusCode, Value) {
        let body = json!({"code": code, "code_verifier": verifier});
        self.server
            .call("POST", "/auth/cli/token", None, Some(body))
            .await
    }

    pub async fn device(&self, browser: &mut Browser) -> (Key, Key) {
        let code = self.device_code(browser).await;
        let (status, keys) = self.collect(&code, VERIFIER).await;
        assert_eq!(status, StatusCode::OK, "{keys}");
        let key = |name: &str| Key {
            id: Uuid::nil(),
            token: keys[name].as_str().expect("key").to_owned(),
        };
        (key("agent_key"), key("admin_key"))
    }

    pub async fn count(&self, query: String) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(query))
            .fetch_one(&self.db)
            .await
            .expect("count")
    }

    pub async fn rows_of(&self, tenant: &str) -> Vec<(String, i64)> {
        let mut rows = Vec::new();
        for table in memoryos_store::TENANT_TABLES {
            let query = format!("SELECT count(*) FROM {table} WHERE tenant = '{tenant}'");
            rows.push((table.to_owned(), self.count(query).await));
        }
        rows
    }

    async fn is_signed_out(&self, browser: &Browser) -> bool {
        let reply = self
            .page(&mut browser.clone(), "GET", "/account", None)
            .await;
        reply.status == StatusCode::UNAUTHORIZED
    }
}

pub fn tenant_of(account: &Value) -> String {
    let id: Uuid = uuid_at(account, "/user/id");
    memoryos_accounts::personal_tenant(id)
}

pub fn source(fact: &Uuid) -> Value {
    json!({"kind": "fact", "id": fact})
}

/// Every kind of memory, all of it holding the secret word.
struct Memory {
    fact: Uuid,
    episode: Uuid,
    entity: Uuid,
    insight: Uuid,
    page: Uuid,
}

async fn fill(server: &Server, agent: &Key) -> Memory {
    let ok = |(status, body): (StatusCode, Value)| {
        assert!(status.is_success(), "{status} {body}");
        body
    };
    let mut facts = Vec::new();
    for text in [
        "Ada keeps zanzibar notes",
        "Ada walks to zanzibar",
        "zanzibar is Ada's word",
    ] {
        facts.push(server.commit_one(agent, "agent:a1", text).await);
    }
    let (fact, _, episode) = facts[0];
    let entity = uuid_at(&server.fact_json(agent, fact).await, "/subject_id");
    ok(server
        .call(
            "PUT",
            "/v1/agents/a1/blocks/l1",
            Some(agent),
            Some(json!({"content": SECRET_WORD})),
        )
        .await);
    let page = ok(server
        .call(
            "PUT",
            "/v1/pages/agent:a1/guide",
            Some(agent),
            Some(json!({"title": SECRET_WORD, "body": "# zanzibar\n\nzanzibar"})),
        )
        .await);
    let insight = ok(server
        .call(
            "POST",
            "/v1/insights",
            Some(agent),
            Some(json!({
                "scope": "agent:a1",
                "statement": "Everything here is about zanzibar",
                "level": "context",
                "sources": facts.iter().map(|(id, _, _)| source(id)).collect::<Vec<_>>(),
            })),
        )
        .await);
    let page_id = page
        .pointer("/page/page_id")
        .or_else(|| page.pointer("/page_id"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no page id in {page}"));
    Memory {
        fact,
        episode,
        entity,
        page: page_id.parse().expect("uuid"),
        insight: insight
            .pointer("/insight/id")
            .or_else(|| insight.pointer("/id"))
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("no insight id in {insight}"))
            .parse()
            .expect("uuid"),
    }
}

// ---- Off ----------------------------------------------------------------------------------------

// spec: accounts.R-001 accounts.AC-001
#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_accounts_has_none_of_their_routes() {
    let server = Server::start().await;
    for path in [
        "/",
        "/account.js",
        "/auth/google/login",
        "/auth/google/callback",
        "/auth/cli/authorize",
        "/account",
        "/api/facts",
    ] {
        let (status, body) = server.call("GET", path, None, None).await;
        assert_error(status, &body, 404, "not_found");
    }
    let root = server.root("t1").await;
    let (status, body) = server.call("DELETE", "/v1/device", Some(&root), None).await;
    assert_error(status, &body, 404, "not_found");
}

// ---- Sign-in ------------------------------------------------------------------------------------

// spec: accounts.R-002 accounts.R-005 accounts.R-006
#[tokio::test(flavor = "multi_thread")]
async fn signing_in_gives_an_account_and_a_protected_cookie() {
    let setup = Setup::open().await;
    let mut browser = Browser::default();
    let ada = Person::named("Ada");
    let reply = setup.try_sign_in(&mut browser, &ada, Flaw::None).await;
    assert_eq!(reply.location, "/");
    let cookie = reply
        .cookies
        .iter()
        .find(|cookie| cookie.starts_with("memoryos_session="))
        .expect("session cookie");
    for part in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=2592000"] {
        assert!(cookie.contains(part), "{cookie}");
    }
    let account = setup.account(&mut browser).await;
    assert_eq!(account["user"]["email"], "ada@example.com");
    assert_eq!(account["user"]["display_name"], "Ada");

    // The database holds only the hash.
    let token = &browser.cookies[0].1;
    let stored: i64 = setup
        .count(format!(
            "SELECT count(*) FROM browser_sessions WHERE token_hash = '{token}'"
        ))
        .await;
    assert_eq!(stored, 0);

    let page = setup.get(&mut Browser::default(), "/").await;
    assert!(page.text.contains("data-cloud"));
}

// spec: accounts.R-002 accounts.AC-002
#[tokio::test(flavor = "multi_thread")]
async fn a_bad_id_token_creates_nothing() {
    let setup = Setup::open().await;
    for flaw in [
        Flaw::Nonce,
        Flaw::Audience,
        Flaw::Issuer,
        Flaw::Signature,
        Flaw::Expired,
    ] {
        let mut browser = Browser::default();
        let reply = setup
            .try_sign_in(&mut browser, &Person::named("Eve"), flaw)
            .await;
        assert_eq!(reply.location, "/?signin=failed", "{flaw:?}");
        assert!(browser.cookies.is_empty(), "{flaw:?}");
    }
    assert_eq!(setup.count("SELECT count(*) FROM users".into()).await, 0);
}

// spec: accounts.R-002 accounts.AC-002
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_works_once_in_the_browser_that_started_it() {
    let setup = Setup::open().await;
    let ada = Person::named("Ada");

    // Another state.
    let mut browser = Browser::default();
    let google = setup.leave(&mut browser).await;
    let (code, _) = setup.google.agree(&google, &ada, Flaw::None);
    let reply = setup.come_back(&mut browser, (code, "other".into())).await;
    assert_eq!(reply.location, "/?signin=expired");

    // Another browser, which is how someone would sign a victim in to their own account.
    let google = setup.leave(&mut Browser::default()).await;
    let back = setup.google.agree(&google, &ada, Flaw::None);
    let reply = setup.come_back(&mut Browser::default(), back.clone()).await;
    assert_eq!(reply.location, "/?signin=expired");
    let mut other = Browser::default();
    setup.leave(&mut other).await;
    let reply = setup.come_back(&mut other, back).await;
    assert_eq!(reply.location, "/?signin=expired");

    // The same reference twice.
    let mut browser = Browser::default();
    let google = setup.leave(&mut browser).await;
    let mut again = browser.clone();
    let back = setup.google.agree(&google, &ada, Flaw::None);
    assert_eq!(setup.come_back(&mut browser, back).await.location, "/");
    let back = setup.google.agree(&google, &ada, Flaw::None);
    let reply = setup.come_back(&mut again, back).await;
    assert_eq!(reply.location, "/?signin=expired");

    // Too late.
    let mut browser = Browser::default();
    let google = setup.leave(&mut browser).await;
    sqlx::query("UPDATE oauth_states SET expires_at = now()")
        .execute(&setup.db)
        .await
        .expect("expire");
    let back = setup.google.agree(&google, &ada, Flaw::None);
    let reply = setup.come_back(&mut browser, back).await;
    assert_eq!(reply.location, "/?signin=expired");

    // Refused at Google.
    let mut browser = Browser::default();
    setup.leave(&mut browser).await;
    let reply = setup
        .get(&mut browser, "/auth/google/callback?error=access_denied")
        .await;
    assert_eq!(reply.location, "/?signin=failed");
}

// spec: accounts.R-003 accounts.AC-003
#[tokio::test(flavor = "multi_thread")]
async fn a_person_is_their_google_id_and_needs_a_verified_email() {
    let setup = Setup::open().await;
    let mut ada = Person::named("Ada");
    let first = setup.account(&mut setup.sign_in(&ada).await).await;
    ada.email = "countess@example.com".into();
    let second = setup.account(&mut setup.sign_in(&ada).await).await;
    assert_eq!(first["user"]["id"], second["user"]["id"]);
    assert_eq!(second["user"]["email"], "countess@example.com");

    // Someone else who now has the old address is someone else.
    let mut heir = Person::named("Ada");
    heir.subject = "google-other".into();
    let third = setup.account(&mut setup.sign_in(&heir).await).await;
    assert_ne!(first["user"]["id"], third["user"]["id"]);

    let mut eve = Person::named("Eve");
    eve.verified = false;
    let reply = setup
        .try_sign_in(&mut Browser::default(), &eve, Flaw::None)
        .await;
    assert_eq!(reply.location, "/?signin=unverified");
}

// spec: accounts.R-004 accounts.AC-004
#[tokio::test(flavor = "multi_thread")]
async fn closed_signup_lets_in_only_the_listed_and_the_known() {
    let setup = Setup::with(&[("MEMORYOS_SIGNUP_EMAILS", "Ada@example.com")]).await;
    let mut ada = Person::named("Ada");
    setup.sign_in(&ada).await;
    let reply = setup
        .try_sign_in(&mut Browser::default(), &Person::named("Bea"), Flaw::None)
        .await;
    assert_eq!(reply.location, "/?signin=closed");
    assert_eq!(setup.count("SELECT count(*) FROM users".into()).await, 1);
    ada.email = "unlisted@example.com".into();
    setup.sign_in(&ada).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_returns_only_to_this_server() {
    let setup = Setup::open().await;
    for (next, expected) in [
        (
            "%2Fauth%2Fcli%2Fauthorize%3Fport%3D5000",
            "/auth/cli/authorize?port=5000",
        ),
        ("https%3A%2F%2Fevil.example", "/"),
        ("%2F%2Fevil.example", "/"),
    ] {
        let mut browser = Browser::default();
        let google = setup
            .get(&mut browser, &format!("/auth/google/login?next={next}"))
            .await
            .location;
        let back = setup
            .google
            .agree(&google, &Person::named("Ada"), Flaw::None);
        assert_eq!(setup.come_back(&mut browser, back).await.location, expected);
    }
}

// ---- The page's requests ------------------------------------------------------------------------

// spec: accounts.R-007 accounts.AC-007
#[tokio::test(flavor = "multi_thread")]
async fn the_page_needs_its_header_and_can_do_only_what_the_local_page_can() {
    let setup = Setup::open().await;
    let mut ada = setup.sign_in(&Person::named("Ada")).await;
    let (agent, _) = setup.device(&mut ada).await;
    let memory = fill(&setup.server, &agent).await;

    let facts = "/api/facts?scope=agent:a1";
    let reply = setup.page(&mut ada, "GET", facts, None).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    assert!(reply.text.contains(SECRET_WORD));
    let one = format!("/api/facts/{}", memory.fact);
    let reply = setup.page(&mut ada, "GET", &one, None).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text);
    let status = setup.page(&mut ada, "GET", "/api/status", None).await;
    assert_eq!(status.json()["status"], "ready", "{}", status.text);
    let recall = json!({"scopes": ["agent:a1"], "query": "zanzibar"});
    let reply = setup
        .page(&mut ada, "POST", "/api/recall", Some(recall))
        .await;
    assert!(reply.text.contains(SECRET_WORD), "{}", reply.text);

    for path in [facts, "/account"] {
        let without = setup.get(&mut ada, path).await;
        assert_error(without.status, &without.json(), 403, "forbidden");
        let nobody = setup.page(&mut Browser::default(), "GET", path, None).await;
        assert_error(nobody.status, &nobody.json(), 401, "unauthorized");
    }
    for (method, path) in [
        ("POST", "/api/commits".to_owned()),
        ("DELETE", "/api/users/u1/memory".to_owned()),
        ("DELETE", "/api/device".to_owned()),
        ("POST", format!("/api/episodes/{}/purge", memory.episode)),
        ("DELETE", "/api/pages/agent:a1/guide".to_owned()),
        ("GET", "/api/facts/..%2F..%2Fmetrics".to_owned()),
    ] {
        let reply = setup.page(&mut ada, method, &path, Some(json!({}))).await;
        assert_error(reply.status, &reply.json(), 404, "not_found");
    }
}

/// AC-005. Every served route, so a new one is covered without a change here.
// spec: accounts.R-005 accounts.AC-005
#[tokio::test(flavor = "multi_thread")]
async fn one_person_reaches_nothing_of_another() {
    let setup = Setup::open().await;
    let mut ada = setup.sign_in(&Person::named("Ada")).await;
    let (agent, _) = setup.device(&mut ada).await;
    let memory = fill(&setup.server, &agent).await;
    let tenant = tenant_of(&setup.account(&mut ada).await);
    let before = setup.rows_of(&tenant).await;

    let mut bea = setup.sign_in(&Person::named("Bea")).await;
    let (bea_agent, bea_admin) = setup.device(&mut bea).await;
    let mut routes: Vec<_> = served_routes()
        .into_iter()
        .filter(|(_, _, public)| !public)
        .collect();
    // Disconnecting ends the key, so it comes last.
    routes.sort_by_key(|(_, path, _)| *path == "/v1/device");
    for (method, path, _) in routes {
        let id = match path {
            path if path.contains("/episodes/") => memory.episode,
            path if path.contains("/entities/") => memory.entity,
            path if path.contains("/insights/") => memory.insight,
            _ => memory.fact,
        };
        let target = path
            .replace("{id}", &id.to_string())
            .replace("{page_id}", &memory.page.to_string())
            .replace("{version}", "1")
            .replace("{scope}", "agent:a1")
            .replace("{slug}", "guide")
            .replace("{agent_id}", "a1")
            .replace("{user_id}", "u1")
            .replace("{label}", "l1");
        let body = (method != "GET").then(|| {
            json!({
                "scope": "agent:a1", "scopes": ["agent:a1"], "query": "word",
                "statement": "word", "reason": "r", "title": "t", "body": "b", "content": "c",
                "topic": "word", "level": "context", "sources": [source(&memory.fact)],
                "source": "test", "facts": [],
            })
        });
        let url = format!("{target}?scope=agent:a1&scopes=agent:a1&query=word");
        for key in [&bea_agent, &bea_admin] {
            let (_, reply) = setup
                .server
                .call(method, &url, Some(key), body.clone())
                .await;
            assert!(
                !reply.to_string().contains(SECRET_WORD),
                "{method} {path} {reply}"
            );
        }
        let page = url.replacen("/v1/", "/api/", 1);
        let reply = setup.page(&mut bea, method, &page, body).await;
        assert!(
            !reply.text.contains(SECRET_WORD),
            "{method} {page} {}",
            reply.text
        );
    }
    assert_eq!(setup.rows_of(&tenant).await, before);

    // Nor the sessions and devices.
    let account = setup.account(&mut ada).await;
    for path in [
        format!("/account/sessions/{}", uuid_at(&account, "/session_id")),
        format!("/account/devices/{}", uuid_at(&account, "/devices/0/id")),
    ] {
        let reply = setup.page(&mut bea, "DELETE", &path, None).await;
        assert_error(reply.status, &reply.json(), 404, "not_found");
    }
    let export = setup.get(&mut bea, "/account/export").await;
    assert_eq!(export.status, StatusCode::OK);
    assert!(!export.text.contains(SECRET_WORD));
}

// ---- Devices ------------------------------------------------------------------------------------

// spec: accounts.R-008 accounts.AC-008
#[tokio::test(flavor = "multi_thread")]
async fn a_device_code_works_once_in_time_with_the_right_secret() {
    let setup = Setup::open().await;
    let mut ada = setup.sign_in(&Person::named("Ada")).await;

    let code = setup.device_code(&mut ada).await;
    let (status, keys) = setup.collect(&code, VERIFIER).await;
    assert_eq!(status, StatusCode::OK, "{keys}");
    assert_eq!(keys["email"], "ada@example.com");
    let (status, body) = setup.collect(&code, VERIFIER).await;
    assert_error(status, &body, 401, "unauthorized");

    // A wrong secret spends the code.
    let code = setup.device_code(&mut ada).await;
    for verifier in [STATE, VERIFIER] {
        let (status, body) = setup.collect(&code, verifier).await;
        assert_error(status, &body, 401, "unauthorized");
    }

    let code = setup.device_code(&mut ada).await;
    sqlx::query("UPDATE cli_login_codes SET expires_at = now()")
        .execute(&setup.db)
        .await
        .expect("expire");
    let (status, body) = setup.collect(&code, VERIFIER).await;
    assert_error(status, &body, 401, "unauthorized");

    let devices = setup.account(&mut ada).await["devices"].clone();
    assert_eq!(devices.as_array().map(Vec::len), Some(1), "{devices}");
    assert_eq!(devices[0]["name"], "Test <Mac>");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_approval_page_asks_and_never_leaves_this_computer() {
    let setup = Setup::open().await;
    let challenge = pkce_challenge(VERIFIER);
    let path = format!(
        "/auth/cli/authorize?port=45678&code_challenge={challenge}&state={STATE}&device=Test+%3CMac%3E"
    );
    let reply = setup.get(&mut Browser::default(), &path).await;
    assert!(
        reply
            .location
            .starts_with("/auth/google/login?next=%2Fauth%2Fcli"),
        "{}",
        reply.location
    );

    let mut ada = setup.sign_in(&Person::named("Ada")).await;
    let reply = setup.get(&mut ada, &path).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.text.contains("Test &lt;Mac&gt;"), "{}", reply.text);
    assert!(reply.csp.contains("form-action 'self' http://127.0.0.1:*"));
    assert!(reply.csp.contains("frame-ancestors 'none'"));

    // A port that is not one of ours, and nobody signed in.
    assert_eq!(
        setup.approve(&mut ada, "80").await.status,
        StatusCode::BAD_REQUEST
    );
    let nobody = setup.approve(&mut Browser::default(), "45678").await;
    assert_eq!(nobody.status, StatusCode::UNAUTHORIZED);
}

// spec: accounts.R-006 accounts.R-009 accounts.R-010
#[tokio::test(flavor = "multi_thread")]
async fn ending_a_device_or_a_session_takes_effect_at_once() {
    let setup = Setup::open().await;
    let person = Person::named("Ada");
    let mut here = setup.sign_in(&person).await;
    let mut there = setup.sign_in(&person).await;
    let works = async |key: &Key| {
        let (status, _) = setup
            .server
            .call("GET", "/v1/scopes", Some(key), None)
            .await;
        status == StatusCode::OK
    };

    // `memoryos logout`, with one key for both.
    let (agent, admin) = setup.device(&mut here).await;
    assert!(works(&agent).await && works(&admin).await);
    let account = setup.account(&mut here).await;
    assert!(
        account["devices"][0]["last_used_at"].is_string(),
        "{account}"
    );
    let (status, _) = setup
        .server
        .call("DELETE", "/v1/device", Some(&agent), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!works(&agent).await && !works(&admin).await);

    // On the account page.
    let (agent, _) = setup.device(&mut here).await;
    let account = setup.account(&mut here).await;
    let path = format!("/account/devices/{}", uuid_at(&account, "/devices/0/id"));
    let reply = setup.page(&mut here, "DELETE", &path, None).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert!(!works(&agent).await);

    // One session, then everything.
    let other = uuid_at(&setup.account(&mut there).await, "/session_id");
    let path = format!("/account/sessions/{other}");
    setup.page(&mut here, "DELETE", &path, None).await;
    assert!(setup.is_signed_out(&there).await);
    assert!(!setup.is_signed_out(&here).await);

    let kept = here.clone();
    let again = setup.sign_in(&person).await;
    let (agent, _) = setup.device(&mut here).await;
    let code = setup.device_code(&mut here).await;
    let reply = setup
        .page(&mut here, "POST", "/account/sign-out-everywhere", None)
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert!(here.cookies.is_empty());
    assert!(setup.is_signed_out(&kept).await && setup.is_signed_out(&again).await);
    assert!(!works(&agent).await);
    assert_eq!(
        setup.collect(&code, VERIFIER).await.0,
        StatusCode::UNAUTHORIZED
    );

    let mut last = setup.sign_in(&person).await;
    let kept = last.clone();
    setup
        .page(&mut last, "POST", "/account/sign-out", None)
        .await;
    assert!(setup.is_signed_out(&kept).await);
}

// ---- Export and delete --------------------------------------------------------------------------

// spec: accounts.R-011 accounts.R-012 accounts.AC-012
#[tokio::test(flavor = "multi_thread")]
async fn an_export_holds_every_row_and_deleting_leaves_none() {
    let setup = Setup::open().await;
    let mut ada = setup.sign_in(&Person::named("Ada")).await;
    let (agent, _) = setup.device(&mut ada).await;
    fill(&setup.server, &agent).await;
    let ada_tenant = tenant_of(&setup.account(&mut ada).await);
    let mut bea = setup.sign_in(&Person::named("Bea")).await;
    let (bea_agent, _) = setup.device(&mut bea).await;
    fill(&setup.server, &bea_agent).await;
    let bea_tenant = tenant_of(&setup.account(&mut bea).await);

    let export = setup.get(&mut ada, "/account/export").await;
    let lines: Vec<Value> = export
        .text
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect();
    let end = lines.last().expect("last line");
    assert_eq!(end["end"], true);
    for (table, rows) in setup.rows_of(&ada_tenant).await {
        let found = lines
            .iter()
            .filter(|line| line["table"] == table.as_str())
            .count();
        assert_eq!(found as i64, rows, "{table}");
        assert_eq!(end["counts"][&table], rows, "{table}");
    }

    let wrong = json!({"email": "bea@example.com"});
    let reply = setup
        .page(&mut ada, "POST", "/account/delete", Some(wrong))
        .await;
    assert_error(reply.status, &reply.json(), 400, "invalid_input");

    let kept = ada.clone();
    let before = setup.rows_of(&bea_tenant).await;
    let right = json!({"email": "ADA@example.com"});
    let reply = setup
        .page(&mut ada, "POST", "/account/delete", Some(right))
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text);
    assert!(setup
        .rows_of(&ada_tenant)
        .await
        .iter()
        .all(|(_, rows)| *rows == 0));
    assert_eq!(setup.rows_of(&bea_tenant).await, before);
    for table in ["users", "external_identities", "browser_sessions"] {
        let left = setup.count(format!("SELECT count(*) FROM {table}")).await;
        assert_eq!(left, 1, "{table}");
    }
    let keys = format!("SELECT count(*) FROM api_keys WHERE tenant = '{ada_tenant}'");
    assert_eq!(setup.count(keys).await, 0);
    assert!(setup.is_signed_out(&kept).await);
    let (status, _) = setup
        .server
        .call("GET", "/v1/scopes", Some(&agent), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// spec: accounts.R-013
#[tokio::test(flavor = "multi_thread")]
async fn the_role_that_serves_memory_cannot_read_accounts() {
    let server = Server::start().await;
    let db = PgPool::connect(&server.database_url).await.expect("db");
    for table in [
        "users",
        "external_identities",
        "browser_sessions",
        "oauth_states",
        "cli_login_codes",
        "api_keys",
    ] {
        let mut tx = db.begin().await.expect("begin");
        sqlx::query("SET LOCAL ROLE memoryos_app")
            .execute(&mut *tx)
            .await
            .expect("role");
        let error = sqlx::query(AssertSqlSafe(format!("SELECT 1 FROM {table}")))
            .execute(&mut *tx)
            .await
            .expect_err(table);
        let code = error
            .as_database_error()
            .and_then(|e| e.code().map(|c| c.into_owned()));
        assert_eq!(code.as_deref(), Some("42501"), "{table}");
    }
}

/// Not a test. Serves the stand-in for Google, to try sign-in in a browser without the real one:
/// `cargo test -p memoryos-server --features integration --test integration serve_the_google_stub
/// -- --ignored`, with MEMORYOS_OIDC_ISSUER=http://127.0.0.1:6499 and the client `stub-client`,
/// `stub-secret` for the server.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs until stopped"]
async fn serve_the_google_stub() {
    let stub = GoogleStub::start("127.0.0.1:6499").await;
    eprintln!("the stand-in for Google listens on {}", stub.url);
    std::future::pending::<()>().await;
}
