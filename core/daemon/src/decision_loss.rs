//! What each option of a question loses: nothing, data that goes to a
//! trash, or data that is gone for good. A surface reads it and asks
//! for a confirmation before an answer with no undo.
//!
//! The value is computed when a question is read, and no question
//! stores it: the user can turn the trash off after the question was
//! asked. Design: `docs/architecture/data-flow.md` §Decisions.

use crate::trash::TrashSettings;
use serde_json::Value;
use vapor_shared::config::VaporConfigLoadResult;
use vapor_shared::constants::config::KEY_TRASH;
use vapor_shared::constants::decision::{
    KIND_CLOUD_ONLY_FILES, KIND_CONFLICT, KIND_ONE_WAY_MODE, KIND_ROOT_MISSING, KIND_ROOT_REPLACED,
    KIND_TYPE_MISMATCH, KIND_UNSYNCABLE_NAME, LOSS_NONE, LOSS_PERMANENT, LOSS_TRASH, OPTION_ENABLE,
    OPTION_KEEP, OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD, OPTION_PREFER_LOCAL, OPTION_REATTACH,
    OPTION_RECREATE, OPTION_REMOVE, OPTION_SKIP,
};

/// What an option loses, the least first. Where one part of an answer
/// goes to a trash and another part is gone for good, the option is
/// [`Self::Permanent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Loss {
    /// The answer removes and overwrites nothing.
    None,
    /// What the answer removes goes to a trash.
    Trash,
    /// What the answer removes or overwrites has no undo.
    Permanent,
}

impl Loss {
    /// The value that every `--json` payload holds.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => LOSS_NONE,
            Self::Trash => LOSS_TRASH,
            Self::Permanent => LOSS_PERMANENT,
        }
    }

    /// The loss that [`Self::as_str`] wrote.
    pub fn from_value(value: &str) -> Option<Self> {
        [Self::None, Self::Trash, Self::Permanent]
            .into_iter()
            .find(|loss| loss.as_str() == value)
    }

    fn of_a_removal(kept_in_a_trash: bool) -> Self {
        if kept_in_a_trash {
            Self::Trash
        } else {
            Self::Permanent
        }
    }
}

/// Which sides of a profile keep a removed file in a trash now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trashes {
    pub device: bool,
    pub cloud: bool,
}

impl Trashes {
    /// The two sides of the profile `profile_id`. What the file does not
    /// say counts as no trash: a profile that it does not name (a file
    /// that does not parse names none), and a `trash` of the wrong
    /// shape, for which the daemon keeps the value that it read before.
    pub fn of_profile(load: &VaporConfigLoadResult, profile_id: &str) -> Self {
        let mut trash = TrashSettings::resolve(&load.config);
        trash.enabled &= !load.invalid_keys.contains(&KEY_TRASH);
        crate::profiles::resolve_profiles(&load.config)
            .iter()
            .find(|profile| profile.id == profile_id)
            .map_or(
                Self {
                    device: false,
                    cloud: false,
                },
                |profile| Self::under(&trash, &profile.provider_kind),
            )
    }

    /// The two sides of a profile at the provider `provider_kind`, under
    /// these settings. With a retention of zero the next purge takes the
    /// file, so that is no trash.
    pub fn under(settings: &TrashSettings, provider_kind: &str) -> Self {
        let enabled = settings.enabled && !settings.retention.is_zero();
        Self {
            device: enabled,
            cloud: vapor_providers::keeps_removed_files(provider_kind, enabled),
        }
    }
}

/// What the answer `option` to a question of `kind` loses. A kind or an
/// option with no rule here is [`Loss::Permanent`], so no surface lets
/// an answer through that nobody looked at.
pub fn of_option(kind: &str, option: &str, evidence: &Value, trashes: Trashes) -> Loss {
    match (kind, option) {
        // In a mirror these two end its confirmation: the profile asks
        // again before the mirror overwrites or removes anything.
        (KIND_ROOT_MISSING, OPTION_RECREATE) | (KIND_ROOT_REPLACED, OPTION_REATTACH) => Loss::None,
        (KIND_UNSYNCABLE_NAME, OPTION_SKIP)
        | (KIND_CLOUD_ONLY_FILES, OPTION_KEEP)
        | (KIND_TYPE_MISMATCH, OPTION_KEEP_BOTH) => Loss::None,
        (KIND_TYPE_MISMATCH, OPTION_PREFER_LOCAL) | (KIND_CLOUD_ONLY_FILES, OPTION_REMOVE) => {
            Loss::of_a_removal(trashes.cloud)
        }
        (KIND_TYPE_MISMATCH, OPTION_PREFER_CLOUD) => Loss::of_a_removal(trashes.device),
        (KIND_CONFLICT, kept) if holds_only(evidence, kept) => Loss::None,
        // The other versions leave this device, and then their cloud
        // files go. The cloud may not hold a version yet, so only the
        // trash of this device counts.
        (KIND_CONFLICT, _) => Loss::of_a_removal(trashes.device),
        // A mirror overwrites, and an overwrite has no undo.
        (KIND_ONE_WAY_MODE, OPTION_ENABLE) => Loss::Permanent,
        _ => Loss::Permanent,
    }
}

/// Whether the version `kept` is the only one that the question lists.
fn holds_only(evidence: &Value, kept: &str) -> bool {
    evidence["versions"]
        .as_array()
        .is_some_and(|versions| matches!(versions.as_slice(), [only] if only["file"] == kept))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;
    use vapor_shared::SyncMode;
    use vapor_shared::constants::provider::{FILESYSTEM, GDRIVE};

    const COPY: &str = "report~conflict-other-mac-1750000000123.md";

    /// The profile `photos` with its cloud at `provider`, and `trash` as
    /// the group of that name.
    fn load(provider: &str, trash: Value) -> VaporConfigLoadResult {
        loaded(serde_json::json!({
            "trash": trash,
            "profiles": [{
                "id": "photos",
                "provider": provider,
                "localRoot": "/home/sam/Photos",
                "cloudRoot": "/Photos",
            }],
        }))
    }

    fn loaded(document: Value) -> VaporConfigLoadResult {
        vapor_shared::config::load_from_document(document.as_object().expect("an object"))
    }

    fn versions(files: &[&str]) -> Value {
        serde_json::json!({
            "versions": files
                .iter()
                .map(|file| serde_json::json!({ "file": file }))
                .collect::<Vec<_>>(),
        })
    }

    /// One row: a kind, an option, the evidence, and what the option
    /// loses with the trash on and off, on a disk and in Google Drive.
    struct Row {
        kind: &'static str,
        option: &'static str,
        evidence: Value,
        disk: [Loss; 2],
        drive: [Loss; 2],
    }

    fn rows() -> Vec<Row> {
        let row = |kind, option, evidence, disk, drive| Row {
            kind,
            option,
            evidence,
            disk,
            drive,
        };
        let nothing = [Loss::None; 2];
        let by_the_setting = [Loss::Trash, Loss::Permanent];
        let for_good = [Loss::Permanent; 2];
        let none = Value::Null;
        vec![
            row(
                KIND_ROOT_MISSING,
                OPTION_RECREATE,
                none.clone(),
                nothing,
                nothing,
            ),
            row(
                KIND_ROOT_REPLACED,
                OPTION_REATTACH,
                none.clone(),
                nothing,
                nothing,
            ),
            row(
                KIND_UNSYNCABLE_NAME,
                OPTION_SKIP,
                none.clone(),
                nothing,
                nothing,
            ),
            row(
                KIND_TYPE_MISMATCH,
                OPTION_KEEP_BOTH,
                none.clone(),
                nothing,
                nothing,
            ),
            row(
                KIND_TYPE_MISMATCH,
                OPTION_PREFER_LOCAL,
                none.clone(),
                by_the_setting,
                [Loss::Trash; 2],
            ),
            row(
                KIND_TYPE_MISMATCH,
                OPTION_PREFER_CLOUD,
                none.clone(),
                by_the_setting,
                by_the_setting,
            ),
            row(
                KIND_CLOUD_ONLY_FILES,
                OPTION_KEEP,
                none.clone(),
                nothing,
                nothing,
            ),
            row(
                KIND_CLOUD_ONLY_FILES,
                OPTION_REMOVE,
                none.clone(),
                by_the_setting,
                [Loss::Trash; 2],
            ),
            row(KIND_ONE_WAY_MODE, OPTION_ENABLE, none, for_good, for_good),
            // The copies that go can be on this device only.
            row(
                KIND_CONFLICT,
                "report.md",
                versions(&["report.md", COPY]),
                by_the_setting,
                by_the_setting,
            ),
            row(
                KIND_CONFLICT,
                COPY,
                versions(&["report.md", COPY]),
                by_the_setting,
                by_the_setting,
            ),
            // The last copy takes the name, and no other version goes.
            row(KIND_CONFLICT, COPY, versions(&[COPY]), nothing, nothing),
        ]
    }

    #[test]
    fn each_option_says_what_it_loses_for_each_trash_and_each_provider() {
        for row in rows() {
            for (provider, wanted) in [(FILESYSTEM, row.disk), (GDRIVE, row.drive)] {
                for (enabled, wanted) in [true, false].into_iter().zip(wanted) {
                    let load = load(provider, serde_json::json!({ "enabled": enabled }));
                    let trashes = Trashes::of_profile(&load, "photos");
                    assert_eq!(
                        of_option(row.kind, row.option, &row.evidence, trashes),
                        wanted,
                        "{} {} with {provider}, trash {enabled}",
                        row.kind,
                        row.option
                    );
                }
            }
        }
    }

    /// A question that offers one more option needs a rule for it: with
    /// none, every surface asks for a confirmation that it may not need.
    /// A question about a replaced root has its one option where it asks,
    /// and the options of a conflict are file names, so they are not here.
    #[test]
    fn every_option_in_a_fixed_list_has_a_row() {
        use crate::root_identity::{RootSide, missing_options};
        let object = vapor_providers::UnlistedObject {
            id: "id-1".to_string(),
            name: "Budget".to_string(),
            modified_at_ms: 1,
            size: None,
            folder: false,
        };
        let offered = [
            (
                KIND_ROOT_MISSING,
                missing_options(RootSide::Local, SyncMode::TwoWay),
            ),
            (
                KIND_TYPE_MISMATCH,
                crate::type_mismatch::options(true).to_vec(),
            ),
            (
                KIND_TYPE_MISMATCH,
                crate::type_mismatch::options_about_a_link(true, true).to_vec(),
            ),
            (KIND_UNSYNCABLE_NAME, crate::unsyncable::options().to_vec()),
            (
                KIND_ONE_WAY_MODE,
                crate::one_way::options(SyncMode::PullOnly).to_vec(),
            ),
            (
                KIND_CLOUD_ONLY_FILES,
                crate::cloud_only_files::options(
                    &[object],
                    crate::cloud_only_files::Here::at(Path::new("/home/sam/gone")),
                )
                .to_vec(),
            ),
        ];
        let with_a_row: BTreeSet<_> = rows().iter().map(|row| (row.kind, row.option)).collect();
        for (kind, options) in offered {
            assert!(!options.is_empty(), "{kind}");
            for option in options {
                assert!(
                    with_a_row.contains(&(kind, option.key.as_str())),
                    "{kind} {} has no row",
                    option.key
                );
            }
        }
    }

    #[test]
    fn what_this_build_does_not_know_counts_as_gone_for_good() {
        let on = Trashes {
            device: true,
            cloud: true,
        };
        let of = |kind, option, evidence| of_option(kind, option, &evidence, on);
        assert_eq!(of("new-kind", "keep", Value::Null), Loss::Permanent);
        assert_eq!(
            of(KIND_TYPE_MISMATCH, "new-option", Value::Null),
            Loss::Permanent
        );
        // A conflict whose evidence does not read says nothing about
        // the other versions: they count as there.
        assert_eq!(of(KIND_CONFLICT, "report.md", Value::Null), Loss::Trash);
    }

    #[test]
    fn what_the_configuration_does_not_say_counts_as_no_trash() {
        let trashes = |load: &VaporConfigLoadResult, id: &str| {
            let trashes = Trashes::of_profile(load, id);
            (trashes.device, trashes.cloud)
        };
        let on = serde_json::json!({ "enabled": true });
        assert_eq!(
            trashes(&load(FILESYSTEM, on.clone()), "photos"),
            (true, true)
        );
        assert_eq!(trashes(&load(FILESYSTEM, on), "gone"), (false, false));
        assert_eq!(
            trashes(&VaporConfigLoadResult::default(), "photos"),
            (false, false)
        );
        // The default of the group is a trash that is on, and the daemon
        // can still run with the one that was off before this edit.
        let wrong = load(
            FILESYSTEM,
            serde_json::json!({ "enabled": false, "retentionDays": "14" }),
        );
        assert!(wrong.config.trash.enabled);
        assert_eq!(trashes(&wrong, "photos"), (false, false));
        let no_time = serde_json::json!({ "enabled": true, "retentionDays": 0 });
        assert_eq!(
            trashes(&load(FILESYSTEM, no_time), "photos"),
            (false, false)
        );
    }

    #[test]
    fn the_profile_of_a_file_with_no_list_has_the_provider_of_the_top_level() {
        let load = loaded(serde_json::json!({
            "provider": GDRIVE,
            "localRoot": "/home/sam/Photos",
            "cloudRoot": "/Photos",
            "trash": { "enabled": false },
        }));
        let trashes =
            Trashes::of_profile(&load, vapor_shared::constants::profile::DEFAULT_PROFILE_ID);
        assert!(trashes.cloud && !trashes.device, "{trashes:?}");
    }
}
