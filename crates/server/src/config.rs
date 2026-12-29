//! Environment configuration (SPEC section 10). Missing requirements fail here, at startup, with a
//! message naming the variable.

use std::fmt;
use std::time::Duration;

use memoryos_accounts::{OidcSettings, Signup};
use memoryos_core::REFLECT_MIN_FACTS_DEFAULT;
use memoryos_embed::RerankModel;
use memoryos_ingest::SingleValued;
use memoryos_retrieve::DEFAULT_RERANK_TOP;
use memoryos_store::Backend;

use memoryos_hooks::settings::Lookup;

#[derive(Clone)]
pub struct Config {
    pub store_backend: Backend,
    pub database_url: String,
    pub bind: String,
    pub db_max_connections: u32,
    pub rate_limit_rps: u32,
    pub request_timeout: Duration,
    /// `MEMORYOS_CLIENT_IP_HEADER`: the header in which a proxy on a private address names the client.
    pub client_ip_header: Option<String>,
    /// `MEMORYOS_SINGLE_VALUED_PREDICATES`, a comma list that replaces the default list. A value
    /// with no names, such as `,`, turns the rule off.
    pub single_valued: SingleValued,
    /// `MEMORYOS_RERANKER`: whether recall reorders its top facts with the local reranker.
    pub reranker: RerankerMode,
    /// `MEMORYOS_RERANK_MODEL`: which local model reranks, by its name in `RerankModel`.
    pub rerank_model: RerankModel,
    /// `MEMORYOS_RERANK_TOP`: the most fused facts one recall sends to the reranker.
    pub rerank_top: usize,
    /// `MEMORYOS_REFLECT_MIN_FACTS`: the fewest uncited facts on one subject that a reflect batch
    /// offers as a topic.
    pub reflect_min_facts: i64,
    /// `None` when this server has no accounts, as on a person's own computer.
    pub accounts: Option<AccountsConfig>,
    /// `MEMORYOS_STANDALONE`: serve the browser page without a sign-in, on this computer only.
    pub standalone: bool,
    /// `MEMORYOS_TEST_EMBEDDER`, in milliseconds per call: use the test embedder, not the model.
    #[cfg(feature = "test-embedder")]
    pub test_embedder_delay: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RerankerMode {
    Local,
    Off,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("bind", &self.bind)
            .field("store_backend", &self.store_backend)
            .field("database_url", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

const REFLECT_MIN_FACTS_LOWEST: i64 = 2;
const REFLECT_MIN_FACTS_HIGHEST: i64 = 1000;

pub type ConfigResult<T> = std::result::Result<T, String>;

/// Loopback only, so a server started without settings is not reachable from the network. The
/// Docker image sets `MEMORYOS_BIND=0.0.0.0:6366`, since a container must listen on all of its own
/// interfaces for a published port to reach it.
pub const DEFAULT_BIND: &str = "127.0.0.1:6366";

/// The three reranker settings, which `memoryos reranker` reads without the rest of the
/// configuration, so it works where `DATABASE_URL` is not set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RerankerSettings {
    pub mode: RerankerMode,
    pub model: RerankModel,
    pub top: usize,
}

impl RerankerSettings {
    pub fn from_lookup(lookup: &Lookup) -> ConfigResult<Self> {
        Self::from_get(&|name: &str| lookup.get(name))
    }

    fn from_get(get: &impl Fn(&str) -> Option<String>) -> ConfigResult<Self> {
        Ok(Self {
            mode: reranker_mode(get)?,
            model: get("MEMORYOS_RERANK_MODEL")
                .map(|name| name.parse())
                .transpose()
                .map_err(|e| format!("MEMORYOS_RERANK_MODEL: {e}"))?
                .unwrap_or_default(),
            top: number(get, "MEMORYOS_RERANK_TOP", DEFAULT_RERANK_TOP)?,
        })
    }
}

impl Config {
    /// The process environment, then `server.env`.
    pub fn from_env() -> ConfigResult<Self> {
        let lookup = Lookup::load()?;
        Self::from_lookup(|name| lookup.get(name))
    }

    /// An empty variable counts as unset, as it does for most tools reading the same environment.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> ConfigResult<Self> {
        let get = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
        let (store_backend, database_url) = database_from(&get)?;
        let rerank = RerankerSettings::from_get(&get)?;
        let bind = get("MEMORYOS_BIND").unwrap_or_else(|| DEFAULT_BIND.into());
        let accounts = accounts_from(&get, store_backend)?;
        let standalone = standalone(&get, &bind, accounts.is_some())?;

        Ok(Self {
            store_backend,
            database_url,
            bind,
            db_max_connections: number(&get, "MEMORYOS_DB_MAX_CONNECTIONS", 20)?,
            rate_limit_rps: number(&get, "MEMORYOS_RATE_LIMIT_RPS", 100)?,
            client_ip_header: get("MEMORYOS_CLIENT_IP_HEADER"),
            request_timeout: Duration::from_secs(number(
                &get,
                "MEMORYOS_REQUEST_TIMEOUT_SECS",
                30,
            )?),
            single_valued: get("MEMORYOS_SINGLE_VALUED_PREDICATES")
                .map(|list| SingleValued::parse(&list))
                .unwrap_or_default(),
            reranker: rerank.mode,
            rerank_model: rerank.model,
            rerank_top: rerank.top,
            reflect_min_facts: reflect_min_facts(&get)?,
            accounts,
            standalone,
            #[cfg(feature = "test-embedder")]
            test_embedder_delay: get("MEMORYOS_TEST_EMBEDDER")
                .map(|millis| {
                    millis
                        .trim()
                        .parse()
                        .map(Duration::from_millis)
                        .map_err(|_| "MEMORYOS_TEST_EMBEDDER must be a number of milliseconds")
                })
                .transpose()?,
        })
    }
}

/// For the commands that only touch the database. The process environment, then `server.env`.
pub fn database_from_env() -> ConfigResult<(Backend, String)> {
    let lookup = Lookup::load()?;
    database_from(&|name: &str| lookup.get(name))
}

fn database_from(get: &impl Fn(&str) -> Option<String>) -> ConfigResult<(Backend, String)> {
    let backend = get("MEMORYOS_STORE")
        .map(|value| value.parse())
        .transpose()?
        .unwrap_or(Backend::Postgres);
    let url = get("DATABASE_URL").ok_or_else(|| "DATABASE_URL is required".to_owned())?;
    if backend == Backend::Sqlite && !url.starts_with("sqlite:") {
        return Err("DATABASE_URL must be a sqlite URL when MEMORYOS_STORE=sqlite".into());
    }
    Ok((backend, url))
}

/// Accounts and the browser page (specs/accounts.md), when they are configured.
#[derive(Clone)]
pub struct AccountsConfig {
    pub oidc: OidcSettings,
    pub signup: Signup,
    /// The public URL is https, so cookies are Secure.
    pub secure: bool,
    pub limits: LimitSettings,
}

/// What one person may use (specs/cloud-limits.md).
#[derive(Debug, Clone, Copy)]
pub struct LimitSettings {
    pub memory_max_bytes: i64,
    pub person_rps: u32,
    pub person_parallel: usize,
}

fn limits(get: &impl Fn(&str) -> Option<String>) -> ConfigResult<LimitSettings> {
    let megabytes: u32 = number(get, "MEMORYOS_MEMORY_MAX_MB", 100)?;
    Ok(LimitSettings {
        memory_max_bytes: i64::from(megabytes) * 1_000_000,
        person_rps: number(get, "MEMORYOS_PERSON_RPS", 30)?,
        person_parallel: number(get, "MEMORYOS_PERSON_PARALLEL", 4)?,
    })
}

const GOOGLE_ISSUER: &str = "https://accounts.google.com";

fn accounts_from(
    get: &impl Fn(&str) -> Option<String>,
    backend: Backend,
) -> ConfigResult<Option<AccountsConfig>> {
    const NAMES: [&str; 3] = [
        "MEMORYOS_PUBLIC_URL",
        "MEMORYOS_GOOGLE_CLIENT_ID",
        "MEMORYOS_GOOGLE_CLIENT_SECRET",
    ];
    let [public_url, client_id, client_secret] = match NAMES.map(get) {
        [None, None, None] => return Ok(None),
        [Some(url), Some(id), Some(secret)] => [url, id, secret],
        found => {
            let missing: Vec<&str> = NAMES
                .into_iter()
                .zip(found)
                .filter_map(|(name, value)| value.is_none().then_some(name))
                .collect();
            return Err(format!("accounts also need {}", missing.join(" and ")));
        }
    };
    if backend == Backend::Sqlite {
        return Err("accounts need Postgres: unset MEMORYOS_PUBLIC_URL or MEMORYOS_STORE".into());
    }
    let url = reqwest::Url::parse(public_url.trim())
        .map_err(|e| format!("MEMORYOS_PUBLIC_URL is not a URL: {e}"))?;
    let secure = url.scheme() == "https";
    let local = url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
    if !(secure || local) {
        return Err("MEMORYOS_PUBLIC_URL must be https, or http on localhost".into());
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(
            "MEMORYOS_PUBLIC_URL must be only a host, such as https://memory.example".into(),
        );
    }
    Ok(Some(AccountsConfig {
        oidc: OidcSettings {
            issuer: get("MEMORYOS_OIDC_ISSUER").unwrap_or_else(|| GOOGLE_ISSUER.into()),
            client_id,
            client_secret,
            redirect_url: format!("{url}auth/google/callback"),
        },
        signup: signup(get)?,
        secure,
        limits: limits(get)?,
    }))
}

fn signup(get: &impl Fn(&str) -> Option<String>) -> ConfigResult<Signup> {
    let mode = get("MEMORYOS_SIGNUP").unwrap_or_else(|| "closed".into());
    let open_per_day = match mode.trim().to_ascii_lowercase().as_str() {
        "open" => Some(i64::from(number::<u32>(
            get,
            "MEMORYOS_SIGNUP_PER_DAY",
            50,
        )?)),
        "closed" => None,
        _ => return Err("MEMORYOS_SIGNUP must be open or closed".into()),
    };
    let emails = get("MEMORYOS_SIGNUP_EMAILS")
        .unwrap_or_default()
        .split(',')
        .map(|email| email.trim().to_lowercase())
        .filter(|email| !email.is_empty())
        .collect();
    Ok(Signup {
        emails,
        open_per_day,
    })
}

/// The page then trusts whoever reaches it, so nobody else may (specs/standalone.md).
fn standalone(
    get: &impl Fn(&str) -> Option<String>,
    bind: &str,
    accounts: bool,
) -> ConfigResult<bool> {
    let on = match get("MEMORYOS_STANDALONE") {
        None => false,
        Some(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => return Err("MEMORYOS_STANDALONE must be true or false".into()),
        },
    };
    if on && accounts {
        return Err(
            "MEMORYOS_STANDALONE has no sign-in, so it cannot be used with accounts: unset it or \
             MEMORYOS_PUBLIC_URL"
                .into(),
        );
    }
    if on && !memoryos_hooks::is_loopback_bind(bind) {
        return Err(format!(
            "MEMORYOS_STANDALONE has no sign-in, so MEMORYOS_BIND must be an address of this \
             computer only, such as {DEFAULT_BIND}, not {bind}"
        ));
    }
    Ok(on)
}

fn reranker_mode(get: &impl Fn(&str) -> Option<String>) -> ConfigResult<RerankerMode> {
    let Some(text) = get("MEMORYOS_RERANKER") else {
        return Ok(RerankerMode::Local);
    };
    match text.trim().to_ascii_lowercase().as_str() {
        "local" => Ok(RerankerMode::Local),
        "off" => Ok(RerankerMode::Off),
        _ => Err("MEMORYOS_RERANKER must be local or off".to_owned()),
    }
}

/// The store accepts 2 to 1000: one fact is no topic to synthesize.
fn reflect_min_facts(get: &impl Fn(&str) -> Option<String>) -> ConfigResult<i64> {
    let Some(text) = get("MEMORYOS_REFLECT_MIN_FACTS") else {
        return Ok(REFLECT_MIN_FACTS_DEFAULT);
    };
    match text.trim().parse::<i64>() {
        Ok(value) if (REFLECT_MIN_FACTS_LOWEST..=REFLECT_MIN_FACTS_HIGHEST).contains(&value) => {
            Ok(value)
        }
        _ => Err(format!(
            "MEMORYOS_REFLECT_MIN_FACTS must be an integer from {REFLECT_MIN_FACTS_LOWEST} to \
             {REFLECT_MIN_FACTS_HIGHEST}"
        )),
    }
}

/// Every number here is a size or a period, where zero would mean the service cannot work.
fn number<T>(get: &impl Fn(&str) -> Option<String>, name: &str, default: T) -> ConfigResult<T>
where
    T: std::str::FromStr + PartialEq + From<u8>,
{
    let Some(text) = get(name) else {
        return Ok(default);
    };
    match text.trim().parse::<T>() {
        Ok(value) if value != T::from(0) => Ok(value),
        _ => Err(format!("{name} must be a positive integer")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn load(vars: &[(&str, &str)]) -> ConfigResult<Config> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Config::from_lookup(|name| map.get(name).cloned())
    }

    fn message(result: ConfigResult<Config>) -> String {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(message) => message,
        }
    }

    const DB: (&str, &str) = ("DATABASE_URL", "postgres://x");

    #[test]
    fn only_the_database_is_required() {
        let config = load(&[DB]).expect("valid");
        assert_eq!(config.store_backend, Backend::Postgres);
        assert_eq!(config.rate_limit_rps, 100);
        assert_eq!(config.bind, "127.0.0.1:6366");
    }

    const ACCOUNTS: [(&str, &str); 4] = [
        DB,
        ("MEMORYOS_PUBLIC_URL", "https://memory.example"),
        ("MEMORYOS_GOOGLE_CLIENT_ID", "id"),
        ("MEMORYOS_GOOGLE_CLIENT_SECRET", "secret"),
    ];

    fn accounts_with(extra: &[(&str, &str)]) -> ConfigResult<Config> {
        load(&[ACCOUNTS.as_slice(), extra].concat())
    }

    #[test]
    fn accounts_are_off_until_all_three_settings_are_there() {
        assert!(load(&[DB]).expect("valid").accounts.is_none());
        let accounts = accounts_with(&[]).expect("valid").accounts.expect("on");
        assert!(accounts.secure);
        assert_eq!(accounts.oidc.issuer, "https://accounts.google.com");
        assert_eq!(
            accounts.oidc.redirect_url,
            "https://memory.example/auth/google/callback"
        );
        let error = message(load(&ACCOUNTS[..2]));
        assert!(error.contains("MEMORYOS_GOOGLE_CLIENT_ID and MEMORYOS_GOOGLE_CLIENT_SECRET"));
    }

    // spec: accounts.R-001
    #[test]
    fn accounts_need_postgres_and_an_address_that_is_safe_to_use() {
        let sqlite = accounts_with(&[
            ("MEMORYOS_STORE", "sqlite"),
            ("DATABASE_URL", "sqlite://x.db"),
        ]);
        assert!(message(sqlite).contains("Postgres"));
        for bad in [
            "http://memory.example",
            "ftp://localhost",
            "https://memory.example/app",
            "memory.example",
        ] {
            let error = message(accounts_with(&[("MEMORYOS_PUBLIC_URL", bad)]));
            assert!(error.contains("MEMORYOS_PUBLIC_URL"), "{bad}: {error}");
        }
        let local = accounts_with(&[("MEMORYOS_PUBLIC_URL", "http://localhost:6366")]);
        assert!(!local.expect("valid").accounts.expect("on").secure);
    }

    // spec: standalone.R-002
    #[test]
    fn standalone_is_off_unless_set_and_only_for_this_computer() {
        const ON: (&str, &str) = ("MEMORYOS_STANDALONE", "true");
        assert!(!load(&[DB]).expect("valid").standalone);
        assert!(load(&[DB, ON]).expect("valid").standalone);
        for local in ["127.0.0.1:9000", "[::1]:9000", "localhost:9000"] {
            assert!(load(&[DB, ON, ("MEMORYOS_BIND", local)]).is_ok(), "{local}");
        }
        for open in [
            "0.0.0.0:6366",
            "[::]:6366",
            "192.168.1.5:6366",
            "localhost.evil:1",
        ] {
            let error = message(load(&[DB, ON, ("MEMORYOS_BIND", open)]));
            assert!(error.contains("MEMORYOS_BIND"), "{open}: {error}");
        }
        assert!(message(accounts_with(&[ON])).contains("accounts"));
        let bad = load(&[DB, ("MEMORYOS_STANDALONE", "maybe")]);
        assert!(message(bad).contains("MEMORYOS_STANDALONE"));
    }

    #[test]
    fn signup_is_closed_unless_opened() {
        let signup = |extra: &[(&str, &str)]| {
            accounts_with(extra).map(|config| config.accounts.expect("on").signup)
        };
        let none = signup(&[]).expect("closed");
        assert!(none.emails.is_empty() && none.open_per_day.is_none());
        let emails = ("MEMORYOS_SIGNUP_EMAILS", "Ada@example.com, ,b@c.d");
        let listed = signup(&[emails]).expect("closed");
        assert_eq!(listed.emails, ["ada@example.com", "b@c.d"]);
        let open = signup(&[emails, ("MEMORYOS_SIGNUP", "open")]).expect("open");
        assert_eq!(open.open_per_day, Some(50));
        assert_eq!(open.emails.len(), 2);
        assert!(signup(&[("MEMORYOS_SIGNUP", "yes")]).is_err());
    }

    #[test]
    fn empty_variables_count_as_unset() {
        assert!(message(load(&[("DATABASE_URL", " ")])).contains("DATABASE_URL"));
        let config = load(&[DB, ("MEMORYOS_RATE_LIMIT_RPS", "")]).expect("valid");
        assert_eq!(config.rate_limit_rps, 100);
    }

    #[test]
    fn bad_values_name_the_variable() {
        let bad_rate = load(&[DB, ("MEMORYOS_RATE_LIMIT_RPS", "0")]);
        assert!(message(bad_rate).contains("MEMORYOS_RATE_LIMIT_RPS"));
    }

    #[test]
    fn sqlite_backend_requires_a_sqlite_url() {
        let config = load(&[
            ("MEMORYOS_STORE", "sqlite"),
            ("DATABASE_URL", "sqlite:///tmp/memoryos.db"),
        ])
        .expect("valid sqlite config");
        assert_eq!(config.store_backend, Backend::Sqlite);
        assert!(message(load(&[
            ("MEMORYOS_STORE", "sqlite"),
            ("DATABASE_URL", "postgres://x"),
        ]))
        .contains("sqlite URL"));
        assert!(message(load(&[("MEMORYOS_STORE", "mysql"), DB])).contains("MEMORYOS_STORE"));
    }

    #[test]
    fn single_valued_predicates_default_and_can_be_replaced_or_turned_off() {
        assert_eq!(
            load(&[DB]).expect("valid").single_valued,
            SingleValued::default()
        );
        let custom = load(&[
            DB,
            ("MEMORYOS_SINGLE_VALUED_PREDICATES", "owns_car, livesIn"),
        ])
        .expect("valid")
        .single_valued;
        assert_eq!(custom.names().collect::<Vec<_>>(), ["lives_in", "owns_car"]);
        assert!(!custom.contains("works_at"));
        let off = load(&[DB, ("MEMORYOS_SINGLE_VALUED_PREDICATES", ",")]).expect("valid");
        assert_eq!(off.single_valued.names().count(), 0);
        let blank = load(&[DB, ("MEMORYOS_SINGLE_VALUED_PREDICATES", " ")]).expect("valid");
        assert_eq!(blank.single_valued, SingleValued::default());
    }

    #[test]
    fn the_reranker_is_local_with_a_top_of_10_unless_set() {
        let config = load(&[DB]).expect("valid");
        assert_eq!(config.reranker, RerankerMode::Local);
        assert_eq!(config.rerank_top, 10);
        let config = load(&[
            DB,
            ("MEMORYOS_RERANKER", " OFF "),
            ("MEMORYOS_RERANK_TOP", "8"),
        ])
        .expect("valid");
        assert_eq!(config.reranker, RerankerMode::Off);
        assert_eq!(config.rerank_top, 8);
        let config = load(&[DB, ("MEMORYOS_RERANKER", "local")]).expect("valid");
        assert_eq!(config.reranker, RerankerMode::Local);
    }

    #[test]
    fn the_rerank_model_defaults_and_is_chosen_by_name() {
        let config = load(&[DB]).expect("valid");
        assert_eq!(config.rerank_model, RerankModel::BgeRerankerBase);
        let config = load(&[DB, ("MEMORYOS_RERANK_MODEL", "ms-marco-minilm-l6")]).expect("valid");
        assert_eq!(config.rerank_model, RerankModel::MsMarcoMiniLmL6);
        let bad = load(&[DB, ("MEMORYOS_RERANK_MODEL", "gpt-5")]);
        assert!(message(bad).contains("MEMORYOS_RERANK_MODEL"));
    }

    #[test]
    fn bad_reranker_settings_name_the_variable() {
        let bad_mode = load(&[DB, ("MEMORYOS_RERANKER", "remote")]);
        assert!(message(bad_mode).contains("MEMORYOS_RERANKER"));
        let bad_top = load(&[DB, ("MEMORYOS_RERANK_TOP", "0")]);
        assert!(message(bad_top).contains("MEMORYOS_RERANK_TOP"));
    }

    #[test]
    fn reflect_min_facts_defaults_to_3_and_accepts_2_to_1000() {
        assert_eq!(load(&[DB]).expect("valid").reflect_min_facts, 3);
        for (text, expected) in [("2", 2), (" 1000 ", 1000)] {
            let config = load(&[DB, ("MEMORYOS_REFLECT_MIN_FACTS", text)]).expect("valid");
            assert_eq!(config.reflect_min_facts, expected);
        }
        for bad in ["1", "1001", "three"] {
            let result = load(&[DB, ("MEMORYOS_REFLECT_MIN_FACTS", bad)]);
            assert!(
                message(result).contains("MEMORYOS_REFLECT_MIN_FACTS"),
                "{bad}"
            );
        }
    }

    #[cfg(feature = "test-embedder")]
    #[test]
    fn the_test_embedder_is_off_unless_asked_for() {
        assert_eq!(load(&[DB]).expect("valid").test_embedder_delay, None);
        let delay = load(&[DB, ("MEMORYOS_TEST_EMBEDDER", "0")]).expect("valid");
        assert_eq!(delay.test_embedder_delay, Some(Duration::ZERO));
        let bad = load(&[DB, ("MEMORYOS_TEST_EMBEDDER", "soon")]);
        assert!(message(bad).contains("MEMORYOS_TEST_EMBEDDER"));
    }

    #[test]
    fn debug_output_hides_secrets() {
        let config = load(&[("DATABASE_URL", "postgres://user:hunter2@db")]).expect("valid");
        assert!(!format!("{config:?}").contains("hunter2"));
    }
}
