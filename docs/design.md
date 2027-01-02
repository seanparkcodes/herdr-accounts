# Design

hacc keeps several Claude Code and Codex subscription logins on one machine and lets each shell
or herdr pane pick one, with each account's usage limits on screen. This page records how it
works and why, including facts measured against the CLIs, so changes can be checked against
them.

## Goals

- Register, list, rename and remove accounts the way Orca does, from a CLI or a herdr popup.
- Pick the account per shell or pane. Two panes can run on two accounts at the same time.
- Show which account a pane runs on and how much of its 5-hour and weekly limits is used.
- Keep every login where its CLI expects it. No login is ever copied.
- Conversations stay shared. A session started on one account can be continued on another.

Not goals: rotating accounts automatically when a limit is hit, API keys, or any CLI other than
Claude Code and Codex.

## One directory per account

Refresh tokens rotate. Once two places hold copies of one login, whichever renews first logs the
other out. So hacc never copies a login and never swaps one into place. Each account is logged
in once, inside a directory of its own, and stays there:

```
$HACC_HOME (default ${XDG_DATA_HOME:-~/.local/share}/hacc)
  accounts/<random id>/   the account's own credential store, plus account.json
  default.json            the account new shells use, per CLI
  usage/<key>.json        last usage reading (no secrets)
```

Switching means choosing which directory a new CLI process is pointed at. Only paths go into the
environment, never tokens. A directory never moves, because Claude derives the account's
Keychain item from its path.

### Claude Code

`CLAUDE_SECURESTORAGE_CONFIG_DIR=<dir>` gives one Claude Code process its own login store. The
rest is shared: settings, `~/.claude.json`, and conversations under `~/.claude/projects`.

- On macOS the login is the Keychain item `Claude Code-credentials-<first 8 hex of sha256(dir)>`,
  with `$USER` as the Keychain account. Without a usable Keychain it is `<dir>/.credentials.json`.
  The path is NFC-normalized before it is hashed. hacc requires ASCII paths, which NFC leaves
  unchanged.
- Claude renews the token in that store, under its own lock files in `<dir>`.
- `claude auth login` with the variable set writes the new login to the directory's store. It
  also overwrites `oauthAccount` in the shared `~/.claude.json`, which describes the main login.
  `hacc add claude` saves that field before the login and puts it back afterwards, under Claude's
  `<file>.lock` directory lock. It keeps the overwritten value as the new account's identity.
- `claude auth status` inside a directory shows the shared `oauthAccount` email.
- Claude Code rewrites the shared `oauthAccount` with the account it runs on, also when it runs
  on an account's own store. So that field does not say whose the CLI's own login is. Recent
  Claude Code versions record `accountUuid` in each login, and `oauthAccount` carries one too.
  hacc takes `oauthAccount` as the CLI login's identity only when the two match, and then
  remembers it (`cli-login-claude.json`, no secrets). When they differ it uses the remembered
  identity, or shows the login as `○ ?`. A login it cannot read is never named after an account
  with a store of its own. A login without `accountUuid` (older Claude Code) still trusts
  `oauthAccount`.
  `storedLoginOrganizationUuid` names the directory's account, and that login makes the requests.

Measured on Claude Code 2.1.336 (macOS).

### Codex

Codex keeps its login in `$CODEX_HOME/auth.json`. Each account gets its own `CODEX_HOME` with:

- `config.toml` set to `cli_auth_credentials_store = "file"`, so the login goes to its own
  `auth.json` and not to the shared OS keyring;
- symlinks to the main home's `sessions`, `archived_sessions`, `history.jsonl`, `AGENTS.md`,
  `prompts` and `rules`.

`codex login` revokes the login that the target home held before, so an account is always logged
in to a fresh home. `codex resume --last` lists only the current account's sessions.
`hacc resume codex` therefore finds the newest interactive session started in the current
directory and resumes it by id.

## Names and adopted logins

Every account has a name, unique per CLI. `me` can be a Claude and a Codex account at once, and
`hacc use me` switches both. Commands take `claude` or `codex` before a name only to break a tie.

`hacc adopt claude|codex NAME` names the login the CLI already has. It writes only
`account.json` with `"login": true` and the login's email. The login stays in the CLI's own store,
and selecting the account unsets the store variable. The adopted name applies while the CLI's
login still has that email. If someone logs the CLI in to another account, the adopted entry is
marked stale and the new login shows as unnamed. hacc refuses to start an agent on a stale name,
since it would run on the other account. `hacc rm` on an adopted account removes only the
name. A login nobody has named shows as `○ email`. `login` selects it on the command line. It
is left out of the list when an account with the same email is registered and another account is
the default for new shells: the row would show one account twice, and nothing would use it.

`hacc add` refuses a login that turns out to be an account already here: same email, and the
same organization (Claude) or plan (Codex) where both are known. It deletes the login it just
made and names the existing account. An adopted name the CLI has since left does not count,
because it holds no login.

A login that is killed part-way leaves an empty account directory. `hacc add` removes every
empty directory under `accounts/` before it makes a new one. It holds the login lock while it
does, so it never removes the directory of a login that is still running.

## Choosing an account

The order of precedence, highest first:

1. `hacc run NAME …`: one process.
2. `HACC_CLAUDE` / `HACC_CODEX`, an account name or `login`. `hacc use NAME` sets these in one
   shell through the hook. `hacc pane NAME` passes them to a new herdr pane.
3. `default.json`, written by `hacc use NAME --default`. It applies to new shells.
4. The CLI's own login, called `login`.

The shell hook (`hacc init zsh|bash`) runs `hacc env` at startup and after each `hacc` command.
It exports `CLAUDE_SECURESTORAGE_CONFIG_DIR` / `CODEX_HOME`, `HACC_*_ACTIVE` and `HACC_HOOK`. A CLI
that is already running keeps its account. Restart it to switch, for example with
`claude --continue`.

The hook also wraps `claude` and `codex` in shell functions that run `hacc _preflight KIND ARGS`
first. It exits 3, with the reason and the fix on stderr, when the invocation would start an
agent on a login this shell cannot read while hacc has accounts for that CLI; the function then
returns without starting it. Any other exit lets the agent start, so a broken hacc never blocks
one. This is the check that prevents the failure. The checks on running agents below only catch
agents started some other way.

### When the choice does not arrive

herdr offers a plugin no way to set a new pane's environment, so the hook is the only way a
default reaches a process hacc did not start itself. A shell can skip it: a dotfile that finds
hacc through PATH runs before PATH has `~/.local/bin`, and a herdr server started over ssh gives
its panes a short PATH. The CLI then runs on its own login without a word. On macOS that login
may also be unreadable: a session started over ssh cannot open the login Keychain.

So hacc checks the result, not the setup. What matters is whether the agent can sign in, not
which account it is on: an agent on another account still works, and may be there on purpose.
The preflight above stops such an agent before it starts. For one started past it, on every agent
event hacc reads the agent's login the way the agent would; when it cannot, it sets
`$hacc_problem` and a `⚠` on the pane and sends one herdr notification per agent. An agent that
is working or blocked is left for a later event. `hacc doctor` runs the
same checks over every pane, plus the causes it can see: this shell's hook, dotfile lines, the
server's PATH and ssh origin, the Keychain, and Claude logins kept twice.

Claude keeps a login in the Keychain when it can and in `<dir>/.credentials.json` when it
cannot, so an account signed in from both kinds of session has two copies. Claude reads the
Keychain copy whenever it can read one, even when the file copy expires later, and the file only
otherwise (checked with Claude Code 2.1: both copies present, `claude auth status` reported the
Keychain copy's `loginExpiresAt`). hacc reads in the same order, so what it shows is what the
agent gets. `doctor` compares the Keychain item's date (readable while locked) with the
file's, and `--fix` deletes the older copy.

## Switching a running pane

`hacc switch` (or `s` in the accounts box) restarts the agent in a pane on another account:

1. It finds the agent through `herdr pane process-info`. If herdr reports it as `working` or
   `blocked`, it stops, because a restart drops the work in progress. The command line then needs
   `--force`. The accounts box asks first.
2. It looks up the conversation. Claude Code keeps `~/.claude/sessions/<pid>.json` with the
   process's `sessionId`. A session with no messages has no transcript, so it starts fresh.
   Codex prints `codex resume <id>` when it exits. If that line is missing, hacc takes the
   newest interactive session in the directory.
3. It sends ctrl+c until the process exits, the way a person quits.
4. It runs `env -u <store var> [<store var>=<dir>] HACC_<KIND>=<name> claude --resume <id>`, or
   `codex resume <id>`, in the pane's shell. `env` skips shell aliases, so the flags that set
   how much the agent may do without asking are copied from the old process's command line:
   `--dangerously-skip-permissions` and `--permission-mode` for Claude Code,
   `--dangerously-bypass-approvals-and-sandbox`, `--sandbox` and `--ask-for-approval` for Codex.
   Other flags, such as `--model`, are not carried over. Claude Code's mode can change after
   it starts (shift+tab), so hacc reads the current one from the pane's status line and passes it
   as `--permission-mode`. An agent started with `--dangerously-skip-permissions` and now in
   another mode restarts with `--allow-dangerously-skip-permissions`, which keeps bypass one
   shift+tab away. The transcript is no use here: it records the mode only with the next
   message. If no status line is on screen, the flags the agent started with are used. A mode
   Codex changed after it started is not followed.

`hacc pane` (enter in the accounts box) takes the mode the same way from the agent in the pane
it was opened from, when that agent is the same CLI. Opened from a plain shell, the new agent starts in
the CLI's default mode.

## Signing in again

`hacc login NAME` runs the CLI's login into the account's existing directory, so its Keychain
item or `auth.json` is replaced in place. For Claude, `oauthAccount` is restored the same way as
in `add`. For an adopted account it signs in the CLI's own login. A rejected token (401) is shown
as "signed out". Expired tokens never reach the endpoint (for Codex, by the JWT's `exp`), so a 401
means the login was revoked.

## Usage limits

The Claude reading comes from `GET https://api.anthropic.com/api/oauth/usage` with
`anthropic-beta: oauth-2025-04-20`. hacc reads its `limits` list: each entry has `group`
(`weekly`, …), `percent`, `resets_at` and an optional `scope.model.display_name` for per-model
limits such as Fable. Older responses only have `five_hour` / `seven_day`. A limit that does not
apply comes as `null` and is left out, never shown as 0%. The endpoint
needs the `user:profile` scope, which `claude auth login` grants and `claude setup-token` does not.

The Codex reading comes from `GET https://chatgpt.com/backend-api/wham/usage` with
`ChatGPT-Account-Id`. It returns `rate_limit.primary_window` and `secondary_window`, plus
`rate_limit_reset_credits.available_count`, which the accounts box shows as "N limit resets left".
hacc never spends those resets.

Both endpoints are undocumented. Rules:

- hacc never renews a token. An expired token is skipped until the CLI renews it. The account then
  shows as idle, with the age of its last numbers, and not as a warning, because nothing is wrong
  with it.
- The token goes to curl on stdin (`-H @-`), never in arguments. A process's arguments are
  visible to other users. Its environment variables are not.
- Each account is read at most every 10 minutes, unless refreshed by hand.
- Screens never wait for the network. `hacc bar` and the pane hook show the cache, and when an
  account is due they start one detached `hacc _refresh` (its own process group, no terminal).
  A lock makes sure only one refresher runs.
- One read per account at a time, under a lock next to its cache file. A read that finds the
  lock taken shows the cache instead of asking again.
- A failed read (unreachable, 401, 403, 429, other HTTP errors, or a 200 with no limits) keeps
  the last numbers. The next try waits 5 minutes, then twice as long after each further failure,
  up to an hour, and never less than a 429's `Retry-After`. A refresh by hand waits too, because
  each early retry can restart the provider's window. No request is made for a missing login or
  an expired token. Those are tried again at the normal pace.
- A limit whose reset time has passed shows 0% until the next read.
- The cache keeps percentages, reset times and the account's email (so a reading never shows
  under another login), nothing secret.

## Other machines

An account is registered on one machine: its directory, its login and its usage cache live there.
hacc does not copy logins between machines. A provider may replace the refresh token when a login is renewed, and
two machines holding the same login would then invalidate each other's. Having an
account on two machines means signing in twice.

herdr runs a plugin on the server of the selected workspace, so the popup opened from a remote
workspace runs on that remote. hacc there cannot reach the browser of the person's own machine:
herdr gives a popup no link clicks, and offers a plugin nothing that runs on the client. Only
OSC 52 gets through, which is why that popup puts the URL on the clipboard.

A browser can be opened only by a hacc running on the person's machine. So the popup of a Local
workspace is the one that works across machines. It lists `herdr machine list --json` (enabled
entries) and runs the hacc on each over `ssh TARGET`, with `~/.local/bin` added to `PATH`:

- `hacc usage --json` gives the rows. It carries the email, plan and state of each row for this.
- `rename`, `adopt`, `rm` and `use --default` run there as they are.
- `add` and `login` run there with `HACC_RELAY` set, stdout on a pipe and stdin passed through.
  In that mode the login prints `[hacc-url] URL` on a line of its own instead of the URL text for
  a person. The local hacc opens that URL in the browser and copies it. What the person types
  locally reaches the CLI on the other machine, which is how Claude's code gets there. If the
  local side hangs up (Ctrl-C ends the ssh), the remote login is stopped.

The popup has a view per machine and a first view, All, that lists each account once. Rows of
different machines are one account when the kind and email match, and the organization (Claude)
or plan (Codex) match where both are known: the rule `add` uses for duplicates. Names are not
compared, since each machine has its own. All shows one mark per machine (signed in, absent,
signed out) and the newest usage reading, because usage belongs to the account.

A key in All runs on every machine the account is on (`rename`, `use --default`), or asks which
(`rm`, `login`, `add`). There is no queue: a machine that does not answer is reported and left
as it is. Where a machine has both a named account and the bare CLI login of the same email, the
named one is the one acted on.

The remote hacc sees `SSH_CONNECTION`, so it takes the away path on its own: Claude's printed
URL, which works from any machine, and `--device-auth` for Codex.

hacc does not list machines when it is itself being looked at from another machine. A relayed
login would open the browser on the wrong one.

## herdr

| Surface | What hacc does |
|---|---|
| `[[events]]` `pane.agent_detected`, `pane.agent_status_changed` | `hacc _hook` finds the pane's account and sets the sidebar tokens `$hacc_host` (this machine's short hostname, the part of `hostname` before the first dot; herdr's own `machine` token says `Local` for the machine the client runs on), `$hacc_kind` (claude or codex; herdr's `agent` token shows a named agent's name instead) and `$hacc_account`, plus `$hacc_warn` (80%+) or `$hacc_crit` (95%+) of the fullest usage window, from the cache. When the agent goes idle it starts a background read if one is due. |
| `[[startup]]` | `hacc _sweep` labels the agent panes already open. `adopt`, `rename` and `rm` relabel them too: herdr sends no event for a pane whose agent stays idle or stays working, so its old name would stay on screen. |
| `[[panes]]` popup `accounts` | `hacc ui`: the account list with usage bars and how many panes use each account. It can open a pane on an account, set the default, refresh, add or remove. Alone it names its machine in the top line. In a Local workspace with saved machines it has tabs: All, and one per machine (see Other machines). Adding and signing in again run as `hacc add` and `hacc login` processes, so a login that gives up leaves its reason on screen instead of closing the popup. |
| `[[actions]]` `open`, `refresh` | Bind a key to open the popup, which clicking cannot do yet. |
| `ui.tab_bar_right` command | `hacc bar`: each account's fullest limit and when it resets, as `[claude] me 12% 2d 20h · work 15% 4d 3h  [codex] me 55% 41m`. herdr strips styles there, so it is plain text. herdr re-runs it on an interval, not on focus change. |

To find a pane's account, hacc asks `herdr pane process-info` for the foreground `claude` or
`codex` process. It then reads that process's `CLAUDE_SECURESTORAGE_CONFIG_DIR` / `CODEX_HOME`:
`ps -E` on macOS, `/proc/<pid>/environ` on Linux. No value is printed or stored. macOS shows the
environment only for your own processes, and not for platform binaries.

## Security notes

- Everything under `$HACC_HOME` is 0700 / 0600. The process runs with umask 077.
- Logins never leave the CLI's own store. hacc reads an access token only to call the usage
  endpoint.
- Each CLI's login runs in a pseudo-terminal, and its attempt to open a browser is caught, so a
  login started over ssh does not open a browser on someone else's screen. What happens to the
  URL depends on who is there. A person at a terminal gets it on the clipboard (OSC 52, which
  reaches their own terminal through herdr and ssh, and `pbcopy` on macOS), because a herdr popup
  lets them neither select text nor click a link. Ctrl-O opens the browser on request, and their
  keys reach the CLI, so a code from the browser is pasted at its prompt. Without a terminal (an
  agent, a pipe) the URL is printed and a code is passed in with `hacc login-code`. Codex on
  macOS opens the browser itself, past the stand-in.
- A person may be looking at this machine from another one, over ssh or through `herdr --remote`.
  Their browser cannot reach this machine's localhost, where a browser login ends. For Claude the
  printed URL ends on a code instead, so the screen leads with pasting the URL and then the code.
  For Codex hacc runs `codex login --device-auth`, which shows a link and a code to enter. hacc
  takes the person to be away when the ssh variables are set, or when a `herdr
  remote-client-bridge` process runs here: herdr's server is not started over ssh, so its panes
  carry no ssh variables. A bridge left by a client that has gone makes the guess wrong, and the
  screen still works from this machine.
  One login runs at a time, because logins share these files.
- `hacc rm` deletes the account's Keychain item and directory.

## Prior art

- [msiric/herdr-auth-picker](https://github.com/msiric/herdr-auth-picker) switches the one login
  that every session uses. It covers more providers, and its lock handling informed this design.
  hacc differs in two ways: it keeps one store per account, so no login is ever swapped, and it
  picks the account per pane.
- [Orca](https://github.com/stablyai/orca) keeps one config directory per account and shows usage
  per account. The account list and usage view follow it.
