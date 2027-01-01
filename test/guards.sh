#!/bin/sh
# Behaviour checks against a throwaway HOME with stand-in claude, codex, herdr and curl. No network:
# usage reads either stop before a request (expired tokens) or reach the stand-in curl.
set -u
cd "$(dirname "$0")/.."
BIN=$PWD/target/release/hacc
[ -x "$BIN" ] || { echo "build first: cargo build --release" >&2; exit 1; }

T=$(mktemp -d)
trap 'kill $SLEEPER $ON_LOGIN $AGENT $STRAY $NOBODY 2>/dev/null; wait 2>/dev/null; rm -rf "$T"' EXIT
SLEEPER= ON_LOGIN= AGENT= STRAY= NOBODY=
export HOME=$T/home USER=hacc-guard-nobody HACC_HOME=$T/data
unset HERDR_ACTIVE_PANE_ID HERDR_PANE_ID HERDR_PLUGIN_CONTEXT_JSON CLAUDE_CONFIG_DIR CLAUDE_SECURESTORAGE_CONFIG_DIR CODEX_HOME HACC_CLAUDE HACC_CODEX HACC_CLAUDE_ACTIVE HACC_CODEX_ACTIVE HACC_HOOK HACC_SECURITY_BIN XDG_DATA_HOME
mkdir -p "$HOME/.codex/sessions/2026/12/07" "$T/fake"
# Never the real herdr: commands that relabel panes would write this throwaway HOME's names on them.
export HERDR_BIN_PATH=$T/fake/herdr
printf '#!/bin/sh\n' > "$T/fake/herdr"
chmod +x "$T/fake/herdr"
SECRET=sk-ant-oat01-GUARDSECRETdoNotPrint
pass=0 fail=0
ok() { pass=$((pass + 1)); echo "PASS $1"; }
no() { fail=$((fail + 1)); echo "FAIL $1"; }
check() { if eval "$2"; then ok "$1"; else no "$1"; fi; }

# --- fixtures ---
printf '{"oauthAccount":{"emailAddress":"main@example.com","organizationName":"Main Org"}}' > "$HOME/.claude.json"
mkdir -p "$HOME/.claude"
printf '{"claudeAiOauth":{"accessToken":"%s","expiresAt":1000,"subscriptionType":"pro"}}' "$SECRET" > "$HOME/.claude/.credentials.json"
b64() { printf '%s' "$1" | base64 | tr -d '=\n' | tr '/+' '_-'; }
claims=$(b64 '{"email":"coder@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"plus","chatgpt_account_id":"acct-1"}}')
mkacct() { # id kind name email
  mkdir -p "$HACC_HOME/accounts/$1"
  printf '{"id":"%s","kind":"%s","name":"%s","email":"%s","plan":"max"}' "$1" "$2" "$3" "$4" > "$HACC_HOME/accounts/$1/account.json"
}
mkacct aaaa claude work work@example.com
printf '{"claudeAiOauth":{"accessToken":"%s","expiresAt":1000}}' "$SECRET" > "$HACC_HOME/accounts/aaaa/.credentials.json"
mkacct bbbb codex side side@example.com
printf '{"tokens":{"id_token":"x.%s.y","access_token":null}}' "$claims" > "$HACC_HOME/accounts/bbbb/auth.json"

cat > "$T/fake/claude" <<'EOF'
#!/bin/sh
if [ "$1 $2" = "auth login" ]; then
  # Like the real one: the login goes to the store, and the shared oauthAccount is overwritten.
  who=${FAKE_LOGIN_EMAIL:-extra@example.com}
  printf '{"claudeAiOauth":{"accessToken":"%s","expiresAt":1000,"subscriptionType":"max"}}' "$FAKE_TOKEN" > "${CLAUDE_SECURESTORAGE_CONFIG_DIR:-$HOME/.claude}/.credentials.json"
  printf '{"oauthAccount":{"emailAddress":"%s","organizationName":"Extra Org"}}' "$who" > "$HOME/.claude.json"
  [ -n "${FAKE_URL:-}" ] && echo "Visit $FAKE_URL to sign in"
  echo "Login successful"
  exit 0
fi
echo "store=${CLAUDE_SECURESTORAGE_CONFIG_DIR:-none} oauth=${CLAUDE_CODE_OAUTH_TOKEN:-none} args=$*"
EOF
cat > "$T/fake/codex" <<'EOF'
#!/bin/sh
echo "codex home=${CODEX_HOME:-none} args=$*"
EOF
chmod +x "$T/fake/claude" "$T/fake/codex"
export HACC_CLAUDE_BIN=$T/fake/claude HACC_CODEX_BIN=$T/fake/codex
all=$T/all.out
run() { "$BIN" "$@" 2>&1 | tee -a "$all"; }

check "contract names the interface other tools check" '[ "$("$BIN" contract)" = "horch-accounts 1" ]'

# --- listing ---
out=$(run)
check "list shows the unnamed CLI login and both accounts" 'echo "$out" | grep -q "claude  ○ main@example.com" && echo "$out" | grep -q "work" && echo "$out" | grep -q "side"'
check "the login is the default when none is set" 'echo "$out" | grep "○ main@example.com" | grep -q "★"'
check "an expired token is not used, and reads as idle" 'echo "$out" | grep "work" | grep -q "idle: token expired"'

# --- selecting ---
check "use without the hook explains itself" '! "$BIN" use work >/dev/null 2>&1'
run use work --default >/dev/null
check "use --default records the default" 'grep -q "\"claude\": \"work\"" "$HACC_HOME/default.json"'
env_out=$(run env)
check "env exports the account's store dir" 'echo "$env_out" | grep -q "CLAUDE_SECURESTORAGE_CONFIG_DIR=.*accounts/aaaa"'
check "a shell without the hook is told the default does not reach it" '"$BIN" | grep -q "this shell has no hacc hook, so claude here won.t use work. Run hacc doctor"'
check "a shell with the hook is not" '! bash -c "eval \"\$(\"\$0\" init bash)\"; hacc" "$BIN" | grep -q "has no hacc hook"'
check "HACC_CLAUDE=login overrides the default" 'HACC_CLAUDE=login HACC_CLAUDE_ACTIVE=work "$BIN" env | grep -q "^unset CLAUDE_SECURESTORAGE_CONFIG_DIR"'
run use login claude --default >/dev/null
check "use login --default clears it" '[ -z "$("$BIN" env)" ]'

hooked=$(bash -c 'eval "$("$0" init bash)"; hacc use work 2>/dev/null; echo "$CLAUDE_SECURESTORAGE_CONFIG_DIR|$HACC_CLAUDE"' "$BIN" 2>&1)
check "the shell hook switches this shell only" 'echo "$hooked" | grep -q "accounts/aaaa|work" && [ -z "$("$BIN" env)" ]'
# What horch runs in a pane before it starts an agent: whatever the pane inherited, the agent
# gets the account's store, as `hacc pane` and `hacc switch` start it.
e=$(CLAUDE_SECURESTORAGE_CONFIG_DIR=/inherited HACC_CLAUDE_ACTIVE=other "$BIN" env claude work)
want="unset CLAUDE_SECURESTORAGE_CONFIG_DIR HACC_CLAUDE_ACTIVE
export CLAUDE_SECURESTORAGE_CONFIG_DIR='$HACC_HOME/accounts/aaaa'
export HACC_CLAUDE='work'"
check "env KIND NAME prints the exports for that account" '[ "$e" = "$want" ]'
r=$(CLAUDE_SECURESTORAGE_CONFIG_DIR=/inherited sh -c 'eval "$("$0" env claude work)" && "$HACC_CLAUDE_BIN"' "$BIN")
check "a process started after those exports runs on the account" 'echo "$r" | grep -q "store=.*accounts/aaaa "'
want="unset CLAUDE_SECURESTORAGE_CONFIG_DIR HACC_CLAUDE_ACTIVE
export HACC_CLAUDE='login'"
check "env KIND login clears the store" '[ "$("$BIN" env claude login)" = "$want" ]'
check "env KIND NAME refuses unknown names and a missing kind" '! "$BIN" env claude nobody >/dev/null 2>&1 && ! "$BIN" env work >/dev/null 2>&1'
check "use rejects unknown names" '! "$BIN" use nobody --default >/dev/null 2>&1'

# --- running ---
r=$(CLAUDE_CODE_OAUTH_TOKEN=leak "$BIN" run work --continue)
check "run starts claude on the account and drops a token override" 'echo "$r" | grep -q "store=.*accounts/aaaa oauth=none args=--continue"'
r=$("$BIN" run side)
check "run starts codex with the account's home" 'echo "$r" | grep -q "codex home=.*accounts/bbbb"'

# --- codex conversations ---
proj=$T/proj; mkdir -p "$proj"
printf '{"payload":{"id":"0000aaaa-0000-4000-8000-000000000001","cwd":"%s","source":"cli"}}\n' "$proj" > "$HOME/.codex/sessions/2026/12/07/a.jsonl"
sleep 1
printf '{"payload":{"id":"0000aaaa-0000-4000-8000-000000000002","cwd":"%s","source":"cli"}}\n' "$proj" > "$HOME/.codex/sessions/2026/12/07/b.jsonl"
printf '{"payload":{"id":"0000aaaa-0000-4000-8000-000000000003","cwd":"%s","source":"exec"}}\n' "$proj" > "$HOME/.codex/sessions/2026/12/07/c.jsonl"
r=$(cd "$proj" && HACC_DRY_RUN=1 "$BIN" resume codex)
check "resume codex picks the newest interactive session here" 'echo "$r" | grep -q "resume 0000aaaa-0000-4000-8000-000000000002$"'

# --- herdr pane detection ---
# Not a system binary: macOS hides the environment of those from ps -E.
printf '#include <unistd.h>\nint main(void){sleep(30);return 0;}\n' | cc -x c - -o "$T/claude"
CLAUDE_SECURESTORAGE_CONFIG_DIR=$HACC_HOME/accounts/aaaa "$T/claude" &
SLEEPER=$!
"$T/claude" &
ON_LOGIN=$!
cat > "$T/fake/herdr" <<EOF
#!/bin/sh
pid=$SLEEPER
[ "\$4" = w1:p0 ] && pid=$ON_LOGIN
case "\$1 \$2" in
  "pane list") printf '{"result":{"panes":[{"pane_id":"w1:p0","agent":"claude"},{"pane_id":"w1:p1","agent":"claude"}]}}' ;;
  "pane process-info") printf '{"result":{"process_info":{"foreground_processes":[{"pid":'\$pid',"name":"claude","argv0":"claude","cwd":"/"}]}}}' ;;
  "pane report-metadata"|"notification show") echo "\$*" >> "$T/herdr.log" ;;
esac
EOF
chmod +x "$T/fake/herdr"
sleep 0.3
HERDR_BIN_PATH=$T/fake/herdr HERDR_PLUGIN_EVENT_JSON='{"data":{"pane_id":"w1:p1","agent":"claude","agent_status":"working"}}' "$BIN" _hook
HOST=$(hostname | cut -d. -f1)
check "the hook labels a pane with the machine and account it runs on" 'grep -q "w1:p1 --source agent.hacc --token hacc_host=$HOST --token hacc_kind=claude --token hacc_account=work" "$T/herdr.log"'
check "no warning below 80%" 'grep -q "clear-token hacc_warn --clear-token hacc_crit" "$T/herdr.log"'
HERDR_BIN_PATH=$T/fake/herdr HERDR_PLUGIN_EVENT_JSON='{"data":{"pane_id":"w1:p1","agent":"pi"}}' "$BIN" _hook
check "the hook ignores other agents" '[ "$(wc -l < "$T/herdr.log")" -eq 1 ]'
b=$(HERDR_BIN_PATH=$T/fake/herdr HERDR_PANE_ID=w1:p1 "$BIN" bar)
check "bar shows each account's fullest limit" 'echo "$b" | grep -q "^\\[claude\\] ○ main@example.com ? · work ?  \\[codex\\] side ?$"'

# --- a pane whose agent is not signed in ---
# w1:p0 runs on the CLI login with none of the hook's variables: its shell skipped the hook.
hook() { HERDR_BIN_PATH=$T/fake/herdr HERDR_PLUGIN_EVENT_JSON="{\"data\":{\"pane_id\":\"$1\",\"agent\":\"claude\",\"agent_status\":\"idle\"}}" "$BIN" _hook; }
run use work --default >/dev/null
: > "$T/herdr.log"
hook w1:p0
check "a pane signed in on a login other than the default is left alone" 'grep "w1:p0 " "$T/herdr.log" | grep -q "hacc_account=○ main@example.com --clear-token hacc_problem" && ! grep -q "^notification show" "$T/herdr.log"'
mv "$HOME/.claude/.credentials.json" "$T/creds.keep"
hook w1:p0
check "a pane whose agent is not signed in is marked" 'grep "^pane report-metadata w1:p0 " "$T/herdr.log" | tail -1 | grep -q "hacc_account=⚠ ○ main@example.com --token hacc_problem=not signed in --"'
check "the person is told once, with an account that works" '[ "$(grep -c "^notification show" "$T/herdr.log")" -eq 1 ] && grep "^notification show" "$T/herdr.log" | grep -q "claude is not signed in (w1:p0) --body Fix: hacc switch claude work --pane w1:p0"'
hook w1:p0
check "and not again for the same agent" '[ "$(grep -c "^notification show" "$T/herdr.log")" -eq 1 ]'
hook w1:p1
check "a pane on its account is not marked" 'grep "w1:p1 " "$T/herdr.log" | grep -q "hacc_account=work --clear-token hacc_problem"'
mv "$T/creds.keep" "$HOME/.claude/.credentials.json"
run use login claude --default >/dev/null

# --- adopting the CLI's own login ---
run adopt claude main >/dev/null
out=$(run)
check "adopt names the CLI login" 'echo "$out" | grep -q "^claude  main" && ! echo "$out" | grep -q "○ main@example.com"'
check "adopt relabels the panes already running on that login" 'grep -q "w1:p0 .*hacc_account=main" "$T/herdr.log"'
check "adopting twice is refused" '! "$BIN" adopt claude again >/dev/null 2>&1'
check "an adopted account selects the CLI login" 'HACC_CLAUDE=main "$BIN" env | grep -q "^unset CLAUDE_SECURESTORAGE_CONFIG_DIR" && HACC_CLAUDE=main "$BIN" env | grep -q "HACC_CLAUDE_ACTIVE=.main."'
r=$(CLAUDE_SECURESTORAGE_CONFIG_DIR=/elsewhere "$BIN" run main)
check "run on an adopted account uses the CLI login" 'echo "$r" | grep -q "store=none"'
cp "$HOME/.claude.json" "$T/claude.json.keep"
printf '{"oauthAccount":{"emailAddress":"other@example.com"}}' > "$HOME/.claude.json"
check "an adopted name is refused once the CLI is logged in to someone else" '! "$BIN" run main >/dev/null 2>&1'
cp "$T/claude.json.keep" "$HOME/.claude.json"

# --- one name for a claude and a codex account ---
run rename side work >/dev/null
check "a name can be both a claude and a codex account" '"$BIN" | grep -q "^codex   work"'
check "an ambiguous name needs the CLI" '! "$BIN" run work >/dev/null 2>&1 && "$BIN" run codex work | grep -q "codex home=.*accounts/bbbb"'
run use work --default >/dev/null
check "use NAME switches every CLI with that name" 'grep -q "\"claude\": \"work\"" "$HACC_HOME/default.json" && grep -q "\"codex\": \"work\"" "$HACC_HOME/default.json"'

# --- rename and remove ---
run rename claude work job >/dev/null
check "rename relabels the panes already running on it" 'grep -q "w1:p1 .*hacc_account=job" "$T/herdr.log"'
check "rename keeps the machine on the panes it relabels" 'grep "w1:p1 .*hacc_account=job" "$T/herdr.log" | grep -q "hacc_host=$HOST "'
check "rename keeps the default pointing at it" 'grep -q "\"claude\": \"job\"" "$HACC_HOME/default.json"'
e=$(HACC_CLAUDE=work CLAUDE_SECURESTORAGE_CONFIG_DIR=/kept "$BIN" env 2>"$T/env.err")
check "a shell on a renamed name is warned and left as it is" '! echo "$e" | grep -q CLAUDE_SECURESTORAGE_CONFIG_DIR && grep -q "no longer exists" "$T/env.err"'
check "rename refuses a name taken in the same CLI" '! "$BIN" rename job main >/dev/null 2>&1'
check "names are checked" '! "$BIN" rename job "a b" >/dev/null 2>&1 && ! "$BIN" rename job login >/dev/null 2>&1 && ! "$BIN" rename job codex >/dev/null 2>&1'
run rm job >/dev/null
check "rm deletes the account and clears the default" '[ ! -d "$HACC_HOME/accounts/aaaa" ] && ! grep -q job "$HACC_HOME/default.json"'
run rm main >/dev/null
check "rm on an adopted account puts the email back on its panes" '[ "$(grep "w1:p0 " "$T/herdr.log" | tail -1 | grep -c "hacc_account=○ main@example.com")" -eq 1 ]'
check "rm on an adopted account keeps the login" '[ -f "$HOME/.claude/.credentials.json" ] && "$BIN" | grep -q "○ main@example.com"'
check "rm refuses the CLI login keyword" '! "$BIN" rm login >/dev/null 2>&1'

# --- signing in ---
export FAKE_TOKEN=$SECRET
run add claude --name extra >/dev/null
check "add logs a new account into its own store" '[ -f "$(dirname "$(grep -l "\"extra\"" "$HACC_HOME"/accounts/*/account.json)")/.credentials.json" ] && "$BIN" | grep -q "^claude  extra .*extra@example.com"'
check "add puts the main login's identity back" 'grep -q main@example.com "$HOME/.claude.json"'
n=$(ls "$HACC_HOME/accounts" | wc -l)
mkdir "$HACC_HOME/accounts/deadbeef0000"
out=$(run add claude 2>&1)
check "add clears the empty directory a killed login left" '[ ! -e "$HACC_HOME/accounts/deadbeef0000" ]'
check "add refuses an account that is already here, and leaves nothing behind" 'echo "$out" | grep -q "extra@example.com is already here as .extra." && [ "$(ls "$HACC_HOME/accounts" | wc -l)" = "$n" ]'
FAKE_LOGIN_EMAIL=moved@example.com run login extra >/dev/null 2>&1
check "login signs an account in again, in place" '"$BIN" | grep -q "^claude  extra .*moved@example.com" && grep -q main@example.com "$HOME/.claude.json"'

# --- the CLI's own login, when it is an account already listed ---
mkacct cccc claude same main@example.com
check "an unnamed login of a listed account is shown while new shells use it" '"$BIN" | grep -q "○ main@example.com"'
run use claude same --default >/dev/null
check "it is not shown twice once another account is the default" '! "$BIN" | grep -q "○ main@example.com"'
run use claude login --default >/dev/null
rm -rf "$HACC_HOME/accounts/cccc"

# --- doctor ---
printf '. "$HOME/.cargo/env"\nexport SECRET_THING=%s\ncommand -v hacc >/dev/null && eval "$(hacc init zsh)"\n' "$SECRET" > "$HOME/.zshenv"
out=$("$BIN" doctor 2>&1); rc=$?
check "doctor finds a hook line that depends on PATH, and says what to write instead" 'echo "$out" | grep -q "~/.zshenv:3 finds hacc through PATH" && echo "$out" | grep -qF "[ -x \"\$HOME/.local/bin/hacc\" ] && eval \"\$(\"\$HOME/.local/bin/hacc\" init zsh)\"" && [ $rc -ne 0 ]'
check "doctor never prints a dotfile's other lines" '! echo "$out" | grep -q "SECRET_THING\|$SECRET"'
check "doctor says when this shell has no hook" 'echo "$out" | grep -q "this shell has no hacc hook"'
printf '[ -x "$HOME/.local/bin/hacc" ] && eval "$("$HOME/.local/bin/hacc" init zsh)"\n' > "$HOME/.zshenv"
check "an absolute hook line passes" '! "$BIN" doctor 2>&1 | grep -q "finds hacc through PATH"'
check "doctor names each account and whether its login can be read here" '"$BIN" doctor 2>&1 | grep -q "✓ claude extra: signed in"'
rm "$HOME/.zshenv"

# --- a login kept in the Keychain and in a file (macOS) ---
if [ "$(uname)" = Darwin ]; then
  xdir=$(dirname "$(grep -l '"extra"' "$HACC_HOME"/accounts/*/account.json)")
  svc="Claude Code-credentials-$(printf %s "$xdir" | shasum -a 256 | cut -c1-8)"
  cat > "$T/fake/security" <<EOF
#!/bin/sh
# Only the extra account has a Keychain item, written on Dec 17; FAKE_KC_LOCKED locks the Keychain.
case "\$1" in
  show-keychain-info) [ -n "\${FAKE_KC_LOCKED:-}" ] && exit 36; [ -n "\${FAKE_KC_MISSING:-}" ] && exit 37; exit 0 ;;
  find-generic-password|delete-generic-password)
    [ "\$3" = "$svc" ] || exit 44
    if [ "\$1" = delete-generic-password ]; then echo "delete \$3" >> "$T/security.log"; exit 0; fi
    case " \$* " in
      *" -w "*) [ -n "\${FAKE_KC_LOCKED:-}" ] && exit 36; printf '{"claudeAiOauth":{"accessToken":"kc","expiresAt":500}}\n' ;;
      *) printf '    "mdat"<timedate>=0x00  "20261217102806Z\\000"\n' ;;
    esac ;;
esac
EOF
  chmod +x "$T/fake/security"
  export HACC_SECURITY_BIN=$T/fake/security
  out=$("$BIN" doctor 2>&1)
  check "doctor finds a login kept twice and says which copy is older" 'echo "$out" | grep -q "claude extra: kept twice, in the Keychain (Dec 17) and in a file (" && echo "$out" | grep -q "the Keychain copy is older"'
  "$BIN" doctor --fix >/dev/null 2>&1
  check "doctor --fix removes the older copy" 'grep -qF "delete $svc" "$T/security.log" && [ -f "$xdir/.credentials.json" ]'
  out=$(FAKE_KC_LOCKED=1 "$BIN" 2>&1)
  check "the list says when the Keychain is locked for this session" 'echo "$out" | grep -q "the macOS Keychain is locked for this session"'
  check "doctor says it too" 'FAKE_KC_LOCKED=1 "$BIN" doctor 2>&1 | grep -q "the macOS Keychain is locked for this session"'
  check "a Keychain that fails for another reason is not called locked" '! FAKE_KC_MISSING=1 "$BIN" 2>&1 | grep -q "Keychain is locked"'
  unset HACC_SECURITY_BIN
fi

# --- another machine ---
# ssh is a stand-in that runs the command here, as a machine with a home and accounts of its own.
mkdir -p "$T/far/home" "$T/farbin"
printf '{"oauthAccount":{"emailAddress":"far@example.com"}}' > "$T/far/home/.claude.json"
cat > "$T/farbin/ssh" <<EOF
#!/bin/sh
for last; do :; done
HOME=$T/far/home HACC_HOME=$T/far/data SSH_CONNECTION=x exec sh -c "\$last"
EOF
cat > "$T/fake/herdr-machines" <<'EOF'
#!/bin/sh
[ "$1 $2" = "machine list" ] && printf '[{"id":"1","label":"far","target":"far-host","enabled":true},{"id":"2","label":"off","target":"off-host","enabled":false}]'
EOF
chmod +x "$T/farbin/ssh" "$T/fake/herdr-machines"
far() { (unset SSH_CONNECTION SSH_TTY HERDR_ENV; PATH="$T/farbin:$PATH" HERDR_BIN_PATH=$T/fake/herdr-machines HACC_REMOTE_BIN=$BIN HACC_NO_DESKTOP=1 "$BIN" "$@" 2>&1) | tee -a "$all"; }
n=$(ls "$HACC_HOME/accounts" | wc -l)
out=$( (sleep 2) | FAKE_TOKEN=tok-far FAKE_LOGIN_EMAIL=far-new@example.com FAKE_URL="https://signin.example/far?code=1" far add claude --name roam --on far)
check "add --on signs in on the other machine, and adds nothing here" 'grep -q "\"name\": *\"roam\"" "$T"/far/data/accounts/*/account.json && [ "$(ls "$HACC_HOME/accounts" | wc -l)" = "$n" ]'
check "the URL from the other machine is handed to this one's browser and clipboard" 'echo "$out" | grep -q "sign-in URL is on your clipboard" && ! echo "$out" | grep -q "hacc-url"'
out=$(far add claude --on nowhere)
check "add --on names a machine herdr does not know" 'echo "$out" | grep -q "no machine called nowhere"'
out=$(far add claude --on off)
check "a machine switched off in herdr is not used" 'echo "$out" | grep -q "no machine called off"'
out=$(HOME=$T/far/home HACC_HOME=$T/far/data "$BIN" usage --json)
check "usage --json says whose login a row is" 'echo "$out" | grep -q "\"email\":\"far-new@example.com\"" && echo "$out" | grep -q "\"named\":true"'

# --- switching a running pane ---
# Orphaned on purpose, so it is reaped when it exits (as a pane's shell reaps its agent).
(CLAUDE_SECURESTORAGE_CONFIG_DIR=$(dirname "$(grep -l '"extra"' "$HACC_HOME"/accounts/*/account.json)") "$T/claude" & echo $! > "$T/agent.pid")
AGENT=$(cat "$T/agent.pid")
mkdir -p "$HOME/.claude/sessions"
printf '{"pid":%s,"sessionId":"0123abcd-0000-4000-8000-00000000beef"}' "$AGENT" > "$HOME/.claude/sessions/$AGENT.json"
mkdir -p "$HOME/.claude/projects/-proj" && : > "$HOME/.claude/projects/-proj/0123abcd-0000-4000-8000-00000000beef.jsonl"
cat > "$T/fake/herdr2" <<EOF
#!/bin/sh
case "\$1 \$2" in
  "pane process-info") kill -0 $AGENT 2>/dev/null && printf '{"result":{"process_info":{"foreground_processes":[{"pid":$AGENT,"name":"claude","argv0":"claude","argv":["claude","--dangerously-skip-permissions","--permission-mode=plan","--resume","stale"],"cwd":"/"}]}}}' || printf '{"result":{"process_info":{"foreground_processes":[]}}}' ;;
  "pane get") printf '{"result":{"pane":{"agent_status":"%s"}}}' "\$(cat "$T/status")" ;;
  "pane send-keys") kill -TERM $AGENT 2>/dev/null ;;  # background jobs ignore SIGINT
  "pane run") shift 3; echo "\$*" >> "$T/run.log" ;;
esac
EOF
chmod +x "$T/fake/herdr2"
sleep 0.3
echo working > "$T/status"
check "switch refuses a working agent without --force" '! HERDR_BIN_PATH=$T/fake/herdr2 "$BIN" switch claude login --pane w1:p2 >/dev/null 2>&1 && kill -0 $AGENT'
echo idle > "$T/status"
HERDR_BIN_PATH=$T/fake/herdr2 "$BIN" switch claude login --pane w1:p2 >/dev/null 2>&1
check "switch restarts the agent on the account, same conversation" '! kill -0 $AGENT 2>/dev/null && grep -q "env -u CLAUDE_SECURESTORAGE_CONFIG_DIR -u HACC_CLAUDE_ACTIVE HACC_CLAUDE=.login. claude .*--resume 0123abcd-0000-4000-8000-00000000beef" "$T/run.log"'
check "switch keeps the permission mode the agent was started with" 'grep -q "claude --dangerously-skip-permissions --permission-mode=plan --resume 0123abcd-0000-4000-8000-00000000beef$" "$T/run.log"'

# --- doctor lists panes whose agent is not signed in ---
(cd / && "$T/claude" & echo $! > "$T/stray.pid")
STRAY=$(cat "$T/stray.pid")
cat > "$T/fake/herdr4" <<EOF
#!/bin/sh
case "\$1 \$2" in
  "pane list") printf '{"result":{"panes":[{"pane_id":"w1:p3","agent":"claude"}]}}' ;;
  "pane process-info") kill -0 $STRAY 2>/dev/null && printf '{"result":{"process_info":{"foreground_processes":[{"pid":$STRAY,"name":"claude","argv0":"claude","argv":["claude"],"cwd":"/"}]}}}' || printf '{"result":{"process_info":{"foreground_processes":[]}}}' ;;
esac
EOF
chmod +x "$T/fake/herdr4"
sleep 0.3
run use claude extra --default >/dev/null
check "doctor does not list a pane that is signed in" '! HERDR_BIN_PATH=$T/fake/herdr4 "$BIN" doctor 2>&1 | grep -q "pane w1:p3"'
mv "$HOME/.claude/.credentials.json" "$T/creds.keep"
out=$(HERDR_BIN_PATH=$T/fake/herdr4 "$BIN" doctor 2>&1)
mv "$T/creds.keep" "$HOME/.claude/.credentials.json"
check "doctor lists a pane whose agent is not signed in, with the command that fixes it" 'echo "$out" | grep -q "⚠ pane w1:p3: claude is not signed in. Fix: hacc switch claude extra --pane w1:p3"'
run use claude login --default >/dev/null

# --- opening a pane beside an agent ---
cat > "$T/fake/herdr3" <<EOF
#!/bin/sh
case "\$1 \$2" in
  "pane process-info") printf '{"result":{"process_info":{"foreground_processes":[{"pid":1,"name":"%s","argv0":"%s","argv":["%s","%s"],"cwd":"/"}]}}}' "\$BESIDE" "\$BESIDE" "\$BESIDE" "\$BESIDE_FLAG" ;;
  "pane split") printf '{"result":{"pane":{"pane_id":"w1:p9"}}}' ;;
  "pane read") printf '%s\n' "\${SCREEN:-}" ;;
  "pane run") shift 3; echo "\$*" >> "$T/open.log" ;;
esac
EOF
chmod +x "$T/fake/herdr3"
BESIDE=claude BESIDE_FLAG=--dangerously-skip-permissions HERDR_PANE_ID=w1:p2 HERDR_BIN_PATH=$T/fake/herdr3 "$BIN" pane claude login >/dev/null 2>&1
check "pane keeps the permission mode of the agent beside it" 'grep -q "claude --dangerously-skip-permissions --continue || claude --dangerously-skip-permissions.$" "$T/open.log"'
BESIDE=codex BESIDE_FLAG=--dangerously-bypass-approvals-and-sandbox HERDR_PANE_ID=w1:p2 HERDR_BIN_PATH=$T/fake/herdr3 "$BIN" pane codex login >/dev/null 2>&1
check "pane keeps a codex agent's mode too" 'grep -q "resume codex --dangerously-bypass-approvals-and-sandbox || codex --dangerously-bypass-approvals-and-sandbox" "$T/open.log"'
: > "$T/open.log"
BESIDE=codex BESIDE_FLAG=--dangerously-bypass-approvals-and-sandbox HERDR_PANE_ID=w1:p2 HERDR_BIN_PATH=$T/fake/herdr3 "$BIN" pane claude login >/dev/null 2>&1
check "pane takes no mode from another CLI" 'grep -q "claude --continue || claude.$" "$T/open.log"'
: > "$T/open.log"
SCREEN='  ⏵⏵ auto mode on (shift+tab to cycle)' BESIDE=claude BESIDE_FLAG=--dangerously-skip-permissions HERDR_PANE_ID=w1:p2 HERDR_BIN_PATH=$T/fake/herdr3 "$BIN" pane claude login >/dev/null 2>&1
check "pane follows a mode the agent changed after it started" 'grep -q "claude --allow-dangerously-skip-permissions --permission-mode auto --continue || " "$T/open.log"'

# --- reading usage (a stand-in curl; no network) ---
# A separate store with one account whose token is still valid.
U=$T/usage-home && mkdir -p "$U/accounts/cccc"
printf '{"id":"cccc","kind":"claude","name":"live","email":"live@example.com"}' > "$U/accounts/cccc/account.json"
printf '{"claudeAiOauth":{"accessToken":"%s","expiresAt":99999999999999}}' "$SECRET" > "$U/accounts/cccc/.credentials.json"
cat > "$T/fake/curl" <<EOF
#!/bin/sh
cat > /dev/null                                  # headers, token included, come on stdin
echo "\$*" >> "$T/curl.args"; echo call >> "$T/curl.log"
case "\$(cat "$T/curl.mode")" in
  slow) sleep 3; printf '{"limits":[{"group":"weekly","percent":40,"resets_at":"2099-01-01T00:00:00Z"}]}\n200 ' ;;
  ok) printf '{"limits":[{"group":"weekly","percent":40,"resets_at":"2099-01-01T00:00:00Z"}]}\n200 ' ;;
  busy) printf '{}\n429 1200' ;;
esac
EOF
chmod +x "$T/fake/curl"
calls() { [ -f "$T/curl.log" ] && wc -l < "$T/curl.log" | tr -d ' ' || echo 0; }
ucache=$U/usage/cccc.json
(
  export HACC_HOME=$U PATH=$T/fake:$PATH
  echo slow > "$T/curl.mode"
  start=$(date +%s); b=$("$BIN" bar); took=$(( $(date +%s) - start ))
  check "the tab bar never waits for the network" '[ "$took" -le 1 ] && echo "$b" | grep -q "live ?"'
  sleep 4
  check "a background read fills the cache for the next tab bar" '"$BIN" bar | grep -q "live 40%"'

  before=$(calls)
  "$BIN" usage --json > "$T/usage.json"
  check "usage --json reads the cache, not the network" '[ "$(calls)" -eq "$before" ]'
  check "usage --json gives each account's limits with absolute reset times" 'python3 - "$T/usage.json" <<"PY"
import json, sys
rows = {r["name"]: r for r in json.load(open(sys.argv[1]))}
live, login = rows["live"], rows["login"]
assert all(set(r) >= {"kind", "name", "default", "windows", "read_at", "error"} for r in rows.values()), rows
assert live["kind"] == "claude" and live["default"] is False and live["error"] is None and live["read_at"] > 0, live
assert live["windows"] == [{"label": "wk", "percent": 40.0, "resets_at": 4070908800}], live
assert login["default"] is True and login["windows"] == [] and login["error"].startswith("idle"), login
PY'
  check "usage NAME --json keeps only that account" '[ "$("$BIN" usage live --json | python3 -c "import json,sys; print(*[r[\"name\"] for r in json.load(sys.stdin)])")" = live ]'

  before=$(calls)
  for _ in 1 2 3 4; do "$BIN" usage --refresh >/dev/null & done; wait
  check "one read per account at a time" '[ $(( $(calls) - before )) -eq 1 ]'

  echo busy > "$T/curl.mode"; before=$(calls)
  "$BIN" usage --refresh >/dev/null
  check "a refused read keeps the last numbers" '"$BIN" bar | grep -q "live 40%"'
  check "usage --json shows the kept numbers with the error" '"$BIN" usage live --json | python3 -c "import json,sys; r=json.load(sys.stdin)[0]; sys.exit(0 if r[\"error\"].startswith(\"rate limited\") and r[\"windows\"][0][\"percent\"] == 40 else 1)"'
  check "a refused read waits as long as the server asks" 'python3 -c "import json,sys,time; d=json.load(open(sys.argv[1])); sys.exit(0 if d[\"retry_after\"] - time.time() > 1100 else 1)" "$ucache"'
  "$BIN" usage --refresh >/dev/null; "$BIN" bar >/dev/null; sleep 1
  check "nothing asks again while waiting, even when forced" '[ $(( $(calls) - before )) -eq 1 ]'

  python3 -c "import json,sys; f=sys.argv[1]; d=json.load(open(f)); d[\"windows\"][0][\"resets_at\"]=1; json.dump(d,open(f,\"w\"))" "$ucache"
  check "a limit past its reset time shows 0%" '"$BIN" bar | grep -q "live 0%"'
  check "the token goes to curl on stdin, never in its arguments" '! grep -q "$SECRET" "$T/curl.args"'
) | tee "$T/usage.out"
pass=$((pass + $(grep -c '^PASS' "$T/usage.out"))); fail=$((fail + $(grep -c '^FAIL' "$T/usage.out")))

# --- retro ---
events=$HACC_HOME/events.jsonl
check "retro is off by default and nothing was recorded" '[ ! -e "$events" ] && "$BIN" retro | grep -q "^retro is off"'
"$BIN" retro on > /dev/null
"$BIN" env claude extra > /dev/null
"$BIN" env codex work > /dev/null
check "retro on records an agent start by kind and account name" '[ "$(wc -l < "$events" | tr -d " ")" = 2 ] && head -1 "$events" | grep -q "\"account\":\"extra\".*\"cmd\":\"env\".*\"kind\":\"claude\".*\"result\":\"ok\""'
check "retro records hold no email, path or token" '! grep -q "example.com\|$HACC_HOME\|$SECRET" "$events"'
check "the retro record is private" '[ "$(ls -l "$events" | cut -c1-10)" = "-rw-------" ]'
check "retro summarises starts per account" '"$BIN" retro | grep -Eq "^  claude  extra +1 +0 +0 +0 "'
check "retro --json gives the events, and --since bounds them" '"$BIN" retro --json | grep -q "\"on\":true" && [ "$("$BIN" retro --json --since 4000000000)" = "{\"events\":[],\"on\":true}" ]'
"$BIN" retro off > /dev/null
"$BIN" env claude extra > /dev/null
check "retro off records nothing more" '[ "$(wc -l < "$events" | tr -d " ")" = 2 ]'

# --- who the CLI's own login is ---
# Claude writes the account it runs on into the shared oauthAccount, also when it runs on an
# account's own store. Only the login's own credentials say whose the CLI login is.
whohome() { # dir: a home whose CLI login is main (u-main), and an account work (u-work)
  mkdir -p "$1/home/.claude" "$1/data/accounts/dddd"
  printf '{"claudeAiOauth":{"accessToken":"a","expiresAt":1000,"accountUuid":"u-main"}}' > "$1/home/.claude/.credentials.json"
  printf '{"oauthAccount":{"emailAddress":"main@example.com","accountUuid":"u-main"}}' > "$1/home/.claude.json"
  printf '{"id":"dddd","kind":"claude","name":"work","email":"work@example.com"}' > "$1/data/accounts/dddd/account.json"
  printf '{"claudeAiOauth":{"accessToken":"b","expiresAt":1000,"accountUuid":"u-work"}}' > "$1/data/accounts/dddd/.credentials.json"
}
ranon() { printf '{"oauthAccount":{"emailAddress":"work@example.com","accountUuid":"u-work"}}' > "$1/home/.claude.json"; }
whohome "$T/who1"
w1() { HOME=$T/who1/home HACC_HOME=$T/who1/data "$BIN" "$@"; }
check "the CLI login is who the shared identity says while the two agree" 'w1 | grep -q "○ main@example.com"'
ranon "$T/who1"
check "after another account's process wrote the shared identity, the CLI login is still who it was" 'w1 | grep -q "○ main@example.com" && ! w1 | grep -q "○ work@example.com"'
whohome "$T/who2"; ranon "$T/who2"
w2() { HOME=$T/who2/home HACC_HOME=$T/who2/data "$BIN" "$@"; }
check "a CLI login nobody has seen named is not given another account's name" '! w2 | grep -q "○ work@example.com"'
"$T/claude" & NOBODY=$!
cat > "$T/fake/herdr5" <<EOF
#!/bin/sh
case "\$1 \$2" in
  "pane process-info") printf '{"result":{"process_info":{"foreground_processes":[{"pid":$NOBODY,"name":"claude","argv0":"claude","cwd":"/"}]}}}' ;;
  "pane report-metadata") echo "\$*" >> "$T/who.log" ;;
esac
EOF
chmod +x "$T/fake/herdr5"
sleep 0.3
HERDR_BIN_PATH=$T/fake/herdr5 HERDR_PLUGIN_EVENT_JSON='{"data":{"pane_id":"w1:p7","agent":"claude","agent_status":"idle"}}' w2 _hook
check "its panes say the owner is unknown instead of keeping an old name" 'grep -q "w1:p7 .*--token hacc_account=○ ? " "$T/who.log"'
whohome "$T/who3"; ranon "$T/who3"; rm "$T/who3/home/.claude/.credentials.json"
check "nor is a CLI login that cannot be read here" '! HOME=$T/who3/home HACC_HOME=$T/who3/data "$BIN" | grep -q "○ work@example.com"'

# --- an agent never starts without a login it can read ---
P=$T/pf
mkdir -p "$P/home/.claude" "$P/home/.codex" "$P/bin"
ln -s "$T/fake/claude" "$P/bin/claude"
ln -s "$T/fake/codex" "$P/bin/codex"
printf '#!/bin/sh\nexit 44\n' > "$P/nosec"
chmod +x "$P/nosec"
(
  HACC_HOME=$P/data
  mkacct p1 claude work work@example.com
  printf '{"claudeAiOauth":{"accessToken":"%s","expiresAt":1000}}' "$SECRET" > "$HACC_HOME/accounts/p1/.credentials.json"
  mkacct p2 claude gone gone@example.com
  mkacct p3 codex side side@example.com
  printf '{"tokens":{"id_token":"x.%s.y"}}' "$claims" > "$HACC_HOME/accounts/p3/auth.json"
)
pf() { # bash with the hook, on a home whose CLI logins are empty and whose Keychain has nothing
  env HOME="$P/home" HACC_HOME="${PF_DATA:-$P/data}" HACC_SECURITY_BIN="$P/nosec" PATH="$P/bin:$PATH" \
    bash -c "eval \"\$(${PF_INIT:-\"\$0\" init bash})\"; $1" "$BIN" 2>&1
}
out=$(pf 'hacc use work >/dev/null; claude hi; echo "rc=$?"')
check "an account whose login can be read starts as before" 'echo "$out" | grep -q "store=.*accounts/p1 .*args=hi" && echo "$out" | grep -q "rc=0"'
out=$(pf 'export CLAUDE_SECURESTORAGE_CONFIG_DIR=$HACC_HOME/accounts/p2; claude hi; echo "rc=$?"')
check "an account whose login cannot be read does not start, and says how to fix it" '! echo "$out" | grep -q "store=" && echo "$out" | grep -q "hacc login claude gone" && echo "$out" | grep -q "rc=3"'
check "it also says how to start anyway" 'echo "$out" | grep -q "command claude"'
out=$(pf 'export CLAUDE_SECURESTORAGE_CONFIG_DIR=$HACC_HOME/accounts/p2; claude --version; claude auth login; claude mcp list')
check "commands that start no agent are never stopped" '[ "$(echo "$out" | grep -c "store=")" -eq 2 ] && echo "$out" | grep -q "Login successful"'
rm -f "$P/data/accounts/p2/.credentials.json"
out=$(pf 'claude; echo "rc=$?"')
check "the CLI login it cannot read does not start, and an account that works is offered" '! echo "$out" | grep -q "store=" && echo "$out" | grep -q "hacc use claude work" && echo "$out" | grep -q "rc=3"'
out=$(pf 'export ANTHROPIC_API_KEY=k; claude')
check "a login given in the environment is left to the CLI" 'echo "$out" | grep -q "store=none"'
out=$(pf 'codex; echo "rc=$?"; codex login --help')
check "codex is held to the same rule" 'echo "$out" | grep -q "hacc use codex side" && echo "$out" | grep -q "rc=3" && echo "$out" | grep -q "args=login --help"'
out=$(PF_DATA=$P/empty pf 'claude')
check "with no account in hacc, the CLI is left to sign in on its own" 'echo "$out" | grep -q "store=none"'
out=$(PF_INIT='"$0" init bash | sed "s#$0#/nonexistent/hacc#g"' pf 'claude 2>/dev/null')
check "a hacc that cannot run never stops the agent" 'echo "$out" | grep -q "store=none"'
if command -v zsh >/dev/null; then
  printf 'alias claude="claude --flag"\neval "$("$1" init zsh)"\nhacc use work >/dev/null\nclaude\n' > "$P/z.zsh"
  out=$(env HOME="$P/home" HACC_HOME="$P/data" HACC_SECURITY_BIN="$P/nosec" PATH="$P/bin:$PATH" zsh -f "$P/z.zsh" "$BIN" 2>&1)
  check "in zsh, an alias for claude still goes through the check" 'echo "$out" | grep -q "store=.*accounts/p1 .*args=--flag" && ! echo "$out" | grep -qi "error\|alias"'
fi

# --- privacy ---
perms=$(find "$HACC_HOME" -maxdepth 1 -type d -perm -005 | wc -l | tr -d ' ')
check "the data dir is private" '[ "$perms" -eq 0 ] && [ "$(find "$HACC_HOME/usage" -type f -perm -004 | wc -l | tr -d " ")" -eq 0 ]'
check "no token ever reaches the output or the cache" '! grep -rq "$SECRET" "$all" "$HACC_HOME/usage" "$HACC_HOME/default.json"'

echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
