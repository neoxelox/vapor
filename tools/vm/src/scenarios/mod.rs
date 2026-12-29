//! The scenario catalog. `all()` is the source of truth for
//! `vapor-vm list` and the docs; ids are stable, and one scenario
//! proves one behaviour.

use crate::scenario::Scenario;

pub mod activity;
pub mod app;
pub mod click;
pub mod configuration;
pub mod decisions;
pub mod diagnostics;
pub mod drive;
pub mod finder;
pub mod icon;
pub mod install;
pub mod keychain;
pub mod login_item;
pub mod menu;
pub mod messages;
pub mod notifications;
pub mod places;
pub mod provider;
pub mod settings;
pub mod setup;
pub mod sign_in;
pub mod states;
pub mod sync_now;
pub mod trash;
pub mod uninstall;
pub mod update;
pub mod window;

pub fn all() -> Vec<Scenario> {
    let mut list = Vec::new();
    list.extend(install::scenarios());
    list.extend(app::scenarios());
    list.extend(activity::scenarios());
    list.extend(click::scenarios());
    list.extend(states::scenarios());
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
    list.extend(update::scenarios());
    // `V101` comes after `V99`, not after `V10`.
    list.sort_by_key(|scenario| (scenario.id.len(), scenario.id));
    list
}

#[cfg(test)]
mod tests {
    use super::*;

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
