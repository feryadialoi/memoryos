//! `memoryos login` and `memoryos logout`: connects this computer to a MemoryOS server with accounts
//! (specs/accounts.md). The browser signs in and approves, and sends a code that works once to a port
//! this program listens on. The code is worth nothing without the secret kept here.

use std::io::IsTerminal;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

use crate::config::{self, process_env, Env};
use crate::credentials::{self, Credentials};
use crate::{install, Agent};

const CLOUD_URL: &str = "https://memoryos.feryadi.dev";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Long enough to create a Google account on the way.
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const BROWSER_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_BYTES: usize = 16 * 1024;

#[derive(Deserialize)]
struct DeviceKeys {
    agent_key: String,
    admin_key: String,
    email: String,
}

/// Keys a person approved for this computer, which it does not use until they are kept.
pub struct Login {
    pub url: String,
    keys: DeviceKeys,
}

impl Login {
    /// Waits for the person to approve in the browser.
    pub async fn begin(url: &str, open: bool) -> Result<Self, String> {
        let keys = connect(url, open).await?;
        Ok(Self {
            url: url.to_owned(),
            keys,
        })
    }

    pub fn email(&self) -> &str {
        &self.keys.email
    }

    pub fn admin_key(&self) -> &str {
        &self.keys.admin_key
    }

    /// From here on every agent on this computer uses the account.
    pub async fn keep(&self) -> Result<(), String> {
        let env: Env<'_> = &process_env;
        let before = credentials::load(env)?;
        credentials::save(env, &after_login(before.clone(), &self.url, &self.keys))?;
        // The keys of an account this computer was connected to before are of no more use here.
        if let Some(old) = before.as_ref().and_then(held_login) {
            if let Err(reason) = disconnect(old).await {
                eprintln!("The earlier login of this computer is still active: {reason}");
            }
        }
        Ok(())
    }

    /// Revokes the keys. This computer goes on as before.
    pub async fn abandon(self) -> Result<(), String> {
        let keys = after_login(None, &self.url, &self.keys);
        disconnect(&keys).await
    }
}

/// The address of the server to use: `url`, else the account this computer is logged in to, else
/// the public one.
pub fn account_url(url: Option<&str>) -> Result<String, String> {
    if let Some(url) = url {
        return config::server_url(url);
    }
    let stored = credentials::load(&process_env)?.filter(|stored| stored.account.is_some());
    Ok(stored.map_or_else(|| CLOUD_URL.to_owned(), |stored| stored.url))
}

/// The email and review key of this computer's login, when it is logged in to that server.
pub fn logged_in(url: &str) -> Result<Option<(String, String)>, String> {
    let stored = credentials::load(&process_env)?.filter(|stored| stored.url == url);
    Ok(stored.and_then(|stored| stored.account.zip(stored.admin_key)))
}

pub fn login(url: Option<&str>, agent: Option<Agent>, open: bool) -> Result<(), String> {
    let env: Env<'_> = &process_env;
    let url = config::server_url(url.unwrap_or(CLOUD_URL))?;
    // A configuration that cannot be merged stops this before anyone signs in.
    let plans = match agent {
        Some(agent) => install::plan_install(agent, true, &config::home(env)?, env)?,
        None => Vec::new(),
    };
    let runtime = runtime()?;
    let connected = runtime.block_on(async {
        let login = Login::begin(&url, open).await?;
        login.keep().await?;
        Ok::<_, String>(login.keys.email)
    });
    // Reading the terminal may still block a thread. It must not keep the program running.
    runtime.shutdown_background();
    println!("Connected to {url} as {}.", connected?);
    if !plans.is_empty() {
        println!("{}", install::apply(&plans, false)?);
    }
    for name in ["MEMORYOS_URL", "MEMORYOS_API_KEY"] {
        if env(name).is_some() {
            println!("{name} is set in this shell and is used instead of this login.");
        }
    }
    println!("Restart your agent so it uses this memory.");
    Ok(())
}

pub fn logout(force: bool) -> Result<(), String> {
    let env: Env<'_> = &process_env;
    let mut stored = credentials::load(env)?.unwrap_or_default();
    let login = held_login(&stored).ok_or("this computer is not logged in")?;
    if let Err(reason) = runtime()?.block_on(disconnect(login)) {
        if !force {
            return Err(format!(
                "{reason}. Nothing changed. `memoryos logout --force` forgets the keys here; then \
                 disconnect this computer on your account page"
            ));
        }
        eprintln!("The keys were not revoked: {reason}");
    }
    if stored.account.is_none() {
        // Standalone mode kept the login. The connection in use stays.
        stored.parked = None;
        credentials::save(env, &stored)?;
        println!("Disconnected. This computer still uses {}.", stored.url);
        return Ok(());
    }
    match stored.previous {
        Some(previous) => {
            credentials::save(env, &previous)?;
            println!("Disconnected. This computer uses {} again.", previous.url);
        }
        None => {
            credentials::remove(env)?;
            println!("Disconnected. This computer has no memory server now.");
        }
    }
    Ok(())
}

/// One earlier connection is kept: the one that was not a login.
fn after_login(before: Option<Credentials>, url: &str, keys: &DeviceKeys) -> Credentials {
    let previous = match before {
        Some(old) if old.account.is_some() => old.previous,
        // A login that standalone mode kept is revoked by the caller, so it must not come back.
        Some(mut old) if !old.url.is_empty() => {
            old.parked = old.parked.filter(|kept| kept.account.is_none());
            Some(Box::new(old))
        }
        _ => None,
    };
    Credentials {
        url: url.to_owned(),
        agent_key: Some(keys.agent_key.clone()),
        admin_key: Some(keys.admin_key.clone()),
        account: Some(keys.email.clone()),
        previous,
        parked: None,
    }
}

/// The login this computer holds: the one in use, or the one standalone mode keeps.
fn held_login(stored: &Credentials) -> Option<&Credentials> {
    [Some(stored), stored.parked.as_deref()]
        .into_iter()
        .flatten()
        .find(|held| held.account.is_some())
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| format!("cannot start the HTTP client: {e}"))
}

/// 43 url-safe characters from 32 random bytes.
fn secret() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("no system randomness: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The name people gave the computer on macOS, else its host name.
fn device_name() -> String {
    let named = |program: &str, args: &[&str]| {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .ok()?;
        let name = String::from_utf8(output.stdout).ok()?.trim().to_owned();
        (output.status.success() && !name.is_empty()).then_some(name)
    };
    named("scutil", &["--get", "ComputerName"])
        .or_else(|| named("hostname", &[]))
        .unwrap_or_else(|| "This computer".to_owned())
}

async fn connect(url: &str, open: bool) -> Result<DeviceKeys, String> {
    let client = client()?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("cannot listen on this computer: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("cannot read the local address: {e}"))?
        .port();
    let (verifier, state) = (secret()?, secret()?);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut address = Url::parse(&format!("{url}/auth/cli/authorize"))
        .map_err(|e| format!("not a server address: {e}"))?;
    address
        .query_pairs_mut()
        .append_pair("port", &port.to_string())
        .append_pair("code_challenge", &challenge)
        .append_pair("state", &state)
        .append_pair("device", &device_name());

    println!("Open this address to connect this computer:\n\n  {address}\n");
    let opened = open && open_browser(address.as_str());
    let from_terminal = std::io::stdin().is_terminal();
    if from_terminal {
        println!(
            "If the browser is on another computer, it ends on a page that does not load. Paste \
             that page's address here and press Enter."
        );
    } else if !opened {
        println!("Waiting for the browser.");
    }

    let exchange = |code: String| {
        let (client, verifier) = (&client, &verifier);
        async move { collect_keys(client, url, &code, verifier).await }
    };
    let approved = async {
        tokio::select! {
            done = from_browser(&listener, &state, &exchange) => done,
            done = from_paste(&state, &exchange), if from_terminal => done,
        }
    };
    tokio::time::timeout(APPROVAL_TIMEOUT, approved)
        .await
        .map_err(|_| "nobody approved this login within 15 minutes".to_owned())?
}

/// The keys are collected before the browser gets its answer, so the page tells what happened.
async fn from_browser<F, Fut>(
    listener: &TcpListener,
    state: &str,
    exchange: &F,
) -> Result<DeviceKeys, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<DeviceKeys, String>>,
{
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|e| format!("the local listener stopped: {e}"))?;
        // Browsers open spare connections that send nothing.
        let Ok(Some(target)) =
            tokio::time::timeout(BROWSER_READ_TIMEOUT, request_target(&mut stream)).await
        else {
            continue;
        };
        let Some(code) = code_from(&target, state) else {
            answer(&mut stream, "404 Not Found", "Nothing here", "").await;
            continue;
        };
        let done = exchange(code).await;
        match &done {
            Ok(keys) => {
                let text = format!(
                    "This computer is connected to the memory of {}. You can close this tab.",
                    keys.email.replace(['<', '>', '&'], "")
                );
                answer(&mut stream, "200 OK", "Connected", &text).await;
            }
            Err(_) => {
                let text = "Run memoryos login again. The terminal says what went wrong.";
                answer(&mut stream, "200 OK", "Not connected", text).await;
            }
        }
        return done;
    }
}

async fn from_paste<F, Fut>(state: &str, exchange: &F) -> Result<DeviceKeys, String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<DeviceKeys, String>>,
{
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match code_from(line, state) {
            Some(code) => return exchange(code).await,
            None => println!("That is not the address of this login. Paste the whole address."),
        }
    }
    // The terminal closed its input. The browser can still answer.
    std::future::pending().await
}

/// The path of a request, once its head has arrived.
async fn request_target(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut chunk = [0; 2048];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 || head.len() + read > MAX_REQUEST_BYTES {
            return None;
        }
        head.extend_from_slice(&chunk[..read]);
    }
    let line = String::from_utf8(head).ok()?;
    let mut words = line.split_whitespace();
    (words.next()? == "GET").then(|| words.next().map(str::to_owned))?
}

/// The code in `/callback?code=...&state=...`, as a path or a whole address, when the state is ours.
fn code_from(target: &str, state: &str) -> Option<String> {
    let base = Url::parse("http://127.0.0.1").ok()?;
    let url = base.join(target).ok()?;
    let value = |wanted: &str| {
        url.query_pairs()
            .find(|(name, _)| name == wanted)
            .map(|(_, value)| value.into_owned())
    };
    (url.path() == "/callback" && value("state")? == state).then(|| value("code"))?
}

async fn answer(stream: &mut TcpStream, status: &str, title: &str, text: &str) {
    let body = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width\">\
         <meta name=\"color-scheme\" content=\"light dark\"><title>{title} · MemoryOS</title>\
         <body style=\"font:16px/1.5 system-ui;max-width:26rem;margin:20vh auto;padding:0 1rem;\
         text-align:center\"><h1 style=\"font-size:1.4rem\">{title}</h1><p>{text}</p>"
    );
    let reply = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\n\
         cache-control: no-store\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    // The keys are saved whether or not the page arrives.
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn collect_keys(
    client: &reqwest::Client,
    url: &str,
    code: &str,
    verifier: &str,
) -> Result<DeviceKeys, String> {
    let response = client
        .post(format!("{url}/auth/cli/token"))
        .json(&json!({"code": code, "code_verifier": verifier}))
        .send()
        .await
        .map_err(|_| format!("cannot reach {url}"))?;
    if !response.status().is_success() {
        return Err(refusal(response).await);
    }
    response
        .json()
        .await
        .map_err(|_| format!("{url} did not answer like a MemoryOS server"))
}

/// Revokes this computer's keys. Keys the server no longer knows are revoked already.
async fn disconnect(stored: &Credentials) -> Result<(), String> {
    let key = stored.agent_key.as_deref().unwrap_or_default();
    let response = client()?
        .delete(format!("{}/v1/device", stored.url))
        .bearer_auth(key)
        .send()
        .await
        .map_err(|_| format!("cannot reach {}", stored.url))?;
    if response.status().is_success() || response.status() == StatusCode::UNAUTHORIZED {
        Ok(())
    } else {
        Err(refusal(response).await)
    }
}

async fn refusal(response: reqwest::Response) -> String {
    let status = response.status();
    let body: Value = response.json().await.unwrap_or_default();
    match body["error"]["message"].as_str() {
        Some(message) => format!("the server refused: {message}"),
        None => format!("the server answered {status}"),
    }
}

/// Best effort: every caller also prints the address. Returns whether a browser was started.
pub fn open_browser(address: &str) -> bool {
    let (program, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        ("open", vec![address])
    } else if cfg!(target_os = "windows") {
        ("rundll32", vec!["url.dll,FileProtocolHandler", address])
    } else {
        ("xdg-open", vec![address])
    };
    let started = std::process::Command::new(program)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok();
    if !started {
        println!("Could not open a browser. Open the address above yourself.");
    }
    started
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(name: &str) -> DeviceKeys {
        DeviceKeys {
            agent_key: format!("agent-{name}"),
            admin_key: format!("admin-{name}"),
            email: format!("{name}@example.com"),
        }
    }

    #[test]
    fn a_code_is_taken_only_with_our_state() {
        let taken = |target: &str| code_from(target, "ours");
        assert_eq!(taken("/callback?code=c&state=ours").as_deref(), Some("c"));
        assert_eq!(
            taken("http://127.0.0.1:5000/callback?code=c&state=ours").as_deref(),
            Some("c")
        );
        for bad in [
            "/callback?code=c&state=theirs",
            "/callback?code=c",
            "/callback?state=ours",
            "/favicon.ico",
            "nonsense",
        ] {
            assert_eq!(taken(bad), None, "{bad}");
        }
    }

    // spec: accounts.R-009
    #[test]
    fn a_second_login_still_returns_to_the_local_server() {
        let local = Credentials {
            url: "http://127.0.0.1:6366".into(),
            agent_key: Some("local".into()),
            ..Credentials::default()
        };
        let first = after_login(Some(local.clone()), "https://a", &keys("ada"));
        let second = after_login(Some(first), "https://b", &keys("bea"));
        assert_eq!(second.url, "https://b");
        assert_eq!(second.account.as_deref(), Some("bea@example.com"));
        assert!(second.previous.as_deref() == Some(&local));
        assert!(after_login(None, "https://a", &keys("ada"))
            .previous
            .is_none());
    }

    // spec: standalone.R-009
    #[test]
    fn a_login_kept_by_standalone_mode_is_found_and_replaced() {
        let kept = after_login(None, "https://a", &keys("ada"));
        let here = Credentials {
            url: "http://127.0.0.1:6366".into(),
            parked: Some(Box::new(kept.clone())),
            ..Credentials::default()
        };
        assert!(held_login(&here) == Some(&kept));
        let new = after_login(Some(here), "https://b", &keys("bea"));
        let previous = new.previous.as_deref().expect("the local server");
        assert_eq!(previous.url, "http://127.0.0.1:6366");
        assert!(previous.parked.is_none(), "its keys are revoked");
        assert!(held_login(previous).is_none());
    }
}
