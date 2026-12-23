//! The data-loss question of a one-way mode, for the commands that set
//! a profile up: whether it waits for an answer, and where the answer
//! goes. The daemon holds the profile until then, and reads both from
//! the state database of the profile.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use vapor_daemon::decision_loss::Trashes;
use vapor_daemon::mirror_source;
use vapor_daemon::one_way;
use vapor_daemon::path_filter::EventPathFilterOptions;
use vapor_daemon::profiles::{ResolvedProfile, resolve_profiles};
use vapor_daemon::root_identity::{recorded_identity, source_of_the_mirror};
use vapor_daemon::state_db::{DecisionRecord, DurableStateDb, StateDbError};
use vapor_shared::SyncMode;
use vapor_shared::config::VaporConfigLoadResult;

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

    /// The question before the profile is written.
    pub fn question(&self) -> String {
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

    /// The mirror as the state database names it.
    fn fingerprint(&self) -> String {
        one_way::fingerprint(
            self.mode,
            &self.local_root,
            &self.provider,
            &self.cloud_root,
        )
    }

    /// What a yes that the user gives now keeps of the folder that the
    /// mirror copies from (`mirror_source::source_for_a_yes`).
    fn source_for_a_yes(&self, load: &VaporConfigLoadResult) -> Option<String> {
        mirror_source::source_for_a_yes(
            self.mode,
            &self.local_root,
            vapor_providers::select_provider(&self.provider)
                .ok()?
                .as_ref(),
            &self.cloud_root,
            &EventPathFilterOptions::from_config(&load.config),
        )
    }

    /// Before the yes to `question` is written: the mirror that it is
    /// about, and what the yes keeps of its source. `None` when the
    /// profile adopted that folder already, so nothing is compared later,
    /// and for a question about another mirror than the profile is now.
    pub fn source_of_the_answer(
        load: &VaporConfigLoadResult,
        profile_id: &str,
        state_db: &DurableStateDb,
        question: &DecisionRecord,
    ) -> Result<Option<(String, Option<String>)>, StateDbError> {
        let profile = resolve_profiles(&load.config)
            .into_iter()
            .find(|profile| profile.id == profile_id);
        let Some(mirror) = profile.as_ref().and_then(Self::of) else {
            return Ok(None);
        };
        let Some(side) = source_of_the_mirror(mirror.mode) else {
            return Ok(None);
        };
        let fingerprint = mirror.fingerprint();
        if question.evidence["fingerprint"].as_str() != Some(fingerprint.as_str())
            || recorded_identity(state_db, side)?.is_some()
        {
            return Ok(None);
        }
        Ok(Some((fingerprint, mirror.source_for_a_yes(load))))
    }

    /// Records the yes of a user who was asked before the profile was
    /// written, so the daemon does not ask. `false` when the yes does not
    /// count: no look can tell which folder it is for, no file in the
    /// folder syncs, or the daemon looked into it before this write and
    /// asks one more time.
    pub fn acknowledge(
        &self,
        load: &VaporConfigLoadResult,
        storage: &ProfileStorage,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        let source = self.source_for_a_yes(load);
        one_way::acknowledge_from_a_setup(
            &mut DurableStateDb::open(self.database(storage))?,
            self.mode,
            &self.local_root,
            &self.provider,
            &self.cloud_root,
            source.as_deref(),
            now,
        )
    }

    /// The question as `vapor decisions list --json` gives it, opened
    /// here when the daemon did not ask yet, so that a surface can show
    /// it and answer it with `vapor decisions resolve`. `None` when it
    /// has its answer.
    pub fn ask(
        &self,
        load: &VaporConfigLoadResult,
        storage: &ProfileStorage,
        now: SystemTime,
    ) -> Result<Option<DecisionJson>, Refusal> {
        let mut state_db =
            DurableStateDb::open(self.database(storage)).map_err(decisions::refused)?;
        self.ask_in(&mut state_db, load, now)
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
    /// now, it stays open and this returns that text.
    pub fn enable(
        &self,
        load: &VaporConfigLoadResult,
        storage: &ProfileStorage,
        read: &str,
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
        decisions::resolve_in(
            &mut state_db,
            load,
            &self.profile_id,
            question.id,
            one_way::OPTION_ENABLE,
            Some(&question.mark),
            now,
        )
        .map(|_| None)
    }
}
