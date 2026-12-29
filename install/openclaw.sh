#!/usr/bin/env bash
# Install marmot-agent with OpenClaw. OpenClaw must already be installed, as `openclaw` on your PATH, and
# set up (openclaw onboard) with its model (D-102). The core runs as a service and serves its socket; the
# Marmot channel plugin, built here from packages/openclaw, is installed into your OpenClaw with its own
# plugin commands, and connects to that socket from inside your OpenClaw gateway. Of your OpenClaw's
# settings it changes only the marmot channel, whom OpenClaw takes for its owner and whose commands it
# takes on Marmot, that its nightly memory leaves Marmot out and, if they are off, which approvals are
# forwarded to a chat; a copy of the settings is kept first, and --uninstall takes out what it added, all
# but what keeps the chats out of the memory. Run with --help for the options. The shared part is in lib.sh.
set -euo pipefail
# shellcheck source=lib.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

HARNESS=openclaw
HARNESS_TITLE=OpenClaw
HARNESS_KIND=plugin
HARNESS_OPTIONS="replace-plugin"
HARNESS_SUPPORT="packages/openclaw"
# shellcheck disable=SC2034 # read by lib.sh
CONNECTOR_TRACK=openclaw
# The plugin needs this release or later (packages/openclaw/package.json, openclaw.install.minHostVersion).
OPENCLAW_LEAST=2026.11.5
OPENCLAW_HOW="Install or update it (https://docs.openclaw.ai), set it up with: openclaw onboard, then run this again."
OUR_PACKAGE=marmot-agent-openclaw
CLAWHUB_PACKAGE=@marmot-protocol/marmot-agent-openclaw
CLAWHUB_SOCKET_PROTOCOL="marmot.agent-control.v3"
# Which approvals OpenClaw forwards to the chat they came from, when it forwards none: those of a Marmot
# chat, whose session keys hold ":marmot:", and no others. Without forwarding, an approval waits unseen
# (docs/reference/openclaw-messages.md).
OUR_APPROVALS='{"enabled":true,"mode":"session","sessionFilter":[":marmot:"]}'
# The id our plugin gives the owner in their own two-person chat, and nowhere else (D-224; OWNER in
# packages/openclaw/src/scope.ts).
OUR_OWNER="owner-in-own-chat"
# The messengers whose chats OpenClaw's nightly sweep leaves out, which takes words from chats into the
# agent's memory.
LEFT_OUT=plugins.entries.memory-core.config.memoryPolicy.excludeSessions.channels
# The settings our plugin's channel takes (packages/openclaw/openclaw.plugin.json); OpenClaw refuses any
# other in channels.marmot while our plugin is in.
OUR_CHANNEL_KEYS="enabled home"

harness_check() {
    # What harness_connect reads, also when a dry run goes on without OpenClaw.
    OLD_PLUGIN="" OUR_FOLDER="" CHANNEL_HOME="" OPENCLAW_FOUND=0 OWNER_LISTED=0 CLAWHUB_PLUGIN=0
    choose_files_from ""
    need_node
    OPENCLAW=$(program_path openclaw) || {
        OPENCLAW=openclaw
        missing "OpenClaw" "$OPENCLAW_HOW"
        return 0
    }
    OPENCLAW_FOUND=1
    local version
    version=$(version_of "$OPENCLAW") || version=""
    if [ -z "$version" ] || version_below "$version" "$OPENCLAW_LEAST"; then
        missing "OpenClaw $OPENCLAW_LEAST or later" "This is OpenClaw ${version:-of an unknown version}. $OPENCLAW_HOW"
        return 0
    fi
    say "found OpenClaw $version at $OPENCLAW"
    # Which OpenClaw this is, that a change of its plugin a run before left under way names; an upgrade
    # this run cannot finish goes back before anything below reads the OpenClaw (lib.sh).
    MA_GATEWAY=$("$OPENCLAW" config file 2>/dev/null) || MA_GATEWAY=""
    lock_installs
    local found package
    found=$(plugin_found)
    check_clawhub_recovery "$found"
    check_clawhub_plugin "$found"
    upgrade_recover
    if [ "$CLAWHUB_PLUGIN" -eq 0 ]; then
        finish_half_done_move
        found=$(plugin_found)
        check_clawhub_plugin "$found"
    fi
    require_plugin_inspection "$found"
    openclaw_files_from
    # One OpenClaw serves one agent: its marmot channel names one agent's home.
    CHANNEL_HOME=$(oc_get channels.marmot.home)
    if [ -n "$CHANNEL_HOME" ] && [ "$CHANNEL_HOME" != "$MA_HOME" ]; then
        die "your OpenClaw already connects to the agent whose home is $CHANNEL_HOME. One OpenClaw serves one agent: uninstall that one first (install/openclaw.sh --uninstall --name <its name>), or install into another OpenClaw (OPENCLAW_HOME)"
    fi
    [ "$CLAWHUB_PLUGIN" -eq 0 ] || return 0
    package=$(plugin_package "${found#* }")
    if [ -z "$found" ]; then
        :
    elif [ "${found%% *}" = found ]; then
        # A plugin OpenClaw loads from a folder it is pointed at wins over one it installed, a checkout of
        # ours too.
        missing "room for our Marmot plugin" "Your OpenClaw loads a plugin called marmot ($package) from" \
            "${found#* }, a folder its settings point it at (plugins.load.paths), and it would load that" \
            "one in place of ours. Take that folder out of plugins.load.paths (moving the install over" \
            "first if it is today's connector, docs/move.md), then run this again."
    elif [ "$package" = "$OUR_PACKAGE" ]; then
        # Ours, as an earlier install put it in: an update replaces it.
        OUR_FOLDER=${found#* }
    else
        if [ "$REPLACE_PLUGIN" -eq 1 ]; then
            OLD_PLUGIN=${found#* }
        else
            missing "room for our Marmot plugin" "Your OpenClaw has another plugin called marmot ($package), such as the one of" \
                "today's connector. Move that install over first (docs/move.md), then run this again with" \
                "--replace-plugin to put ours in its place; a copy of the old one is kept in the agent's folder."
        fi
    fi
}

check_clawhub_plugin() {
    case $1 in
        "clawhub "*)
            [ -n "$MA_GATEWAY" ] || die "OpenClaw did not say where it keeps its settings"
            [ "$REPLACE_PLUGIN" -eq 0 ] || die "OpenClaw manages this plugin through ClawHub; omit --replace-plugin"
            CLAWHUB_PLUGIN=1
            ;;
        "registry "*)
            die "To pair, install a compatible $CLAWHUB_PACKAGE from clawhub.ai."
            ;;
        "installed "*|"found "*)
            # A scoped package remains outside the manual installer even if its install record was lost.
            if [ "$(plugin_package "${1#* }")" = "$CLAWHUB_PACKAGE" ]; then
                die "To pair, install a compatible $CLAWHUB_PACKAGE from clawhub.ai."
            fi
            ;;
    esac
}

# A move stopped part way, after our plugin went in and before the old plugin's settings came out of its
# channel, leaves an OpenClaw that refuses to read or change any of its settings, or to start. With the
# old plugin in, OpenClaw takes them, and harness_connect takes them out with OpenClaw's own command; here
# they come out of the settings file itself, after a copy of it is kept. Only those OpenClaw names in its
# refusal, and only from a file that is plain JSON.
finish_half_done_move() {
    local config leftovers refusal
    config=$("$OPENCLAW" config file 2>/dev/null) || return 0
    [ -f "$config" ] || return 0
    # Invalid settings can hide a scoped install from inspection. Leave that profile to OpenClaw.
    [ "$(plugin_package "${config%/*}/extensions/marmot")" != "$CLAWHUB_PACKAGE" ] || return 0
    leftovers=$(channel_leftovers "$config")
    [ -n "$leftovers" ] || return 0
    if refusal=$("$OPENCLAW" config get channels.marmot 2>&1); then return 0; fi
    case $refusal in *channels.marmot*) ;; *) return 0 ;; esac
    if [ "$DRY_RUN" -eq 1 ]; then
        say "would take $leftovers out of channels.marmot in $config, which OpenClaw refuses with our plugin in"
        say "run without --dry-run to continue after repairing those settings"
        exit 0
    fi
    # The core first: a run refused for an older one has changed nothing (D-226). Then a look again, as that puts
    # back what a killed run left, should this one not finish it, and the old plugin's settings are then its own.
    if [ "$MA_STAGED" -eq 0 ]; then
        install_core
        finish_half_done_move
        return 0
    fi
    backup_file "$config"
    # shellcheck disable=SC2016 # read by node
    "$NODE" -e '
        const fs = require("fs"), [file, ours] = process.argv.slice(1);
        const c = JSON.parse(fs.readFileSync(file, "utf8")), channel = c.channels.marmot;
        for (const k of Object.keys(channel)) if (!ours.split(" ").includes(k)) delete channel[k];
        const next = `${file}.marmot-agent`;
        fs.writeFileSync(next, JSON.stringify(c, null, 2) + "\n", { mode: fs.statSync(file).mode & 0o777 });
        fs.renameSync(next, file);' "$config" "$OUR_CHANNEL_KEYS" ||
        die "could not take $leftovers out of channels.marmot in $config: take them out yourself, then run this again"
    say "took $leftovers out of channels.marmot in $config: a move stopped part way left them, and OpenClaw refuses them with our plugin in"
}

# The settings in the marmot channel of OpenClaw's settings file that our plugin does not take, sorted
# and joined by commas; nothing if there are none, or the file is not plain JSON.
channel_leftovers() {
    # shellcheck disable=SC2016 # read by node
    "$NODE" -e '
        try {
          const c = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"))?.channels?.marmot;
          if (c && typeof c === "object" && !Array.isArray(c)) {
            const ours = process.argv[2].split(" ");
            process.stdout.write(Object.keys(c).filter((k) => !ours.includes(k)).sort().join(", "));
          }
        } catch {}' "$1" "$OUR_CHANNEL_KEYS" 2>/dev/null || true
}

# A value of OpenClaw's settings, as JSON with --json; nothing if it is not set.
oc_get() {
    local out
    if out=$("$OPENCLAW" config get "$@" 2>/dev/null); then printf '%s' "$out"; fi
}

# The same as JSON, for what a change depends on. OpenClaw fails for a setting that is not set and for one it
# could not read, and only its message says which: for the second, this stops the run. An invalid setting can have
# it advise "config unset" for another path, so the path counts too.
oc_read() {
    local out
    if ! out=$("$OPENCLAW" config get "$1" --json 2>/dev/null); then
        case $out in *"unset: $1"*) return 0 ;; esac
        die "OpenClaw could not read its setting $1, so nothing there is changed. Look at: openclaw doctor. Then run this again"
    fi
    printf '%s' "$out"
}

# Writes a list of OpenClaw's settings, and does nothing for no list. OpenClaw's command replaces a list
# whole: so only if it is still as it was read, WAS, or still not there.
oc_set_list() {
    local path=$1 was=$2 list=$3
    [ -n "$list" ] || return 0
    if [ -n "$was" ]; then set -- --expect-current-json "$was"; else set -- --expect-current-absent; fi
    act "$OPENCLAW" config set "$path" "$list" --strict-json "$@"
}

# The JSON list LIST with ENTRY at its end (add) or without it (drop); nothing if that is no change.
changed_list() {
    # shellcheck disable=SC2016 # read by node
    "$NODE" -e '
        const [how, entry, json] = process.argv.slice(1), list = JSON.parse(json || "[]"), add = how === "add";
        if (list.includes(entry) !== add) process.stdout.write(JSON.stringify(add ? [...list, entry] : list.filter((e) => e !== entry)));' "$@"
}

# The active marmot plugin, as an ownership kind and a path. "clawhub" is our compatible package
# from the public registry. "registry" is a ClawHub install we cannot use but still leave in place.
# Only OpenClaw's explicit not-found result means there is no plugin.
plugin_found() {
    local report status=0
    report=$("$OPENCLAW" plugins inspect marmot --json 2>/dev/null) || status=$?
    "$NODE" -e '
        let s = ""; process.stdin.on("data", (d) => (s += d)).on("end", () => {
          try {
            const j = JSON.parse(s);
            if (process.argv[2] !== "0" && j.ok === false && j.error?.type === "cli_error" &&
                /^Plugin not found: marmot(?:\.|$)/.test(j.error.message)) return;
            const p = j.plugin, install = j.install, installed = install?.installPath;
            if (process.argv[2] !== "0" || p?.id !== "marmot") throw new Error();
            const folder = installed || p.rootDir || (p.source ? require("path").dirname(p.source) : "");
            if (!require("path").isAbsolute(folder)) throw new Error();
            if (install?.source === "clawhub" || install?.clawhubPackage) {
              let matches = false;
              try {
                const fs = require("fs"), path = require("path");
                const manifest = JSON.parse(fs.readFileSync(path.join(installed, "openclaw.plugin.json"), "utf8"));
                const pkg = JSON.parse(fs.readFileSync(path.join(installed, "package.json"), "utf8"));
                matches = install.source === "clawhub" &&
                  ["https://clawhub.ai", "https://clawhub.ai/"].includes(install.clawhubUrl) &&
                  install.clawhubFamily === "code-plugin" && install.clawhubPackage === process.argv[1] &&
                  p.id === "marmot" && manifest.id === p.id && pkg.name === process.argv[1] &&
                  typeof install.version === "string" && pkg.version === install.version &&
                  pkg.marmot?.socketProtocol === process.argv[3] &&
                  fs.realpathSync(p.rootDir) === fs.realpathSync(installed);
              } catch {}
              process.stdout.write((matches ? "clawhub " : "registry ") + folder);
            } else {
              process.stdout.write((installed ? "installed " : "found ") + folder);
            }
          } catch { process.stdout.write("unknown"); }
        });' "$CLAWHUB_PACKAGE" "$status" "$CLAWHUB_SOCKET_PROTOCOL" <<<"$report"
}

require_plugin_inspection() {
    [ "$1" != unknown ] ||
        die "OpenClaw could not inspect the Marmot plugin. Check: openclaw plugins inspect marmot --json. Then run this again."
}

# If an interrupted manual install still holds a copy of the plugin, replaying it could put
# those files over a package that ClawHub now owns. Keep the saved work for recovery.
check_clawhub_recovery() {
    local found=$1 record
    while IFS= read -r record; do
        [ -f "$record" ] || continue
        check_registry_change "$record" || exit 1
        if [[ "$found" == "clawhub "* ]] && CLAWHUB_GATEWAY="$MA_GATEWAY" awk -F '\t' '
            $1 == "file" && $2 == ENVIRON["CLAWHUB_GATEWAY"] { same_gateway = 1 }
            $1 == "folder" || $1 == "own" { has_plugin_copy = 1 }
            END { exit !(same_gateway && has_plugin_copy) }
        ' "$record"; then
            die "an interrupted manual install still holds OpenClaw backups in $record. To recover the manual install, first remove the ClawHub plugin with OpenClaw."
        fi
    done < <(
        printf '%s\n' "$MA_CHANGE" "$MA_UPGRADE/plugin-change"
        if [ -f "$MA_UPGRADE/plugin-changes" ]; then cat "$MA_UPGRADE/plugin-changes"; fi
    )
}
# The package name of the plugin in a folder; nothing for no folder.
plugin_package() {
    local folder=$1
    [ -n "$folder" ] || return 0
    [ -f "$folder/package.json" ] || { printf 'unknown'; return 0; }
    "$NODE" -e 'try { process.stdout.write(require(process.argv[1]).name || "unknown"); } catch { process.stdout.write("unknown"); }' \
        "$folder/package.json"
}

# Builds the plugin as JavaScript and packs it, as a release of it is installed. The packages that only
# build it are removed after.
harness_prepare() {
    if [ "$CLAWHUB_PLUGIN" -eq 1 ]; then
        [ "$DRY_RUN" -eq 0 ] || return 0
        local protocol requirement="the installed plugin requires $CLAWHUB_SOCKET_PROTOCOL"
        protocol=$(selected_core_protocol)
        [ -n "$protocol" ] || die "$requirement, but the selected marmot-agent declares no socket protocol"
        [ "$protocol" = "$CLAWHUB_SOCKET_PROTOCOL" ] || die "$requirement, but the selected marmot-agent declares $protocol"
        return 0
    fi
    say "building the OpenClaw plugin"
    # shellcheck disable=SC2016 # expanded by that shell
    act sh -c 'cd "$1" && npm ci --no-fund --no-audit --loglevel=error && npm run --silent build &&
        npm pack --silent >/dev/null && mv -f marmot-agent-openclaw-*.tgz marmot-agent-openclaw.tgz && rm -rf node_modules' \
        sh "$(canonical "$MA_STAGE/packages/openclaw")"
}

# The workspace of the OpenClaw agent that takes the Marmot channel's chats, which it writes the files it
# sends in (D-090), as OpenClaw itself resolves it (docs/concepts/multi-agent.md): the one agent its
# bindings route the channel's default account to, or, with no binding, its one agent or its system
# agent. None when the chats may go to more than one agent, or to none OpenClaw names. OpenClaw's state
# folder, beside its settings and its agents' own folders, and its media store in it are kept out: they
# hold the files people sent it on any channel.
openclaw_files_from() {
    local agents bindings config line state found=""
    agents=$("$OPENCLAW" agents list --json 2>/dev/null) || agents=""
    bindings=$("$OPENCLAW" agents bindings --json 2>/dev/null) || bindings=""
    config=$("$OPENCLAW" config file 2>/dev/null) || config=""
    case $config in /*) GATEWAY_STATE+=("$(dirname "$config")") ;; esac
    while IFS= read -r line; do
        case $line in
            "workspace "*) found=${line#workspace } ;;
            "why "*) FILES_WHY=${line#why } ;;
            "state "*) GATEWAY_STATE+=("${line#state }") ;;
        esac
    done <<END
$(printf '%s' "$agents" | channel_agent "$bindings")
END
    for state in ${GATEWAY_STATE[@]+"${GATEWAY_STATE[@]}"}; do GATEWAY_CACHE+=("$state/media"); done
    if [ -z "$found" ]; then
        state=${FILES_WHY:-OpenClaw did not say which of its agents takes the Marmot chats}
        choose_files_from ""
        FILES_WHY="$state; list the workspace of the agent that takes them"
        return 0
    fi
    choose_files_from "$found"
}

# Reads OpenClaw's agents (`agents list --json`) on standard input and its bindings (`agents bindings
# --json`) as an argument, and says "workspace FOLDER" for the agent the Marmot channel's chats go to,
# or "why WORDS", and "state FOLDER" for the state folder each agent's own folder lies in.
channel_agent() {
    # shellcheck disable=SC2016 # read by node
    "$NODE" -e '
        let s = ""; process.stdin.on("data", (d) => (s += d)).on("end", () => {
          const read = (t) => { try { return JSON.parse(t); } catch { return null; } };
          const agents = read(s), bindings = read(process.argv[1]) ?? [];
          if (!Array.isArray(agents) || !Array.isArray(bindings)) return console.log("why OpenClaw did not list its agents");
          for (const a of agents) {
            const m = /^(.*)\/agents\/[^/]+\/agent\/?$/.exec(String(a?.agentDir ?? ""));
            if (m && m[1]) console.log(`state ${m[1]}`);
          }
          // The plugin has one account, "default": a binding names it, or every account, or none.
          const ours = bindings.filter((b) => b?.match?.channel === "marmot" && [undefined, "", "default", "*"].includes(b.match.accountId));
          const narrow = (b) => Object.keys(b.match).some((k) => k !== "channel" && k !== "accountId");
          const ids = [...new Set(ours.map((b) => b.agentId))];
          const fallback = agents.length === 1 ? agents[0]?.id : agents.find((a) => a?.isDefault === true)?.id;
          let id;
          if (ids.length === 0) id = fallback;
          else if (ids.length === 1 && (ours.some((b) => !narrow(b)) || ids[0] === fallback)) id = ids[0];
          else return console.log("why OpenClaw may give its Marmot chats to more than one of its agents");
          const agent = agents.find((a) => a?.id === id);
          if (id === undefined || agent === undefined) return console.log("why OpenClaw gives its Marmot chats to no agent it names");
          if (typeof agent.workspace !== "string" || agent.workspace === "") return console.log("why OpenClaw did not say where its agent works");
          console.log(`workspace ${agent.workspace}`);
        });' "$1" 2>/dev/null || true
}

harness_settings() {
    files_from_settings
    say ""
    say "[connector]"
}

# Adds the plugin to the person's OpenClaw and points its channel at this agent's home.
harness_connect() {
    local config channel approvals enabled
    if [ "$OPENCLAW_FOUND" -eq 0 ]; then
        say "would add the Marmot plugin to your OpenClaw, once it is installed"
        return 0
    fi
    # What it changes is put back if the install fails or is stopped before the core is started
    # (change_begin in lib.sh): OpenClaw's settings, and the plugin it replaces, the old connector's or
    # an older one of ours, which goes with the core the install before put in.
    config=$("$OPENCLAW" config file 2>/dev/null) || config=""
    set -- add
    [ -z "$OLD_PLUGIN" ] || set -- replace
    [ -z "$config" ] || set -- "$@" file "$config"
    [ -z "$OLD_PLUGIN" ] || set -- "$@" folder "$OLD_PLUGIN"
    [ -z "$OUR_FOLDER" ] || set -- "$@" own "$OUR_FOLDER"
    change_begin "$@"
    channel=$("$NODE" -e 'process.stdout.write(JSON.stringify({ enabled: true, home: process.argv[1] }))' "$MA_HOME")
    if [ "$CLAWHUB_PLUGIN" -eq 1 ]; then
        say "pairing the Marmot plugin managed by ClawHub"
        act "$OPENCLAW" config set channels.marmot "$channel" --strict-json
        if [ "$(oc_get plugins.entries.marmot.enabled)" = false ]; then
            say "your OpenClaw has the Marmot plugin switched off. To enable it, run openclaw plugins enable marmot"
        fi
    else
        put_plugin_in "$channel"
    fi
    list_owner
    approvals=$(oc_get approvals.exec --json)
    # On is true or "auto"; only one that is off or not set is switched on.
    enabled=$(printf '%s' "$approvals" | json_field enabled)
    if [ -n "$enabled" ] && [ "$enabled" != false ]; then
        if [ ! -f "$MA_AGENT_DIR/openclaw-approvals" ]; then
            say "your OpenClaw forwards approvals already (approvals.exec): it must forward those of a Marmot chat's"
            say "sessions to their own chat, or an approval waits unseen"
        fi
        return 0
    fi
    # What was there before, to put back on --uninstall: the setting as JSON, or nothing.
    if [ "$DRY_RUN" -eq 1 ]; then
        say "would record approvals.exec as it is in $MA_AGENT_DIR/openclaw-approvals"
    else
        printf '%s\n' "$approvals" | put "$MA_AGENT_DIR/openclaw-approvals" 600
    fi
    act "$OPENCLAW" config set approvals.exec "$OUR_APPROVALS" --strict-json
}

# Takes the old plugin's channel out, puts our plugin in, and points its channel at this agent's home,
# given as JSON. Fails at the first of these that fails.
put_plugin_in() {
    local left
    # The old plugin's channel has settings ours does not take (its socket, account and who may write).
    # OpenClaw checks the whole of its settings against the installed plugin's schema before it reads or
    # changes any, so once ours is in, it would refuse to do anything: take them out first, while the old
    # plugin still accepts what is left. The copy kept before has them. A gateway that runs loads the old plugin
    # again on that, and where it is too old for this OpenClaw the command fails although they are out.
    if [ -n "$OLD_PLUGIN" ] && [ -n "$(oc_get channels.marmot)" ]; then
        if ! act "$OPENCLAW" config unset channels.marmot; then
            left=$(oc_read channels.marmot) && [ -z "$left" ] || return 1
            say "the old plugin's settings are out all the same, so this goes on"
        fi
    fi
    say "adding the Marmot plugin to your OpenClaw"
    act "$OPENCLAW" plugins install --force --accept-capabilities "$MA_LIB/packages/openclaw/marmot-agent-openclaw.tgz" ||
        return 1
    # That switches the plugin on, unless it was switched off, which is how OpenClaw leaves one it uninstalled.
    if [ "$(oc_get plugins.entries.marmot.enabled)" = false ]; then
        if [ -n "$OUR_FOLDER" ] && [ "$CHANNEL_HOME" = "$MA_HOME" ]; then
            say "your OpenClaw has the Marmot plugin switched off, and an update leaves it off: the agent answers"
            say "nobody until you switch it on: openclaw plugins enable marmot"
        else
            act "$OPENCLAW" plugins enable --accept-capabilities marmot || return 1
        fi
    fi
    act "$OPENCLAW" config set channels.marmot "$1" --strict-json
}

# Has OpenClaw take the person for its owner in their own two-person chat with the agent (D-224). With an
# owner listed for Marmot, OpenClaw takes no command there from anybody else, and Stop is one, unless
# commands.allowFrom says who may type them: everybody the core lets write, as before, where the person has
# not said so themselves. And from its owner OpenClaw would take words into the memory, which every chat can
# search: from Marmot it takes none, as before. Only the first install of this agent into this OpenClaw does
# all this, or the first upgrade that knows of it (harness_done): what they change after that stays as they
# have it.
list_owner() {
    local allow typing owners list left_out
    if [ -f "$MA_AGENT_DIR/openclaw-commands" ] && [ "$CHANNEL_HOME" = "$MA_HOME" ]; then return 0; fi
    OWNER_LISTED=1 OUR_COMMANDS=""
    allow=$(oc_read commands.allowFrom)
    typing=$(printf '%s' "$allow" | json_field marmot)
    case $typing in
        "")
            # A list for every messenger counts for Marmot too.
            if [ -z "$(printf '%s' "$allow" | json_field '*')" ]; then OUR_COMMANDS='["*"]'; fi
            oc_set_list commands.allowFrom.marmot "" "$OUR_COMMANDS"
            ;;
        # Everybody may, or nobody: it is as they said.
        *'"*"'* | "[]") ;;
        *)
            # They listed people one by one, and the owner has another id now.
            list=$(changed_list add "$OUR_OWNER" "$typing")
            oc_set_list commands.allowFrom.marmot "$typing" "$list"
            ;;
    esac
    owners=$(oc_read commands.ownerAllowFrom)
    list=$(changed_list add "marmot:$OUR_OWNER" "$owners")
    left_out=$(oc_read "$LEFT_OUT")
    oc_set_list "$LEFT_OUT" "$left_out" "$(changed_list add marmot "$left_out")"
    oc_set_list commands.ownerAllowFrom "$owners" "$list"
    say "in your own two-person chat with the agent, OpenClaw now takes you for its owner: you can ask it for"
    say "reminders there, and for the rest that OpenClaw does for its owner alone (docs/using.md)"
    case $owners in "" | "[]")
        say "it no longer makes the first person who pairs on another messenger its owner. To be its owner there too:"
        say "    openclaw config set commands.ownerAllowFrom '[\"marmot:$OUR_OWNER\", \"telegram:123456789\"]' --strict-json"
        ;;
    esac
}

# Records that list_owner has been, with the list it wrote for commands.allowFrom, if any.
harness_done() {
    if [ "$OWNER_LISTED" -eq 1 ]; then printf '%s\n' "$OUR_COMMANDS" | put "$MA_AGENT_DIR/openclaw-commands" 600; fi
}

# Takes out what list_owner put in, but for what keeps the chats out of the memory: OpenClaw still has them.
# The owner's entry goes whether there is a record or not: once OpenClaw has no plugin called marmot, it
# counts it for every messenger, and takes commands there from nobody else. So nothing is taken out, the
# plugin neither, when OpenClaw could not read the lists.
unlist_owner() {
    local record="$MA_AGENT_DIR/openclaw-commands" allow typing owners list
    owners=$(oc_read commands.ownerAllowFrom)
    allow=$(oc_read commands.allowFrom)
    list=$(changed_list drop "marmot:$OUR_OWNER" "$owners")
    if [ "$list" = "[]" ]; then
        act "$OPENCLAW" config unset commands.ownerAllowFrom
    else
        oc_set_list commands.ownerAllowFrom "$owners" "$list"
    fi
    [ -f "$record" ] || return 0
    typing=$(printf '%s' "$allow" | json_field marmot)
    if [ -n "$typing" ] && [ "$typing" = "$(cat "$record")" ]; then
        act "$OPENCLAW" config unset commands.allowFrom.marmot
    else
        # Theirs, without our id. An empty list stays one: with none, others may type commands.
        oc_set_list commands.allowFrom.marmot "$typing" "$(changed_list drop "$OUR_OWNER" "$typing")"
    fi
    allow=$(oc_read commands.allowFrom)
    if [ "$allow" = "{}" ]; then act "$OPENCLAW" config unset commands.allowFrom; fi
    act rm -f "$record"
}

# A top-level field of a JSON object on standard input, as JSON; nothing if it cannot be read.
json_field() {
    "$NODE" -e '
        let s = ""; process.stdin.on("data", (d) => (s += d)).on("end", () => {
          try { const v = JSON.parse(s)[process.argv[1]]; if (v !== undefined) process.stdout.write(JSON.stringify(v)); } catch {}
        });' "$1" 2>/dev/null || true
}

# One line about the harness for the welcome the agent sends its owner (write_welcome).
harness_note() {
    say "I run in your OpenClaw gateway, which keeps its own workspace and approval settings."
}

harness_summary() {
    say ""
    files_from_summary
    say "Your OpenClaw loads the plugin when its gateway starts. Restart it: openclaw gateway restart"
    say "(or start it: openclaw gateway run). The plugin connects to the agent once both run."
}

# Takes out of the person's OpenClaw what the install added: the plugin and its channel, the owner's id, and
# the approvals setting, if it is still the one the install wrote. Only if the channel names this agent. The
# plugin goes last, and the channel with it, so that a run again after one that failed part way still
# finds the OpenClaw this agent's, and takes out the rest.
harness_uninstall() {
    OPENCLAW=$(program_path openclaw) || {
        warn "openclaw is not on PATH: remove the marmot plugin from your OpenClaw yourself (openclaw plugins uninstall marmot)"
        return 0
    }
    NODE=$(program_path node) || NODE=node
    local channel ours found remove_plugin=0
    # Stops here if OpenClaw cannot read its settings, which is not the same as having no agent of ours.
    channel=$(oc_read channels.marmot)
    ours=$("$NODE" -e 'process.stdout.write(JSON.stringify(process.argv[1]))' "$MA_HOME")
    if [ "$(printf '%s' "$channel" | json_field home)" != "$ours" ]; then
        say "your OpenClaw does not connect to this agent; it is left as it is"
        return 0
    fi
    found=$(plugin_found)
    require_plugin_inspection "$found"
    if [ "${found%% *}" = installed ] && [ "$(plugin_package "${found#* }")" = "$OUR_PACKAGE" ]; then
        remove_plugin=1
        say "removing the Marmot plugin and its channel from your OpenClaw"
    else
        say "removing the Marmot channel from your OpenClaw"
    fi
    unlist_owner
    if [ -f "$MA_AGENT_DIR/openclaw-approvals" ]; then
        local before now
        before=$(cat "$MA_AGENT_DIR/openclaw-approvals")
        # The same as ours whatever the order of its keys, which a tool that rewrites the file may change.
        now=$(oc_get approvals.exec --json | "$NODE" -e '
            let s = ""; process.stdin.on("data", (d) => (s += d)).on("end", () => {
              try { if (require("util").isDeepStrictEqual(JSON.parse(s), JSON.parse(process.argv[1]))) process.stdout.write("ours"); } catch {}
            });' "$OUR_APPROVALS" 2>/dev/null || true)
        if [ "$now" = ours ]; then
            if [ -n "$before" ]; then
                act "$OPENCLAW" config set approvals.exec "$before" --strict-json
            else
                act "$OPENCLAW" config unset approvals.exec
            fi
        fi
        act rm -f "$MA_AGENT_DIR/openclaw-approvals"
    fi
    if [ "$remove_plugin" -eq 1 ]; then
        act "$OPENCLAW" plugins uninstall --force marmot
    else
        act "$OPENCLAW" config unset channels.marmot
    fi
    case $(oc_get "$LEFT_OUT" --json) in *'"marmot"'*)
        say "OpenClaw still has your Marmot chats. Its nightly memory goes on leaving them out: $LEFT_OUT"
        ;;
    esac
    say "Restart your OpenClaw gateway to apply the change: openclaw gateway restart"
}

main "$@"
