//! A running daemon and the edits of `vapor.json` that change no sync:
//! the first profile that moves into the `profiles` list, and the
//! `userActivity` setting.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use tempfile::TempDir;
use vapor_daemon::clock::{Clock, ManualClock};
use vapor_daemon::metrics::StaticMetricsSampler;
use vapor_daemon::multi_runtime::MultiProfileRuntime;
use vapor_daemon::path_filter::EventPathFilterOptions;
use vapor_daemon::resource_budget::{EffectiveBudgetConfig, ResourceBudget};
use vapor_daemon::state_db::DurableStateDb;
use vapor_daemon::throttle::{ThrottleCause, ThrottleController, ThrottleInputs};
use vapor_platform::idle::{AlwaysIdleNotifier, idle_without_signal, user_present};
use vapor_platform::{SharedUserActivity, UserActivitySetting};
use vapor_shared::{SyncMode, ThrottleState, constants};

/// A daemon composed from the configuration at `config_path`, the way
/// the bootstrap composes it, with the profile databases under `temp`.
fn daemon(temp: &TempDir, config_path: &Path, clock: Arc<ManualClock>) -> MultiProfileRuntime {
    let load = vapor_shared::config::load_from(config_path);
    let set = vapor_daemon::profiles::resolve_profile_set(&load);
    let mut multi = MultiProfileRuntime::start_with_state_root(
        set.profiles,
        EventPathFilterOptions::default(),
        Arc::new(StaticMetricsSampler::default()),
        clock,
        "testdev",
        false,
        Some(state_root(temp)),
        EffectiveBudgetConfig::resolve(&load.config),
    )
    .expect("multi runtime");
    multi.watch_config(config_path, load.config);
    multi
}

fn state_root(temp: &TempDir) -> PathBuf {
    temp.path().join("state")
}

/// Rewrites the configuration with a modification time the reloader
/// sees as new, and lets the poll interval pass.
fn edit(config_path: &Path, contents: &serde_json::Value, clock: &ManualClock, step: u64) {
    std::fs::write(config_path, contents.to_string()).expect("edit config");
    std::fs::File::options()
        .write(true)
        .open(config_path)
        .and_then(|file| file.set_modified(SystemTime::now() + Duration::from_secs(step * 10)))
        .expect("advance mtime");
    clock.advance(Duration::from_secs(2));
    clock.advance_system(Duration::from_secs(2));
}

/// The move that `vapor profiles rename` makes: the roots, the
/// provider, and the mode of the first profile leave the top level and
/// go into its entry, in one write. The daemon keeps the profile
/// running, and its one-way mode stays confirmed: the pair of roots and
/// the mode did not change.
#[test]
fn the_first_profile_moves_into_the_list_and_goes_on_as_it_was() {
    let temp = TempDir::new().expect("temp dir");
    let clock = Arc::new(ManualClock::at_now());
    let local = temp.path().join("local");
    let cloud = temp.path().join("cloud");
    std::fs::create_dir_all(&local).expect("local");
    std::fs::create_dir_all(&cloud).expect("cloud");
    let local = vapor_shared::paths::canonicalize(&local).expect("canonical");
    let config_path = temp.path().join("vapor.json");
    std::fs::write(
        &config_path,
        serde_json::json!({
            "provider": "filesystem",
            "syncMode": "push-only",
            "localRoot": local,
            "cloudRoot": cloud,
        })
        .to_string(),
    )
    .expect("seed config");

    // The user confirmed the mirror before the daemon started.
    let load = vapor_shared::config::load_from(&config_path);
    let resolved = vapor_daemon::profiles::resolve_profile_set(&load).profiles;
    let scope = &resolved[0].scope;
    {
        // With a state root of its own, the daemon keeps every profile
        // database under `profiles/<id>/`.
        let mut db = DurableStateDb::open(
            state_root(&temp)
                .join(constants::runtime::PROFILES_DIRECTORY_NAME)
                .join("default")
                .join(constants::runtime::SQLITE_DATABASE_FILE_NAME),
        )
        .expect("open profile db");
        vapor_daemon::one_way::acknowledge(
            &mut db,
            SyncMode::PushOnly,
            scope.local_root.as_deref().expect("local root"),
            &scope.cloud_root,
            SystemTime::now(),
        )
        .expect("acknowledge");
    }
    std::fs::write(local.join("before.txt"), b"synced before the move").expect("seed file");

    let mut multi = daemon(&temp, &config_path, clock.clone());
    let tick_until = |multi: &mut MultiProfileRuntime, done: &dyn Fn() -> bool| {
        for _ in 0..80 {
            clock.advance(Duration::from_millis(250));
            clock.advance_system(Duration::from_millis(250));
            multi.tick_all(clock.now_system());
            if done() {
                return true;
            }
        }
        false
    };
    assert!(
        tick_until(&mut multi, &|| cloud.join("before.txt").is_file()),
        "the confirmed mirror syncs before the move"
    );

    edit(
        &config_path,
        &serde_json::json!({
            "profiles": [{
                "id": "default",
                "name": "Home",
                "provider": "filesystem",
                "localRoot": local,
                "cloudRoot": cloud,
                "syncMode": "push-only",
            }],
        }),
        &clock,
        1,
    );
    multi.tick_all(clock.now_system());

    let summaries = multi.profile_summaries();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].name, "Home", "the new name applies live");
    assert_eq!(summaries[0].sync_mode, SyncMode::PushOnly);
    assert_eq!(summaries[0].failed_reason, None);
    let recomposed = multi
        .timeline()
        .snapshot(None)
        .into_iter()
        .filter(|entry| entry.message.starts_with("profile composed"))
        .count();
    assert_eq!(recomposed, 0, "the profile is not started again");
    assert!(multi.restart_required().is_empty());
    let db = multi.runtime_for("default").expect("runtime").state_db();
    assert_eq!(
        db.open_decision_count().expect("decisions"),
        0,
        "no new one-way question: the mirror stays confirmed"
    );
    assert!(
        vapor_daemon::one_way::acknowledged(
            db,
            SyncMode::PushOnly,
            scope.local_root.as_deref().expect("local root"),
            &scope.cloud_root,
        )
        .expect("read")
    );
}

/// A change of `userActivity` reaches the idle source of the host at
/// the next poll, with no restart.
#[test]
fn a_user_activity_change_reaches_the_idle_source_with_no_restart() {
    let temp = TempDir::new().expect("temp dir");
    let clock = Arc::new(ManualClock::at_now());
    let config_path = temp.path().join("vapor.json");
    std::fs::write(&config_path, "{}\n").expect("seed config");
    let mut multi = daemon(&temp, &config_path, clock.clone());
    let shared = Arc::new(SharedUserActivity::for_host(
        UserActivitySetting::Auto,
        false,
    ));
    multi.share_user_activity(shared.clone());
    multi.tick_all(clock.now_system());

    for (step, setting) in [
        (1, UserActivitySetting::Always),
        (2, UserActivitySetting::Never),
        (3, UserActivitySetting::Auto),
    ] {
        edit(
            &config_path,
            &serde_json::json!({ "userActivity": setting.as_config_value() }),
            &clock,
            step,
        );
        multi.tick_all(clock.now_system());
        assert_eq!(shared.get(), setting);
        assert!(multi.restart_required().is_empty());
    }
}

/// On a host with no input signal, `always` counts a user at the device:
/// sync runs at `Throttled` and idle boost stays off, and no lasting
/// condition with it ever gives `Suspended`. `never` counts nobody: the
/// state is the one of the other inputs, and idle boost may run.
#[test]
fn with_no_input_signal_always_slows_sync_and_never_lets_idle_boost_run() {
    let lasting = ThrottleInputs {
        on_battery: true,
        low_power_mode: true,
        system_cpu_load_percent: 95,
        ..ThrottleInputs::default()
    };
    for setting in [UserActivitySetting::Always, UserActivitySetting::Never] {
        let idle_for = idle_without_signal(setting, AlwaysIdleNotifier::IDLE_FOR);
        let user_active = user_present(idle_for);
        assert_eq!(user_active, setting == UserActivitySetting::Always);

        let quiet = ThrottleInputs {
            user_active,
            ..ThrottleInputs::default()
        };
        let decision = ThrottleController::default().evaluate(quiet);
        if user_active {
            assert_eq!(decision.state, ThrottleState::Throttled);
            assert_eq!(decision.cause, ThrottleCause::UserActivity);
        } else {
            assert_eq!(decision.state, ThrottleState::Idle);
        }
        assert!(decision.caps.allow_uploads && decision.caps.allow_downloads);

        let worst = ThrottleController::default().evaluate(ThrottleInputs {
            user_active,
            ..lasting
        });
        assert_ne!(
            worst.state,
            ThrottleState::Suspended,
            "{setting:?}: a lasting condition never stops sync"
        );

        let mut budget = ResourceBudget::new(EffectiveBudgetConfig::resolve(&Default::default()));
        let ceilings = budget.tick(decision.state, &quiet, idle_for, Instant::now());
        let expected = if user_active {
            constants::idle_boost_state::OFF
        } else {
            constants::idle_boost_state::RAMPING_UP
        };
        assert_eq!(ceilings.boost_state, expected, "{setting:?}");
    }
}
