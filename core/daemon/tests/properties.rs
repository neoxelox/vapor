//! Property tests for the invariants a random input is likeliest to
//! break (`docs/architecture/testing-strategy.md` §Property tests).
//! Each runs 256 cases so the Tier 1 budget holds. The release gate
//! runs the same properties with `PROPTEST_CASES` set to thousands
//! (`scripts/perf.sh`), which reaches the rare counterexample.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use proptest::prelude::*;
use vapor_daemon::event_intents::PendingIntentKind;
use vapor_daemon::fs_events::resolve_event_path_within_watch_root;
use vapor_daemon::retry::{RetryFailureKind, RetryPolicy};
use vapor_daemon::scheduler::KeyedSupersedingScheduler;

/// A path component the way a filesystem event could spell one: a
/// plain name, a dot, a parent step, or an empty piece from a doubled
/// separator.
fn component() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => "[a-zA-Z0-9_. -]{1,12}".prop_map(|s| s),
        1 => Just(".".to_string()),
        2 => Just("..".to_string()),
        1 => Just(String::new()),
    ]
}

fn event_path() -> impl Strategy<Value = PathBuf> {
    (prop::collection::vec(component(), 0..8), any::<bool>()).prop_map(|(parts, absolute)| {
        let joined = parts.join(std::path::MAIN_SEPARATOR_STR);
        if absolute {
            PathBuf::from(format!("{}{joined}", std::path::MAIN_SEPARATOR_STR))
        } else {
            PathBuf::from(joined)
        }
    })
}

/// Device conditions, each one from none to its worst.
fn throttle_inputs() -> impl Strategy<Value = vapor_shared::ThrottleInputs> {
    use vapor_shared::{ResourcePressure, ThermalPressure};
    let thermal = prop_oneof![
        Just(ThermalPressure::Nominal),
        Just(ThermalPressure::Fair),
        Just(ThermalPressure::Serious),
        Just(ThermalPressure::Critical),
    ];
    let disk = prop_oneof![
        Just(ResourcePressure::Nominal),
        Just(ResourcePressure::Elevated),
        Just(ResourcePressure::High),
        Just(ResourcePressure::Severe),
    ];
    (
        any::<bool>(),
        any::<bool>(),
        thermal,
        0u8..=100,
        disk,
        0u8..=100,
        any::<bool>(),
    )
        .prop_map(
            |(on_battery, low_power_mode, thermal_pressure, cpu, disk_pressure, errors, active)| {
                vapor_shared::ThrottleInputs {
                    on_battery,
                    low_power_mode,
                    thermal_pressure,
                    system_cpu_load_percent: cpu,
                    disk_pressure,
                    network_error_rate_percent: errors,
                    user_active: active,
                    ..vapor_shared::ThrottleInputs::default()
                }
            },
        )
}

/// 256 cases for each property, or what `PROPTEST_CASES` says.
fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(256)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    /// The engine only ever admits event paths that resolve inside the
    /// watch root. Whatever the watcher spells (`..` hops, `.`
    /// components, doubled separators, an absolute path elsewhere), a
    /// path that the check accepts lies under the root once its
    /// components are normalized, and no accepted path escapes.
    #[test]
    fn accepted_event_paths_never_escape_the_watch_root(candidate in event_path()) {
        let temp = tempfile::TempDir::new().expect("temp");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical root");
        let inside = root.join(&candidate);
        if resolve_event_path_within_watch_root(&root, &inside) {
            // Normalize lexically the way the engine does and confirm
            // the result is under the root: every `..` consumed stays
            // inside it.
            let mut depth: i64 = 0;
            for component in candidate.components() {
                match component {
                    std::path::Component::ParentDir => depth -= 1,
                    std::path::Component::Normal(_) => depth += 1,
                    _ => {}
                }
                prop_assert!(depth >= 0, "accepted a path that climbs above the root: {candidate:?}");
            }
        }
        // A path rooted somewhere else is never accepted, however it is spelled.
        let elsewhere = PathBuf::from(format!("{}elsewhere-{}", std::path::MAIN_SEPARATOR_STR, std::process::id()));
        prop_assert!(!resolve_event_path_within_watch_root(&root, &elsewhere.join(&candidate)));
    }

    /// Any interleaving of upserts leaves the scheduler with at most
    /// one pending intent per path, and the one it keeps is the latest
    /// kind for that path.
    #[test]
    fn scheduler_keeps_one_pending_intent_per_path(
        ops in prop::collection::vec((0u8..6, 0u8..4, 0u64..100_000), 1..64)
    ) {
        let mut scheduler = KeyedSupersedingScheduler::default();
        let mut latest: std::collections::BTreeMap<PathBuf, PendingIntentKind> =
            std::collections::BTreeMap::new();
        let kinds = [
            PendingIntentKind::Upload,
            PendingIntentKind::Delete,
            PendingIntentKind::Rename,
            PendingIntentKind::Download,
        ];
        for (path_index, kind_index, at_ms) in ops {
            let path = PathBuf::from(format!("/root/file-{path_index}.txt"));
            let kind = kinds[usize::from(kind_index)];
            scheduler.upsert_intent(path.clone(), kind, SystemTime::UNIX_EPOCH + Duration::from_millis(at_ms));
            latest.insert(path, kind);
        }
        prop_assert_eq!(scheduler.pending_count(), latest.len());
        for (path, kind) in &latest {
            let scheduled = scheduler
                .scheduled_intent(path)
                .expect("every upserted path stays scheduled");
            prop_assert_eq!(scheduled.kind, *kind, "the latest kind wins for {}", path.display());
        }
        // Draining claims each path exactly once.
        let mut claimed = std::collections::BTreeSet::new();
        while let Some(intent) = scheduler.claim_next() {
            prop_assert!(claimed.insert(intent.path.clone()), "claimed twice: {}", intent.path.display());
        }
        prop_assert_eq!(claimed.len(), latest.len());
    }

    /// Transient retry delays never shrink as attempts grow and never
    /// exceed the policy's ceiling, whatever the intent id (which only
    /// seeds the jitter).
    #[test]
    fn retry_backoff_is_monotonic_and_capped(
        intent_id in any::<i64>(),
        attempts in 1u32..40,
    ) {
        let policy = RetryPolicy::default();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let ceiling = vapor_shared::constants::engine::RETRY_MAX_DELAY_MILLIS as u128;
        let jitter = u128::from(vapor_shared::constants::engine::RETRY_JITTER_PERCENT);
        let mut previous: Option<u128> = None;
        for attempt in 1..=attempts {
            let decision = policy.decide(intent_id, attempt, RetryFailureKind::Transient, now);
            prop_assert!(decision.retryable);
            let delay = decision.delay.expect("transient failures retry").as_millis();
            prop_assert!(delay > 0, "attempt {attempt}: a zero delay would spin");
            // Jitter is symmetric around the exponential base, so the
            // widest the delay can be is the ceiling plus its band.
            prop_assert!(
                delay * 100 <= ceiling * (100 + jitter),
                "attempt {attempt}: {delay} ms is past the ceiling"
            );
            // The base never shrinks between attempts: the lowest the
            // next band can reach is above the highest the previous
            // band could have reached, once both are scaled by the
            // band width.
            if let Some(previous) = previous {
                prop_assert!(
                    previous * (100 - jitter) <= delay * (100 + jitter),
                    "attempt {attempt}: {delay} ms after {previous} ms is a shrinking base"
                );
            }
            previous = Some(delay);
        }
    }

    /// The durable queue hands out the intents of one priority in the
    /// order they were stored, whatever their paths, and each of them
    /// one time.
    #[test]
    fn the_durable_queue_leases_in_the_order_of_arrival(
        names in prop::collection::btree_set("[a-z0-9]{1,10}", 1..40),
        batch in 1usize..9,
    ) {
        let mut state_db =
            vapor_daemon::state_db::DurableStateDb::open_in_memory().expect("state db");
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        // One extension, so one debounce class and one lease priority.
        let stored: Vec<PathBuf> = names
            .iter()
            .map(|name| PathBuf::from(format!("/sync/{name}.txt")))
            .collect();
        for (index, path) in stored.iter().enumerate() {
            state_db
                .enqueue_intent(
                    path,
                    PendingIntentKind::Upload,
                    start + Duration::from_millis(index as u64),
                )
                .expect("enqueue");
        }
        let now = start + Duration::from_secs(60);
        let mut leased = Vec::new();
        loop {
            let slice = state_db.lease_ready_batch(now, batch).expect("lease");
            if slice.is_empty() {
                break;
            }
            prop_assert!(slice.len() <= batch);
            leased.extend(slice.into_iter().map(|intent| intent.path));
        }
        prop_assert_eq!(leased, stored);
    }

    /// The name of a conflict copy says which file it is a copy of,
    /// whose version it holds, and when: the parser gives back what the
    /// name was made from, also for a name that was taken, and the copy
    /// stays next to its original.
    #[test]
    fn a_conflict_copy_name_gives_back_what_it_was_made_from(
        stem in "[a-zA-Z0-9][a-zA-Z0-9 _.-]{0,20}",
        extension in prop::option::of("[a-z0-9]{1,5}"),
        device in "[a-z0-9][a-z0-9-]{0,14}[a-z0-9]",
        timestamp_ms in 1_000_000_000_000u64..9_999_999_999_999,
        taken in 0u64..4,
    ) {
        let file_name = match &extension {
            Some(extension) => format!("{stem}.{extension}"),
            None => stem.clone(),
        };
        // A name that the grammar of a copy would read apart is not a
        // name this property is about.
        prop_assume!(!file_name.contains("~conflict-") && !file_name.ends_with('.'));
        let original = PathBuf::from("/sync/folder").join(&file_name);
        let mut names_taken = std::collections::BTreeSet::new();
        let mut copy = PathBuf::new();
        for _ in 0..=taken {
            copy = vapor_daemon::conflict::conflict_copy_path(
                &original,
                &device,
                timestamp_ms,
                |candidate| names_taken.contains(candidate),
            );
            prop_assert!(names_taken.insert(copy.clone()), "a name was given twice");
        }
        prop_assert_eq!(copy.parent(), original.parent());
        let name = copy.file_name().and_then(|name| name.to_str()).expect("name");
        let parsed = vapor_daemon::conflict::parse_conflict_copy_name(name);
        prop_assert!(parsed.is_some(), "{name} is not read as a copy");
        let parsed = parsed.expect("checked");
        prop_assert_eq!(&parsed.canonical_file_name, &file_name, "copy name {}", name);
        prop_assert_eq!(&parsed.device_id, &device);
        prop_assert_eq!(parsed.timestamp_ms, timestamp_ms);
        prop_assert_eq!(parsed.sequence, (taken > 0).then_some(taken + 1));
    }

    /// More pressure on the device never opens the throttle. For two
    /// readings where the second is at least as bad as the first in
    /// every condition, the state of the second is at least as strict,
    /// and no cap of it is wider.
    #[test]
    fn more_pressure_never_gives_a_wider_throttle(
        calm in throttle_inputs(),
        more in throttle_inputs(),
    ) {
        use vapor_daemon::throttle::ThrottleController;
        use vapor_shared::{ResourcePressure, ThermalPressure, ThrottleState};
        let thermal_rank = |pressure: ThermalPressure| match pressure {
            ThermalPressure::Nominal => 0,
            ThermalPressure::Fair => 1,
            ThermalPressure::Serious => 2,
            ThermalPressure::Critical => 3,
        };
        let disk_rank = |pressure: ResourcePressure| match pressure {
            ResourcePressure::Nominal => 0,
            ResourcePressure::Elevated => 1,
            ResourcePressure::High => 2,
            ResourcePressure::Severe => 3,
        };
        // The second reading: the worse of the two in each condition.
        let worse = vapor_shared::ThrottleInputs {
            on_battery: calm.on_battery || more.on_battery,
            low_power_mode: calm.low_power_mode || more.low_power_mode,
            thermal_pressure: if thermal_rank(more.thermal_pressure)
                > thermal_rank(calm.thermal_pressure)
            {
                more.thermal_pressure
            } else {
                calm.thermal_pressure
            },
            system_cpu_load_percent: calm
                .system_cpu_load_percent
                .max(more.system_cpu_load_percent),
            disk_pressure: if disk_rank(more.disk_pressure) > disk_rank(calm.disk_pressure) {
                more.disk_pressure
            } else {
                calm.disk_pressure
            },
            network_error_rate_percent: calm
                .network_error_rate_percent
                .max(more.network_error_rate_percent),
            user_active: calm.user_active || more.user_active,
            ..calm
        };
        let strictness = |state: ThrottleState| match state {
            ThrottleState::Idle => 0,
            ThrottleState::Light => 1,
            ThrottleState::Throttled => 2,
            ThrottleState::Suspended => 3,
        };
        // A controller that starts: its first reading decides with no
        // dwell of an earlier state.
        let before = ThrottleController::new().evaluate(calm);
        let after = ThrottleController::new().evaluate(worse);
        prop_assert!(
            strictness(after.state) >= strictness(before.state),
            "{:?} for {calm:?}, {:?} for {worse:?}", before.state, after.state
        );
        let (wide, narrow) = (before.caps, after.caps);
        prop_assert!(narrow.planner_workers <= wide.planner_workers);
        prop_assert!(narrow.hash_workers <= wide.hash_workers);
        prop_assert!(narrow.read_tokens <= wide.read_tokens);
        prop_assert!(narrow.upload_concurrency <= wide.upload_concurrency);
        prop_assert!(narrow.download_concurrency <= wide.download_concurrency);
        prop_assert!(wide.allow_reconcile || !narrow.allow_reconcile);
        prop_assert!(wide.allow_hashing || !narrow.allow_hashing);
        prop_assert!(wide.allow_uploads || !narrow.allow_uploads);
        prop_assert!(wide.allow_downloads || !narrow.allow_downloads);
    }
}
