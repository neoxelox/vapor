//! The contract of [`AppInstall`], run by the tests of this crate
//! against the fake and by a Tier VM program against the native one. No
//! shipping code calls it.
//!
//! The native one removes the app of the machine that it runs on, which
//! no test may do on a contributor's device. So the body is public, and
//! the program runs it inside a virtual machine
//! (`docs/development/vm-verification.md`).

use std::time::Instant;

use super::{AppInstall, AppProcess, AskAt, Command, Look};
use crate::service::contract::Verdict;

/// The points of the contract, in the order of a run: the name that a
/// verdict carries, and the promise of the trait that it checks.
pub const POINTS: [(&str, &str); 9] = [
    ("look", "a look finds each thing that an install left"),
    (
        "end-app",
        "the process of the app is gone when the end returns, and an end with no app succeeds",
    ),
    (
        "login-item",
        "a removal of the login item leaves none and the rest of the install whole, and a \
         second one finds none",
    ),
    (
        "preferences",
        "a removal of the preferences leaves none, and one with none there succeeds",
    ),
    ("dropped-rights", "rights that are dropped remove nothing"),
    (
        "remove",
        "a removal takes the record, the command, and the app, and a second one succeeds",
    ),
    (
        "nothing-there",
        "a look after a removal finds nothing of the install",
    ),
    (
        "other-command",
        "a removal leaves a command that another program put on the PATH",
    ),
    (
        "app-link",
        "an app that is a link goes as a link, and the folder that it leads to stays whole",
    ),
];

/// What the contract needs from a device besides the trait. Its account
/// gets administrator rights with no password.
pub trait AppInstallHost {
    type Install: AppInstall;

    fn app_install(&self) -> &Self::Install;

    /// Installs the app, starts it, and gives it a preference. The app
    /// registers its login item.
    fn install(&self) -> Result<(), String>;

    /// Whether the OS has the login item of the app.
    fn login_item_registered(&self) -> bool;

    /// Puts something that is not of Vapor at the path of the command.
    fn put_another_command(&self) -> Result<(), String>;

    /// Moves the app to another folder and puts a link to it at its
    /// place.
    fn put_the_app_behind_a_link(&self) -> Result<(), String>;

    /// Whether the app is still whole in that folder.
    fn the_app_behind_the_link_is_whole(&self) -> bool;
}

type Check<H> = fn(&H) -> Result<(), String>;

/// Runs every point against `host`, in the order of [`POINTS`]. The
/// points share one device, and each starts from what it needs.
pub fn run<H: AppInstallHost>(host: &H) -> Vec<Verdict> {
    let checks: [Check<H>; POINTS.len()] = [
        look,
        end_app,
        login_item,
        preferences,
        dropped_rights,
        remove,
        nothing_there,
        other_command,
        app_link,
    ];
    POINTS
        .iter()
        .zip(checks)
        .map(|((point, promise), check)| {
            let started = Instant::now();
            let failure = check(host).err();
            Verdict {
                point,
                promise,
                failure,
                elapsed: started.elapsed(),
            }
        })
        .collect()
}

fn look<H: AppInstallHost>(host: &H) -> Result<(), String> {
    host.install()?;
    let found = look_of(host)?;
    expect(
        found.app
            && found.command == Command::OfTheApp
            && found.package_record
            && found.preferences
            && found.app_process == AppProcess::Runs
            && !found.runs_for_another_account
            && found.needs_an_administrator(),
        || format!("after an install the look is {found:?}"),
    )
}

fn end_app<H: AppInstallHost>(host: &H) -> Result<(), String> {
    host.install()?;
    for round in ["the end", "the second end"] {
        done(round, host.app_install().end_app())?;
        let found = look_of(host)?;
        expect(found.app_process == AppProcess::None, || {
            format!("when {round} returned, the look is {found:?}")
        })?;
    }
    let found = look_of(host)?;
    expect(found.app && found.preferences, || {
        format!("an end removes nothing, and the look is {found:?}")
    })
}

fn login_item<H: AppInstallHost>(host: &H) -> Result<(), String> {
    host.install()?;
    expect(host.login_item_registered(), || {
        "after an install the app has no login item".to_string()
    })?;
    done("the end of the app", host.app_install().end_app())?;
    let removed = host
        .app_install()
        .remove_login_item()
        .map_err(|error| format!("the removal failed: {error}"))?;
    expect(removed && !host.login_item_registered(), || {
        format!(
            "the removal said {removed}, and the login item is {}",
            if host.login_item_registered() {
                "still there"
            } else {
                "gone"
            }
        )
    })?;
    let again = host
        .app_install()
        .remove_login_item()
        .map_err(|error| format!("the second removal failed: {error}"))?;
    expect(!again, || {
        "the second removal found a login item".to_string()
    })?;
    let found = look_of(host)?;
    expect(
        found.app
            && found.preferences
            && found.package_record
            && found.command == Command::OfTheApp,
        || format!("the removal of the login item took more, and the look is {found:?}"),
    )
}

fn preferences<H: AppInstallHost>(host: &H) -> Result<(), String> {
    host.install()?;
    done("the end of the app", host.app_install().end_app())?;
    for round in ["the removal", "the second removal"] {
        done(round, host.app_install().remove_preferences())?;
        let found = look_of(host)?;
        expect(!found.preferences, || {
            format!("after {round} of the preferences the look is {found:?}")
        })?;
    }
    Ok(())
}

fn dropped_rights<H: AppInstallHost>(host: &H) -> Result<(), String> {
    host.install()?;
    let before = look_of(host)?;
    let rights = host
        .app_install()
        .authorize(AskAt::Terminal)
        .map_err(|error| format!("the question for the rights failed: {error}"))?;
    let with_rights = look_of(host)?;
    drop(rights);
    let after = look_of(host)?;
    expect(before == with_rights && before == after, || {
        format!("the look was {before:?}, {with_rights:?} with the rights, then {after:?}")
    })
}

fn remove<H: AppInstallHost>(host: &H) -> Result<(), String> {
    host.install()?;
    done("the end of the app", host.app_install().end_app())?;
    for round in ["the removal", "the second removal"] {
        remove_with_rights(host, round)?;
        let found = look_of(host)?;
        expect(!found.needs_an_administrator(), || {
            format!("after {round} the look is {found:?}")
        })?;
    }
    Ok(())
}

fn nothing_there<H: AppInstallHost>(host: &H) -> Result<(), String> {
    host.install()?;
    done("the end of the app", host.app_install().end_app())?;
    done("the preferences", host.app_install().remove_preferences())?;
    remove_with_rights(host, "the removal")?;
    let found = look_of(host)?;
    let nothing = Look {
        other_accounts: found.other_accounts,
        ..Look::default()
    };
    expect(found == nothing, || {
        format!("after everything is removed the look is {found:?}")
    })
}

fn other_command<H: AppInstallHost>(host: &H) -> Result<(), String> {
    host.install()?;
    done("the end of the app", host.app_install().end_app())?;
    host.put_another_command()?;
    remove_with_rights(host, "the removal")?;
    let found = look_of(host)?;
    expect(
        found.command == Command::OfAnotherProgram && !found.needs_an_administrator(),
        || format!("after the removal the look is {found:?}"),
    )
}

fn app_link<H: AppInstallHost>(host: &H) -> Result<(), String> {
    host.install()?;
    done("the end of the app", host.app_install().end_app())?;
    host.put_the_app_behind_a_link()?;
    remove_with_rights(host, "the removal")?;
    let found = look_of(host)?;
    expect(!found.app, || {
        format!("after the removal the look is {found:?}")
    })?;
    expect(host.the_app_behind_the_link_is_whole(), || {
        "the removal went through the link and took files of the folder behind it".to_string()
    })
}

fn look_of<H: AppInstallHost>(host: &H) -> Result<Look, String> {
    host.app_install()
        .look()
        .map_err(|error| format!("the look failed: {error}"))
}

fn remove_with_rights<H: AppInstallHost>(host: &H, what: &str) -> Result<(), String> {
    let rights = host
        .app_install()
        .authorize(AskAt::Terminal)
        .map_err(|error| format!("the question for the rights failed: {error}"))?;
    done(what, rights.remove())
}

fn done(what: &str, result: Result<(), super::AppInstallError>) -> Result<(), String> {
    result.map_err(|error| format!("{what} failed: {error}"))
}

fn expect(holds: bool, otherwise: impl FnOnce() -> String) -> Result<(), String> {
    if holds { Ok(()) } else { Err(otherwise()) }
}
