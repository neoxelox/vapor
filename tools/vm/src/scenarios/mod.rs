//! The scenario catalog. `all()` is the source of truth for
//! `vapor-vm list` and the docs; ids are stable, and one scenario
//! proves one behaviour.

use crate::scenario::Scenario;

pub mod activity;
pub mod analytics;
pub mod app;
pub mod awake;
pub mod click;
pub mod configuration;
pub mod decisions;
pub mod diagnostics;
pub mod drive;
pub mod finder;
pub mod icon;
pub mod install;
pub mod kept_out;
pub mod keychain;
pub mod login_item;
pub mod long_sync;
pub mod menu;
pub mod messages;
pub mod notifications;
pub mod places;
pub mod protected_folder;
pub mod provider;
pub mod published;
pub mod repositories;
pub mod settings;
pub mod setup;
pub mod sign_in;
pub mod states;
pub mod supervisor;
pub mod sync_now;
pub mod trash;
pub mod uninstall;
pub mod update;
pub mod window;

/// The scenarios with a sign-in to Google Drive. They keep it in the login
/// keychain, some unlock that one with the password of the guest image, and
/// none may reach Google.
pub const GUEST_IMAGE_ONLY: [&str; 9] = [
    "keychain-sign-in",
    "failed-sign-in-says-why",
    "menu-sign-in",
    "sign-in-again-while-one-waits",
    "sign-in-brings-the-app-back",
    "sign-ins-of-two-profiles",
    "quit-ends-a-sign-in",
    "sign-in-and-out-in-settings",
    "provider-change-to-disk",
];

/// The scenarios that show what the app looks like, for a change of the
/// look only (`--look`): each page in both themes, the menu, the switcher
/// with two profiles, the setup, the questions as cards and as sheets, the
/// smallest window, and each mark of the menu bar item. Their pictures are
/// what the owner judges.
pub const LOOK: [&str; 20] = [
    "main-window",
    "menu",
    "settings-pages",
    "menu-two-profiles",
    "every-place",
    "appearance",
    "conflict-answer",
    "type-mismatch-answers",
    "answers-in-the-smallest-window",
    "profile-mode-cancel",
    "cloud-folder-change",
    "trash-empty",
    "add-profile-cancel",
    "uninstall-in-settings-changes-nothing-until-allowed",
    "setup-opens-at-first-start",
    "setup-filesystem",
    "icon-all-in-sync",
    "icon-sync-does-not-run",
    "icon-needs-you",
    "state-syncing",
];

pub fn all() -> Vec<Scenario> {
    let mut list = Vec::new();
    list.extend(install::scenarios());
    list.extend(app::scenarios());
    list.extend(awake::scenarios());
    list.extend(kept_out::scenarios());
    list.extend(activity::scenarios());
    list.extend(analytics::scenarios());
    list.extend(click::scenarios());
    list.extend(states::scenarios());
    list.extend(long_sync::scenarios());
    list.extend(menu::scenarios());
    list.extend(messages::scenarios());
    list.extend(notifications::scenarios());
    list.extend(window::scenarios());
    list.extend(places::scenarios());
    list.extend(decisions::scenarios());
    list.extend(diagnostics::scenarios());
    list.extend(trash::scenarios());
    list.extend(icon::scenarios());
    list.extend(finder::scenarios());
    list.extend(keychain::scenarios());
    list.extend(sign_in::scenarios());
    list.extend(setup::scenarios());
    list.extend(settings::scenarios());
    list.extend(provider::scenarios());
    list.extend(configuration::scenarios());
    list.extend(sync_now::scenarios());
    list.extend(login_item::scenarios());
    list.extend(drive::scenarios());
    list.extend(uninstall::scenarios());
    list.extend(supervisor::scenarios());
    list.extend(update::scenarios());
    list.extend(published::scenarios());
    list.extend(protected_folder::scenarios());
    list.extend(repositories::scenarios());
    // `V101` comes after `V99`, not after `V10`.
    list.sort_by_key(|scenario| (scenario.id.len(), scenario.id));
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_scenario_of_a_list_exists_and_is_named_one_time() {
        let names: std::collections::BTreeSet<&str> =
            all().iter().map(|scenario| scenario.name).collect();
        for list in [&LOOK[..], &GUEST_IMAGE_ONLY[..]] {
            let listed: std::collections::BTreeSet<&str> = list.iter().copied().collect();
            assert_eq!(listed.len(), list.len());
            assert!(listed.is_subset(&names), "{:?}", listed.difference(&names));
        }
    }

    #[test]
    fn scenario_ids_and_names_are_unique() {
        let all = all();
        let mut ids = std::collections::BTreeSet::new();
        let mut names = std::collections::BTreeSet::new();
        for scenario in &all {
            assert!(ids.insert(scenario.id), "duplicate id {}", scenario.id);
            assert!(
                names.insert(scenario.name),
                "duplicate name {}",
                scenario.name
            );
            assert!(
                !scenario.proves.is_empty(),
                "{} proves nothing",
                scenario.id
            );
        }
    }
}
