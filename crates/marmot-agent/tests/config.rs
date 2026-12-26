//! The settings file: what it takes, and what it refuses.

use marmot_agent::config::{Config, ConfigError};
use marmot_agent::{Answers, FullActivity, GroupKey, PubKey, Who};
use marmot_agent_codex::{ApprovalPolicy, Sandbox};

// NIP-19's own example.
const NPUB: &str = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
const HEX: &str = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e";
const OTHER: &str = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

fn settings(owner: &str, prompt: &str, invite: &str) -> String {
    format!(
        "home = \"/unused\"\nrelays = []\nowner = \"{owner}\"\nprompt = {prompt}\n\
         invite = [{invite}]\n[connector]\n"
    )
}

// A key in the settings is a public key in hex, in either case, or an npub; each is read as the
// lowercase hex MDK gives, so the owner and the people listed are recognised (S6).
#[test]
fn keys_are_read_in_any_form_a_person_has_them() {
    let upper = HEX.to_uppercase();
    for owner in [HEX, upper.as_str(), NPUB] {
        let text = settings(
            owner,
            &format!("{{ people = [\"{}\"] }}", OTHER.to_uppercase()),
            &format!("\"{NPUB}\""),
        );
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.owner, PubKey::from(HEX), "{owner}");
        assert_eq!(config.prompt, Who::People(vec![PubKey::from(OTHER)]));
        assert_eq!(config.invite, vec![PubKey::from(HEX)]);
        let rights = config.rights();
        assert!(rights.allows(&PubKey::from(HEX), marmot_agent::Right::Approve));
    }
}

// A key the core cannot read is refused when the settings are read, naming the setting, instead
// of never matching anyone and locking the owner out (S6).
#[test]
fn a_key_that_is_not_one_is_refused() {
    let nsec = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
    let short = &HEX[..62];
    let cases = [
        (settings("alice", "\"owner\"", ""), "owner"),
        (settings(nsec, "\"owner\"", ""), "owner"),
        (settings(short, "\"owner\"", ""), "owner"),
        (settings(HEX, "{ people = [\"bob\"] }", ""), "prompt"),
        (settings(HEX, "\"owner\"", "\"carol\""), "invite"),
    ];
    for (text, setting) in cases {
        match Config::parse(&text) {
            Err(ConfigError::Value(named)) => assert_eq!(named, setting),
            Err(other) => panic!("{setting}: {other}"),
            Ok(_) => panic!("{setting}: taken"),
        }
    }
    let approve = settings(HEX, "\"owner\"", "")
        .replace("prompt = \"owner\"", "approve = { people = [\"dave\"] }");
    assert!(matches!(
        Config::parse(&approve),
        Err(ConfigError::Value("approve"))
    ));
}

// Two cores on one home would write over each other's state: the second is refused when it
// opens the home, for as long as the first holds it.
#[test]
fn a_second_core_on_the_same_home_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let text = format!(
        "home = \"{}\"\nrelays = []\nowner = \"{HEX}\"\n[connector]\n",
        home.path().display()
    );
    let config = Config::parse(&text).unwrap();
    let first = marmot_agent::marmot::open(&config).expect("the first opens it");
    let second = marmot_agent::marmot::open(&config);
    assert_eq!(
        second.err().as_deref(),
        Some("the account home could not be opened; is another core running on it?")
    );
    drop(first);
    assert!(
        marmot_agent::marmot::open(&config).is_ok(),
        "free again once the first has gone"
    );
}

// Only a home another core holds is said to be: any other reason is named, without its path
// (D-071, D-228).
#[test]
fn a_home_that_cannot_be_opened_says_why() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), "").unwrap();
    let home = dir.path().join("file/home");
    let text = format!("home = {home:?}\nrelays = []\nowner = \"{HEX}\"\n[connector]\n");
    let config = Config::parse(&text).unwrap();
    assert_eq!(
        marmot_agent::marmot::open(&config).err().as_deref(),
        Some("the account home could not be opened (not a directory)")
    );
}

// The folders a chat may move a coding harness to are whole paths, or start with `~`, the home;
// any other is refused when the settings are read, naming the setting (D-101).
#[test]
fn the_folders_a_chat_may_use_are_whole_paths() {
    let text = |folders: &str| {
        format!(
            "home = \"/unused\"\nrelays = []\nowner = \"{HEX}\"\nfolders = {folders}\n[connector]\n"
        )
    };
    let config = Config::parse(&text("[\"/srv/work\", \"~\", \"~/projects\"]")).unwrap();
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    assert_eq!(
        config.folders,
        Some(vec![
            "/srv/work".into(),
            home.clone(),
            home.join("projects")
        ])
    );
    assert!(matches!(
        Config::parse(&text("[\"projects\"]")),
        Err(ConfigError::Value("folders"))
    ));
    assert_eq!(
        Config::parse(&text("[]")).unwrap().folders,
        Some(Vec::new())
    );
}

// An ACP agent is given the driver's file tool, which listens on the loopback address, unless its
// settings switch it off (D-110).
#[test]
fn an_acp_agent_sends_files_only_when_its_settings_say_so() {
    let text = |extra: &str| {
        format!(
            "home = \"/unused\"\nrelays = []\nowner = \"{HEX}\"\n\
             [acp]\nname = \"opencode\"\ncommand = [\"opencode\", \"acp\"]\ncwd = \"/w\"\n{extra}"
        )
    };
    let acp = |extra: &str| Config::parse(&text(extra)).unwrap().acp.unwrap();
    assert!(acp("").send_files, "on by default");
    assert!(acp("send_files = true\n").send_files);
    assert!(!acp("send_files = false\n").send_files);
    assert!(matches!(
        Config::parse(&text("send_files = \"yes\"\n")),
        Err(ConfigError::Invalid(_))
    ));
}

// Which groups are sent the agent's full activity: none by default, those listed, or every chat
// (D-136). A group id is read in either case, as MDK gives it in lowercase hex.
#[test]
fn the_groups_sent_full_activity_are_listed_or_all() {
    let base = settings(HEX, "\"owner\"", "");
    let config = Config::parse(&base).unwrap();
    assert_eq!(config.full_activity, FullActivity::Groups(Vec::new()));

    let listed = base.replace("invite = []", "invite = []\nfull_activity = [\"ABCDEF01\"]");
    let config = Config::parse(&listed).unwrap();
    assert_eq!(
        config.full_activity,
        FullActivity::Groups(vec![GroupKey::from("abcdef01")])
    );

    let all = base.replace("invite = []", "invite = []\nfull_activity = \"all\"");
    assert_eq!(
        Config::parse(&all).unwrap().full_activity,
        FullActivity::All
    );

    for wrong in ["\"some\"", "[\"not hex\"]", "true"] {
        let text = base.replace(
            "invite = []",
            &format!("invite = []\nfull_activity = {wrong}"),
        );
        assert!(Config::parse(&text).is_err(), "{wrong}");
    }
}

// White Noise relays are on by default, and Pi runs as `pi` when the settings omit `program`
// (D-073).
#[test]
fn defaults_for_white_noise_and_pi_program() {
    let text = format!("home = \"/unused\"\nrelays = []\nowner = \"{HEX}\"\n[pi]\ncwd = \"/w\"\n");
    let config = Config::parse(&text).unwrap();
    assert!(config.white_noise, "white_noise is on by default");
    let pi = config.pi_setup().expect("pi setup");
    assert_eq!(pi.program, "pi");
    assert!(pi.args.is_empty());
    assert_eq!(pi.cwd, std::path::Path::new("/w"));
    // The driver keeps the sessions that held a message in the account home (D-172).
    assert_eq!(pi.held, std::path::Path::new("/unused/pi-held-sessions"));

    let custom = format!(
        "home = \"/unused\"\nrelays = []\nowner = \"{HEX}\"\nwhite_noise = false\n\
         [pi]\nprogram = \"/opt/pi.sh\"\nargs = [\"--sandbox\"]\ncwd = \"/w\"\n"
    );
    let config = Config::parse(&custom).unwrap();
    assert!(!config.white_noise);
    let pi = config.pi_setup().expect("pi setup");
    assert_eq!(pi.program, "/opt/pi.sh");
    assert_eq!(pi.args, vec!["--sandbox"]);
}

// The install's label and showing the owner are off unless the settings set them; a label of
// nothing but spaces is refused (D-175).
#[test]
fn the_label_and_showing_the_owner_are_off_by_default() {
    let plain = Config::parse(&settings(HEX, "\"owner\"", "")).unwrap();
    assert_eq!((plain.label, plain.show_owner), (None, false));
    let text = settings(HEX, "\"owner\"", "").replace(
        "[connector]",
        "label = \"laptop\"\nshow_owner = true\n[connector]",
    );
    let set = Config::parse(&text).unwrap();
    assert_eq!(
        (set.label.as_deref(), set.show_owner),
        (Some("laptop"), true)
    );
    let blank = settings(HEX, "\"owner\"", "").replace("[connector]", "label = \" \"\n[connector]");
    assert!(matches!(
        Config::parse(&blank),
        Err(ConfigError::Value("label"))
    ));
}

// Every Codex sandbox and approval policy word maps to its setting, and an unknown word is
// refused naming the setting.
#[test]
fn codex_setup_maps_sandbox_and_approval_policy() {
    let parse = |extra: &str| {
        let text = format!(
            "home = \"/unused\"\nrelays = []\nowner = \"{HEX}\"\n[codex]\ncwd = \"/w\"\n{extra}"
        );
        Config::parse(&text)
    };

    let default = parse("").unwrap().setup().unwrap();
    assert_eq!(default.sandbox, Sandbox::WorkspaceWrite);
    assert_eq!(default.approval_policy, ApprovalPolicy::OnRequest);

    for (word, expected) in [
        ("read-only", Sandbox::ReadOnly),
        ("workspace-write", Sandbox::WorkspaceWrite),
        ("danger-full-access", Sandbox::DangerFullAccess),
    ] {
        let setup = parse(&format!("sandbox = \"{word}\"\n"))
            .unwrap()
            .setup()
            .unwrap();
        assert_eq!(setup.sandbox, expected, "{word}");
    }
    assert!(matches!(
        parse("sandbox = \"wide-open\"\n"),
        Err(ConfigError::Value("codex.sandbox"))
    ));

    for (word, expected) in [
        ("untrusted", ApprovalPolicy::Untrusted),
        ("on-failure", ApprovalPolicy::OnFailure),
        ("on-request", ApprovalPolicy::OnRequest),
        ("never", ApprovalPolicy::Never),
    ] {
        let setup = parse(&format!("approval_policy = \"{word}\"\n"))
            .unwrap()
            .setup()
            .unwrap();
        assert_eq!(setup.approval_policy, expected, "{word}");
    }
    assert!(matches!(
        parse("approval_policy = \"always\"\n"),
        Err(ConfigError::Value("codex.approval_policy"))
    ));
}

// A mistake in the settings file is named by its line and its kind, so a person finds it from the
// log alone. None of the file's own words is shown: one may be a key (D-071, D-228).
#[test]
fn a_mistake_in_the_settings_file_is_named_by_its_line_and_its_kind() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let missing = Config::read(&path).err().unwrap().to_string();
    assert_eq!(
        missing,
        "the settings file could not be read (entity not found)"
    );

    let owner = format!("owner = \"{HEX}\"");
    let good = [
        "home = \"/secret\"",
        "relays = [\"wss://secret.a\", \"wss://secret.b\"]",
        &owner,
        "name = \"secret\"",
        "prompt = \"owner\"",
        "[codex]",
        "cwd = \"/secret\"",
    ];
    std::fs::write(&path, good.join("\n")).unwrap();
    assert!(Config::read(&path).is_ok(), "the file has no mistake yet");
    // The line that is wrong, what it says, and what a person is told.
    let cases = [
        (
            2,
            "relays = [\"wss://secret.a\" \"wss://secret.b\"]",
            "line 2 lacks a comma",
        ),
        (
            2,
            "relays = \"wss://secret.a\"",
            "line 2 has a value of the wrong type",
        ),
        (3, "", "`owner` is missing"),
        (
            3,
            "owner = \"secret\"",
            "line 3 gives `owner` a value it does not take",
        ),
        (
            4,
            "nam = \"secret\"",
            "line 4 has a key the core does not know",
        ),
        (4, "name \"secret\"", "line 4 has a key without a value"),
        (4, "name = \"secret", "line 4 lacks a closing quote"),
        (
            4,
            "name = secret",
            "line 4 has a value that is missing or not in quotes",
        ),
        (
            4,
            "name =",
            "line 4 has a value that is missing or not in quotes",
        ),
        (
            4,
            "home = \"/secret\"",
            "line 4 has a key that was given before",
        ),
        (4, "name = \"\\secret\"", "line 4 is not valid TOML"),
        (
            5,
            "prompt = \"secret\"",
            "line 5 has a value the setting does not take",
        ),
        (
            5,
            "full_activity = \"secret\"",
            "line 5 has a value the setting does not take",
        ),
        (6, "[codex", "line 6 lacks a closing bracket"),
        (
            6,
            "[connector]\n[codex]",
            "it needs exactly one of the sections `[codex]`, `[acp]`, `[pi]` and `[connector]`",
        ),
        (6, "[secret]", "line 6 has a key the core does not know"),
        (7, "", "`cwd` is missing in the section on line 6"),
        (
            7,
            "cwd = \"/\"\nsandbox = \"secret\"",
            "line 8 gives `codex.sandbox` a value it does not take",
        ),
    ];
    for (line, wrong, told) in cases {
        let mut lines = good;
        lines[line - 1] = wrong;
        std::fs::write(&path, lines.join("\n")).unwrap();
        let error = Config::read(&path).err().unwrap().to_string();
        assert_eq!(error, format!("the settings file is not valid: {told}"));
    }
}

// D-200: per-chat rights changes are on by default and can be turned off in the settings file.
#[test]
fn allow_chat_rights_defaults_to_true_and_can_be_disabled() {
    let base =
        format!("home = \"/tmp/agent\"\nrelays = [\"wss://relay.example\"]\nowner = \"{HEX}\"\n");
    assert!(
        Config::parse(&format!("{base}[connector]\n"))
            .unwrap()
            .allow_chat_rights
    );
    assert!(
        !Config::parse(&format!("{base}allow_chat_rights = false\n[connector]\n"))
            .unwrap()
            .allow_chat_rights
    );
}

// D-204: which group messages the agent answers is `mentions` unless the settings file says
// `every_message`, and no other value is taken.
#[test]
fn answers_defaults_to_mentions() {
    let base =
        format!("home = \"/tmp/agent\"\nrelays = [\"wss://relay.example\"]\nowner = \"{HEX}\"\n");
    let parse = |extra: &str| Config::parse(&format!("{base}{extra}[connector]\n"));
    assert_eq!(parse("").unwrap().answers, Answers::Mentions);
    assert_eq!(
        parse("answers = \"mentions\"\n").unwrap().answers,
        Answers::Mentions
    );
    assert_eq!(
        parse("answers = \"every_message\"\n").unwrap().answers,
        Answers::EveryMessage
    );
    assert!(parse("answers = \"default\"\n").is_err());
}
