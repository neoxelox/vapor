//! The data-loss question of a one-way mode, for the commands that set
//! a profile up: whether it waits for an answer, and where the answer
//! goes. The daemon holds the profile until then, and reads both from
//! the state database of the profile.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use vapor_daemon::cloud_look::{CloudAnswer, CloudLook, CloudRequest};
use vapor_daemon::decision_loss::Trashes;
use vapor_daemon::mirror_source::{self, NoLook, SourceLook};
use vapor_daemon::one_way::{self, AsksAgain, MirrorRoots, Read, Yes};
use vapor_daemon::path_filter::EventPathFilterOptions;
use vapor_daemon::profiles::{ResolvedProfile, resolve_profiles};
use vapor_daemon::state_db::{DecisionRecord, DurableStateDb, StateDbError};
use vapor_shared::SyncMode;
use vapor_shared::config::VaporConfigLoadResult;
use vapor_shared::constants::{self, folders};

use super::cloud::Ask;
use super::decisions::{self, DecisionJson};
use super::profiles::ProfileStorage;
use super::refusal::Refusal;

/// What a profile in a one-way mode mirrors.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mirror {
    pub profile_id: String,
    pub mode: SyncMode,
    local_root: PathBuf,
    provider: String,
    cloud_root: String,
}

impl Mirror {
    /// `None` for a two-way mode. `local_root` is made canonical, as
    /// the daemon holds it: the question and its answer are about
    /// exactly that path.
    pub fn new(
        profile_id: &str,
        mode: SyncMode,
        local_root: &Path,
        provider: &str,
        cloud_root: &str,
    ) -> Option<Self> {
        (mode != SyncMode::TwoWay).then(|| Self {
            profile_id: profile_id.to_string(),
            mode,
            local_root: vapor_shared::paths::canonicalize_ahead(local_root),
            provider: provider.trim().to_string(),
            cloud_root: cloud_root.to_string(),
        })
    }

    pub fn of(profile: &ResolvedProfile) -> Option<Self> {
        Self::new(
            &profile.id,
            profile.scope.sync_mode,
            profile.scope.local_root.as_deref()?,
            &profile.provider_kind,
            &profile.scope.cloud_root,
        )
    }

    /// The question before the profile is written, after the look `found`: what it says
    /// of the folder that the mirror copies from, and the text.
    pub fn question_after(
        &self,
        found: &Result<SourceLook, NoLook>,
    ) -> (Option<AsksAgain>, String) {
        let found = found.as_ref().ok();
        let why = found.and_then(|found| AsksAgain::for_what_is_in(found.holds));
        let text = one_way::question_for(
            why,
            self.mode,
            &self.local_root,
            &self.provider,
            &self.cloud_root,
        );
        (why, text)
    }

    fn question(&self) -> String {
        one_way::question(self.mode, &self.local_root, &self.cloud_root)
    }

    /// The question about a profile that is written: the daemon can have
    /// found the folder that the mirror copies from empty, and then it
    /// says so.
    pub fn question_now(&self, storage: &ProfileStorage) -> String {
        DurableStateDb::open_read_only(self.database(storage))
            .and_then(|state_db| {
                state_db
                    .map(|state_db| {
                        one_way::question_now(
                            &state_db,
                            self.mode,
                            &self.local_root,
                            &self.provider,
                            &self.cloud_root,
                        )
                    })
                    .transpose()
            })
            .ok()
            .flatten()
            .unwrap_or_else(|| self.question())
    }

    fn database(&self, storage: &ProfileStorage) -> PathBuf {
        vapor_shared::runtime_paths::profile_database_path_in(&storage.state, &self.profile_id)
    }

    /// Whether the question has no answer yet. No state database means
    /// nobody was asked. A database that cannot be read says nothing,
    /// and `vapor status` stays the place that tells.
    pub fn waits(&self, storage: &ProfileStorage) -> bool {
        DurableStateDb::open_read_only(self.database(storage))
            .and_then(|state_db| {
                state_db.map_or(Ok(false), |state_db| {
                    one_way::confirmed(
                        &state_db,
                        self.mode,
                        &self.local_root,
                        &self.provider,
                        &self.cloud_root,
                    )
                })
            })
            .is_ok_and(|confirmed| !confirmed)
    }

    /// The mirror that the profile is now.
    pub fn of_the_profile(load: &VaporConfigLoadResult, profile_id: &str) -> Option<Self> {
        resolve_profiles(&load.config)
            .iter()
            .find(|profile| profile.id == profile_id)
            .and_then(Self::of)
    }

    /// The parts of the mirror as the state database names them.
    fn roots(&self) -> MirrorRoots<'_> {
        MirrorRoots {
            mode: self.mode,
            local_root: &self.local_root,
            provider: &self.provider,
            cloud_root: &self.cloud_root,
        }
    }

    /// The look at the folder that the mirror copies from, for a yes that
    /// the user gives now. `look` is a look into an account.
    pub fn look_for_a_yes(
        &self,
        load: &VaporConfigLoadResult,
        look: &mut Ask<'_>,
    ) -> Result<SourceLook, NoLook> {
        let rules = EventPathFilterOptions::from_config(&load.config);
        let in_an_account = || {
            let request = CloudRequest {
                provider: self.provider.clone(),
                profile_id: self.profile_id.clone(),
                look: CloudLook::Source {
                    path: self.cloud_root.clone(),
                    local_root: self.local_root.clone(),
                    rules: rules.clone(),
                },
            };
            let no_answer =
                || NoLook::NoAnswer(constants::provider::display_name(&self.provider).to_string());
            match look(&request) {
                CloudAnswer::Source(found) => Ok(found),
                CloudAnswer::Refused(refusal) => Err(match refusal.code.as_str() {
                    folders::REFUSAL_GONE | folders::REFUSAL_NOT_A_FOLDER => NoLook::NoFolder,
                    folders::REFUSAL_NO_ANSWER | folders::REFUSAL_UNREACHABLE => no_answer(),
                    _ => NoLook::Cannot(refusal.message),
                }),
                _ => Err(no_answer()),
            }
        };
        // A build with no client for the provider makes no provider, and the
        // daemon binary can still look.
        let cloud_folder = vapor_providers::select_provider(&self.provider)
            .and_then(|provider| provider.root_on_this_device(&self.cloud_root))
            .ok()
            .flatten();
        mirror_source::look_for_a_yes(
            self.mode,
            &self.local_root,
            cloud_folder.as_deref(),
            &rules,
            in_an_account,
        )
    }

    /// Takes the yes to a question by the rule of [`one_way::take_a_yes`].
    /// `answer` records it.
    pub fn answer(
        &self,
        state_db: &mut DurableStateDb,
        load: &VaporConfigLoadResult,
        read: Read<'_>,
        look: &mut Ask<'_>,
        now: SystemTime,
        answer: impl Fn(&mut DurableStateDb) -> Result<DecisionRecord, StateDbError>,
    ) -> Result<Yes<DecisionRecord>, StateDbError> {
        one_way::take_a_yes(
            state_db,
            self.roots(),
            read,
            &mut || self.look_for_a_yes(load, look),
            now,
            answer,
        )
    }

    /// Records the yes of a user who was asked before the profile was
    /// written, so the daemon does not ask. `found` is the look right after
    /// that yes, and `read` what the question said
    /// ([`Self::question_after`]). `false` when the yes does not count: the
    /// question then opens with the profile.
    pub fn acknowledge(
        &self,
        load: &VaporConfigLoadResult,
        storage: &ProfileStorage,
        (found, read): (Result<SourceLook, NoLook>, Option<AsksAgain>),
        look: &mut Ask<'_>,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        // Nobody can compare this folder at the first contact.
        if !found.as_ref().is_ok_and(|found| found.folder.is_some()) {
            return Ok(false);
        }
        let mut state_db = DurableStateDb::open(self.database(storage))?;
        let mut found = Some(found);
        let yes = one_way::take_a_yes(
            &mut state_db,
            self.roots(),
            Read::BeforeTheProfile(read),
            &mut || {
                found
                    .take()
                    .unwrap_or_else(|| self.look_for_a_yes(load, look))
            },
            now,
            |state_db| {
                one_way::acknowledge(
                    state_db,
                    self.mode,
                    &self.local_root,
                    &self.provider,
                    &self.cloud_root,
                    now,
                )
            },
        )?;
        Ok(yes == Yes::Counts(()))
    }

    /// The question as `vapor decisions list --json` gives it, opened
    /// here when the daemon did not ask yet, so that a surface can show
    /// it and answer it with `vapor decisions resolve`. `None` when it
    /// has its answer.
    ///
    /// It says what is in the folder that the mirror copies from, by `found`, a look
    /// before the profile was written, or else by a look now.
    pub fn ask(
        &self,
        load: &VaporConfigLoadResult,
        storage: &ProfileStorage,
        found: Option<Result<SourceLook, NoLook>>,
        look: &mut Ask<'_>,
        now: SystemTime,
    ) -> Result<Option<DecisionJson>, Refusal> {
        let mut state_db =
            DurableStateDb::open(self.database(storage)).map_err(decisions::refused)?;
        let is_confirmed = one_way::confirmed(
            &state_db,
            self.mode,
            &self.local_root,
            &self.provider,
            &self.cloud_root,
        );
        if !is_confirmed.map_err(decisions::refused)?
            // With no look the question is the plain one, and the yes looks again.
            && let Ok(found) = found.unwrap_or_else(|| self.look_for_a_yes(load, look))
        {
            one_way::say_what_a_look_found(&mut state_db, self.roots(), &found, now)
                .map_err(decisions::refused)?;
        }
        self.ask_in(&mut state_db, load, now)
    }

    /// The profile is two-way now: the question goes, with what a look found for it.
    pub fn withdraw(&self, storage: &ProfileStorage, now: SystemTime) -> Result<(), Refusal> {
        DurableStateDb::open(self.database(storage))
            .and_then(|mut state_db| {
                one_way::leave_the_other_mirrors(
                    &mut state_db,
                    SyncMode::TwoWay,
                    &self.local_root,
                    &self.provider,
                    &self.cloud_root,
                    now,
                )
            })
            .map_err(decisions::refused)
    }

    fn ask_in(
        &self,
        state_db: &mut DurableStateDb,
        load: &VaporConfigLoadResult,
        now: SystemTime,
    ) -> Result<Option<DecisionJson>, Refusal> {
        let asked = one_way::ask(
            state_db,
            self.mode,
            &self.local_root,
            &self.provider,
            &self.cloud_root,
            now,
        )
        .map_err(decisions::refused)?;
        Ok(asked.filter(|asked| asked.question.is_open()).map(|asked| {
            let trashes = Trashes::of_profile(load, &self.profile_id);
            decisions::to_json(&self.profile_id, trashes, asked.question)
        }))
    }

    /// Answers the question with the yes of a user who read it on this
    /// terminal as `read`, the way `vapor decisions resolve --mark` does.
    /// The daemon applies the answer. When the question has another text
    /// now, or after the look of this yes, it stays open and this returns
    /// that text.
    pub fn enable(
        &self,
        load: &VaporConfigLoadResult,
        storage: &ProfileStorage,
        read: &str,
        look: &mut Ask<'_>,
        now: SystemTime,
    ) -> Result<Option<String>, Refusal> {
        let mut state_db =
            DurableStateDb::open(self.database(storage)).map_err(decisions::refused)?;
        let Some(question) = self.ask_in(&mut state_db, load, now)? else {
            return Ok(None);
        };
        if question.question != read {
            return Ok(Some(question.question));
        }
        let answered = decisions::resolve_in(
            &mut state_db,
            load,
            &self.profile_id,
            question.id,
            decisions::Answer {
                choice: one_way::OPTION_ENABLE,
                mark: Some(&question.mark),
                look,
            },
            now,
        );
        match answered {
            Ok(_) => Ok(None),
            Err(refusal) => match self.question_now(storage) {
                other if other != read => Ok(Some(other)),
                _ => Err(refusal),
            },
        }
    }
}
