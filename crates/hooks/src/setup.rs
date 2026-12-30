//! `memoryos setup`: Docker, Postgres, the server, two keys and the agent's configuration, in one
//! command with nothing for the user to edit. Running it again keeps the data, the password and
//! the keys.
//!
//! Everything lives in `<config>/memoryos`: `credentials.json`, `.env`, the Compose file and the
//! Postgres data. Only the model cache is a Docker volume, because uid 10001 in the container could
//! not write to a directory the user owns on Linux.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::config::{self, process_env, Env};
use crate::credentials::{self, Credentials};
use crate::install::{self, Agent};
use crate::{mcp, reflect, settings, standalone};
use crate::{SetupArgs, UninstallArgs};
use memoryos_embed::RerankModel;

const COMPOSE_FILE: &str = include_str!("../../../deploy/docker-compose.yml");
const DEFAULT_PROJECT: &str = "memoryos";
const DEFAULT_IMAGE: &str = "memoryos:local";
const DEFAULT_PUBLISH: &str = "127.0.0.1:6366";
/// The tenant `memoryos setup` creates its keys in.
pub const LOCAL_TENANT: &str = "local";
const POSTGRES_DIR_IN_CONTAINER: &str = "/var/lib/postgresql/data";
/// Compose gets these from `.env`. A value in the user's shell would override the file.
const ENV_KEYS: [&str; 5] = [
    "POSTGRES_PASSWORD",
    "MEMORYOS_IMAGE",
    "MEMORYOS_PUBLISH",
    "MEMORYOS_PGDATA",
    "MEMORYOS_BUILD_CONTEXT",
];
/// The model download depends on the user's connection, and has been seen at 150 KB/s.
const READY_TIMEOUT: Duration = Duration::from_secs(90 * 60);
const READY_POLL: Duration = Duration::from_secs(3);
const READY_REPORT_EVERY: Duration = Duration::from_secs(15);

/// One key `setup` creates.
pub(crate) struct KeySpec {
    name: &'static str,
    admin: bool,
    max_trust: &'static str,
}

/// Hooks and MCP. Never an admin: an injected agent must not approve its own quarantined facts.
const AGENT_KEY: KeySpec = KeySpec {
    name: "agent",
    admin: false,
    max_trust: "agent",
};
/// `memoryos quarantine` only. An admin action needs trust that reaches its target's, and this one
/// stands for the human, so it may review anything.
const ADMIN_KEY: KeySpec = KeySpec {
    name: "admin",
    admin: true,
    max_trust: "system",
};

impl KeySpec {
    fn args(&self) -> Vec<&'static str> {
        let mut args = vec![
            "key",
            "create",
            "--tenant",
            LOCAL_TENANT,
            "--name",
            self.name,
            "--scopes",
            "agent:*,user:*,shared:*",
            "--max-trust",
            self.max_trust,
        ];
        if self.admin {
            args.push("--admin");
        }
        args
    }
}

// ---- Settings ----------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Settings {
    dir: PathBuf,
    project: String,
    password: String,
    image: String,
    publish: String,
    build_context: Option<PathBuf>,
}

impl Settings {
    fn compose_file(&self) -> PathBuf {
        self.dir.join("docker-compose.yml")
    }

    fn env_file(&self) -> PathBuf {
        self.dir.join(".env")
    }

    fn pgdata(&self) -> PathBuf {
        self.dir.join("data").join("postgres")
    }

    fn url(&self) -> String {
        let publish = self.publish.replacen("0.0.0.0:", "127.0.0.1:", 1);
        format!("http://{publish}")
    }

    /// `.env`, read by Compose. Single quotes keep a path with spaces in one value.
    fn render(&self) -> String {
        let context = self
            .build_context
            .as_ref()
            .map_or(String::new(), |path| path.display().to_string());
        format!(
            "# Written by `memoryos setup`. The password is only for this machine's database.\n\
             MEMORYOS_PROJECT={}\n\
             POSTGRES_PASSWORD={}\n\
             MEMORYOS_IMAGE={}\n\
             MEMORYOS_PUBLISH={}\n\
             MEMORYOS_PGDATA='{}'\n\
             MEMORYOS_BUILD_CONTEXT='{}'\n",
            self.project,
            self.password,
            self.image,
            self.publish,
            self.pgdata().display(),
            context,
        )
    }

    /// What an earlier run wrote, if any.
    fn load(env: Env<'_>) -> Result<Option<Self>, String> {
        let dir = config::memoryos_dir(env)?;
        let path = dir.join(".env");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        let value = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .map(|value| value.trim().trim_matches('\'').to_owned())
                .filter(|value| !value.is_empty())
        };
        let Some(password) = value("POSTGRES_PASSWORD") else {
            return Err(format!(
                "{} has no POSTGRES_PASSWORD. Restore it, or run `memoryos setup --uninstall \
                 --delete-data` to start over",
                path.display()
            ));
        };
        Ok(Some(Self {
            project: value("MEMORYOS_PROJECT").unwrap_or_else(|| DEFAULT_PROJECT.to_owned()),
            password,
            image: value("MEMORYOS_IMAGE").unwrap_or_else(|| DEFAULT_IMAGE.to_owned()),
            publish: value("MEMORYOS_PUBLISH").unwrap_or_else(|| DEFAULT_PUBLISH.to_owned()),
            build_context: value("MEMORYOS_BUILD_CONTEXT").map(PathBuf::from),
            dir,
        }))
    }

    /// Keeps what an earlier run chose, above all the password, since the data depends on it. The
    /// `MEMORYOS_COMPOSE_PROJECT`, `MEMORYOS_IMAGE` and `MEMORYOS_PUBLISH` variables only count on
    /// a first run.
    fn prepare(env: Env<'_>) -> Result<Self, String> {
        let mut settings = match Self::load(env)? {
            Some(settings) => settings,
            None => Self::first_run(env)?,
        };
        settings.build_context = source_dir(env).or(settings.build_context);
        if settings.dir.display().to_string().contains('\'') {
            return Err(format!(
                "{} has a single quote in its path, which Compose's .env cannot hold",
                settings.dir.display()
            ));
        }
        fs::create_dir_all(settings.pgdata())
            .map_err(|e| format!("cannot create {}: {e}", settings.pgdata().display()))?;
        credentials::write_private(&settings.env_file(), settings.render().as_bytes())?;
        fs::write(settings.compose_file(), COMPOSE_FILE)
            .map_err(|e| format!("cannot write the Compose file: {e}"))?;
        Ok(settings)
    }

    fn first_run(env: Env<'_>) -> Result<Self, String> {
        let dir = config::memoryos_dir(env)?;
        let settings = Self {
            project: env("MEMORYOS_COMPOSE_PROJECT").unwrap_or_else(|| DEFAULT_PROJECT.to_owned()),
            password: generate_password()?,
            image: env("MEMORYOS_IMAGE").unwrap_or_else(|| DEFAULT_IMAGE.to_owned()),
            publish: env("MEMORYOS_PUBLISH").unwrap_or_else(|| DEFAULT_PUBLISH.to_owned()),
            build_context: None,
            dir,
        };
        let has_data =
            fs::read_dir(settings.pgdata()).is_ok_and(|mut entries| entries.next().is_some());
        if has_data {
            return Err(format!(
                "{} holds a database, but its password in .env is gone, so it cannot be opened. \
                 Restore .env, or move the directory away to start over",
                settings.pgdata().display()
            ));
        }
        Ok(settings)
    }
}

fn generate_password() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("cannot generate a password: {e}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Where to build the image from: `MEMORYOS_SOURCE_DIR`, or the checkout `cargo install --path`
/// built this binary from, while it still exists.
fn source_dir(env: Env<'_>) -> Option<PathBuf> {
    let built_from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let candidate = env("MEMORYOS_SOURCE_DIR").map_or(built_from, PathBuf::from);
    if !candidate.join("Dockerfile").is_file() {
        return None;
    }
    fs::canonicalize(candidate).ok()
}

// ---- What setup needs from the outside ---------------------------------------------------------

/// Docker and the running server. Tests use a recording double, so no unit test starts a container.
trait Stack {
    fn check(&self) -> Result<(), String>;
    /// Builds the image if there is none, then starts Postgres, migrations and the server.
    fn start(&self, settings: &Settings) -> Result<(), String>;
    fn wait_ready(&self, settings: &Settings) -> Result<(), String>;
    /// Returns the token. It is printed by no one.
    fn create_key(&self, settings: &Settings, spec: &KeySpec) -> Result<String, String>;
    fn key_works(&self, url: &str, key: &str) -> Result<bool, String>;
    /// Stops the containers and removes their volumes and the Postgres files.
    fn destroy(&self, settings: &Settings) -> Result<(), String>;
    /// Stops and removes the containers. The volumes and the Postgres files stay.
    fn stop(&self, settings: &Settings) -> Result<(), String>;
}

struct Docker;

impl Docker {
    fn compose(settings: &Settings, args: &[&str]) -> Command {
        let mut command = Command::new("docker");
        command
            .arg("compose")
            .arg("-p")
            .arg(&settings.project)
            .arg("-f")
            .arg(settings.compose_file())
            .arg("--env-file")
            .arg(settings.env_file())
            .args(args);
        for key in ENV_KEYS {
            command.env_remove(key);
        }
        command
    }

    fn run(mut command: Command, what: &str) -> Result<(), String> {
        let status = command
            .status()
            .map_err(|e| format!("cannot run docker: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{what} failed. The output above says why."))
        }
    }

    /// For the progress line only, so a failure just shows as unknown.
    fn model_cache_size(settings: &Settings) -> String {
        let output = Self::compose(
            settings,
            &[
                "exec",
                "-T",
                "memoryos",
                "du",
                "-sm",
                "/var/lib/memoryos/models",
            ],
        )
        .stderr(Stdio::null())
        .output();
        output
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| {
                let text = String::from_utf8_lossy(&output.stdout).into_owned();
                text.split_whitespace().next().map(|mb| format!("{mb} MB"))
            })
            .unwrap_or_else(|| "unknown".to_owned())
    }

    fn ensure_image(settings: &Settings) -> Result<(), String> {
        let present = Command::new("docker")
            .args(["image", "inspect", &settings.image])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if present {
            return Ok(());
        }
        if settings.build_context.is_none() {
            return Err(format!(
                "there is no {} image, and no source to build it from. Set MEMORYOS_SOURCE_DIR to \
                 a MemoryOS checkout",
                settings.image
            ));
        }
        println!(
            "Building the {} image, once. This takes several minutes.",
            settings.image
        );
        Self::run(
            Self::compose(settings, &["build", "memoryos"]),
            "building the image",
        )
    }
}

impl Stack for Docker {
    fn check(&self) -> Result<(), String> {
        let info = Command::new("docker")
            .args(["info", "--format", "{{.ServerVersion}}"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match info {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(
                "Docker is not installed. Install Docker, start it and run this again.".to_owned(),
            ),
            Err(error) => Err(format!("cannot run docker: {error}")),
            Ok(status) if !status.success() => {
                Err("Docker is not running. Start Docker and run this again.".to_owned())
            }
            Ok(_) => {
                let compose = Command::new("docker")
                    .args(["compose", "version"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success());
                if compose {
                    Ok(())
                } else {
                    Err(
                        "Docker Compose is missing. Install the `docker compose` plugin."
                            .to_owned(),
                    )
                }
            }
        }
    }

    fn start(&self, settings: &Settings) -> Result<(), String> {
        Self::ensure_image(settings)?;
        Self::run(
            Self::compose(settings, &["up", "-d"]),
            "starting the containers",
        )
    }

    fn wait_ready(&self, settings: &Settings) -> Result<(), String> {
        let url = settings.url();
        let runtime = runtime()?;
        let http = http_client()?;
        let endpoint = format!("{url}/readyz");
        let started = Instant::now();
        let mut reported = started;
        loop {
            let response = runtime.block_on(async { http.get(&endpoint).send().await });
            if response.is_ok_and(|response| response.status().is_success()) {
                return Ok(());
            }
            if started.elapsed() > READY_TIMEOUT {
                return Err(format!(
                    "the server was not ready after {} minutes. See its log with `docker logs` \
                     on the memoryos container",
                    READY_TIMEOUT.as_secs() / 60
                ));
            }
            if reported.elapsed() >= READY_REPORT_EVERY {
                reported = Instant::now();
                println!(
                    "  still waiting, {}s. Model cache: {} of 481 MB, downloaded once. About 2.5 \
                     minutes on a fast connection.",
                    started.elapsed().as_secs(),
                    Self::model_cache_size(settings),
                );
            }
            std::thread::sleep(READY_POLL);
        }
    }

    fn create_key(&self, settings: &Settings, spec: &KeySpec) -> Result<String, String> {
        let mut args = vec!["exec", "-T", "memoryos", "memoryos"];
        args.extend(spec.args());
        let output = Self::compose(settings, &args)
            .output()
            .map_err(|e| format!("cannot run docker: {e}"))?;
        let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !output.status.success() || token.is_empty() {
            return Err(format!(
                "cannot create the {} key: {}",
                spec.name,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(token)
    }

    fn key_works(&self, url: &str, key: &str) -> Result<bool, String> {
        key_accepted(url, key)
    }

    fn destroy(&self, settings: &Settings) -> Result<(), String> {
        Self::run(
            Self::compose(settings, &["down"]),
            "stopping the containers",
        )?;
        // On Linux these files belong to the container's postgres user, so only a container can
        // remove them.
        Self::run(
            Self::compose(
                settings,
                &[
                    "run",
                    "--rm",
                    "--no-deps",
                    "--entrypoint",
                    "find",
                    "postgres",
                    POSTGRES_DIR_IN_CONTAINER,
                    "-mindepth",
                    "1",
                    "-delete",
                ],
            ),
            "removing the database files",
        )?;
        Self::run(
            Self::compose(settings, &["down", "-v"]),
            "removing the containers and volumes",
        )
    }

    fn stop(&self, settings: &Settings) -> Result<(), String> {
        Self::run(
            Self::compose(settings, &["down"]),
            "stopping the containers",
        )
    }
}

/// Whether the server at `url` takes `key`.
fn key_accepted(url: &str, key: &str) -> Result<bool, String> {
    let runtime = runtime()?;
    let http = http_client()?;
    // Inside the runtime: a request with a timeout needs its timer as soon as it is sent.
    let response = runtime.block_on(async {
        http.post(format!("{url}/mcp"))
            .bearer_auth(key)
            .header("content-type", "application/json")
            .body(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string())
            .send()
            .await
    });
    match response {
        Ok(response) => Ok(response.status().as_u16() != 401),
        Err(error) => Err(format!("cannot check a stored key at {url}: {error}")),
    }
}

/// Where `setup` creates and checks the two keys.
trait KeyMaker {
    fn url(&self) -> String;
    /// Returns the token. It is printed by no one.
    fn create_key(&self, spec: &KeySpec) -> Result<String, String>;
    fn key_works(&self, key: &str) -> Result<bool, String>;
}

struct DockerKeys<'a> {
    stack: &'a dyn Stack,
    settings: &'a Settings,
}

impl KeyMaker for DockerKeys<'_> {
    fn url(&self) -> String {
        self.settings.url()
    }

    fn create_key(&self, spec: &KeySpec) -> Result<String, String> {
        self.stack.create_key(self.settings, spec)
    }

    fn key_works(&self, key: &str) -> Result<bool, String> {
        self.stack.key_works(&self.settings.url(), key)
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| format!("cannot start the HTTP client: {e}"))
}

// ---- Local: SQLite and `memoryos serve` on this machine -----------------------------------------

/// Settings `setup --local` writes to `server.env` when the file has none of its own, so a second
/// run keeps what the user changed, such as the reranking model or a Postgres `DATABASE_URL`.
const LOCAL_BIND: &str = "127.0.0.1:6366";

/// What `setup --local --reranker` writes to `server.env`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reranker {
    Off,
    Model(RerankModel),
}

impl std::str::FromStr for Reranker {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.trim().eq_ignore_ascii_case("off") {
            return Ok(Self::Off);
        }
        text.parse()
            .map(Self::Model)
            .map_err(|e| format!("{e}, or off"))
    }
}

/// The `memoryos` commands `setup --local` and `standalone` run. Tests use a recording double.
pub(crate) trait Local {
    /// Runs `memoryos <args>` with its output shown.
    fn run(&self, args: &[&str], what: &str) -> Result<(), String>;
    /// Runs `memoryos <args>` and returns what it printed on stdout.
    fn output(&self, args: &[&str], what: &str) -> Result<String, String>;
    fn key_works(&self, url: &str, key: &str) -> Result<bool, String>;
    /// Whether something answers at the local address `url`.
    fn running(&self, url: &str) -> bool {
        !mcp::needs_start(url)
    }
}

/// This program, so the server and keys come from the same build as `setup`.
pub(crate) struct LocalServer {
    exe: PathBuf,
}

impl LocalServer {
    pub(crate) fn new() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
        Ok(Self { exe })
    }
}

impl Local for LocalServer {
    fn run(&self, args: &[&str], what: &str) -> Result<(), String> {
        let status = Command::new(&self.exe)
            .args(args)
            .status()
            .map_err(|e| format!("{what} failed: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{what} failed. The output above says why."))
        }
    }

    fn output(&self, args: &[&str], what: &str) -> Result<String, String> {
        let output = Command::new(&self.exe)
            .args(args)
            .output()
            .map_err(|e| format!("{what} failed: {e}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if output.status.success() && !stdout.is_empty() {
            Ok(stdout)
        } else {
            Err(format!(
                "{what} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }

    fn key_works(&self, url: &str, key: &str) -> Result<bool, String> {
        key_accepted(url, key)
    }
}

struct LocalKeys<'a> {
    local: &'a dyn Local,
    url: String,
}

impl KeyMaker for LocalKeys<'_> {
    fn url(&self) -> String {
        self.url.clone()
    }

    fn create_key(&self, spec: &KeySpec) -> Result<String, String> {
        self.local
            .output(&spec.args(), &format!("creating the {} key", spec.name))
    }

    fn key_works(&self, key: &str) -> Result<bool, String> {
        self.local.key_works(&self.url, key)
    }
}

fn server_env(env: Env<'_>) -> Result<PathBuf, String> {
    Ok(config::memoryos_dir(env)?.join(settings::FILE))
}

/// `~/.local/share/memoryos`, where the SQLite database and the server log live.
fn local_data_dir(env: Env<'_>) -> Result<PathBuf, String> {
    Ok(config::home(env)?.join(".local/share/memoryos"))
}

/// The last value `server.env` gives `name`.
fn setting(lines: &[(String, String)], name: &str) -> Option<String> {
    lines
        .iter()
        .rev()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

/// The SQLite file of a local install, read from `server.env`. `None` for Docker, or for a local
/// server on Postgres, whose data `setup` did not create.
fn local_sqlite_file(env: Env<'_>) -> Result<Option<PathBuf>, String> {
    let lines = settings::read(&server_env(env)?)?;
    if setting(&lines, "MEMORYOS_STORE").as_deref() != Some("sqlite") {
        return Ok(None);
    }
    Ok(setting(&lines, "DATABASE_URL")
        .and_then(|url| url.strip_prefix("sqlite://").map(PathBuf::from))
        .filter(|path| path.is_absolute()))
}

fn setup_local(
    env: Env<'_>,
    local: &dyn Local,
    agent: Agent,
    global: bool,
    project: &Path,
    reranker: Option<Reranker>,
) -> Result<String, String> {
    // A configuration file that cannot be merged stops this before anything starts.
    let plans = install::plan_install(agent, global, project, env)?;

    let url = start_local(env, local, reranker, None)?;
    let keys = ensure_local_keys(env, local, &url)?;
    let written = install::apply(&plans, false)?;

    let mut lines = vec![keys, written];
    lines.extend(agent_notes(agent, env));
    lines.push(format!(
        "Done. Data is in {}. After a reboot the agent's `memoryos mcp` starts the server.",
        local_data_dir(env)?.display()
    ));
    if is_standalone(&settings::read(&server_env(env)?)?) {
        lines.push(format!(
            "See your memory at {}, with no sign-in.",
            standalone::page_url(&url)
        ));
    }
    Ok(lines.join("\n"))
}

pub(crate) fn ensure_local_keys(
    env: Env<'_>,
    local: &dyn Local,
    url: &str,
) -> Result<String, String> {
    let url = url.to_owned();
    ensure_keys(env, &LocalKeys { local, url })
}

fn is_standalone(lines: &[(String, String)]) -> bool {
    setting(lines, standalone::SETTING).is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

/// Writes the setting, and says whether standalone mode was on. A file without it is left alone when
/// there is nothing to turn off.
pub(crate) fn set_standalone(env: Env<'_>, on: bool) -> Result<bool, String> {
    let path = server_env(env)?;
    let was_on = is_standalone(&settings::read(&path)?);
    if was_on != on {
        settings::write(&path, &[(standalone::SETTING, on.to_string())])?;
    }
    Ok(was_on)
}

/// The address of the server of a local install.
pub(crate) fn local_url(env: Env<'_>) -> Result<String, String> {
    let bind = setting(&settings::read(&server_env(env)?)?, "MEMORYOS_BIND")
        .unwrap_or_else(|| LOCAL_BIND.to_owned());
    Ok(format!(
        "http://{}",
        bind.replacen("0.0.0.0:", "127.0.0.1:", 1)
    ))
}

/// Writes the settings a local server still needs, updates its database and restarts it. Returns its
/// address. `standalone` turns that mode on or off. Without it a new install gets it, and an
/// existing one keeps what it has.
pub(crate) fn start_local(
    env: Env<'_>,
    local: &dyn Local,
    reranker: Option<Reranker>,
    standalone: Option<bool>,
) -> Result<String, String> {
    let path = server_env(env)?;
    let data = local_data_dir(env)?;
    let existing = settings::read(&path)?;
    let bind = setting(&existing, "MEMORYOS_BIND").unwrap_or_else(|| LOCAL_BIND.to_owned());
    let with_accounts = setting(&existing, "MEMORYOS_PUBLIC_URL").is_some_and(|v| !v.is_empty());
    let only_here = standalone::is_loopback_bind(&bind);
    if standalone == Some(true) {
        // The server refuses these too, but only after the one that runs now was stopped.
        if with_accounts {
            return Err(format!(
                "this server has accounts, so it needs its sign-in. Remove MEMORYOS_PUBLIC_URL and the \
                 Google settings from {} first",
                path.display()
            ));
        }
        if !only_here {
            return Err(format!(
                "other computers can reach this server, and standalone mode has no sign-in. Set \
                 MEMORYOS_BIND={LOCAL_BIND} in {} first",
                path.display()
            ));
        }
    }
    fs::create_dir_all(&data).map_err(|e| format!("cannot create {}: {e}", data.display()))?;
    let mut updates: Vec<(&str, String)> = Vec::new();
    match setting(&existing, "DATABASE_URL") {
        // No database yet: a local install uses SQLite.
        None => {
            updates.push(("MEMORYOS_STORE", "sqlite".to_owned()));
            updates.push((
                "DATABASE_URL",
                format!("sqlite://{}", data.join("memoryos.db").display()),
            ));
            let unset = setting(&existing, standalone::SETTING).is_none();
            if standalone.is_none() && unset && only_here && !with_accounts {
                updates.push((standalone::SETTING, "true".to_owned()));
            }
        }
        // A database the user chose, such as Postgres from `make local-setup`, stays. Only the
        // store is set to match its URL, which also repairs the `MEMORYOS_STORE=sqlite` an
        // earlier `setup --local` added next to a Postgres URL.
        Some(url) => {
            let store = if url.starts_with("sqlite:") {
                "sqlite"
            } else {
                "postgres"
            };
            let current = setting(&existing, "MEMORYOS_STORE");
            let matches = current
                .as_deref()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case(store))
                || (current.is_none() && store == "postgres");
            if !matches {
                updates.push(("MEMORYOS_STORE", store.to_owned()));
            }
        }
    }
    if let Some(on) = standalone {
        updates.push((standalone::SETTING, on.to_string()));
    }
    if setting(&existing, "MEMORYOS_BIND").is_none() {
        updates.push(("MEMORYOS_BIND", LOCAL_BIND.to_owned()));
    }
    match reranker {
        // A choice made now replaces whatever the file had.
        Some(Reranker::Off) => updates.push(("MEMORYOS_RERANKER", "off".to_owned())),
        Some(Reranker::Model(model)) => {
            updates.push(("MEMORYOS_RERANKER", "local".to_owned()));
            updates.push(("MEMORYOS_RERANK_MODEL", model.name().to_owned()));
        }
        None => {
            if setting(&existing, "MEMORYOS_RERANK_MODEL").is_none() {
                updates.push((
                    "MEMORYOS_RERANK_MODEL",
                    RerankModel::default().name().to_owned(),
                ));
            }
        }
    }
    if !updates.is_empty() {
        settings::write(&path, &updates)?;
    }
    println!("Settings are in {}.", path.display());

    let started = local
        .run(&["migrate"], "migrating the database")
        .and_then(|()| {
            println!("Starting the server. The first start downloads about 760 MB of models.");
            local.run(&["restart"], "starting the server")
        });
    if let Err(reason) = started {
        // The next start must not turn on a mode the person was told had failed.
        if standalone == Some(true) && !is_standalone(&existing) {
            set_standalone(env, false)?;
        }
        return Err(reason);
    }
    local_url(env)
}

// ---- The commands ------------------------------------------------------------------------------

pub fn run(args: &SetupArgs) -> Result<(), String> {
    let project =
        std::env::current_dir().map_err(|e| format!("cannot read the current directory: {e}"))?;
    if args.uninstall {
        let report = uninstall(
            &process_env,
            &Docker,
            &LocalServer::new()?,
            args.agent,
            args.global,
            args.delete_data,
            &project,
        )?;
        println!("{report}");
        return Ok(());
    }
    let agent = args.agent.ok_or("--agent is required")?;
    let report = if args.local {
        setup_local(
            &process_env,
            &LocalServer::new()?,
            agent,
            args.global,
            &project,
            args.reranker,
        )?
    } else {
        setup(&process_env, &Docker, agent, args.global, &project)?
    };
    println!("{report}");
    Ok(())
}

fn setup(
    env: Env<'_>,
    stack: &dyn Stack,
    agent: Agent,
    global: bool,
    project: &Path,
) -> Result<String, String> {
    // A configuration file that cannot be merged stops this before anything starts.
    let plans = install::plan_install(agent, global, project, env)?;

    println!("Checking Docker.");
    stack.check()?;

    let settings = Settings::prepare(env)?;
    println!(
        "Starting Postgres and the server, as Compose project {}.",
        settings.project
    );
    stack.start(&settings)?;

    let url = settings.url();
    println!("Waiting for {url}/readyz.");
    stack.wait_ready(&settings)?;
    println!("The server is ready.");

    let keys = ensure_keys(
        env,
        &DockerKeys {
            stack,
            settings: &settings,
        },
    )?;
    let written = install::apply(&plans, false)?;

    let mut lines = vec![keys, written];
    lines.extend(agent_notes(agent, env));
    lines.push(format!("Done. Data is in {}.", settings.dir.display()));
    Ok(lines.join("\n"))
}

/// Keeps every stored key the server still accepts. Saves after each one, so a failure between the
/// two cannot lose a token that was already shown once.
fn ensure_keys(env: Env<'_>, keys: &dyn KeyMaker) -> Result<String, String> {
    let mut stored = credentials::load(env)?.unwrap_or_default();
    // Writing here would lose the keys of the login, and with them the way to revoke them.
    if stored.account.is_some() {
        return Err(format!(
            "this computer is logged in to {}. Run `memoryos logout` first",
            stored.url
        ));
    }
    stored.url = keys.url();

    let agent_state = ensure_key(env, keys, &AGENT_KEY, &mut stored, |c| &mut c.agent_key)?;
    let admin_state = ensure_key(env, keys, &ADMIN_KEY, &mut stored, |c| &mut c.admin_key)?;
    credentials::save(env, &stored)?;
    Ok(format!(
        "Agent key {agent_state}, admin key {admin_state}, in {}.",
        credentials::path(env)?.display()
    ))
}

fn ensure_key(
    env: Env<'_>,
    keys: &dyn KeyMaker,
    spec: &KeySpec,
    stored: &mut Credentials,
    slot: fn(&mut Credentials) -> &mut Option<String>,
) -> Result<&'static str, String> {
    if let Some(key) = slot(stored).as_deref() {
        if keys.key_works(key)? {
            return Ok("kept");
        }
    }
    let token = keys.create_key(spec)?;
    *slot(stored) = Some(token);
    credentials::save(env, stored)?;
    Ok("created")
}

fn agent_notes(agent: Agent, env: Env<'_>) -> Vec<String> {
    let mut notes = Vec::new();
    if agent == Agent::Pi {
        notes.push(
            "Pi reads .pi/mcp.json only in a trusted project: run /trust in Pi here once."
                .to_owned(),
        );
    }
    if !on_path(env) {
        notes.push(
            "`memoryos` is not on PATH, and the agent starts it by that name. Add it to PATH."
                .to_owned(),
        );
    }
    notes
}

fn on_path(env: Env<'_>) -> bool {
    env("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("memoryos").is_file()))
}

/// A local server on a Postgres that `setup` did not create keeps its database.
const POSTGRES_KEPT: &str =
    "The Postgres database in DATABASE_URL is not touched: setup did not create it.";

/// The agents `setup --global` can configure. Pi has no global configuration from `setup`.
const GLOBAL_AGENTS: [Agent; 5] = [
    Agent::ClaudeCode,
    Agent::Opencode,
    Agent::Codex,
    Agent::Agy,
    Agent::Agentos,
];

fn uninstall(
    env: Env<'_>,
    stack: &dyn Stack,
    local: &dyn Local,
    agent: Option<Agent>,
    global: bool,
    delete_data: bool,
    project: &Path,
) -> Result<String, String> {
    let agents = match agent {
        Some(agent) => vec![agent],
        None if global => GLOBAL_AGENTS.to_vec(),
        // AgentOS is only ever set up globally.
        None => vec![
            Agent::ClaudeCode,
            Agent::Opencode,
            Agent::Pi,
            Agent::Codex,
            Agent::Agy,
        ],
    };
    let mut plans = Vec::new();
    for agent in agents {
        plans.extend(install::plan_uninstall(agent, global, project, env)?);
    }
    let local_database = local_sqlite_file(env)?;
    // A local server on a Postgres that `setup` did not create: its database is never deleted.
    let external_postgres = local_database.is_none()
        && setting(&settings::read(&server_env(env)?)?, "DATABASE_URL")
            .is_some_and(|url| url.starts_with("postgres"));
    let settings = Settings::load(env)?;
    if delete_data && settings.is_some() {
        // Docker being down must not leave half of this done.
        stack.check()?;
    }
    let mut lines = vec![install::apply(&plans, false)?];
    let dir = config::memoryos_dir(env)?;

    if !delete_data {
        if local_database.is_some() {
            lines.push(format!(
                "Data and credentials are kept in {}. The local server is still running. Stop it \
                 with: memoryos stop\nDelete everything with: memoryos setup --uninstall \
                 --delete-data",
                dir.display()
            ));
        }
        if let Some(settings) = settings {
            lines.push(format!(
                "Data and credentials are kept in {}. The server is still running. Stop it with: \
                 docker compose -p {} -f {} down\nDelete everything with: memoryos setup \
                 --uninstall --delete-data",
                dir.display(),
                settings.project,
                settings.compose_file().display(),
            ));
        }
        return Ok(lines.join("\n"));
    }

    if let Some(settings) = &settings {
        stack.destroy(settings)?;
    }
    if let Some(database) = &local_database {
        local.run(&["stop"], "stopping the local server")?;
        remove_sqlite_files(database)?;
        lines.push(format!(
            "Deleted the local database {}. The models stay in the user cache directory, under \
             memoryos/models.",
            database.display()
        ));
    }
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("cannot remove {}: {e}", dir.display()))?;
    }
    if settings.is_some() {
        lines.push(format!(
            "Deleted the database, the model cache, the credentials and {}. The image is kept.",
            dir.display()
        ));
    } else {
        lines.push(format!("Deleted the credentials and {}.", dir.display()));
    }
    if external_postgres {
        lines.push(POSTGRES_KEPT.to_owned());
    }
    Ok(lines.join("\n"))
}

// ---- memoryos uninstall ------------------------------------------------------------------------

pub fn run_uninstall_all(args: &UninstallArgs) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    let report = uninstall_all(
        &process_env,
        &Docker,
        &LocalServer::new()?,
        &mut reflect::run_command,
        &exe,
        args.delete_data,
        args.dry_run,
    )?;
    println!("{report}");
    Ok(())
}

/// Hooks installed in one project's folder cannot be found from here.
const PROJECT_HOOKS_NOTE: &str = "Hooks set up for a single project (`setup` without `--global`) \
     are not found from here. Remove them in that project with `memoryos hook uninstall --agent \
     <agent>` before this, or delete the memoryos entries by hand.";

/// Everything the installer added: the global hooks and MCP of every agent, the nightly reflect,
/// the running server and this program. Data and credentials stay unless `delete_data`.
/// `system` runs launchctl or systemctl, `exe` is this program.
fn uninstall_all(
    env: Env<'_>,
    stack: &dyn Stack,
    local: &dyn Local,
    system: &mut dyn FnMut(&[String]) -> Result<(), String>,
    exe: &Path,
    delete_data: bool,
    dry_run: bool,
) -> Result<String, String> {
    let home = config::home(env)?;
    let mut plans = Vec::new();
    for agent in GLOBAL_AGENTS {
        plans.extend(install::plan_uninstall(agent, true, &home, env)?);
    }
    let schedule = reflect::schedule_files(env)?;
    let docker = Settings::load(env)?;
    let server_lines = settings::read(&server_env(env)?)?;
    let local_server = !server_lines.is_empty();
    let local_database = local_sqlite_file(env)?;
    let dir = config::memoryos_dir(env)?;
    let data_dir = local_data_dir(env)?;
    let state = config::state_home(env)?;
    // A cache the user chose may hold more than ours, so only the default one is deleted.
    let custom_models = setting(&server_lines, "MEMORYOS_MODEL_CACHE")
        .or_else(|| env("MEMORYOS_MODEL_CACHE"))
        .filter(|value| !value.is_empty());
    let models = if local_server && custom_models.is_none() {
        Some(user_cache_dir(env)?.join("memoryos").join("models"))
    } else {
        None
    };
    let external_postgres = local_server && local_database.is_none();
    let binary = installed_binary(env, exe)?;

    if dry_run {
        let mut lines = vec![install::apply(&plans, true)?];
        for path in &schedule {
            lines.push(format!(
                "would remove the nightly reflect {}",
                path.display()
            ));
        }
        if let Some(docker) = &docker {
            lines.push(if delete_data {
                format!(
                    "would remove the containers of Compose project {}, their volumes and the \
                     Postgres files",
                    docker.project
                )
            } else {
                format!(
                    "would stop the containers of Compose project {}",
                    docker.project
                )
            });
        }
        if local_server {
            lines.push("would stop the local server".to_owned());
        }
        if delete_data {
            let mut doomed = vec![&dir, &data_dir, &state];
            doomed.extend(models.as_ref());
            for path in doomed.into_iter().filter(|path| path.exists()) {
                lines.push(format!("would delete {}", path.display()));
            }
            if let Some(database) = &local_database {
                lines.push(format!("would delete {}", database.display()));
            }
        } else {
            lines.push(format!(
                "would keep data and credentials in {}",
                dir.display()
            ));
        }
        lines.push(match &binary {
            Some(path) => format!("would remove {}", path.display()),
            None => format!(
                "would keep {}, which install.sh did not put there",
                exe.display()
            ),
        });
        lines.push(PROJECT_HOOKS_NOTE.to_owned());
        return Ok(lines.join("\n"));
    }

    if delete_data && docker.is_some() {
        // Docker being down must not leave half of this done.
        stack.check()?;
    }
    let mut lines = vec![install::apply(&plans, false)?];
    if !schedule.is_empty() {
        lines.push(reflect::remove_schedule(env, system)?);
    }
    if let Some(docker) = &docker {
        if delete_data {
            stack.destroy(docker)?;
            lines.push(format!(
                "Removed the containers of Compose project {}, their volumes and the Postgres \
                 files. The image is kept.",
                docker.project
            ));
        } else {
            // A stack left from an earlier install, with Docker not running, has nothing to stop,
            // and the hooks are already gone: a failure here must not stop the rest.
            lines.push(match stack.stop(docker) {
                Ok(()) => format!(
                    "Stopped the containers of Compose project {}.",
                    docker.project
                ),
                Err(error) => format!(
                    "Could not stop the containers of Compose project {}: {error}",
                    docker.project
                ),
            });
        }
    }
    if local_server {
        local.run(&["stop"], "stopping the local server")?;
        lines.push("Stopped the local server.".to_owned());
    }
    if delete_data {
        if let Some(database) = &local_database {
            remove_sqlite_files(database)?;
            lines.push(format!("Deleted the database {}.", database.display()));
        }
        let mut doomed = vec![&dir, &data_dir, &state];
        doomed.extend(models.as_ref());
        for path in doomed {
            if path.exists() {
                fs::remove_dir_all(path)
                    .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
                lines.push(format!("Deleted {}.", path.display()));
            }
        }
        if let Some(models) = &models {
            // The `memoryos` cache folder, once the models were all it held.
            if let Some(parent) = models.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
        if let Some(custom) = &custom_models {
            lines.push(format!("The model cache {custom} you chose is kept."));
        }
        if external_postgres {
            lines.push(POSTGRES_KEPT.to_owned());
        }
    } else {
        lines.push(format!(
            "Data and credentials are kept in {}. Delete them with: memoryos uninstall \
             --delete-data (before this program is gone), or remove that folder.",
            dir.display()
        ));
    }
    match &binary {
        Some(path) => {
            remove_file_if_there(path)?;
            lines.push(format!("Removed {}.", path.display()));
        }
        None => lines.push(format!(
            "{} was not put there by install.sh, so it is kept.",
            exe.display()
        )),
    }
    let cargo = home.join(".cargo").join("bin").join("memoryos");
    if cargo.exists() && binary.as_deref() != Some(cargo.as_path()) {
        lines.push(format!(
            "Another memoryos is at {}. Remove it too.",
            cargo.display()
        ));
    }
    lines.push(PROJECT_HOOKS_NOTE.to_owned());
    Ok(lines.join("\n"))
}

/// `exe` when it is the program install.sh installed: `memoryos` in `MEMORYOS_BIN_DIR`, or in
/// `~/.local/bin`.
fn installed_binary(env: Env<'_>, exe: &Path) -> Result<Option<PathBuf>, String> {
    let dir = match env("MEMORYOS_BIN_DIR").filter(|value| !value.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => config::home(env)?.join(".local").join("bin"),
    };
    let installed = dir.join("memoryos");
    let same = match (fs::canonicalize(&installed), fs::canonicalize(exe)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    Ok(same.then_some(installed))
}

/// Where the local server's models are cached by default, as `dirs::cache_dir` finds it.
fn user_cache_dir(env: Env<'_>) -> Result<PathBuf, String> {
    let home = config::home(env)?;
    if cfg!(target_os = "macos") {
        return Ok(home.join("Library").join("Caches"));
    }
    Ok(match env("XDG_CACHE_HOME").map(PathBuf::from) {
        Some(path) if path.is_absolute() => path,
        _ => home.join(".cache"),
    })
}

/// A SQLite database and its write-ahead log files.
fn remove_sqlite_files(database: &Path) -> Result<(), String> {
    for suffix in ["", "-wal", "-shm"] {
        remove_file_if_there(&PathBuf::from(format!("{}{suffix}", database.display())))?;
    }
    Ok(())
}

fn remove_file_if_there(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Hands out numbered tokens and records every call.
    #[derive(Default)]
    struct FakeStack {
        calls: RefCell<Vec<String>>,
        issued: RefCell<Vec<String>>,
        revoked: RefCell<Vec<String>>,
        docker_down: bool,
        stop_fails: bool,
    }

    impl FakeStack {
        fn count(&self, call: &str) -> usize {
            self.calls.borrow().iter().filter(|c| *c == call).count()
        }
    }

    impl Stack for FakeStack {
        fn check(&self) -> Result<(), String> {
            self.calls.borrow_mut().push("check".to_owned());
            if self.docker_down {
                return Err("Docker is not running.".to_owned());
            }
            Ok(())
        }

        fn start(&self, _settings: &Settings) -> Result<(), String> {
            self.calls.borrow_mut().push("start".to_owned());
            Ok(())
        }

        fn wait_ready(&self, _settings: &Settings) -> Result<(), String> {
            self.calls.borrow_mut().push("ready".to_owned());
            Ok(())
        }

        fn create_key(&self, _settings: &Settings, spec: &KeySpec) -> Result<String, String> {
            self.calls.borrow_mut().push("create".to_owned());
            let token = format!("mos_secret_{}_{}", spec.name, self.issued.borrow().len());
            self.issued.borrow_mut().push(token.clone());
            Ok(token)
        }

        fn key_works(&self, _url: &str, key: &str) -> Result<bool, String> {
            Ok(!self.revoked.borrow().iter().any(|k| k == key))
        }

        fn destroy(&self, _settings: &Settings) -> Result<(), String> {
            self.calls.borrow_mut().push("destroy".to_owned());
            Ok(())
        }

        fn stop(&self, _settings: &Settings) -> Result<(), String> {
            self.calls.borrow_mut().push("stop".to_owned());
            if self.stop_fails {
                return Err("Docker is not running.".to_owned());
            }
            Ok(())
        }
    }

    /// Records each `memoryos` command and hands out numbered tokens for `key create`.
    #[derive(Default)]
    struct FakeLocal {
        calls: RefCell<Vec<String>>,
        issued: RefCell<Vec<String>>,
    }

    impl Local for FakeLocal {
        fn run(&self, args: &[&str], _what: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(args.join(" "));
            Ok(())
        }

        fn output(&self, args: &[&str], _what: &str) -> Result<String, String> {
            self.calls.borrow_mut().push(args[..2].join(" "));
            let token = format!("mos_local_{}", self.issued.borrow().len());
            self.issued.borrow_mut().push(token.clone());
            Ok(token)
        }

        fn key_works(&self, _url: &str, key: &str) -> Result<bool, String> {
            Ok(self.issued.borrow().iter().any(|k| k == key))
        }
    }

    struct Sandbox {
        _root: tempfile::TempDir,
        home: PathBuf,
        project: PathBuf,
    }

    impl Sandbox {
        fn new() -> Self {
            let root = tempfile::tempdir().expect("dir");
            let home = root.path().join("home");
            let project = root.path().join("project");
            fs::create_dir_all(&home).expect("home");
            fs::create_dir_all(&project).expect("project");
            Self {
                _root: root,
                home,
                project,
            }
        }

        fn env(&self) -> impl Fn(&str) -> Option<String> {
            let home = self.home.display().to_string();
            move |name: &str| (name == "HOME").then(|| home.clone())
        }

        fn setup(&self, stack: &FakeStack, agent: Agent) -> Result<String, String> {
            setup(&self.env(), stack, agent, false, &self.project)
        }

        fn credentials(&self) -> Credentials {
            credentials::load(&self.env())
                .expect("load")
                .expect("present")
        }

        fn dir(&self) -> PathBuf {
            self.home.join(".config").join("memoryos")
        }

        fn read_all(dir: &Path) -> String {
            let mut out = String::new();
            for entry in fs::read_dir(dir).expect("list").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    out.push_str(&Self::read_all(&path));
                } else {
                    out.push_str(&fs::read_to_string(&path).expect("read"));
                }
            }
            out
        }
    }

    #[test]
    fn setup_local_writes_sqlite_settings_starts_the_server_and_makes_two_keys() {
        let sandbox = Sandbox::new();
        let local = FakeLocal::default();
        let report = setup_local(
            &sandbox.env(),
            &local,
            Agent::ClaudeCode,
            false,
            &sandbox.project,
            None,
        )
        .expect("setup");

        assert_eq!(
            *local.calls.borrow(),
            ["migrate", "restart", "key create", "key create"]
        );
        let lines = settings::read(&sandbox.dir().join("server.env")).expect("read");
        let database = sandbox.home.join(".local/share/memoryos/memoryos.db");
        assert_eq!(setting(&lines, "MEMORYOS_STORE").as_deref(), Some("sqlite"));
        assert_eq!(
            setting(&lines, "DATABASE_URL"),
            Some(format!("sqlite://{}", database.display()))
        );
        assert_eq!(
            setting(&lines, "MEMORYOS_RERANK_MODEL").as_deref(),
            Some("bge-reranker-base")
        );
        let stored = sandbox.credentials();
        assert_eq!(stored.url, "http://127.0.0.1:6366");
        assert_eq!(stored.agent_key.as_deref(), Some("mos_local_0"));
        assert_eq!(stored.admin_key.as_deref(), Some("mos_local_1"));
        assert!(sandbox.project.join(".mcp.json").exists());
        assert!(report.contains("created"), "{report}");
        assert!(!sandbox.dir().join(".env").exists(), "no Docker settings");
    }

    // spec: standalone.R-008
    #[test]
    fn only_a_new_local_install_is_standalone() {
        let standalone_after = |before: &[(&str, String)]| {
            let sandbox = Sandbox::new();
            let path = sandbox.dir().join("server.env");
            if !before.is_empty() {
                settings::write(&path, before).expect("write");
            }
            let report = setup_local(
                &sandbox.env(),
                &FakeLocal::default(),
                Agent::ClaudeCode,
                false,
                &sandbox.project,
                None,
            )
            .expect("setup");
            let on = is_standalone(&settings::read(&path).expect("read"));
            assert_eq!(report.contains("http://localhost:6366"), on, "{report}");
            on
        };
        assert!(standalone_after(&[]));
        let set = |name, value: &str| [(name, value.to_owned())];
        assert!(!standalone_after(&set("DATABASE_URL", "sqlite:///old.db")));
        assert!(!standalone_after(&set("MEMORYOS_STANDALONE", "false")));
        assert!(!standalone_after(&set("MEMORYOS_BIND", "0.0.0.0:6366")));
    }

    #[test]
    fn setup_local_again_keeps_changed_settings_and_working_keys() {
        let sandbox = Sandbox::new();
        let local = FakeLocal::default();
        let run = || {
            setup_local(
                &sandbox.env(),
                &local,
                Agent::ClaudeCode,
                false,
                &sandbox.project,
                None,
            )
        };
        run().expect("first");
        let path = sandbox.dir().join("server.env");
        settings::write(
            &path,
            &[
                ("MEMORYOS_RERANK_MODEL", "bge-reranker-v2-m3".to_owned()),
                ("MEMORYOS_BIND", "127.0.0.1:9090".to_owned()),
            ],
        )
        .expect("write");

        let report = run().expect("second");

        let lines = settings::read(&path).expect("read");
        assert_eq!(
            setting(&lines, "MEMORYOS_RERANK_MODEL").as_deref(),
            Some("bge-reranker-v2-m3")
        );
        assert_eq!(local.issued.borrow().len(), 2, "no new keys");
        assert_eq!(sandbox.credentials().url, "http://127.0.0.1:9090");
        assert!(report.contains("kept"), "{report}");
    }

    #[test]
    fn setup_local_keeps_a_postgres_database_and_repairs_a_sqlite_store_next_to_it() {
        let sandbox = Sandbox::new();
        let local = FakeLocal::default();
        let path = sandbox.dir().join("server.env");
        let postgres = "postgres://memoryos@localhost:6432/memoryos".to_owned();
        let run = || {
            setup_local(
                &sandbox.env(),
                &local,
                Agent::ClaudeCode,
                false,
                &sandbox.project,
                None,
            )
        };

        // As `make local-setup` writes it: a Postgres URL and no store.
        fs::create_dir_all(sandbox.dir()).expect("dir");
        settings::write(&path, &[("DATABASE_URL", postgres.clone())]).expect("write");
        run().expect("postgres install");
        let lines = settings::read(&path).expect("read");
        assert_eq!(setting(&lines, "DATABASE_URL"), Some(postgres.clone()));
        assert_eq!(
            setting(&lines, "MEMORYOS_STORE"),
            None,
            "Postgres is the default"
        );

        // What an earlier `setup --local` left behind.
        settings::write(&path, &[("MEMORYOS_STORE", "sqlite".to_owned())]).expect("write");
        run().expect("repair");
        let lines = settings::read(&path).expect("read");
        assert_eq!(setting(&lines, "DATABASE_URL"), Some(postgres));
        assert_eq!(
            setting(&lines, "MEMORYOS_STORE").as_deref(),
            Some("postgres")
        );
    }

    #[test]
    fn setup_local_writes_the_reranker_chosen_and_a_later_choice_replaces_it() {
        let sandbox = Sandbox::new();
        let local = FakeLocal::default();
        let run = |reranker| {
            setup_local(
                &sandbox.env(),
                &local,
                Agent::ClaudeCode,
                false,
                &sandbox.project,
                reranker,
            )
            .expect("setup");
            settings::read(&sandbox.dir().join("server.env")).expect("read")
        };

        let lines = run(Some("jina-reranker-v1-turbo-en".parse().expect("model")));
        assert_eq!(
            setting(&lines, "MEMORYOS_RERANKER").as_deref(),
            Some("local")
        );
        assert_eq!(
            setting(&lines, "MEMORYOS_RERANK_MODEL").as_deref(),
            Some("jina-reranker-v1-turbo-en")
        );

        let lines = run(None);
        assert_eq!(
            setting(&lines, "MEMORYOS_RERANK_MODEL").as_deref(),
            Some("jina-reranker-v1-turbo-en"),
            "no choice keeps the one set"
        );

        let lines = run(Some("off".parse().expect("off")));
        assert_eq!(setting(&lines, "MEMORYOS_RERANKER").as_deref(), Some("off"));
    }

    #[test]
    fn a_reranker_choice_is_a_model_name_or_off() {
        assert_eq!(" OFF ".parse::<Reranker>(), Ok(Reranker::Off));
        assert_eq!(
            "laya-multilingual".parse::<Reranker>(),
            Ok(Reranker::Model(RerankModel::LayaMultilingual))
        );
        let error = "big".parse::<Reranker>().expect_err("not a model");
        assert!(
            error.contains("bge-reranker-base") && error.ends_with("or off"),
            "{error}"
        );
    }

    #[test]
    fn delete_data_stops_the_local_server_and_removes_its_database() {
        let sandbox = Sandbox::new();
        let local = FakeLocal::default();
        setup_local(
            &sandbox.env(),
            &local,
            Agent::ClaudeCode,
            false,
            &sandbox.project,
            None,
        )
        .expect("setup");
        let database = sandbox.home.join(".local/share/memoryos/memoryos.db");
        fs::write(&database, "db").expect("db");
        fs::write(sandbox.home.join(".local/share/memoryos/server.log"), "log").expect("log");

        let report = uninstall(
            &sandbox.env(),
            &FakeStack::default(),
            &local,
            Some(Agent::ClaudeCode),
            false,
            true,
            &sandbox.project,
        )
        .expect("uninstall");

        assert_eq!(
            local.calls.borrow().last().map(String::as_str),
            Some("stop")
        );
        assert!(!database.exists());
        assert!(sandbox
            .home
            .join(".local/share/memoryos/server.log")
            .exists());
        assert!(!sandbox.dir().exists());
        assert!(!report.contains("image"), "{report}");
    }

    #[test]
    fn uninstall_without_delete_data_says_how_to_stop_the_local_server() {
        let sandbox = Sandbox::new();
        let local = FakeLocal::default();
        setup_local(
            &sandbox.env(),
            &local,
            Agent::ClaudeCode,
            false,
            &sandbox.project,
            None,
        )
        .expect("setup");
        let report = uninstall(
            &sandbox.env(),
            &FakeStack::default(),
            &local,
            Some(Agent::ClaudeCode),
            false,
            false,
            &sandbox.project,
        )
        .expect("uninstall");
        assert!(report.contains("memoryos stop"), "{report}");
        assert!(sandbox.dir().join("server.env").exists());
    }

    #[test]
    fn the_agent_key_is_never_an_admin_and_the_admin_key_is() {
        assert!(!AGENT_KEY.args().contains(&"--admin"));
        assert!(ADMIN_KEY.args().contains(&"--admin"));
        assert!(ADMIN_KEY
            .args()
            .windows(2)
            .any(|pair| pair == ["--max-trust", "system"]));
        let args = AGENT_KEY.args();
        let at = |flag: &str| args[args.iter().position(|a| *a == flag).expect(flag) + 1];
        assert_eq!(at("--scopes"), "agent:*,user:*,shared:*");
        assert_eq!(at("--max-trust"), "agent");
    }

    #[test]
    fn setup_stores_two_different_keys_in_a_private_file() {
        let sandbox = Sandbox::new();
        let stack = FakeStack::default();
        sandbox.setup(&stack, Agent::ClaudeCode).expect("setup");

        let stored = sandbox.credentials();
        assert_eq!(stored.url, "http://127.0.0.1:6366");
        let agent = stored.agent_key.expect("agent key");
        let admin = stored.admin_key.expect("admin key");
        assert!(agent.contains("agent"), "{agent}");
        assert!(admin.contains("admin"), "{admin}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in ["credentials.json", ".env"] {
                let meta = fs::metadata(sandbox.dir().join(name)).expect("stat");
                assert_eq!(meta.permissions().mode() & 0o777, 0o600, "{name}");
            }
        }
    }

    #[test]
    fn running_it_again_keeps_the_password_and_keys_and_creates_none() {
        let sandbox = Sandbox::new();
        let stack = FakeStack::default();
        sandbox.setup(&stack, Agent::Opencode).expect("first");
        let first_creds = fs::read(sandbox.dir().join("credentials.json")).expect("read");
        let first_env = fs::read(sandbox.dir().join(".env")).expect("read");
        let config = fs::read(sandbox.project.join("opencode.json")).expect("read");

        let report = sandbox.setup(&stack, Agent::Opencode).expect("second");

        assert_eq!(stack.count("create"), 2, "only the first run creates keys");
        assert_eq!(stack.count("start"), 2);
        assert!(
            report.contains("Agent key kept, admin key kept"),
            "{report}"
        );
        assert_eq!(
            fs::read(sandbox.dir().join("credentials.json")).expect("read"),
            first_creds
        );
        assert_eq!(
            fs::read(sandbox.dir().join(".env")).expect("read"),
            first_env
        );
        assert_eq!(
            fs::read(sandbox.project.join("opencode.json")).expect("read"),
            config
        );
    }

    #[test]
    fn a_key_the_server_refuses_is_replaced_and_the_other_is_kept() {
        let sandbox = Sandbox::new();
        let stack = FakeStack::default();
        sandbox.setup(&stack, Agent::ClaudeCode).expect("first");
        let before = sandbox.credentials();
        stack
            .revoked
            .borrow_mut()
            .push(before.agent_key.clone().expect("key"));

        sandbox.setup(&stack, Agent::ClaudeCode).expect("second");

        let after = sandbox.credentials();
        assert_eq!(stack.count("create"), 3);
        assert!(after.agent_key != before.agent_key);
        assert!(after.admin_key == before.admin_key);
    }

    #[test]
    fn no_key_reaches_any_agent_configuration() {
        for agent in [
            Agent::ClaudeCode,
            Agent::Opencode,
            Agent::Pi,
            Agent::Codex,
            Agent::Agy,
        ] {
            let sandbox = Sandbox::new();
            let stack = FakeStack::default();
            let report = sandbox.setup(&stack, agent).expect("setup");
            let written = Sandbox::read_all(&sandbox.project);
            assert!(!written.is_empty());
            for secret in ["mos_secret", "MEMORYOS_API_KEY", "Authorization"] {
                assert!(!written.contains(secret), "{secret} in {written}");
            }
            assert!(!report.contains("mos_secret"), "{report}");
        }
    }

    #[test]
    fn docker_down_stops_setup_before_anything_is_written() {
        let sandbox = Sandbox::new();
        let stack = FakeStack {
            docker_down: true,
            ..FakeStack::default()
        };
        let error = sandbox.setup(&stack, Agent::Opencode).expect_err("stop");
        assert!(error.contains("Docker is not running"), "{error}");
        assert_eq!(fs::read_dir(&sandbox.project).expect("list").count(), 0);
        assert_eq!(fs::read_dir(&sandbox.home).expect("list").count(), 0);
    }

    #[test]
    fn a_config_that_cannot_merge_stops_setup_before_docker() {
        let sandbox = Sandbox::new();
        fs::write(sandbox.project.join("opencode.json"), "{ // mine\n}").expect("seed");
        let stack = FakeStack::default();
        assert!(sandbox.setup(&stack, Agent::Opencode).is_err());
        assert_eq!(stack.count("check"), 0);
    }

    #[test]
    fn a_database_without_its_password_is_refused_not_overwritten() {
        let sandbox = Sandbox::new();
        let stack = FakeStack::default();
        sandbox.setup(&stack, Agent::ClaudeCode).expect("first");
        let pg = sandbox.dir().join("data/postgres/PG_VERSION");
        fs::write(&pg, "17").expect("seed");
        fs::remove_file(sandbox.dir().join(".env")).expect("remove");

        let error = sandbox.setup(&stack, Agent::ClaudeCode).expect_err("stop");
        assert!(error.contains("password"), "{error}");
    }

    #[test]
    fn uninstall_keeps_data_and_says_how_to_stop() {
        let sandbox = Sandbox::new();
        let stack = FakeStack::default();
        sandbox.setup(&stack, Agent::Opencode).expect("setup");

        let report = uninstall(
            &sandbox.env(),
            &stack,
            &FakeLocal::default(),
            None,
            false,
            false,
            &sandbox.project,
        )
        .expect("uninstall");

        assert!(!sandbox.project.join("opencode.json").exists());
        assert!(!sandbox
            .project
            .join(".opencode/plugins/memoryos.ts")
            .exists());
        assert!(sandbox.dir().join("credentials.json").exists());
        assert!(sandbox.dir().join("data/postgres").exists());
        assert_eq!(stack.count("destroy"), 0);
        assert!(report.contains("kept"), "{report}");
    }

    #[test]
    fn delete_data_removes_everything_only_when_asked() {
        let sandbox = Sandbox::new();
        let stack = FakeStack::default();
        sandbox.setup(&stack, Agent::ClaudeCode).expect("setup");

        uninstall(
            &sandbox.env(),
            &stack,
            &FakeLocal::default(),
            Some(Agent::ClaudeCode),
            false,
            true,
            &sandbox.project,
        )
        .expect("uninstall");

        assert_eq!(stack.count("destroy"), 1);
        assert!(!sandbox.dir().exists());
    }

    #[test]
    fn delete_data_never_claims_to_delete_a_postgres_it_did_not_create() {
        let sandbox = Sandbox::new();
        fs::create_dir_all(sandbox.dir()).expect("dir");
        fs::write(
            sandbox.dir().join("server.env"),
            "DATABASE_URL=postgres://me@localhost:6432/memoryos\n",
        )
        .expect("env");

        let report = uninstall(
            &sandbox.env(),
            &FakeStack::default(),
            &FakeLocal::default(),
            None,
            true,
            true,
            &sandbox.project,
        )
        .expect("uninstall");

        assert!(!report.contains("Deleted the database"), "{report}");
        assert!(report.contains("DATABASE_URL is not touched"), "{report}");
        assert!(!sandbox.dir().exists());
    }

    #[test]
    fn delete_data_with_docker_down_changes_nothing() {
        let sandbox = Sandbox::new();
        sandbox
            .setup(&FakeStack::default(), Agent::ClaudeCode)
            .expect("setup");
        let down = FakeStack {
            docker_down: true,
            ..FakeStack::default()
        };
        let result = uninstall(
            &sandbox.env(),
            &down,
            &FakeLocal::default(),
            Some(Agent::ClaudeCode),
            false,
            true,
            &sandbox.project,
        );
        assert!(result.is_err());
        assert!(sandbox.project.join(".mcp.json").exists());
        assert!(sandbox.dir().join("credentials.json").exists());
    }

    #[test]
    fn the_first_run_variables_are_ignored_later() {
        let sandbox = Sandbox::new();
        let home = sandbox.home.display().to_string();
        let first = |name: &str| match name {
            "HOME" => Some(home.clone()),
            "MEMORYOS_COMPOSE_PROJECT" => Some("throwaway".to_owned()),
            "MEMORYOS_PUBLISH" => Some("127.0.0.1:18080".to_owned()),
            _ => None,
        };
        let settings = Settings::prepare(&first).expect("first");
        assert_eq!(settings.project, "throwaway");
        assert_eq!(settings.url(), "http://127.0.0.1:18080");

        let later = Settings::prepare(&sandbox.env()).expect("later");
        assert_eq!(later.project, "throwaway");
        assert_eq!(later.password, settings.password);
        assert_eq!(later.publish, settings.publish);
    }

    #[test]
    fn a_password_is_long_and_never_repeats() {
        let one = generate_password().expect("one");
        assert_eq!(one.len(), 64);
        assert!(one != generate_password().expect("two"));
    }

    #[test]
    fn the_compose_file_defines_no_key_and_no_provider() {
        for word in ["ANTHROPIC", "OPENAI", "worker"] {
            assert!(!COMPOSE_FILE.contains(word), "{word}");
        }
    }

    // ---- memoryos uninstall ----

    /// A local SQLite install set up globally for Claude Code, with a nightly reflect, a model cache,
    /// hook state and the program in `~/.local/bin`. Returns the program's path.
    fn installed_locally(sandbox: &Sandbox, local: &FakeLocal) -> PathBuf {
        setup_local(
            &sandbox.env(),
            local,
            Agent::ClaudeCode,
            true,
            &sandbox.project,
            None,
        )
        .expect("setup");
        fs::write(sandbox.home.join(".local/share/memoryos/memoryos.db"), "db").expect("db");
        let schedule = if cfg!(target_os = "macos") {
            sandbox
                .home
                .join("Library/LaunchAgents/memoryos.reflect.plist")
        } else {
            sandbox
                .home
                .join(".config/systemd/user/memoryos-reflect.timer")
        };
        fs::create_dir_all(schedule.parent().expect("parent")).expect("dir");
        fs::write(&schedule, "job").expect("job");
        let models = user_cache_dir(&sandbox.env())
            .expect("cache")
            .join("memoryos/models");
        fs::create_dir_all(&models).expect("models");
        let state = sandbox.home.join(".local/state/memoryos/hook-turns");
        fs::create_dir_all(&state).expect("state");
        let exe = sandbox.home.join(".local/bin/memoryos");
        fs::create_dir_all(exe.parent().expect("parent")).expect("bin");
        fs::write(&exe, "binary").expect("exe");
        exe
    }

    fn uninstall_all_in(
        sandbox: &Sandbox,
        stack: &FakeStack,
        local: &FakeLocal,
        exe: &Path,
        delete_data: bool,
        dry_run: bool,
    ) -> (String, Vec<Vec<String>>) {
        let mut ran = Vec::new();
        let mut system = |command: &[String]| {
            ran.push(command.to_vec());
            Ok(())
        };
        let report = uninstall_all(
            &sandbox.env(),
            stack,
            local,
            &mut system,
            exe,
            delete_data,
            dry_run,
        )
        .expect("uninstall");
        (report, ran)
    }

    #[test]
    fn uninstall_removes_hooks_schedule_server_and_program_but_keeps_data() {
        let sandbox = Sandbox::new();
        let local = FakeLocal::default();
        let exe = installed_locally(&sandbox, &local);
        let settings = sandbox.home.join(".claude/settings.json");
        assert!(fs::read_to_string(&settings)
            .expect("settings")
            .contains("memoryos hook"));

        let (report, ran) =
            uninstall_all_in(&sandbox, &FakeStack::default(), &local, &exe, false, false);

        let left = fs::read_to_string(&settings).unwrap_or_default();
        assert!(!left.contains("memoryos hook"), "{left}");
        assert!(
            !sandbox.home.join(".claude.json").exists()
                || !fs::read_to_string(sandbox.home.join(".claude.json"))
                    .expect("mcp")
                    .contains("memoryos")
        );
        assert!(reflect::schedule_files(&sandbox.env())
            .expect("files")
            .is_empty());
        assert!(!ran.is_empty(), "the job is unloaded");
        assert_eq!(
            local.calls.borrow().last().map(String::as_str),
            Some("stop")
        );
        assert!(!exe.exists());
        assert!(sandbox.dir().join("credentials.json").exists());
        assert!(sandbox
            .home
            .join(".local/share/memoryos/memoryos.db")
            .exists());
        assert!(sandbox.home.join(".local/state/memoryos").exists());
        assert!(report.contains("--delete-data"), "{report}");
    }

    #[test]
    fn uninstall_with_delete_data_also_deletes_database_credentials_models_and_state() {
        let sandbox = Sandbox::new();
        let local = FakeLocal::default();
        let exe = installed_locally(&sandbox, &local);

        let (report, _) =
            uninstall_all_in(&sandbox, &FakeStack::default(), &local, &exe, true, false);

        assert!(!sandbox.dir().exists());
        assert!(!sandbox.home.join(".local/share/memoryos").exists());
        assert!(!sandbox.home.join(".local/state/memoryos").exists());
        let cache = user_cache_dir(&sandbox.env()).expect("cache");
        assert!(!cache.join("memoryos").exists());
        assert!(!exe.exists());
        assert!(!report.contains("DATABASE_URL"), "{report}");
    }

    #[test]
    fn uninstall_dry_run_changes_nothing() {
        let sandbox = Sandbox::new();
        let local = FakeLocal::default();
        let exe = installed_locally(&sandbox, &local);
        let calls = local.calls.borrow().len();

        let (report, ran) =
            uninstall_all_in(&sandbox, &FakeStack::default(), &local, &exe, true, true);

        assert!(ran.is_empty());
        assert_eq!(local.calls.borrow().len(), calls);
        assert!(exe.exists());
        assert!(sandbox.dir().join("credentials.json").exists());
        assert!(!reflect::schedule_files(&sandbox.env())
            .expect("files")
            .is_empty());
        assert!(report.contains("would remove"), "{report}");
        assert!(report.contains("would stop the local server"), "{report}");
    }

    #[test]
    fn uninstall_stops_docker_without_deleting_its_data() {
        let sandbox = Sandbox::new();
        let stack = FakeStack::default();
        sandbox.setup(&stack, Agent::ClaudeCode).expect("setup");
        let exe = sandbox.project.join("memoryos");
        fs::write(&exe, "binary").expect("exe");

        let (report, _) =
            uninstall_all_in(&sandbox, &stack, &FakeLocal::default(), &exe, false, false);

        assert_eq!(stack.count("stop"), 1);
        assert_eq!(stack.count("destroy"), 0);
        assert!(sandbox.dir().join("data/postgres").exists());
        assert!(exe.exists(), "not installed by install.sh");
        assert!(report.contains("is kept"), "{report}");
    }

    #[test]
    fn uninstall_goes_on_when_an_old_docker_stack_cannot_be_stopped() {
        let sandbox = Sandbox::new();
        sandbox
            .setup(&FakeStack::default(), Agent::ClaudeCode)
            .expect("setup");
        let down = FakeStack {
            stop_fails: true,
            ..FakeStack::default()
        };
        let exe = sandbox.project.join("memoryos");

        let (report, _) =
            uninstall_all_in(&sandbox, &down, &FakeLocal::default(), &exe, false, false);

        assert!(report.contains("Could not stop"), "{report}");
        assert!(report.contains("are kept"), "{report}");
    }

    #[test]
    fn uninstall_leaves_a_postgres_it_did_not_create() {
        let sandbox = Sandbox::new();
        let local = FakeLocal::default();
        fs::create_dir_all(sandbox.dir()).expect("dir");
        fs::write(
            sandbox.dir().join("server.env"),
            "DATABASE_URL=postgres://me@localhost:6432/memoryos\n",
        )
        .expect("env");
        let exe = sandbox.project.join("memoryos");

        let (report, _) =
            uninstall_all_in(&sandbox, &FakeStack::default(), &local, &exe, true, false);

        assert_eq!(local.calls.borrow().as_slice(), ["stop"]);
        assert!(!sandbox.dir().exists());
        assert!(report.contains("DATABASE_URL is not touched"), "{report}");
    }
}
