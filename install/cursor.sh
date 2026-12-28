#!/usr/bin/env bash
# Install marmot-agent with Cursor's agent, driven over ACP by the core (D-080). The Cursor CLI must
# already be installed and signed in. Run with --help for the options. The shared part is in lib.sh.
set -euo pipefail
# shellcheck source=lib.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

HARNESS=cursor
HARNESS_TITLE=Cursor
HARNESS_KIND=builtin
HARNESS_OPTIONS=""
HARNESS_SUPPORT=""

harness_check() {
    CURSOR=$(harness_program cursor-agent) || {
        CURSOR=cursor-agent
        missing "the Cursor CLI (cursor-agent)" "Install it (https://cursor.com/cli), sign in with: cursor-agent login," \
            "then run this again."
    }
}

harness_prepare() { :; }

# Cursor opens only folders that it trusts (2026.11.22 did not ask yet, 2026.12.23 does). With --trust it trusts the
# folder it is started in, with what is in it: the work folder the person names here (D-248).
harness_settings() {
    say "[acp]"
    say "name = \"cursor\""
    say "# With --trust, Cursor trusts the folder in cwd, and what is in it, without asking. It remembers that, also when"
    say "# --trust is taken out again. Open any other folder in Cursor once."
    say "command = [$(toml_str "$CURSOR"), \"--trust\", \"acp\"]"
    say "cwd = $(toml_str "$CWD")"
}

# An agent from before keeps its settings, which start Cursor without --trust.
harness_summary() {
    if [ -f "$MA_SETTINGS" ] && ! grep -q '^[^#]*"--trust"' "$MA_SETTINGS"; then
        say ""
        say "Cursor now opens only folders that it trusts. If this agent answers \"Workspace Trust Required\", put \"--trust\""
        say "before \"acp\" in the \"command\" of its settings, and start it again: Cursor then trusts its work folder."
    fi
}

# One line about the harness for the welcome the agent sends its owner (write_welcome).
harness_note() {
    say "Cursor asks here when its own settings say to."
}

main "$@"
