//! The data-loss question of a one-way mode, for the commands that set
//! a profile up: whether it waits for an answer, and where the answer
//! goes. The daemon holds the profile until then, and reads both from
//! the state database of the profile.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use vapor_daemon::decision_loss::Trashes;
use vapor_daemon::one_way;
use vapor_daemon::profiles::ResolvedProfile;
use vapor_daemon::state_db::{DurableStateDb, StateDbError};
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

    /// Records the yes of a user who was asked before the profile was
    /// written, so the daemon does not ask. `false` when the daemon found
    /// the folder that the mirror copies from empty since then: the user
    /// did not read that, and the question of the daemon stays.
    pub fn acknowledge(
        &self,
        storage: &ProfileStorage,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        one_way::acknowledge_from_a_setup(
            &mut DurableStateDb::open(self.database(storage))?,
            self.mode,
            &self.local_root,
            &self.provider,
            &self.cloud_root,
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
