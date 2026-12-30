//! `vapor-vm`: the Tier VM command. `scripts/vm.sh` wraps it.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use vapor_e2e::Failure;
use vapor_e2e::git_work::Order;
use vapor_e2e::runner::default_seed_for;
use vapor_vm::e2e::{self, E2eOptions};
use vapor_vm::places::DEFAULT_WAIT;
use vapor_vm::runner::{self, RunOptions};
use vapor_vm::scenario::GuestKind;
use vapor_vm::scenarios;

#[derive(Parser, Debug)]
#[command(
    name = "vapor-vm",
    about = "Vapor virtual machine verification harness"
)]
struct Args {
    /// Repository root (default: discovered from the executable path).
    #[arg(long, global = true)]
    repo_root: Option<PathBuf>,
    /// Read the options and do nothing: `scripts/vm.sh` asks this
    /// before it builds the installer.
    #[arg(long, global = true, hide = true)]
    check_options: bool,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Run the scenario suite.
    Run {
        /// Scenario ids or names to run (repeatable, comma-separated).
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        /// Run the few scenarios that show what the app looks like, for
        /// a change that touches the look and nothing else.
        #[arg(long, conflicts_with_all = ["only", "drive"])]
        look: bool,
        /// Keep the guest of a failed scenario, stopped, for a look.
        #[arg(long)]
        keep: bool,
        /// Record a video of each scenario. For a change that moves on
        /// the screen; the screenshots cover a screen that does not.
        #[arg(long)]
        video: bool,
        /// Write the JSON report here (default: inside the run directory).
        #[arg(long)]
        json: Option<PathBuf>,
        /// How many seconds a guest waits for its place behind a guest
        /// that no run owns: a manual guest, a kept guest, a VM of
        /// someone else. A wait behind a run has no limit.
        #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_WAIT.as_secs())]
        wait: u64,
        /// The installer of an older build, for the scenarios of an
        /// update and its rollback, in place of the one of the last
        /// published version.
        #[arg(long, value_name = "INSTALLER", value_parser = runner::previous_installer)]
        previous: Option<PathBuf>,
        /// Run the scenarios against Google Drive, and no other. The
        /// guest has a route to the Internet and the sign-in of the
        /// dedicated test account, which ends after 7 days: a run with
        /// none, or with one that is over, stops before it starts a
        /// guest.
        #[arg(long, conflicts_with_all = ["keep", "previous"])]
        drive: bool,
        /// For the scenarios that draw their steps (default: the same steps
        /// each time for the whole suite, and other ones in each run that
        /// names its scenarios). Such a scenario says its seed.
        #[arg(long)]
        seed: Option<u64>,
        /// Run the scenarios on this machine and not in a guest. Only
        /// for a GitHub-hosted runner, a virtual Mac that is thrown away
        /// after its job: the run replaces the installed Vapor. The
        /// scenarios that need a fresh guest, and those with a sign-in to
        /// Google Drive, cannot run.
        #[arg(long, conflicts_with_all = ["keep", "previous", "drive"])]
        here: bool,
    },
    /// What the harness runs in a guest next to the product: work of git,
    /// or a check of what it left. Not for a person.
    #[command(hide = true)]
    Git {
        /// An order of `vapor_e2e::git_work`, as JSON.
        order: String,
    },
    /// Run scenarios of Tier E2E in a guest. With no `--only`: each one
    /// that attaches a disk image, which no Mac of a contributor runs.
    E2e {
        /// Scenario ids or names of Tier E2E (repeatable,
        /// comma-separated).
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        /// How many seconds the guest waits for its place behind a
        /// guest that no run owns. A wait behind a run has no limit.
        #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_WAIT.as_secs())]
        wait: u64,
    },
    /// List the scenarios with the guest each one needs.
    List,
    /// Download the installers of the published versions, pull the guest
    /// image when it is missing, and make the prepared guest. The one
    /// command that uses the network.
    Setup {
        /// Only the installers, for the scenarios of an update.
        #[arg(long)]
        installers: bool,
    },
    /// Start a guest with the build installed, for manual work.
    Guest {
        /// Show the guest's screen in a window on this Mac, to use the
        /// app in it by hand. Only when a person asked to look.
        #[arg(long)]
        window: bool,
        /// Take the place of the fresh guests, not the one of the
        /// shared guest: the scenarios of the installed app, and a
        /// manual guest of another checkout, still run next to it.
        #[arg(long)]
        second: bool,
        /// Give the guest a route to the Internet, to test what needs
        /// it, such as a real cloud provider. A guest has none without
        /// this option.
        #[arg(long)]
        internet: bool,
        /// How many seconds the guest waits for its place behind a
        /// guest that no run owns. A wait behind a run has no limit.
        #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_WAIT.as_secs())]
        wait: u64,
    },
    /// Stop and delete every guest of this checkout: a manual guest,
    /// a guest that `--keep` left, a guest of a run that was killed.
    GuestStop,
    /// Stop and delete the guests of this checkout, and the prepared
    /// guests unless another checkout needs them. The image stays.
    Clean,
}

fn git(order: &str) -> Result<serde_json::Value, Failure> {
    serde_json::from_str::<Order>(order)?.run()
}

fn main() -> ExitCode {
    let args = Args::parse();
    if args.check_options {
        return ExitCode::SUCCESS;
    }
    // Needs no repository: a guest has none.
    if let Cmd::Git { order } = &args.command {
        return match git(order) {
            Ok(answer) => {
                println!("{answer}");
                ExitCode::SUCCESS
            }
            Err(failure) => {
                eprintln!("{failure}");
                ExitCode::FAILURE
            }
        };
    }
    let repo_root = match args
        .repo_root
        .clone()
        .map(Ok)
        .unwrap_or_else(runner::discover_repo_root)
    {
        Ok(root) => root,
        Err(failure) => {
            eprintln!("[vm] {failure}");
            return ExitCode::from(2);
        }
    };
    let outcome = match args.command {
        Cmd::Run {
            only,
            look,
            keep,
            video,
            json,
            wait,
            previous,
            drive,
            seed,
            here,
        } => runner::run(&RunOptions {
            repo_root,
            seed: seed.unwrap_or_else(|| default_seed_for(&only)),
            only: if look {
                scenarios::LOOK.map(str::to_string).to_vec()
            } else {
                only
            },
            keep,
            video,
            json,
            wait: Duration::from_secs(wait),
            previous,
            drive,
            here,
        }),
        Cmd::Git { .. } => unreachable!("answered before the repository was looked for"),
        Cmd::E2e { only, wait } => e2e::run(&E2eOptions {
            repo_root,
            only,
            wait: Duration::from_secs(wait),
        }),
        Cmd::List => {
            for scenario in scenarios::all() {
                let guest = match scenario.guest {
                    GuestKind::Fresh => "fresh",
                    GuestKind::Update => "update",
                    GuestKind::Published | GuestKind::Recorded => "published",
                    GuestKind::Shared(_) => "shared",
                    GuestKind::Drive | GuestKind::DrivePublished => "drive",
                };
                println!(
                    "{}  {:<24} {:<9} {}",
                    scenario.id, scenario.name, guest, scenario.proves
                );
            }
            Ok(true)
        }
        Cmd::Setup { installers } => runner::setup(&repo_root, installers).map(|()| true),
        Cmd::Guest {
            window,
            second,
            internet,
            wait,
        } => runner::manual_guest(
            &repo_root,
            window,
            second,
            internet,
            Duration::from_secs(wait),
        )
        .map(|()| true),
        Cmd::GuestStop => runner::stop_guests(&repo_root).map(|count| {
            println!("[vm] deleted {count} guest(s) of this checkout");
            true
        }),
        Cmd::Clean => runner::clean(&repo_root).map(|count| {
            println!("[vm] deleted {count} VM(s) of the tier");
            true
        }),
    };
    match outcome {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(failure) => {
            eprintln!("[vm] {failure}");
            ExitCode::from(2)
        }
    }
}
