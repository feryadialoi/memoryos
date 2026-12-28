"use strict";

// Only used when this page is served by a MemoryOS server with accounts (specs/accounts.md), which
// marks <html> with data-cloud. app.js calls into this file, and this file uses its helpers.

const CLOUD = document.documentElement.hasAttribute("data-cloud");

const SIGN_IN_PROBLEMS = {
  closed: "Sign-up is closed right now. Your Google account has no MemoryOS account yet.",
  full: "Many people signed up today, so new accounts are paused. Please try again tomorrow.",
  unverified: "Google has not verified the email of that account. Verify it with Google, then try again.",
  expired: "That sign-in took too long or was already used. Please try again.",
  failed: "Signing in with Google did not work. Please try again.",
};

let signInProblem = null;
let account = null;
// What is open instead of a memory: "account", "team" or nothing.
let cloudPage = null;

async function accountCall(path, options) {
  const response = await fetch(`/account${path}`, {
    method: options?.method || "GET",
    headers: { "X-MemoryOS-UI": S.token, "Content-Type": "application/json" },
    body: options?.body ? JSON.stringify(options.body) : undefined,
  }).catch(() => { throw Object.assign(new Error("Cannot reach the server. Check your connection."), { status: 0 }); });
  if (response.status === 204) return null;
  const body = await response.json().catch(() => null);
  if (!response.ok) {
    throw Object.assign(new Error(body?.error?.message || `Request failed with status ${response.status}`), { status: response.status });
  }
  return body;
}

// Whether the person is signed in. Any other failure is thrown.
async function loadAccount() {
  try {
    account = await accountCall("");
  } catch (error) {
    if (error.status !== 401) throw error;
    account = null;
  }
  return account !== null;
}

// The session ended: here, on another device, or by itself.
function showSignIn() {
  account = null;
  cloudPage = null;
  render();
}

function readSignInProblem() {
  const reason = new URLSearchParams(location.search).get("signin");
  if (!reason) return;
  signInProblem = SIGN_IN_PROBLEMS[reason] || SIGN_IN_PROBLEMS.failed;
  history.replaceState(null, "", location.pathname);
}

function renderSignIn() {
  return h("main", { class: "sign-in" }, h("div", { class: "sign-in-card" },
    h("img", { class: "sign-in-mark", alt: "", src: document.querySelector("link[rel=icon]").href }),
    h("h1", {}, "MemoryOS"),
    h("p", {}, "One private memory for all your AI agents, on every computer you use."),
    signInProblem && h("p", { class: "sign-in-problem", role: "alert" }, signInProblem),
    pendingInvite() && h("p", { class: "sign-in-invite" }, "You are invited to a team. Sign in to see the invite."),
    h("a", { class: "btn primary sign-in-button", href: "/auth/google/login" }, "Continue with Google"),
    h("p", { class: "help" }, "MemoryOS receives your name and email from Google, and nothing else."),
    h("details", { class: "privacy" }, h("summary", {}, "What is stored, and who can read it"),
      h("ul", {},
        h("li", {}, "Stored: what your agents and you save, with its history and the text it came from, your name and email, and which computers and browsers you connected."),
        h("li", {}, "Other people cannot read it. In a team, its members read what is saved to that team."),
        h("li", {}, "It is not encrypted against whoever runs this server. They can technically read it, so do not save secrets here."),
        h("li", {}, "On your account page you can download everything, or delete your account with all of your memory. Backups of the server can hold deleted data for up to 14 days.")))));
}

function openAccount() {
  cloudPage = "account";
  render();
  return guarded(async () => { if (await loadAccount()) render(); else showSignIn(); });
}

function closeAccount() {
  cloudPage = null;
  render();
  return refresh(true);
}

function accountButton() {
  if (!CLOUD || !account) return null;
  return h("button", { class: "account-button", title: account.user.email, "aria-label": "Your account", "aria-current": cloudPage === "account" ? "true" : null, onclick: openAccount },
    h("span", { class: "space-avatar" }, account.user.display_name.slice(0, 1).toUpperCase()),
    h("span", { class: "space-name" }, account.user.display_name));
}

function copyable(text) {
  return h("div", { class: "command" }, h("code", {}, text),
    h("button", { class: "btn", onclick: () => navigator.clipboard.writeText(text)
      .then(() => toast("Copied"), () => toast("Select the text and copy it yourself", true)) }, "Copy"));
}

function connectSteps() {
  return h("div", { class: "steps" },
    h("p", {}, "Run this in a terminal on the computer where Claude Code runs. It installs MemoryOS and connects it to your account:"),
    copyable(`curl -fsSL https://raw.githubusercontent.com/feryadialoi/memoryos/main/install.sh | MEMORYOS_LOGIN=${location.origin} bash`),
    h("p", {}, "If MemoryOS is already installed there, this is enough:"),
    copyable(`memoryos login ${location.origin}`),
    h("p", { class: "help" }, "For another agent, add --agent codex, opencode, pi or agy to that command."));
}

// "Chrome on macOS" from a user agent, or its start when neither is known.
function browserName(agent) {
  if (!agent) return "Unknown browser";
  const browser = [["Edg/", "Edge"], ["OPR/", "Opera"], ["Firefox/", "Firefox"], ["Chrome/", "Chrome"], ["Safari/", "Safari"]].find(([mark]) => agent.includes(mark));
  const system = [["iPhone", "iPhone"], ["iPad", "iPad"], ["Android", "Android"], ["Mac OS X", "macOS"], ["Windows", "Windows"], ["Linux", "Linux"]].find(([mark]) => agent.includes(mark));
  if (!browser) return agent.slice(0, 40);
  return system ? `${browser[1]} on ${system[1]}` : browser[1];
}

function accountRow(title, note, action) {
  return h("div", { class: "account-row" },
    h("div", {}, h("div", { class: "account-row-title" }, title), h("div", { class: "meta" }, note)), action);
}

// Runs one change, then shows the account as it is after it.
function changeAccount(path, options, done) {
  return guarded(async () => {
    await accountCall(path, options);
    toast(done);
    if (await loadAccount()) render(); else showSignIn();
  });
}

function renderAccount() {
  const { user, sessions, devices, session_id: here } = account;
  const lastUsed = (time) => (time ? `Last used ${ago(time)}` : "Not used yet");
  const disconnect = (device) => openDialog({
    title: `Disconnect ${device.name}?`,
    intro: "Agents on that computer can no longer read or save your memory. You can connect it again with memoryos login.",
    fields: [], submit: "Disconnect",
    onSubmit: () => changeAccount(`/devices/${device.id}`, { method: "DELETE" }, `${device.name} is disconnected`),
  });
  const everywhere = () => openDialog({
    title: "Sign out everywhere?",
    intro: "Every browser is signed out, this one too, and every computer is disconnected. Your memory stays.",
    fields: [], submit: "Sign out everywhere",
    onSubmit: () => changeAccount("/sign-out-everywhere", { method: "POST" }, "Signed out everywhere"),
  });
  const remove = () => openDialog({
    title: "Delete your account?",
    intro: "This deletes your account and everything in your memory, now and for good. Download your memory first if you may want it later.",
    fields: [{
      name: "email", label: "Your email", placeholder: user.email, hint: `Type ${user.email} to confirm.`,
      check: { test: (text) => text.toLowerCase() === user.email.toLowerCase() }, problem: "This is not the email of your account.",
    }],
    submit: "Delete everything",
    onSubmit: (email) => changeAccount("/delete", { method: "POST", body: { email } }, "Your account is deleted"),
  });
  return h("div", { class: "account" },
    h("button", { class: "link-btn", onclick: closeAccount }, "Back to your memory"),
    h("div", { class: "account-head" },
      h("div", {}, h("h1", {}, user.display_name), h("div", { class: "meta" }, user.email)),
      h("button", { class: "btn", onclick: () => changeAccount("/sign-out", { method: "POST" }, "Signed out") }, "Sign out")),
    h("section", { class: "card" }, h("h2", {}, "Teams"),
      account.teams.length
        ? account.teams.map((item) => accountRow(item.name, ROLES[item.role][0], h("button", { class: "btn", onclick: () => openTeam(item.slug) }, "Open")))
        : h("p", { class: "help" }, "Share a memory with other people and their agents."),
      h("p", { class: "account-foot" }, h("button", { class: "btn", onclick: startNewTeam }, "New team"))),
    h("section", { class: "card" }, h("h2", {}, "Computers"),
      devices.length
        ? devices.map((device) => accountRow(device.name, `${lastUsed(device.last_used_at)}, connected ${date(device.created_at)}`,
          h("button", { class: "btn", onclick: () => disconnect(device) }, "Disconnect")))
        : h("p", { class: "help" }, "No computer is connected yet."),
      h("details", { open: devices.length ? null : true }, h("summary", {}, "Connect a computer"), connectSteps())),
    h("section", { class: "card" }, h("h2", {}, "Browsers"),
      sessions.map((session) => accountRow(browserName(session.user_agent),
        session.id === here ? "This browser" : `${lastUsed(session.last_used_at)}, signed in ${date(session.created_at)}`,
        session.id !== here && h("button", { class: "btn", onclick: () => changeAccount(`/sessions/${session.id}`, { method: "DELETE" }, "That browser is signed out") }, "Sign out"))),
      h("p", { class: "account-foot" }, h("button", { class: "btn", onclick: everywhere }, "Sign out everywhere"))),
    spaceCard("Space"),
    h("section", { class: "card" }, h("h2", {}, "Your data"),
      accountRow("Download your memory", "One file with everything stored about you: facts with their history, pages, insights and notes.",
        h("a", { class: "btn", href: "/account/export", download: "" }, "Download")),
      accountRow("Delete your account", "Removes your account and all of your memory.",
        h("button", { class: "btn danger", onclick: remove }, "Delete"))));
}

// ---- Teams (specs/teams.md) -------------------------------------------------------------------

const TEAM_SPACE = "shared:team.";
const INVITE_KEY = "memoryos-invite";
const ROLES = {
  owner: ["Owner", "Runs the team, changes roles and can delete it"],
  admin: ["Admin", "Invites and removes members, and reviews what is saved"],
  member: ["Member", "Reads the memory and saves to it"],
};
let team = null;

// "Space": how much of a memory is used. Asked for when its page is drawn, so nothing else waits.
function spaceCard(title, slug) {
  const card = h("section", { class: "card", hidden: true });
  accountCall(`/space${slug ? `?team=${slug}` : ""}`).then((space) => {
    if (!space) return;
    const size = (bytes) => (bytes < 1e6 ? "less than 1 MB" : `${Math.round(bytes / 1e6).toLocaleString()} MB`);
    const share = Math.min(1, space.used_bytes / space.max_bytes);
    const full = share >= 1;
    append(card, [h("h2", {}, title),
      h("meter", { class: "space-meter", min: 0, max: 1, high: 0.9, optimum: 0, value: share, "aria-label": title }),
      h("p", { class: "help" }, `${size(space.used_bytes)} of ${size(space.max_bytes)} used.`,
        full ? " It is full, so nothing more is saved. Reading, download and deleting still work."
          : share >= 0.9 && " When it is full, nothing more is saved until you delete something.")]);
    card.removeAttribute("hidden");
  }).catch(() => { /* The page works without it, and its other calls report real failures. */ });
  return card;
}

const teamOf = (scope) => (CLOUD && account?.teams.find((item) => TEAM_SPACE + item.slug === scope)) || null;
// Everything outside a team is the person's own to review.
const reviewsHere = (scope) => teamOf(scope)?.role !== "member";
const spaceName = (scope) => teamOf(scope)?.name || scopeParts(scope).name;
const emptySpace = (scope) => ({ scope, current: 0, past: 0, quarantined: 0, entities: 0, blocks: 0, pages: 0, insights: 0 });

// Names of the people in the open team, to say who wrote something.
let people = new Map();

async function loadPeople(slug) {
  const { members } = await accountCall(`/teams/${slug}`);
  people = new Map(members.map((person) => [`user:${person.user_id}`, person.display_name]));
}

function writtenBy(actor) {
  if (!CLOUD) return actor;
  if (actor === `user:${account.user.id}`) return "you";
  if (actor.startsWith("key:")) return "your agent";
  return people.get(actor) || (actor.startsWith("user:") ? "someone who left the team" : actor);
}

// The person was removed from the open team, or it was deleted. True when this page has moved on.
async function leftTeam(error) {
  const open = teamOf(S.scope);
  if (![403, 404].includes(error.status) || !open || !(await loadAccount().catch(() => true)) || teamOf(S.scope)) return false;
  toast(`You are no longer in ${open.name}`, true);
  team = null;
  cloudPage = null;
  S.scope = null;
  await loadScopes();
  if (S.scope) await selectScope(S.scope); else render();
  return true;
}

function startNewTeam() {
  // The short name follows the name. Someone who wants another one can type it.
  openDialog({
    title: "New team",
    intro: "A team has a memory of its own, which its members and their agents share. You invite people next.",
    fields: [
      { name: "team", label: "Team name", placeholder: "Praja", hint: "What people see.", check: /\S/, problem: "Give the team a name." },
      { name: "slug", label: "Short name", placeholder: "praja", hint: "Used in commands and project files. It cannot be changed later.",
        check: /^(?=.{2,40}$)[a-z0-9]+(-[a-z0-9]+)*$/, problem: "Use 2 to 40 lowercase letters, digits and dashes, such as praja.",
        follows: "team", derive: (name) => name.toLowerCase().replace(/[^a-z0-9]+/g, "-").slice(0, 40).replace(/^-+|-+$/g, "") },
    ],
    submit: "Create team",
    onSubmit: (name, slug) => guarded(async () => {
      await accountCall("/teams", { method: "POST", body: { name, slug } });
      toast(`${name} is ready`);
      await loadAccount();
      await loadScopes();
      await openTeam(slug);
    }),
  });
}

function renderNewTeam() {
  return h("button", { class: "space new-space", onclick: startNewTeam },
    h("span", { class: "space-avatar" }, "+"), h("span", { class: "space-name" }, "New team"));
}

function openTeam(slug) {
  return guarded(async () => {
    team = await accountCall(`/teams/${slug}`);
    S.scope = TEAM_SPACE + slug;
    cloudPage = "team";
    render();
  });
}

// One change to the open team, then the page as it is after it. Without the team, back to a memory.
function changeTeam(path, options, done, leaves) {
  return guarded(async () => {
    const slug = team.slug;
    try {
      await accountCall(`/teams/${slug}${path}`, options);
    } catch (error) {
      // A picker shows the refused choice until the page is drawn again.
      render();
      throw error;
    }
    toast(done);
    await loadAccount();
    if (leaves) {
      team = null;
      cloudPage = null;
      S.scope = null;
      await loadScopes();
      return S.scope ? selectScope(S.scope) : render();
    }
    await openTeam(slug);
  });
}

function rolePicker(value, roles, label, onchange, fixed) {
  return h("select", { class: "role-select", "aria-label": label, disabled: fixed ? true : null, title: fixed || null, onchange: (event) => onchange?.(event.target.value) },
    roles.map((role) => h("option", { value: role, selected: role === value }, ROLES[role][0])));
}

function renderTeam() {
  const me = account.user.id;
  const runs = team.role !== "member";
  const owns = team.role === "owner";
  const onlyOwner = owns && team.members.filter((person) => person.role === "owner").length === 1;
  const until = (time) => new Date(time).toLocaleDateString(undefined, { day: "numeric", month: "short" });
  const member = (person) => `/members/${person.user_id}`;
  const remove = (person) => openDialog({
    title: `Remove ${person.display_name}?`,
    intro: `They and their agents can no longer read or save the memory of ${team.name}. What they saved stays.`,
    fields: [], submit: "Remove",
    onSubmit: () => changeTeam(member(person), { method: "DELETE" }, `${person.display_name} is removed`),
  });
  const leave = () => openDialog({
    title: `Leave ${team.name}?`,
    intro: "You and your agents can no longer read or save its memory. What you saved stays. To come back you need a new invite.",
    fields: [], submit: "Leave",
    onSubmit: () => changeTeam(`/members/${me}`, { method: "DELETE" }, `You left ${team.name}`, true),
  });
  const destroy = () => openDialog({
    title: `Delete ${team.name}?`,
    intro: "This deletes the team and everything in its memory, for every member, now and for good. What members have in their own memory stays.",
    fields: [{
      name: "slug", label: "Short name of the team", placeholder: team.slug, hint: `Type ${team.slug} to confirm.`,
      check: { test: (text) => text === team.slug }, problem: "This is not the short name of the team.",
    }],
    submit: "Delete the team",
    onSubmit: () => changeTeam("", { method: "DELETE" }, `${team.name} is deleted`, true),
  });
  const setRole = (person, role) => changeTeam(member(person), { method: "PUT", body: { role } }, `${person.display_name} is now ${ROLES[role][0].toLowerCase()}`);
  const memberRow = (person) => {
    const removable = person.user_id !== me && (owns || (runs && person.role === "member"));
    return accountRow(person.user_id === me ? `${person.display_name} (you)` : person.display_name, person.email,
      h("div", { class: "row-actions" },
        owns ? rolePicker(person.role, ["owner", "admin", "member"], `Role of ${person.display_name}`, (role) => setRole(person, role),
          onlyOwner && person.user_id === me && "A team needs an owner. Make someone else an owner first.")
          : h("span", { class: "meta" }, ROLES[person.role][0]),
        removable && h("button", { class: "btn", onclick: () => remove(person) }, "Remove")));
  };
  const picker = rolePicker("member", ["member", "admin"], "Role of the person you invite");
  const invite = () => guarded(async () => {
    const made = await accountCall(`/teams/${team.slug}/invites`, { method: "POST", body: { role: picker.value } });
    await openTeam(team.slug);
    document.getElementById("new-invite")?.replaceChildren(
      h("p", {}, `Send this link to one person. It works once, until ${until(made.expires_at)}, and is not shown again:`),
      copyable(`${location.origin}/#invite=${made.invite}`));
  });
  return h("div", { class: "account" },
    h("button", { class: "link-btn", onclick: () => selectScope(TEAM_SPACE + team.slug) }, `Back to the memory of ${team.name}`),
    h("div", { class: "account-head" },
      h("div", {}, h("h1", {}, team.name), h("div", { class: "meta" }, `${ROLES[team.role][0]}: ${ROLES[team.role][1].toLowerCase()}`)),
      !onlyOwner && h("button", { class: "btn", onclick: leave }, "Leave team")),
    h("section", { class: "card" }, h("h2", {}, team.members.length === 1 ? "1 member" : `${team.members.length} members`),
      team.members.map(memberRow),
      owns && h("p", { class: "account-foot help" }, `${ROLES.admin[0]}: ${ROLES.admin[1].toLowerCase()}. ${ROLES.member[0]}: ${ROLES.member[1].toLowerCase()}.`)),
    runs && h("section", { class: "card" }, h("h2", {}, "Invite someone"),
      h("div", { class: "invite-new" }, h("span", {}, "As"), picker, h("button", { class: "btn primary", onclick: invite }, "Create invite link")),
      h("div", { id: "new-invite", class: "steps" }),
      team.invites.map((open) => accountRow(`Open invite as ${ROLES[open.role][0].toLowerCase()}`, `From ${open.invited_by}, works until ${until(open.expires_at)}`,
        h("button", { class: "btn", onclick: () => changeTeam(`/invites/${open.id}`, { method: "DELETE" }, "The invite is withdrawn") }, "Withdraw")))),
    spaceCard("Space", team.slug),
    h("section", { class: "card" }, h("h2", {}, "Use it with your agents"),
      h("div", { class: "steps" },
        h("p", {}, "Put this in a file named .memoryos.toml in a project. Agents working there then also read the team's memory:"),
        copyable(`spaces = ["team.${team.slug}"]`),
        h("p", { class: "help" }, `To save something for the team, ask your agent to save it to shared:team.${team.slug}. An owner or admin approves it before others see it.`))),
    owns && h("section", { class: "card" }, h("h2", {}, "Delete the team"),
      accountRow("Delete the team and its memory", "For every member, for good.", h("button", { class: "btn danger", onclick: destroy }, "Delete"))));
}

// ---- Joining by a link ------------------------------------------------------------------------
// The invite is after the # of the address, which a browser never sends, so it reaches no log. It
// waits in this tab while the person signs in.

const pendingInvite = () => storageGet(sessionStorage, INVITE_KEY);

function readInvite() {
  const match = location.hash.match(/^#invite=([\w-]+)$/);
  if (!match) return;
  storageSet(sessionStorage, INVITE_KEY, match[1]);
  history.replaceState(null, "", location.pathname + location.search);
}

function offerInvite() {
  const invite = pendingInvite();
  if (!invite || !account) return Promise.resolve();
  sessionStorage.removeItem(INVITE_KEY);
  return guarded(async () => {
    let look;
    try {
      look = await accountCall("/invite/look", { method: "POST", body: { invite } });
    } catch (error) {
      if (error.status !== 404) throw error;
      return toast("This invite link does not work any more. Ask for a new one.", true);
    }
    if (look.joined) {
      toast(`You are already in ${look.name}`);
      return selectScope(TEAM_SPACE + look.slug);
    }
    openDialog({
      title: `Join ${look.name}?`,
      intro: `${look.invited_by} invites you as ${ROLES[look.role][0].toLowerCase()}. You and your agents can read this team's memory and save to it. Its members see your name and email. Your own memory stays private.`,
      fields: [], submit: "Join",
      onSubmit: () => guarded(async () => {
        await accountCall("/invite/accept", { method: "POST", body: { invite } });
        toast(`You are in ${look.name}`);
        await loadAccount();
        await loadScopes();
        await openTeam(look.slug);
      }),
    });
  });
}
