//! `marmot-agent`: one agent's member of Marmot groups, driving Codex or Pi built in, or a
//! connector on the socket (D-072).
//!
//! ```text
//! marmot-agent init <settings.toml>   make the agent's identity, and print its public key
//! marmot-agent run <settings.toml>    run until stopped
//! marmot-agent groups <settings.toml> print the groups the agent is in, with their ids, for
//!                                     `full_activity`; with the agent stopped (D-136)
//! marmot-agent key <hex or npub>      print a public key in hex, or fail (for the install scripts)
//! marmot-agent key npub <hex or npub>
//!                                     print it as an npub, or fail (for the install scripts, D-245)
//! marmot-agent version                print which core this is, and how new the stores are that it
//!                                     opens, by which the install scripts compare two (D-226)
//! marmot-agent home copy <home> <copy>
//! marmot-agent home restore <copy> <home>
//!                                     copy an agent's account home to a new folder, and put it back,
//!                                     with the agent stopped (for the install scripts, D-245)
//! marmot-agent import <old home> [--harness <name>] [--owner <key>] [--cwd <folder>]
//!                     [--settings <file>] [--leave-running <service>]... [--dry-run]
//!                                     take over one of today's connector installs (D-089)
//! ```

#![cfg_attr(not(test), warn(clippy::too_many_lines))]

use marmot_account::AccountHome;
use marmot_agent::PubKey;
use marmot_agent::config::Config;
use marmot_agent::home;
use marmot_agent::import::{self, Options, Places};
use marmot_agent::keys::{public_key_hex, public_key_npub};
use marmot_agent::marmot::{self, Marmot};
use marmot_agent::run::{Core, Prepared, Store, say_stopped, serve, start_harness};
use marmot_agent::socket::Endpoint;
use marmot_agent::stop::Stop;
use marmot_agent_acp::Acp;
use marmot_agent_codex::Codex;
use marmot_agent_pi::Pi;
use marmot_app::AccountSetupRequest;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|command| command == "version") {
        return version();
    }
    let (Some(command), Some(path)) = (args.get(1), args.get(2)) else {
        return usage();
    };
    if command == "key" {
        // `npub` goes before the key: there, a core that does not know it fails. After the key, such a core
        // would ignore it and print the key in hex.
        let key = match &args[2..] {
            [form, key] if form == "npub" => public_key_npub(key),
            _ => public_key_hex(path),
        };
        return match key {
            Some(key) => {
                println!("{key}");
                ExitCode::SUCCESS
            }
            None => fail("not a public key in hex or as an npub"),
        };
    }
    if command == "import" {
        return match import(path, &args[3..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(why) => fail(&why),
        };
    }
    if command == "home" {
        return home(&args[2..]);
    }
    let mut config = match Config::read(Path::new(path)) {
        Ok(config) => config,
        Err(error) => return fail(&error.to_string()),
    };
    if command == "run" {
        // The agent's folder is the one its settings are in, never the account home (D-192).
        let folder = Path::new(path).parent().unwrap_or(Path::new(""));
        config.welcome = marmot_agent::welcome::Welcome::load(folder);
    }
    // MDK's unoptimised OpenMLS code needs more stack than Rust's default.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(4 * 1024 * 1024)
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(error) => {
            return fail(&format!(
                "the async runtime could not start ({})",
                error.kind()
            ));
        }
    };
    let outcome = match command.as_str() {
        "init" => runtime.block_on(init(&config)),
        "run" => {
            // Listen for SIGTERM first, so a service manager's stop during start-up is heard too.
            let stop = {
                let _context = runtime.enter();
                Stop::listen()
            };
            let ran = runtime.block_on(run(&config, &stop));
            // Why it failed is said first: the program may end with its runtime.
            if let Err(Some(why)) = &ran {
                let _ = fail(why);
            }
            let status = u8::from(ran.is_err());
            stop.end(runtime, status);
            return ExitCode::from(status);
        }
        "groups" => runtime.block_on(groups(&config)),
        _ => return usage(),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => fail(&why),
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: marmot-agent init|run|groups <settings.toml>, or marmot-agent key <hex or npub>"
    );
    eprintln!("       marmot-agent version");
    // By these the install scripts are to tell a core that has the commands from an older one (D-245).
    eprintln!("       marmot-agent key npub <hex or npub>");
    eprintln!("       marmot-agent home copy <home> <copy>");
    eprintln!("       marmot-agent home restore <copy> <home>");
    eprintln!(
        "       marmot-agent import <old home> [--harness <name>] [--owner <key>] \
         [--cwd <folder>] [--settings <file>] [--leave-running <service>]... [--dry-run]"
    );
    ExitCode::from(2)
}

fn fail(why: &str) -> ExitCode {
    eprintln!("marmot-agent: {why}");
    ExitCode::FAILURE
}

/// Prints which core this is, and the newest stores it opens (D-226).
fn version() -> ExitCode {
    println!("marmot-agent {}", marmot_agent::version::name());
    match marmot_agent::version::stores() {
        Ok([account, shared, cache, state]) => {
            println!("stores {account} {shared} {cache} {state}");
            ExitCode::SUCCESS
        }
        Err(why) => fail(why),
    }
}

/// Copies an agent's account home, or puts a copy back (D-245). Ends with 1 if it failed and the home is whole,
/// and with 3 if the home may hold parts of both.
fn home(args: &[String]) -> ExitCode {
    let [what, from, to] = args else {
        return usage();
    };
    let (Ok(from), Ok(to)) = (std::path::absolute(from), std::path::absolute(to)) else {
        return fail("the paths could not be read");
    };
    let done = match what.as_str() {
        "copy" => home::copy(&from, &to, home::WAIT),
        "restore" => home::restore(&from, &to, home::WAIT),
        _ => return usage(),
    };
    let Err(why) = done else {
        return ExitCode::SUCCESS;
    };
    let failed = fail(&why.to_string());
    // If that cannot be told, it may.
    if what == "restore" && home::in_parts(&to).unwrap_or(true) {
        return ExitCode::from(3);
    }
    failed
}

/// Makes the agent's identity in its home: keys, relay lists and a key package, so it can be
/// invited.
async fn init(config: &Config) -> Result<(), String> {
    // Read from MDK's account records alone, before the store is opened: a newer core moves a store
    // forward as it opens it, out of reach of the older core an upgrade may put back (D-159).
    no_identity(&AccountHome::open(&config.home))?;
    let (home, _, runtime) = marmot::open(config)?;
    // And once more with MDK's lock, as a restore may have put one back until then (D-245).
    no_identity(&home)?;
    let relays: Vec<cgka_traits::TransportEndpoint> = config
        .relays
        .iter()
        .map(|r| cgka_traits::TransportEndpoint(r.clone()))
        .collect();
    let setup = AccountSetupRequest {
        default_relays: relays.clone(),
        bootstrap_relays: relays,
        publish_initial_key_package: true,
        ..AccountSetupRequest::default()
    };
    let made = (runtime.create_identity(setup).await)
        .map_err(|error| format!("the identity could not be made ({})", marmot::kind(&error)))?;
    runtime.shutdown().await;
    // The agent's own public key, for its owner to invite it.
    println!("{}", made.account.account_id_hex);
    Ok(())
}

/// Refuses a home that has an identity, as a core runs only one (D-072).
fn no_identity(home: &AccountHome) -> Result<(), String> {
    let has_one = (home.accounts()).is_ok_and(|a| a.iter().any(|a| a.local_signing));
    if has_one {
        return Err("the home already has an identity".into());
    }
    Ok(())
}

/// Prints each group the agent is in, for the owner to choose the ids `full_activity` lists
/// (D-136): to the terminal only, as a group's id is never logged (D-071). It opens the home
/// without starting MDK, so nothing is fetched or sent, and only while the agent is stopped.
async fn groups(config: &Config) -> Result<(), String> {
    let (home, app, runtime) = marmot::open(config)?;
    let account = marmot::identity(&home)?;
    let marmot = Marmot {
        runtime: runtime.clone(),
        app,
        label: account.label,
        agent: PubKey(account.account_id_hex),
        faults: Default::default(),
    };
    let listed = marmot.listed(&config.owner, &config.full_activity);
    runtime.shutdown().await;
    let listed = listed.map_err(|_| "the agent's groups could not be read")?;
    print!("{}", marmot_agent::groups::table(&listed));
    Ok(())
}

/// Runs the agent until it is asked to stop or its harness ends. A stop ends start-up too, so an
/// MDK or a harness that is slow to start is not waited for, and it ends MDK in the time it has
/// left (D-220). An error says why, or nothing when the log has said it already.
async fn run(config: &Config, stop: &Stop) -> Result<(), Option<String>> {
    let (home, app, runtime) = marmot::open(config)?;
    let account = marmot::identity(&home)?;
    // Subscribe before starting, so what MDK delivers while it starts is not missed, and before
    // the harness starts, so what arrives while it starts is not taken as history.
    let live = marmot::subscribe(&runtime);
    // Saved before anything is waited for: this start can end before the core runs, and what
    // arrived meanwhile is no history for the next one (D-231).
    Store::new(&config.home).note_start(live.since)?;
    let Some(started) = stop.unless_asked(runtime.start()).await else {
        stop.shut_down(async move { runtime.shutdown().await })
            .await;
        return Ok(());
    };
    started.map_err(|error| {
        let kind = marmot::kind(&error);
        format!("MDK could not start the account ({kind})")
    })?;
    let marmot = Marmot {
        runtime: runtime.clone(),
        app,
        label: account.label,
        agent: PubKey(account.account_id_hex),
        faults: Default::default(),
    };
    let ran = match (&config.codex, &config.acp, config.pi_setup()) {
        (Some(codex), _, _) => {
            let setup = config.setup().map_err(|e| e.to_string())?;
            match start_harness(stop, "Codex", Codex::start(&codex.program, setup)).await? {
                Some(driver) => {
                    let core = Core::new(marmot.clone(), driver, config, Store::new(&config.home))?;
                    ready();
                    core.run(live, stop.asked()).await
                }
                None => Ok(()),
            }
        }
        (None, Some(acp), _) => {
            let starting = async {
                let mut driver = Acp::start(&acp.command, &acp.cwd, &acp.name).await?;
                // Unless the settings switch it off: the server listens on the loopback address (D-110).
                if acp.send_files {
                    driver.serve_files().await?;
                }
                Ok(driver)
            };
            match start_harness(stop, "the ACP agent", starting).await? {
                Some(driver) => {
                    let core = Core::new(marmot.clone(), driver, config, Store::new(&config.home))?;
                    ready();
                    core.run(live, stop.asked()).await
                }
                None => Ok(()),
            }
        }
        (None, None, Some(setup)) => match start_harness(stop, "Pi", Pi::start(setup)).await? {
            Some(driver) => {
                let core = Core::new(marmot.clone(), driver, config, Store::new(&config.home))?;
                ready();
                core.run(live, stop.asked()).await
            }
            None => Ok(()),
        },
        (None, None, None) => {
            let since = live.since;
            drop(live);
            // Validate config and saved state before opening the socket or reporting readiness,
            // matching the built-in drivers (#284).
            Prepared::load(config, Store::new(&config.home))?;
            let endpoint = Endpoint::in_home(&config.home);
            let (listener, token) = (endpoint.listen())
                .map_err(|error| format!("the socket could not be opened ({})", error.kind()))?;
            // A connector can connect from now on: the core is ready, whether or not one has.
            ready();
            let (marmot, stop) = (marmot.clone(), stop.asked());
            serve(marmot, config, &config.home, listener, token, since, stop).await
        }
    };
    // A core that was still there when the stop came has said so by now.
    let said = say_stopped(marmot, config, Store::new(&config.home), stop.asked()).await;
    stop.shut_down(async move { runtime.shutdown().await })
        .await;
    ran.and(said).map_err(|_said| None)
}

/// Tells the service manager, if there is one, that the store is open and the driver started
/// (D-178). A core that cannot say so runs on: systemd then counts its start as failed once it has
/// waited, and the installer puts back what it changed.
fn ready() {
    if let Err(why) = marmot_agent::ready::tell() {
        eprintln!("marmot-agent: {why}");
    }
}

/// Takes over one of today's connector installs: plans, prints the plan, and carries it out
/// unless `--dry-run` is given.
fn import(home: &str, rest: &[String]) -> Result<(), String> {
    let mut options = Options {
        home: std::path::absolute(home).map_err(|_| "the old home's path could not be read")?,
        harness: None,
        owner: None,
        cwd: None,
        settings: None,
        leave_running: Vec::new(),
        places: Places::of_this_user()?,
        now: std::time::SystemTime::now(),
    };
    let mut dry_run = false;
    let mut rest = rest.iter();
    while let Some(flag) = rest.next() {
        // An option where a value belongs is a mistake, never the value: `--settings --dry-run`
        // must not write the settings to `--dry-run` and carry the import out.
        let mut value = || match rest.next() {
            Some(value) if !value.starts_with('-') => Ok(value.clone()),
            _ => Err(format!("`{flag}` needs a value; nothing was changed")),
        };
        match flag.as_str() {
            "--harness" => options.harness = Some(value()?),
            "--owner" => options.owner = Some(value()?),
            // Whole, so that the settings, and the commands printed afterwards, work from any folder.
            "--cwd" => {
                let cwd = std::path::absolute(value()?)
                    .map_err(|_| "the work folder's path could not be read")?;
                options.cwd = Some(cwd.to_string_lossy().into_owned());
            }
            "--settings" => {
                let settings = std::path::absolute(value()?)
                    .map_err(|_| "the settings' path could not be read")?;
                options.settings = Some(settings);
            }
            "--leave-running" => options.leave_running.push(value()?),
            "--dry-run" => dry_run = true,
            _ => return Err(format!("`{flag}` is not an option of import")),
        }
    }
    let mut services = import::services::System::default();
    let plan = import::plan(&options, &mut services)?;
    let mut out = std::io::stdout();
    plan.print(&mut out)
        .map_err(|_| "the plan could not be printed")?;
    if dry_run {
        println!("\nDry run: nothing was changed.");
        return Ok(());
    }
    println!();
    import::carry_out(&options, &plan, &mut services, &mut out)
}
