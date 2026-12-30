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
    KIND_CLOUD_ONLY_FILES, KIND_CONFLICT, KIND_FOLDER_NAMES, KIND_FOLDER_TWINS, KIND_ONE_WAY_MODE,
    KIND_REPOSITORY, KIND_ROOT_MISSING, KIND_ROOT_REPLACED, KIND_TYPE_MISMATCH,
    KIND_UNSYNCABLE_NAME, LOSS_NONE, LOSS_PERMANENT, LOSS_TRASH, OPTION_ENABLE, OPTION_KEEP,
    OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD, OPTION_PREFER_LOCAL, OPTION_REATTACH, OPTION_RECREATE,
    OPTION_REMOVE, OPTION_RENAME, OPTION_SKIP,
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
        (KIND_UNSYNCABLE_NAME | KIND_FOLDER_NAMES | KIND_FOLDER_TWINS, OPTION_SKIP)
        | (KIND_FOLDER_TWINS, OPTION_KEEP_BOTH)
        | (KIND_UNSYNCABLE_NAME | KIND_FOLDER_NAMES, OPTION_RENAME)
        | (KIND_CLOUD_ONLY_FILES, OPTION_KEEP)
        | (KIND_TYPE_MISMATCH, OPTION_KEEP_BOTH) => Loss::None,
        (KIND_TYPE_MISMATCH, OPTION_PREFER_LOCAL) | (KIND_CLOUD_ONLY_FILES, OPTION_REMOVE) => {
            Loss::of_a_removal(trashes.cloud)
        }
        // The files that do not stay go to the trash of the provider itself, which no
        // setting of Vapor turns off.
        (KIND_FOLDER_TWINS, option) if crate::folder_twins::keeps_one(option) => Loss::Trash,
        (KIND_TYPE_MISMATCH, OPTION_PREFER_CLOUD) => Loss::of_a_removal(trashes.device),
        (KIND_CONFLICT, kept) if holds_only(evidence, kept) => Loss::None,
        // The other versions leave this device, and then their cloud
        // files go. The cloud may not hold a version yet, so only the
        // trash of this device counts.
        (KIND_CONFLICT, _) => Loss::of_a_removal(trashes.device),
        // Each commit keeps a name. What is staged on the other device goes to the trash of
        // this one with its index.
        (KIND_REPOSITORY, kept) if nothing_is_staged_besides(evidence, kept) => Loss::None,
        (KIND_REPOSITORY, _) => Loss::of_a_removal(trashes.device),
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

/// Whether each device but `kept` has everything in commits. A device that says nothing about
/// it can have staged work.
fn nothing_is_staged_besides(evidence: &Value, kept: &str) -> bool {
    let devices = evidence["devices"].as_array().into_iter().flatten();
    let mut others = devices
        .filter(|device| device["name"] != kept)
        .map(|device| device["staged"] == false)
        .peekable();
    others.peek().is_some() && others.all(|is_clean| is_clean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_db::DecisionOption;
    use std::collections::BTreeSet;
    use std::path::Path;
    use vapor_shared::SyncMode;
    use vapor_shared::constants::provider::{FILESYSTEM, GDRIVE};

    const COPY: &str = "report~conflict-other-mac-1750000000123.md";
    const MINE: &str = "report~conflict-this-mac-1750000000456.md";
    const REPLACED: &str = "report~conflict-replaced-1750000000789.md";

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
        let two_devices = |is_there_staged: bool| {
            serde_json::json!({ "devices": [
                { "name": "macbook-air", "staged": is_there_staged },
                { "name": "mac-studio", "staged": true },
            ]})
        };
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
                KIND_UNSYNCABLE_NAME,
                OPTION_RENAME,
                none.clone(),
                nothing,
                nothing,
            ),
            row(
                KIND_FOLDER_NAMES,
                OPTION_SKIP,
                none.clone(),
                nothing,
                nothing,
            ),
            row(
                KIND_FOLDER_NAMES,
                OPTION_RENAME,
                none.clone(),
                nothing,
                nothing,
            ),
            row(
                KIND_FOLDER_TWINS,
                OPTION_SKIP,
                none.clone(),
                nothing,
                nothing,
            ),
            row(
                KIND_FOLDER_TWINS,
                OPTION_KEEP_BOTH,
                none.clone(),
                nothing,
                nothing,
            ),
            row(
                KIND_FOLDER_TWINS,
                "keep-1",
                none.clone(),
                [Loss::Trash; 2],
                [Loss::Trash; 2],
            ),
            row(
                KIND_FOLDER_TWINS,
                "keep-2",
                none.clone(),
                [Loss::Trash; 2],
                [Loss::Trash; 2],
            ),
            row(
                KIND_FOLDER_TWINS,
                crate::folder_twins::OPTION_KEEP_NEWEST,
                none.clone(),
                [Loss::Trash; 2],
                [Loss::Trash; 2],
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
            row(
                KIND_REPOSITORY,
                "mac-studio",
                none.clone(),
                by_the_setting,
                by_the_setting,
            ),
            row(
                KIND_REPOSITORY,
                "mac-studio",
                two_devices(true),
                by_the_setting,
                by_the_setting,
            ),
            // Only the device that goes on has something staged.
            row(
                KIND_REPOSITORY,
                "mac-studio",
                two_devices(false),
                nothing,
                nothing,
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

    /// The options of each kind of question, in every form that they
    /// have.
    fn offered() -> Vec<(&'static str, Vec<DecisionOption>)> {
        use crate::cloud_only_files::Here;
        use crate::root_identity::{RootSide, missing_options, replaced_options};
        let mut offered = vec![
            (KIND_UNSYNCABLE_NAME, crate::unsyncable::options().to_vec()),
            (
                KIND_UNSYNCABLE_NAME,
                crate::unsyncable::options_with(Some("build (2)")),
            ),
        ];
        for new_name in [None, Some("a-b.txt".to_string())] {
            let name = std::ffi::OsStr::new("a\\b.txt");
            let mut bad =
                crate::folder_names::BadName::here(name, false, crate::folder_names::Why::Sign);
            bad.new_name = new_name;
            offered.push((KIND_FOLDER_NAMES, crate::folder_names::options(&[bad])));
        }
        let twin = |id: &str, folder: bool| vapor_providers::RemoteTwin {
            id: id.to_string(),
            folder,
            size_bytes: 1,
            modified_at: std::time::UNIX_EPOCH,
            content_hash: None,
        };
        let twins = |name: &str, folder: bool| {
            let found = vapor_providers::RemoteTwins {
                name: name.to_string(),
                objects: vec![twin("id-1", folder), twin("id-2", false)],
            };
            crate::folder_twins::Twins::new(&found, None)
        };
        for names in [
            vec![twins("a.txt", false)],
            vec![twins("a.txt", true)],
            vec![twins("a.txt", false), twins("b.txt", false)],
        ] {
            for sync_mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
                let options = crate::folder_twins::options(&names, sync_mode);
                offered.push((KIND_FOLDER_TWINS, options));
            }
        }
        for side in [RootSide::Local, RootSide::Cloud] {
            offered.push((KIND_ROOT_MISSING, missing_options(side, SyncMode::TwoWay)));
        }
        offered.push((KIND_ROOT_REPLACED, replaced_options().to_vec()));
        offered.push((KIND_ONE_WAY_MODE, crate::one_way::options().to_vec()));
        for is_folder in [true, false] {
            offered.push((
                KIND_TYPE_MISMATCH,
                crate::type_mismatch::options(is_folder).to_vec(),
            ));
            offered.push((
                KIND_TYPE_MISMATCH,
                crate::type_mismatch::options_about_a_link(is_folder).to_vec(),
            ));
        }
        let object = |folder| vapor_providers::UnlistedObject {
            id: "id-1".to_string(),
            name: "Budget".to_string(),
            modified_at_ms: 1,
            size: None,
            folder,
        };
        for folders in [
            &[false][..],
            &[false, false],
            &[true],
            &[true, true],
            &[false, true],
        ] {
            let objects: Vec<_> = folders.iter().map(|folder| object(*folder)).collect();
            for here in [
                Here::TheFolder,
                Here::Nothing,
                Here::YourFile,
                Here::UnderYourFile,
                Here::SomethingElse,
                Here::UnderSomethingElse,
            ] {
                offered.push((
                    KIND_CLOUD_ONLY_FILES,
                    crate::cloud_only_files::options(&objects, here).to_vec(),
                ));
            }
        }
        let devices = crate::repository_work::Names {
            here: "this-mac".to_string(),
            there: "other-mac".to_string(),
        };
        let options = crate::repository_question::options(&devices, None);
        offered.push((KIND_REPOSITORY, options));
        let at = |name: &str| Path::new("/home/sam/Photos").join(name);
        for clash in [None, Some(at("report.md"))] {
            let conflict = crate::conflict::Conflict {
                original: at("report.md"),
                clash,
                versions: ["report.md", MINE, COPY, REPLACED].map(at).to_vec(),
            };
            offered.push((
                KIND_CONFLICT,
                crate::conflict::question(&conflict, "this-mac", true).options,
            ));
        }
        offered
    }

    /// `label` with the capitals of a title, by the entry
    /// "capitalization" of the Apple Style Guide. The words of `names`
    /// are files and devices, and stay as they are.
    fn as_a_title(label: &str, names: &[&str]) -> String {
        const LOWERCASE: [&str; 25] = [
            "a", "an", "the", "and", "but", "or", "nor", "for", "yet", "so", "as", "to", "at",
            "by", "from", "in", "into", "of", "off", "on", "onto", "out", "over", "up", "with",
        ];
        let words: Vec<_> = label.split(' ').collect();
        let capital = |word: &str| {
            let mut letters = word.chars();
            letters.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(letters).collect()
            })
        };
        let title = |(at, word): (usize, &&str)| {
            let bare = word
                .trim_matches(|letter: char| !letter.is_alphanumeric())
                .to_lowercase();
            if names.contains(word) {
                (*word).to_string()
            } else if at != 0 && at != words.len() - 1 && LOWERCASE.contains(&bare.as_str()) {
                word.to_lowercase()
            } else if bare == "re-create" {
                // "Re" is a prefix, and no word that takes a capital.
                "Re-create".to_string()
            } else {
                word.split('-').map(capital).collect::<Vec<_>>().join("-")
            }
        };
        words
            .iter()
            .enumerate()
            .map(title)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The Mac app shows each label as a button, and `vapor decisions`
    /// prints the same words.
    #[test]
    fn every_answer_has_the_capitals_of_a_title() {
        let names = ["report.md", "other-mac", "this-mac"];
        let wrong: BTreeSet<_> = offered()
            .into_iter()
            .flat_map(|(kind, options)| options.into_iter().map(move |option| (kind, option)))
            .filter(|(_, option)| option.label != as_a_title(&option.label, &names))
            .map(|(kind, option)| format!("{kind}: {}", option.label))
            .collect();
        assert!(wrong.is_empty(), "not in title case: {wrong:#?}");
    }

    /// A kind that is not in [`offered`] would miss the checks of its
    /// labels and of its losses.
    #[test]
    fn every_kind_of_question_is_offered_here() {
        let constants = include_str!("../../shared/src/constants.rs");
        let kinds: BTreeSet<_> = constants
            .lines()
            .skip_while(|line| *line != "pub mod decision {")
            .take_while(|line| *line != "}")
            .filter_map(|line| line.trim().strip_prefix("pub const KIND_"))
            .map(|constant| {
                constant
                    .split('"')
                    .nth(1)
                    .expect("a value on the same line")
            })
            .collect();
        assert!(kinds.contains(KIND_CONFLICT), "{kinds:?}");
        assert_eq!(
            offered()
                .iter()
                .map(|(kind, _)| *kind)
                .collect::<BTreeSet<_>>(),
            kinds
        );
    }

    /// A question that offers one more option needs a rule for it: with
    /// none, every surface asks for a confirmation that it may not need.
    /// The options of a conflict are file names, so they are not here.
    #[test]
    fn every_option_in_a_fixed_list_has_a_row() {
        let with_a_row: BTreeSet<_> = rows().iter().map(|row| (row.kind, row.option)).collect();
        for (kind, options) in offered() {
            assert!(!options.is_empty(), "{kind}");
            // Their keys are names of files and of devices.
            if kind == KIND_CONFLICT || kind == KIND_REPOSITORY {
                continue;
            }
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
