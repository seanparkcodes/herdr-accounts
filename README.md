# herdr-accounts

Run several Claude Code and Codex subscription accounts side by side in
[herdr](https://herdr.dev), for example a personal and a work account. Each pane picks its own
account, and every account's usage limits stay on screen. The command is `hacc`.

```
 Accounts                                                           updated 2m ago

 Claude ─────────────────────────────────────────────────────────────────────────
 ▸  me  ● this pane  ★ default                                             3 panes
     you@example.com · max · added Dec 4
       weekly   ██░░░░░░░░░░░░░░  12%   resets in 2d 20h
       fable    ░░░░░░░░░░░░░░░░   2%   resets in 2d 20h
    work                                                                    1 pane
     you@work.example · Work Org · max · added Dec 7
       weekly   ██░░░░░░░░░░░░░░  15%   resets in 4d 3h

 Codex ──────────────────────────────────────────────────────────────────────────
    me  ★ default                                                          2 panes
     you@example.com · plus · 2 limit resets left
       5-hour   █████████░░░░░░░  55%   resets in 41m
       weekly   ████░░░░░░░░░░░░  22%   resets in 3d 3h
 ────────────────────────────────────────────────────────────────────────────────
 ↑↓ move  ⏎ new pane  s switch this pane  l sign in again  n rename
 d default for new shells  a add  x remove  r refresh  q close
```

The tab bar shows each account's fullest limit and when it resets:

```
[claude] me 12% 2d 20h · work 15% 4d 3h  [codex] me 55% 41m
```

Each account is logged in once, inside a directory of its own, and stays there. Picking an
account only chooses which directory a new process uses. No login is ever copied or swapped, so
renewing one can never log out another. Conversations stay shared. A conversation started on one
account can be continued on another.

> Status: experimental (0.1). Tested with Claude Code 2.1 and Codex on macOS. It builds and runs
> on Linux. The usage endpoints hacc reads are undocumented and may change.

## Requirements

- herdr 0.9.5 or newer (hacc also works in a plain shell, without herdr)
- macOS or Linux, and `curl` 7.84 or newer
- Claude Code and/or Codex, signed in with a subscription account
- Rust, only when no release build fits your platform

## Quick start

1. Install the plugin. It downloads the release build for your platform and checks its sha256,
   or builds with cargo:

   ```sh
   herdr plugin install seanparkcodes/herdr-accounts
   ```

2. Add the shell hook to `~/.zshenv` (or `~/.bashrc` with `init bash`). It gives each new shell
   the default account and lets `hacc use` change the current shell:

   ```sh
   [ -x "$HOME/.local/bin/hacc" ] && eval "$("$HOME/.local/bin/hacc" init zsh)"
   ```

   Give the full path, not a bare `hacc`. `~/.zshenv` runs before the files that usually put
   `~/.local/bin` on PATH, and a herdr server started over ssh gives its panes a short PATH. A hook
   line that looks hacc up on PATH is then skipped without a word, and agents in those shells run on
   the CLI's own login instead of your default. `hacc doctor` finds such lines.

3. Name the login each CLI already has, and add your other accounts:

   ```sh
   hacc adopt claude me          # the current Claude login stays where it is; it just gets a name
   hacc add claude --name work   # prints a URL: open it and sign in as the other account
   hacc                          # accounts, usage, and which one this shell uses
   ```

   At a terminal, hacc puts the URL on your clipboard, so it works where text cannot be selected
   (a herdr popup). Ctrl-O opens the browser on the machine hacc runs on instead. If the browser
   shows a code, paste it at the prompt. When an agent or a script runs `hacc add`, the URL is
   printed, and `hacc login-code` in another shell passes the code in.

   From another machine (ssh, or `herdr --remote`) the browser is yours, not the remote one's:
   paste the URL into it and paste back the code it shows. Codex shows a link and a code to
   enter there instead.

   With several machines in one herdr, sign in from the machine you sit at and the browser opens
   by itself: `hacc add claude --on workbox`, or the accounts box in a Local workspace (see
   [Other machines](#other-machines)).

4. Set up herdr (below), then open a pane on an account:

   ```sh
   hacc pane work                # a pane to the right, resuming this directory's latest conversation
   ```

Names are short and yours to pick. A login nobody named yet shows as `○ email`. One name can be
both a Claude and a Codex account. `hacc use me` then switches both.

## herdr setup

The plugin labels every Claude Code and Codex pane with its account, warns when an account reaches
80% of a limit and again at 95%, and reads usage again after a turn when a read is due. Add to
`~/.config/herdr/config.toml`:

```toml
[ui]
hide_tab_bar_when_single_tab = false
tab_bar_right = [
  { type = "command", command = "$HOME/.local/bin/hacc bar", interval_seconds = 60, timeout_seconds = 15 },
]

[ui.sidebar.agents]
rows = [
  ["state_icon", "workspace", "tab"],   # keep your own rows; add the one below
  ["$hacc_host", "$hacc_kind", "$hacc_account", { token = "$hacc_problem", fg = "#e06c75", bold = true },
   { token = "$hacc_warn", fg = "#e5c07b", bold = true }, { token = "$hacc_crit", fg = "#e06c75", bold = true },
   "terminal_title_stripped"],
]

[[keys.command]]
key = "prefix+u"
type = "plugin_action"
command = "agent.hacc.open"
description = "accounts and usage"
```

Then run `herdr server reload-config`. The second row reads like `laptop · claude · work · fable 81% ·
Fix the login test`:

- `$hacc_host` is the short hostname of the machine the agent runs on (`hostname` up to the first
  dot). Each machine's hacc labels its own panes, so with several machines in one herdr every row
  names its machine. herdr's own `machine` token is not used because it says `Local` for the
  machine the client runs on, whatever that machine is called.
- `$hacc_kind` is `claude` or `codex`, and `$hacc_account` is the account's name.
- `$hacc_problem` appears only when the agent is not signed in: `not signed in`.
  `$hacc_account` then starts with `⚠`. See
  [When an agent is not signed in](#when-an-agent-is-not-signed-in).
- `$hacc_warn` and `$hacc_crit` appear only when the fullest limit reaches 80% or 95%.
- `terminal_title_stripped` is the agent's terminal title, usually the topic of its conversation.

- **Accounts box:** `prefix+u` (herdr's prefix is `ctrl+b` by default), or "hacc: accounts and
  usage" in the command palette. `s` restarts the agent in the pane you opened the box from on
  the selected account and continues the same conversation. If the agent is busy, hacc asks
  first, since the restart stops its current work.
- **Other machines:** opened in a Local workspace, the box covers every machine herdr knows:
  each account once, with the machines it is signed in on. See [Other machines](#other-machines).
- **Tab bar:** a per-model limit such as Fable is named when it is the fullest
  (`work fable 81% 4d 3h`). With a [Nerd Font](https://www.nerdfonts.com) that has the Claude and
  OpenAI logos (3.5.1 does), `hacc bar --icons` shows them instead of `[claude]` and `[codex]`.
- **Usage** is read in the background, at most every 10 minutes per account, so the tab bar never
  waits for the network. When a provider refuses a read, the last numbers stay on screen and hacc
  waits longer before asking again.

## When an agent is not signed in

### An agent never starts without a login

The shell hook wraps `claude` and `codex`. Just before an agent starts, hacc checks that this
shell can read the login it would run on. If it cannot, and hacc has accounts for that CLI, the
agent does not start, and you see why and what to run:

```
hacc: claude did not start: it has no login here (the Keychain is locked).
  Fix: hacc use claude sean
  To start it anyway: command claude
```

Commands that start no agent (`claude auth login`, `codex login`, `--version`, `mcp`, …) are never
stopped, nor is a CLI given a login in the environment (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, …).
With no account in hacc, the CLI signs in on its own as usual. If hacc itself cannot run, the agent
starts. Aliases such as `alias claude='claude --flag'` still go through the check; running the
binary by its full path does not.

### Agents that are already running

An agent started some other way, such as by full path, is not checked before it starts. hacc
checks every agent it sees in herdr and marks one that is not signed in: the pane reads
`⚠ … not signed in`, herdr shows a notification once with the command that fixes it, and the
accounts box says to select an account and press `s`. An agent signed in on any account, the
default or not, is left alone.

`hacc doctor` lists every cause with its fix, and exits 1 if there is one: the hook in this shell,
hook lines that depend on PATH, how herdr's server was started, a locked Keychain, each account's
login, a Claude login kept in two places, and every pane whose agent is not signed in.

### macOS and ssh

A process started over ssh runs in a session that cannot open the login Keychain. When herdr's
server is started that way, for example by connecting to the machine with `herdr --remote` right
after it boots, every pane it starts inherits the problem:

- A login kept in the Keychain, such as the CLI's own login made at the Mac, cannot be read. An
  agent on it fails with "Not logged in".
- A login made from such a session goes to `<account dir>/.credentials.json` instead. If the
  account also has a Keychain copy, the two drift apart. Claude reads the Keychain copy whenever
  it can, even when the file copy is newer (seen with Claude Code 2.1), so the same account works
  over ssh and fails at the Mac, or the other way round. hacc reads the copy Claude would read,
  and `hacc doctor --fix` removes the older copy.
- The server's PATH is short, which is why the hook line needs the full path.

hacc says so in `hacc`, `hacc doctor` and the accounts box. To avoid it, start herdr's server from
the Mac's own session (for example with a LaunchAgent) before any ssh client connects.

## Other machines

Accounts belong to a machine. Each machine keeps its own list and its own logins, and hacc never
copies a login from one machine to another: two machines sharing one login can sign each other
out when one of them renews it. The same account on two machines is two sign-ins.

herdr runs a plugin on the machine whose workspace you are looking at, so the accounts box opened
from a remote workspace is that machine's, and shows only its accounts.

Opened in a **Local** workspace, the box covers every machine saved with `herdr machine add`. It
reads their accounts over ssh from the hacc installed there (0.5.0 or newer). `Tab` moves between
its views:

- **All** lists each account once, however many machines it is signed in on. Accounts with the
  same email are one account, whatever each machine calls it. On the right, each machine has a
  mark: `✓` signed in, `–` not added there, `⚠` signed out. Usage is the account's, so it is shown
  once.
- **A machine's tab** lists the accounts on that machine, with its own names, default and panes.

A key in **All** acts on every machine the account is on. The same key in a machine's tab acts on
that machine only.

| Key | In All |
|---|---|
| `n` | Rename the account on every machine, so they all use one name |
| `d` | Make it the default on every machine |
| `x` | Remove it from one machine or from all; hacc asks which |
| `l` | Sign in again where it is signed out (`⚠`); otherwise hacc asks which machine |
| `m` | Add it on the machines that lack it (`–`) |
| `a` | Add a new account on one machine or on all |

A sign-in is still needed once per machine. hacc runs them one after another and opens the
browser on the machine you sit at each time. For Claude, paste the code the browser shows into
the box. For Codex, type the code the box shows into the browser. After a change, a line says how
it went on each machine; a machine that did not answer is skipped, and repeating the key later
brings it in line.

Panes are opened and switched only on the machine the box runs on.

`hacc add claude --on LABEL` and `hacc login NAME --on LABEL` do the same from a shell. `LABEL`
is the name in `herdr machine list`.

In the box of a remote workspace no browser can be opened for you. hacc puts the sign-in URL on
your clipboard instead. Paste it into your browser, then paste the code it shows into the box.

## Commands

Give `claude` or `codex` before a name only when both CLIs have an account by that name.

| Command | |
|---|---|
| `hacc` | Accounts, usage, which one this shell uses (●) and new shells use (★) |
| `hacc add claude\|codex [--name N] [--on MACHINE]` | Sign in a new account. The name defaults to its email. `--on` adds it on another machine herdr knows, with the browser here |
| `hacc adopt claude\|codex NAME` | Name the login the CLI already has. Nothing is copied or moved |
| `hacc login [claude\|codex] NAME [--on MACHINE]` | Sign an account in again after its login expired or was revoked |
| `hacc login-code` | Pass a code from the browser to an `add` or `login` that waits in another shell or under an agent |
| `hacc rename [claude\|codex] OLD NEW` | Rename an account |
| `hacc rm [claude\|codex] NAME` | Delete that login from this machine. For an adopted account, only the name goes |
| `hacc use [claude\|codex] NAME` | This shell uses NAME (needs the hook). Restart a running agent to switch |
| `hacc use [claude\|codex] NAME --default` | New shells use NAME |
| `hacc run [claude\|codex] NAME [ARGS]` | Run the CLI on NAME once, for example `hacc run work --continue` |
| `hacc resume claude\|codex` | Continue the latest conversation in this directory, from any account |
| `hacc pane [claude\|codex] NAME` | herdr: open a pane on NAME to the right, resuming the directory's latest conversation |
| `hacc switch [claude\|codex] NAME --pane ID` | herdr: restart that pane's agent on NAME, same conversation. Refuses a busy agent unless `--force` |
| `hacc usage [NAME] [--refresh] [--json]` | Every limit with its reset time |
| `hacc env claude\|codex NAME` | Print the `unset`/`export` lines that start a new process in this shell on NAME |
| `hacc contract` | Print the interface version other tools check |
| `hacc doctor [--fix]` | Every reason an agent could miss its account, with the fix. `--fix` removes the older copy of a login kept twice |
| `hacc retro [on\|off] [--since T] [--until T] [--json]` | Which account agent starts used and how usage reads went. Records nothing until `on` |
| `hacc ui` | The accounts box |
| `hacc bar [--icons]` | The tab-bar line |

## For other tools

A tool that plans which account a new agent runs on (such as
[horch](https://github.com/seanparkcodes/herdr-orchestration)) reads hacc through three commands.

- `hacc contract` prints `horch-accounts 1`. The number goes up when anything below changes in a
  way an existing caller would notice.
- `hacc usage [NAME] [--refresh] --json` prints one JSON array, one object per row of `hacc`,
  from the same 10-minute cache as the human output:

  | Field | |
  |---|---|
  | `kind` | `claude` or `codex` |
  | `name` | The name other commands take; `login` for a CLI login nobody named |
  | `default` | Whether new shells use it |
  | `windows` | `[{label, percent, resets_at}]`. `label` is `5h`, `wk`, `<n>h`/`<n>d`, or a model's weekly limit (`fable`); `percent` is used, 0-100 |
  | `read_at` | When the numbers were read |
  | `error` | Why the last read failed, or null. A failed read keeps the last numbers |
  | `named` | Whether it is an account with a name, not a bare CLI login |
  | `email`, `plan`, `org`, `added_at` | What hacc knows about the account; any may be null |
  | `adopted`, `is_login`, `stale` | A name for the CLI's own login; the CLI's login right now; an adopted name the CLI has since left |
  | `resets_left` | Codex: limit resets the account can still spend, or null |

  Times are Unix seconds. `percent` and `resets_at` may be null; a limit past its reset time
  reads 0% with a null `resets_at` until the next read.
- `hacc env claude|codex NAME` prints what makes a new process run on NAME whatever the shell
  inherited, the same environment `hacc pane` and `hacc switch` start an agent with. Run it in a
  pane with `eval "$(hacc env claude work)"` before starting the agent. `hacc env` without
  arguments is the shell hook's and is unchanged.

## How it works

- **Claude Code** keeps one login per `CLAUDE_SECURESTORAGE_CONFIG_DIR`: a Keychain item named
  after the directory on macOS, or `<dir>/.credentials.json` elsewhere. hacc gives each account
  such a directory and points new processes at it. Settings stay shared.
- **Codex** keeps its login in `$CODEX_HOME/auth.json`. Each account gets its own `CODEX_HOME`
  with links back to the shared sessions, history and instructions. It also has its own
  `config.toml`, so Codex options are set per account.
- **Usage** comes from each provider's usage endpoint, called with the account's current access
  token. hacc never renews a token, and caches only percentages, reset times and the account's
  email.
- **A pane's account** comes from the environment of the agent process that herdr reports in
  the pane.

Details, and facts measured against the CLIs, are in [docs/design.md](docs/design.md).

## Security

- Tokens never appear in arguments, output, logs or the cache. They reach `curl` on stdin.
- Everything hacc writes is private to your user (0700 / 0600).
- `hacc add` runs the CLI's login in a pseudo-terminal, catches its attempt to open a browser and
  hands you the URL instead, so a login started over ssh does not open a browser on someone
  else's screen. The browser opens only when you press Ctrl-O. A Codex build that opens the
  browser without `BROWSER` or `open` bypasses the catch; Codex on macOS does.

## What accounts were used for

hacc can keep a record of which account each agent start used, so you can see how work spreads
over accounts and how full each was. The record is off until you turn it on, per machine:

```sh
hacc retro on     # start recording on this machine
hacc retro        # per account: starts, refused switches, usage reads, fullest window first -> last
hacc retro off    # stop recording; earlier records stay
```

While the record is off, the commands below only check that the switch file is absent. While it
is on, `hacc env KIND NAME`, `run`, `pane`, `switch` and each usage read that reaches the provider
append one line to `events.jsonl` in the data dir, private to your user. A line holds the time,
the command, `claude` or `codex`, the account's name, the result, and the fullest usage window
with its percent. It holds no email, token, path or argument, and hacc sends it nowhere. The file
is cut to its newer half when it passes 5 MB.

`hacc retro --json` prints the recorded lines; `--since` and `--until` take Unix times.

## Install without herdr

```sh
git clone https://github.com/seanparkcodes/herdr-accounts && cd herdr-accounts
sh scripts/install.sh     # release build or cargo build, linked to ~/.local/bin/hacc
```

## Development

```sh
cargo test && cargo build --release && test/guards.sh
```

`test/guards.sh` runs the behaviour checks against a throwaway home with stand-in `claude`,
`codex`, `herdr` and `curl`. It needs no accounts and makes no network requests.

## Credits

[msiric/herdr-auth-picker](https://github.com/msiric/herdr-auth-picker) showed how far a herdr
account plugin can go, and its lock handling informed this one.
[Orca](https://github.com/stablyai/orca) keeps one account per directory and shows usage per
account; hacc's account list and usage view follow it.

## License

MIT
