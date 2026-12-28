//! `memoryos cloud import`: moves the memory of this computer into an account
//! (specs/cloud-import.md). The first half serves the import, the second half sends it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::IsTerminal;
use std::time::Duration;

use axum::extract::State;
use axum::{Extension, Json};
use memoryos_accounts::is_team_scope;
use memoryos_core::{RequestContext, Trust, EMBEDDING_MODEL};
use memoryos_hooks::Login;
use memoryos_store::{Store, FACT_LINKS, GRAPH};
use reqwest::header::RETRY_AFTER;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::Caller;
use crate::cli;
use crate::error::{ApiError, ApiResult};
use crate::limits::Space;
use crate::routes::ApiJson;

#[derive(Serialize, Deserialize)]
pub struct ImportState {
    embedding_model: String,
    /// Rows of the account per table.
    counts: BTreeMap<String, i64>,
    space: Option<Space>,
}

#[derive(Serialize, Deserialize)]
pub struct ImportRequest {
    embedding_model: String,
    table: String,
    rows: Vec<Value>,
}

/// A person's own memory, with a key that may review: an import carries the trust its rows had.
fn may_import(state: &AppState, caller: &Caller) -> ApiResult<()> {
    if state.accounts.is_none() {
        return Err(ApiError::not_found());
    }
    caller.require_admin()?;
    let own = memoryos_accounts::is_personal_tenant(&caller.ctx.tenant);
    if !own || caller.key.max_trust != Trust::System {
        return Err(ApiError::forbidden(
            "only the review key of a computer logged in to an account may import",
        ));
    }
    Ok(())
}

pub async fn describe_import(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
) -> ApiResult<Json<ImportState>> {
    may_import(&state, &caller)?;
    let counts = state.services.store.count_rows(&caller.ctx).await?;
    let space = match &state.limits {
        Some(limits) => limits.space(&state.services.store, &caller.ctx).await?,
        None => None,
    };
    Ok(Json(ImportState {
        space,
        embedding_model: EMBEDDING_MODEL.to_owned(),
        counts: counts
            .into_iter()
            .map(|(table, count)| (table.to_owned(), count))
            .collect(),
    }))
}

pub async fn import_rows(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    ApiJson(request): ApiJson<ImportRequest>,
) -> ApiResult<Json<memoryos_store::Imported>> {
    may_import(&state, &caller)?;
    if request.embedding_model != EMBEDDING_MODEL {
        return Err(ApiError::invalid_input(format!(
            "the vectors are of {}, this server uses {EMBEDDING_MODEL}",
            request.embedding_model
        )));
    }
    refuse_team_spaces(&request.rows)?;
    // Linking adds no memory, so an import that just filled the account can still finish.
    if request.table != GRAPH {
        state.services.require_space(&caller).await?;
    }
    let imported = state
        .services
        .store
        .import_rows(&caller.ctx, &request.table, request.rows)
        .await?;
    Ok(Json(imported))
}

/// In an account such a name stands for a team, so rows under it could never be read again.
fn refuse_team_spaces(rows: &[Value]) -> ApiResult<()> {
    let scopes = rows.iter().filter_map(|row| row.get("scope")?.as_str());
    match scopes
        .filter_map(|scope| scope.parse().ok())
        .find(is_team_scope)
    {
        None => Ok(()),
        Some(scope) => Err(ApiError::invalid_input(format!(
            "{scope} cannot be imported: names starting with team. are for the teams of this server"
        ))),
    }
}

// ---- The command --------------------------------------------------------------------------------

/// Under the server's 1 MiB limit for a request, with room for what surrounds the rows.
const CHUNK_BYTES: usize = 700 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const EXPORT_BUFFER_LINES: usize = 256;
/// The history of what was done stays with the server that did it.
const LEFT_BEHIND: &str = "audit_events";

/// Columns that hold the id of something the account may know under another id.
const POINTS_AT: [(&str, &str); 5] = [
    ("subject_id", "entities"),
    ("object_id", "entities"),
    ("entity_id", "entities"),
    ("episode_id", "episodes"),
    ("closed_by_episode", "episodes"),
];

pub fn import(url: Option<&str>, tenant: &str, open: bool) -> Result<(), String> {
    let url = memoryos_hooks::account_url(url)?;
    let runtime = cli::runtime()?;
    let result = runtime.block_on(run(&url, tenant, open));
    // A login may still be reading the terminal. It must not keep the program running.
    runtime.shutdown_background();
    result
}

async fn run(url: &str, tenant: &str, open: bool) -> Result<(), String> {
    let store = cli::admin_store().await?;
    let tenants = store.tenants().await.map_err(cannot_read)?;
    if !tenants.iter().any(|known| known == tenant) {
        return Err(format!(
            "this computer's server has no memory in tenant {tenant}. It has: {}",
            tenants.join(", ")
        ));
    }
    let (email, key, login) = match memoryos_hooks::logged_in(url)? {
        Some((email, key)) => (email, key, None),
        None => {
            let login = Login::begin(url, open).await?;
            let (email, key) = (login.email().to_owned(), login.admin_key().to_owned());
            (email, key, Some(login))
        }
    };
    println!("Copying the memory of this computer to {email} at {url}.");
    let copied = copy(&store, tenant, Account::new(url, key)?).await;
    match (copied, login) {
        (Ok(()), None) => println!("Done. The agents on this computer use the account."),
        (Ok(()), Some(login)) => {
            login.keep().await?;
            println!("Done. The agents on this computer now use the account. Restart them.");
            println!("The local memory is still here. `memoryos logout` returns to it.");
        }
        (Err(reason), login) => {
            if let Some(login) = login {
                if let Err(reason) = login.abandon().await {
                    eprintln!("Disconnect this computer on your account page: {reason}");
                }
            }
            return Err(format!(
                "{reason}\nThe agents on this computer use the same memory as before. Run the \
                 command again to continue where it stopped"
            ));
        }
    }
    Ok(())
}

fn cannot_read(error: memoryos_core::Error) -> String {
    format!("cannot read the memory of this computer: {error}. Run `memoryos migrate` first")
}

async fn copy(store: &Store, tenant: &str, account: Account) -> Result<(), String> {
    let ImportState {
        embedding_model: model,
        space,
        ..
    } = account.state().await?;
    if model != EMBEDDING_MODEL {
        return Err(format!(
            "the server searches with {model} and this program with {EMBEDDING_MODEL}. Run \
             `memoryos update` first"
        ));
    }
    let ctx = RequestContext {
        tenant: tenant.to_owned(),
        actor: "cloud import".into(),
    };
    if let Some(space) = space {
        let size = store.memory_bytes(&ctx).await.map_err(cannot_read)?;
        require_fit(size, space)?;
    }
    let (sender, lines) = mpsc::channel(EXPORT_BUFFER_LINES);
    let mut copy = Copy::new(account);
    let (read, sent) = tokio::join!(store.export_tenant(&ctx, sender), copy.take(lines));
    sent?;
    read.map_err(cannot_read)?;
    copy.compare().await?;
    // After the comparison, because merging what was stored twice makes the account's counts smaller.
    copy.account.store(GRAPH, Vec::new()).await?;
    Ok(())
}

/// Compared with all the account can hold and not with what is left of it, because an import that
/// continues finds its own rows there. The server refuses rows when the account does become full.
fn require_fit(size: i64, space: Space) -> Result<(), String> {
    if size <= space.max_bytes {
        return Ok(());
    }
    // Rounded up, so it never reads as if it fits.
    let megabytes = |bytes: i64| bytes / 1_000_000 + i64::from(bytes % 1_000_000 > 0);
    Err(format!(
        "the memory of this computer is {} MB and an account holds {} MB. Nothing was sent",
        megabytes(size),
        megabytes(space.max_bytes)
    ))
}

/// The line that counts what was sent, shown only to a person watching.
fn clear_progress() {
    if std::io::stderr().is_terminal() {
        eprint!("\r\u{1b}[K");
    }
}

struct Account {
    http: reqwest::Client,
    url: String,
    key: String,
}

impl Account {
    fn new(url: &str, key: String) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| format!("cannot start the HTTP client: {e}"))?;
        Ok(Self {
            http,
            url: format!("{url}/v1/import"),
            key,
        })
    }

    async fn state(&self) -> Result<ImportState, String> {
        let request = self.http.get(&self.url);
        self.answer(request).await
    }

    async fn store(&self, table: &str, rows: Vec<Value>) -> Result<Stored, String> {
        let request = ImportRequest {
            embedding_model: EMBEDDING_MODEL.to_owned(),
            table: table.to_owned(),
            rows,
        };
        self.answer(self.http.post(&self.url).json(&request)).await
    }

    async fn answer<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, String> {
        loop {
            let attempt = request.try_clone().ok_or("cannot repeat the request")?;
            let response = attempt
                .bearer_auth(&self.key)
                .send()
                .await
                .map_err(|_| format!("the connection to {} broke", self.url))?;
            let status = response.status();
            if status == StatusCode::TOO_MANY_REQUESTS {
                let wait = response.headers().get(RETRY_AFTER);
                let wait = wait.and_then(|value| value.to_str().ok()?.parse().ok());
                tokio::time::sleep(Duration::from_secs(wait.unwrap_or(1))).await;
                continue;
            }
            if status == StatusCode::NOT_FOUND {
                return Err(format!("{} does not take an import", self.url));
            }
            let body: Value = response.json().await.unwrap_or_default();
            if !status.is_success() {
                let reason = body["error"]["message"].as_str().unwrap_or("no reason");
                return Err(format!("the server refused ({status}): {reason}"));
            }
            return serde_json::from_value(body)
                .map_err(|_| format!("{} answered something unexpected", self.url));
        }
    }
}

#[derive(Deserialize)]
struct Stored {
    mapped: Vec<(Uuid, Uuid)>,
    kept: Vec<Uuid>,
}

#[derive(Default)]
struct Tally {
    sent: u64,
    /// The account has these under the same name.
    already: u64,
    /// Versions of a block or page that the account keeps as it is.
    skipped: u64,
}

/// Rows on their way, in the order of the export, so what a row points at is there before it.
struct Copy {
    account: Account,
    table: String,
    rows: Vec<Value>,
    bytes: usize,
    links: Vec<Value>,
    /// Ids of this computer to ids of the account, per table.
    mapped: HashMap<String, HashMap<String, String>>,
    kept: HashSet<String>,
    /// Names of blocks and pages, to tell the person which ones the account kept.
    names: HashMap<String, String>,
    tallies: BTreeMap<String, Tally>,
    order: Vec<String>,
    complete: bool,
}

impl Copy {
    fn new(account: Account) -> Self {
        Self {
            account,
            table: String::new(),
            rows: Vec::new(),
            bytes: 0,
            links: Vec::new(),
            mapped: HashMap::new(),
            kept: HashSet::new(),
            names: HashMap::new(),
            tallies: BTreeMap::new(),
            order: Vec::new(),
            complete: false,
        }
    }

    async fn take(&mut self, mut lines: mpsc::Receiver<String>) -> Result<(), String> {
        while let Some(line) = lines.recv().await {
            let mut line_json: Map<String, Value> =
                serde_json::from_str(&line).map_err(|e| format!("cannot read a row: {e}"))?;
            self.complete |= line_json.contains_key("end");
            let (Some(Value::String(table)), Some(Value::Object(row))) =
                (line_json.remove("table"), line_json.remove("row"))
            else {
                continue;
            };
            if table != LEFT_BEHIND {
                self.add(table, row, line.len()).await?;
            }
        }
        self.flush().await?;
        for links in std::mem::take(&mut self.links).chunks(1000) {
            self.account.store(FACT_LINKS, links.to_vec()).await?;
        }
        Ok(())
    }

    async fn add(
        &mut self,
        table: String,
        mut row: Map<String, Value>,
        bytes: usize,
    ) -> Result<(), String> {
        if table != self.table || self.bytes + bytes > CHUNK_BYTES {
            self.flush().await?;
        }
        if table != self.table {
            self.order.push(table.clone());
            self.table = table;
        }
        let owner = row.get("page_id").or_else(|| row.get("block_id"));
        if owner
            .and_then(Value::as_str)
            .is_some_and(|owner| self.kept.contains(owner))
        {
            self.tally().skipped += 1;
            return Ok(());
        }
        self.use_account_ids(&mut row);
        match self.table.as_str() {
            "facts" => self.set_links_aside(&mut row),
            "blocks" => self.remember_name(&row, ["agent_id", "label"], "block"),
            "pages" => self.remember_name(&row, ["scope", "slug"], "page"),
            _ => {}
        }
        self.bytes += bytes;
        self.rows.push(Value::Object(row));
        Ok(())
    }

    fn tally(&mut self) -> &mut Tally {
        self.tallies.entry(self.table.clone()).or_default()
    }

    fn use_account_ids(&self, row: &mut Map<String, Value>) {
        for (column, target) in POINTS_AT {
            let known = row
                .get(column)
                .and_then(Value::as_str)
                .and_then(|id| self.mapped.get(target)?.get(id));
            if let Some(known) = known {
                row.insert(column.to_owned(), Value::String(known.clone()));
            }
        }
    }

    fn set_links_aside(&mut self, row: &mut Map<String, Value>) {
        let superseded_by = row.insert("superseded_by".into(), Value::Null);
        let pending = row.insert("pending_supersede_of".into(), Value::Null);
        let is_set = |link: &Option<Value>| link.as_ref().is_some_and(|link| !link.is_null());
        if is_set(&superseded_by) || is_set(&pending) {
            self.links.push(json!({
                "id": row.get("id"),
                "superseded_by": superseded_by,
                "pending_supersede_of": pending,
            }));
        }
    }

    fn remember_name(&mut self, row: &Map<String, Value>, name: [&str; 2], kind: &str) {
        let text = |column: &str| row.get(column).and_then(Value::as_str).unwrap_or_default();
        self.names.insert(
            text("id").to_owned(),
            format!("{kind} {} in {}", text(name[1]), text(name[0])),
        );
    }

    async fn flush(&mut self) -> Result<(), String> {
        let rows = std::mem::take(&mut self.rows);
        self.bytes = 0;
        if rows.is_empty() {
            return Ok(());
        }
        let count = rows.len() as u64;
        let stored = self.account.store(&self.table, rows).await?;
        let tally = self.tally();
        tally.sent += count;
        let sent = tally.sent;
        tally.already += (stored.mapped.len() + stored.kept.len()) as u64;
        if std::io::stderr().is_terminal() {
            eprint!(
                "\r  {:<22}{sent:>14} sent\u{1b}[K",
                self.table.replace('_', " ")
            );
        }
        let ids = self.mapped.entry(self.table.clone()).or_default();
        ids.extend(
            stored
                .mapped
                .into_iter()
                .map(|(from, to)| (from.to_string(), to.to_string())),
        );
        for id in stored.kept {
            let id = id.to_string();
            if let Some(name) = self.names.get(&id) {
                clear_progress();
                println!("  Kept the account's own {name}, not the one of this computer.");
            }
            self.kept.insert(id);
        }
        Ok(())
    }

    /// The server checks that it holds every row it was sent. This checks the other half, that every
    /// row here was sent, and shows both sides.
    async fn compare(&self) -> Result<(), String> {
        if !self.complete {
            return Err("the memory of this computer was not read to its end".into());
        }
        let counts = self.account.state().await?.counts;
        clear_progress();
        println!("\n  {:<22}{:>14}{:>10}", "", "this computer", "account");
        let mut short = Vec::new();
        for table in &self.order {
            let Some(tally) = self.tallies.get(table) else {
                continue;
            };
            let there = counts.get(table).copied().unwrap_or_default().max(0) as u64;
            println!(
                "  {:<22}{:>14}{:>10}",
                table.replace('_', " "),
                tally.sent + tally.skipped,
                there
            );
            if there < tally.sent - tally.already {
                short.push(table.as_str());
            }
        }
        println!();
        if short.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "the account has fewer rows than were sent: {}",
                short.join(", ")
            ))
        }
    }
}
