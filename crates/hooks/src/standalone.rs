//! `memoryos standalone`: this computer's own server and memory, with nothing to sign in to
//! (specs/standalone.md). A login is kept in `credentials.json` meanwhile, so `--off` returns to it.

use std::net::SocketAddr;

use crate::config::{process_env, Env};
use crate::credentials::{self, Credentials};
use crate::setup::{self, Local, LocalServer};

pub const SETTING: &str = "MEMORYOS_STANDALONE";

/// Whether a server bound to this address is reachable from this computer only.
pub fn is_loopback_bind(bind: &str) -> bool {
    let bind = bind.trim();
    match bind.parse::<SocketAddr>() {
        Ok(address) => address.ip().is_loopback(),
        Err(_) => bind
            .strip_prefix("localhost:")
            .is_some_and(|port| port.parse::<u16>().is_ok()),
    }
}

/// The address of the page for a person to open.
pub(crate) fn page_url(url: &str) -> String {
    url.replacen("//127.0.0.1:", "//localhost:", 1)
        .replacen("//[::1]:", "//localhost:", 1)
}

pub fn run(off: bool, open: bool) -> Result<(), String> {
    let env: Env<'_> = &process_env;
    let local = LocalServer::new()?;
    if off {
        println!("{}", disable(env, &local)?);
    } else {
        let (report, page) = enable(env, &local)?;
        println!("{report}");
        if open {
            crate::open_browser(&page);
        }
    }
    for name in ["MEMORYOS_URL", "MEMORYOS_API_KEY"] {
        if env(name).is_some() {
            println!("{name} is set in this shell and is used instead of this connection.");
        }
    }
    println!("Restart your agent so it uses this memory.");
    Ok(())
}

/// Returns what to tell the person, and the address of the page.
fn enable(env: Env<'_>, local: &dyn Local) -> Result<(String, String), String> {
    let before = credentials::load(env)?;
    // Until the server runs with this setting, the agents stay where they are.
    let url = setup::start_local(env, local, None, Some(true))?;
    let stored = before.clone().unwrap_or_default();
    let kept = !is_local(&stored, &url);
    credentials::save(env, &go_local(stored, &url))?;
    if let Err(reason) = setup::ensure_local_keys(env, local, &url) {
        match &before {
            Some(before) => credentials::save(env, before)?,
            None => credentials::remove(env)?,
        }
        return Err(reason);
    }
    let page = page_url(&url);
    let mut report = format!("Standalone mode is on. Your memory is at {page}, with no sign-in.");
    if let Some(back) = before.filter(|_| kept) {
        let name = back.account.unwrap_or(back.url);
        report.push_str(&format!(
            "\nThe connection to {name} is kept: `memoryos standalone --off` returns to it. What is \
             saved in one memory does not appear in the other."
        ));
    }
    Ok((report, page))
}

fn disable(env: Env<'_>, local: &dyn Local) -> Result<String, String> {
    let stored = credentials::load(env)?;
    let was_on = setup::set_standalone(env, false)?;
    let url = setup::local_url(env)?;
    if was_on && local.running(&url) {
        local.run(&["restart"], "restarting the server")?;
    }
    let mut lines = vec![if was_on {
        "Standalone mode is off.".to_owned()
    } else {
        "Standalone mode was not on.".to_owned()
    }];
    if let Some(stored) = stored {
        let had_other = stored.parked.is_some();
        let now = go_back(stored);
        if had_other {
            credentials::save(env, &now)?;
        }
        let name = now.account.unwrap_or(now.url);
        lines.push(format!("This computer uses the memory of {name}."));
    }
    Ok(lines.join("\n"))
}

fn is_local(stored: &Credentials, url: &str) -> bool {
    stored.account.is_none() && (stored.url.is_empty() || stored.url == url)
}

/// The connection to the local server at `url`, holding on to the one used until now.
fn go_local(stored: Credentials, url: &str) -> Credentials {
    if is_local(&stored, url) {
        return stored;
    }
    let known = stored.previous.as_deref().filter(|old| is_local(old, url));
    Credentials {
        url: url.to_owned(),
        parked: Some(Box::new(stored.clone())),
        ..known.cloned().unwrap_or_default()
    }
}

/// The connection kept by [`go_local`], or `stored` when there is none. A login gets the local keys of
/// now as the ones `memoryos logout` returns to.
fn go_back(mut stored: Credentials) -> Credentials {
    let Some(mut back) = stored.parked.take() else {
        return stored;
    };
    let returns_here = match &back.previous {
        Some(old) => old.url == stored.url,
        None => true,
    };
    if back.account.is_some() && returns_here {
        back.previous = Some(Box::new(stored));
    }
    *back
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::fs;

    use super::*;
    use crate::settings;

    const URL: &str = "http://127.0.0.1:6366";

    /// Hands out numbered keys and takes only those and `known`.
    #[derive(Default)]
    struct Fake {
        calls: RefCell<Vec<String>>,
        issued: Cell<usize>,
        fails_at: Option<&'static str>,
        stopped: bool,
    }

    impl Local for Fake {
        fn run(&self, args: &[&str], _what: &str) -> Result<(), String> {
            self.output(args, "").map(|_| ())
        }

        fn output(&self, args: &[&str], _what: &str) -> Result<String, String> {
            self.calls.borrow_mut().push(args[0].to_owned());
            if self.fails_at == Some(args[0]) {
                return Err(format!("{} failed", args[0]));
            }
            self.issued.set(self.issued.get() + 1);
            Ok(format!("mos_new_{}", self.issued.get()))
        }

        fn key_works(&self, _url: &str, key: &str) -> Result<bool, String> {
            Ok(key.starts_with("mos_new_") || key.starts_with("local-"))
        }

        fn running(&self, _url: &str) -> bool {
            !self.stopped
        }
    }

    struct Home(tempfile::TempDir);

    impl Home {
        fn new() -> Self {
            Self(tempfile::tempdir().expect("dir"))
        }

        fn env(&self) -> impl Fn(&str) -> Option<String> {
            let home = self.0.path().display().to_string();
            move |name: &str| (name == "HOME").then(|| home.clone())
        }

        fn stored(&self) -> Credentials {
            credentials::load(&self.env())
                .expect("load")
                .expect("present")
        }

        fn settings(&self) -> String {
            let path = self.0.path().join(".config/memoryos/server.env");
            fs::read_to_string(path).unwrap_or_default()
        }

        fn with_settings(self, updates: &[(&str, String)]) -> Self {
            let path = self.0.path().join(".config/memoryos/server.env");
            settings::write(&path, updates).expect("write");
            self
        }
    }

    fn local() -> Credentials {
        Credentials {
            url: URL.into(),
            agent_key: Some("local-agent".into()),
            admin_key: Some("local-admin".into()),
            ..Credentials::default()
        }
    }

    fn login() -> Credentials {
        Credentials {
            url: "https://memory.example".into(),
            agent_key: Some("cloud-agent".into()),
            admin_key: Some("cloud-admin".into()),
            account: Some("ada@example.com".into()),
            previous: Some(Box::new(local())),
            ..Credentials::default()
        }
    }

    // spec: standalone.R-005
    #[test]
    fn a_new_computer_gets_settings_keys_and_the_page() {
        let home = Home::new();
        let fake = Fake::default();
        let (report, page) = enable(&home.env(), &fake).expect("on");
        assert_eq!(page, "http://localhost:6366");
        assert!(!report.contains("kept"), "{report}");
        assert_eq!(*fake.calls.borrow(), ["migrate", "restart", "key", "key"]);
        assert!(home.settings().contains("MEMORYOS_STANDALONE=true"));
        assert!(home.settings().contains("MEMORYOS_STORE=sqlite"));
        let stored = home.stored();
        assert_eq!(stored.url, URL);
        assert!(stored.agent_key.is_some() && stored.admin_key.is_some());
        assert!(stored.parked.is_none());
    }

    // spec: standalone.R-006
    #[test]
    fn a_login_is_kept_and_comes_back_without_a_sign_in() {
        let home = Home::new();
        credentials::save(&home.env(), &login()).expect("save");
        let fake = Fake::default();

        let (report, _) = enable(&home.env(), &fake).expect("on");
        assert!(report.contains("ada@example.com"), "{report}");
        let here = home.stored();
        assert_eq!(here.agent_key.as_deref(), Some("local-agent"));
        assert!(here.account.is_none());
        assert!(!fake.calls.borrow().iter().any(|call| call == "key"));

        // Twice must not lose what is kept.
        enable(&home.env(), &fake).expect("on again");
        let report = disable(&home.env(), &fake).expect("off");
        assert!(report.contains("ada@example.com"), "{report}");
        assert!(home.stored() == login());
    }

    #[test]
    fn a_server_elsewhere_without_accounts_is_kept_too() {
        let home = Home::new();
        let other = Credentials {
            url: "http://10.0.0.5:6366".into(),
            ..local()
        };
        credentials::save(&home.env(), &other).expect("save");
        enable(&home.env(), &Fake::default()).expect("on");
        assert_eq!(home.stored().url, URL);
        disable(&home.env(), &Fake::default()).expect("off");
        assert!(home.stored() == other);
    }

    // spec: standalone.R-006
    #[test]
    fn a_failure_leaves_the_agents_where_they_were() {
        for step in ["migrate", "restart", "key"] {
            let home = Home::new();
            let before = Credentials {
                previous: None,
                ..login()
            };
            credentials::save(&home.env(), &before).expect("save");
            let fake = Fake {
                fails_at: Some(step),
                ..Fake::default()
            };
            assert!(enable(&home.env(), &fake).is_err(), "{step}");
            assert!(home.stored() == before, "{step}");
        }
    }

    // spec: standalone.R-002
    #[test]
    fn a_server_others_can_reach_is_refused_before_anything_changes() {
        for (name, value) in [
            ("MEMORYOS_BIND", "0.0.0.0:6366"),
            ("MEMORYOS_PUBLIC_URL", "https://memory.example"),
        ] {
            let home = Home::new().with_settings(&[(name, value.to_owned())]);
            let before = home.settings();
            let fake = Fake::default();
            let error = enable(&home.env(), &fake).expect_err("refused");
            assert!(error.contains(name), "{error}");
            assert!(fake.calls.borrow().is_empty());
            assert_eq!(home.settings(), before);
        }
    }

    // spec: standalone.R-007
    #[test]
    fn off_restarts_only_a_running_server() {
        for stopped in [false, true] {
            let home = Home::new();
            enable(&home.env(), &Fake::default()).expect("on");
            let fake = Fake {
                stopped,
                ..Fake::default()
            };
            disable(&home.env(), &fake).expect("off");
            assert_eq!(fake.calls.borrow().is_empty(), stopped);
            assert!(home.settings().contains("MEMORYOS_STANDALONE=false"));
            let again = disable(&home.env(), &fake).expect("off again");
            assert!(again.contains("was not on"), "{again}");
        }
    }

    #[test]
    fn only_this_computer_counts_as_loopback() {
        for yes in ["127.0.0.1:1", "[::1]:1", "localhost:1", " 127.0.0.1:1 "] {
            assert!(is_loopback_bind(yes), "{yes}");
        }
        for no in ["0.0.0.0:1", "[::]:1", "10.0.0.1:1", "localhost.evil:1", ""] {
            assert!(!is_loopback_bind(no), "{no}");
        }
    }
}
