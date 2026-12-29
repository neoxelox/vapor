//! The scenario catalog. `all()` is the source of truth for
//! `vapor-e2e list` and the docs; ids are stable, order is the run
//! order. One scenario proves one behavior.

use crate::scenario::Scenario;

pub mod basics;
pub mod cli;
pub mod disks;
pub mod drive;
pub mod folders;
pub mod local_shares;
pub mod modes;
pub mod provider;
pub mod repositories;
pub mod resilience;
pub mod service;
pub mod shares;
pub mod structure;
pub mod sync;
pub mod uninstall;
pub mod updates;

pub fn all() -> Vec<Scenario> {
    let mut list = Vec::new();
    list.extend(basics::scenarios());
    list.extend(sync::scenarios());
    list.extend(repositories::scenarios());
    list.extend(cli::scenarios());
    list.extend(structure::scenarios());
    list.extend(resilience::scenarios());
    list.extend(modes::scenarios());
    list.extend(provider::scenarios());
    list.extend(drive::scenarios());
    list.extend(folders::scenarios());
    list.extend(disks::scenarios());
    list.extend(service::scenarios());
    list.extend(shares::scenarios());
    list.extend(local_shares::scenarios());
    list.extend(uninstall::scenarios());
    list.extend(updates::scenarios());
    // Stable run order: S scenarios by their number, then the R phase.
    list.sort_by_key(|scenario| {
        (
            scenario.id.starts_with('R'),
            scenario.id[1..].parse::<u32>().unwrap_or(u32::MAX),
            scenario.id,
        )
    });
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
                "{} has no proves line",
                scenario.id
            );
        }
    }

    #[test]
    fn the_catalog_is_in_the_order_of_the_numbers_also_past_ninety_nine() {
        let ids: Vec<&str> = all().iter().map(|scenario| scenario.id).collect();
        let place = |id: &str| ids.iter().position(|other| *other == id).expect(id);
        assert!(place("S09") < place("S10"));
        assert!(place("S90") < place("S99"));
        assert!(place("S99") < place("S100"));
        assert!(place("S100") < place("R01"));
    }
}
