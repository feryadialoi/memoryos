"use strict";

// Only used when this page is served by a MemoryOS server with accounts (specs/accounts.md), which
// marks <html> with data-cloud. app.js calls into this file, and this file uses its helpers.

const CLOUD = document.documentElement.hasAttribute("data-cloud");

const SIGN_IN_PROBLEMS = {
  closed: "Sign-up is closed right now. Your Google account has no MemoryOS account yet.",
  unverified: "Google has not verified the email of that account. Verify it with Google, then try again.",
  expired: "That sign-in took too long or was already used. Please try again.",
  failed: "Signing in with Google did not work. Please try again.",
};

let signInProblem = null;
let account = null;
let accountOpen = false;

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
  accountOpen = false;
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
    h("a", { class: "btn primary sign-in-button", href: "/auth/google/login" }, "Continue with Google"),
    h("p", { class: "help" }, "MemoryOS receives your name and email from Google, and nothing else.")));
}

function openAccount() {
  accountOpen = true;
  render();
  return guarded(async () => { if (await loadAccount()) render(); else showSignIn(); });
}

function closeAccount() {
  accountOpen = false;
  render();
  return refresh(true);
}

function accountButton() {
  if (!CLOUD || !account) return null;
  return h("button", { class: "account-button", title: account.user.email, "aria-label": "Your account", "aria-current": accountOpen ? "true" : null, onclick: openAccount },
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
    h("section", { class: "card" }, h("h2", {}, "Your data"),
      accountRow("Download your memory", "One file with everything stored about you: facts with their history, pages, insights and notes.",
        h("a", { class: "btn", href: "/account/export", download: "" }, "Download")),
      accountRow("Delete your account", "Removes your account and all of your memory.",
        h("button", { class: "btn danger", onclick: remove }, "Delete"))));
}
