//! Property tests for the invariants a random input is likeliest to
//! break (`docs/architecture/testing-strategy.md` §Property tests).
//! Each runs 256 cases so the Tier 1 budget holds. The release gate
//! runs the same properties with `PROPTEST_CASES` set to thousands
//! (`scripts/perf.sh`), which reaches the rare counterexample.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use proptest::prelude::*;
use vapor_daemon::event_intents::PendingIntentKind;
use vapor_daemon::fs_events::resolve_event_path_within_watch_root;
use vapor_daemon::lane_pace::{HALVING_GAP, LanePace};
use vapor_daemon::path_filter::{EventPathFilter, EventPathFilterOptions};
use vapor_daemon::retry::{RetryFailureKind, RetryPolicy};
use vapor_daemon::scheduler::KeyedSupersedingScheduler;
use vapor_shared::statistics::Counts;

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
    use vapor_shared::ThermalPressure;
    let thermal = prop_oneof![
        Just(ThermalPressure::Nominal),
        Just(ThermalPressure::Fair),
        Just(ThermalPressure::Serious),
        Just(ThermalPressure::Critical),
    ];
    (
        any::<bool>(),
        any::<bool>(),
        thermal,
        0u8..=100,
        0u8..=100,
        any::<bool>(),
    )
        .prop_map(
            |(on_battery, low_power_mode, thermal_pressure, cpu, errors, active)| {
                vapor_shared::ThrottleInputs {
                    on_battery,
                    low_power_mode,
                    thermal_pressure,
                    system_cpu_load_percent: cpu,
                    network_error_rate_percent: errors,
                    user_active: active,
                    ..vapor_shared::ThrottleInputs::default()
                }
            },
        )
}

/// One ignore rule as a person writes it: a negation or not, anchored
/// at the root or not, one to three segments of a few names or `*`,
/// for folders only or not. The names are few, so rules often overlap.
fn ignore_rule() -> impl Strategy<Value = String> {
    let segment = prop_oneof![Just("a"), Just("b"), Just("c"), Just("*")];
    (
        any::<bool>(),
        any::<bool>(),
        prop::collection::vec(segment, 1..=3),
        any::<bool>(),
    )
        .prop_map(|(negated, anchored, segments, folder_only)| {
            format!(
                "{}{}{}{}",
                if negated { "!" } else { "" },
                if anchored { "/" } else { "" },
                segments.join("/"),
                if folder_only { "/" } else { "" },
            )
        })
}

/// A path under the sync root, from the names the rules use.
fn sync_path() -> impl Strategy<Value = Vec<&'static str>> {
    prop::collection::vec(prop_oneof![Just("a"), Just("b"), Just("c")], 1..=4)
}

/// Rules given in `vapor.json` only: no ignore file is read.
fn filter_of(
    root: &std::path::Path,
    rules: &[String],
) -> vapor_daemon::path_filter::EventPathFilter {
    vapor_daemon::path_filter::EventPathFilter::for_watch_root(
        root,
        &vapor_daemon::path_filter::EventPathFilterOptions {
            use_gitignore: false,
            use_vaporignore: false,
            pre_user_rules: rules.to_vec(),
            post_user_rules: Vec::new(),
        },
    )
}

/// Names whose letters a volume can fold: capitals, an accent, `ß`, the
/// sigmas, `ﬁ`, the Kelvin sign, a long `s`, and the dotless `ı`.
const NAMES: [&str; 9] = [
    "Photos",
    "Caf\u{e9}",
    "Straße",
    "οδος",
    "ﬁnance",
    "Kelvin",
    "Haus.log",
    "ırmak",
    "A\u{f1}o.LOG",
];

/// The key that the spellings of one name share on a volume.
fn key_of_a_name(name: &str) -> String {
    vapor_shared::paths::fold_name_fully(name)
}

/// The spellings that a volume can take for `name`: capitals, the letters
/// that fold to others, and both Unicode forms of each.
fn spellings_of(name: &str) -> Vec<String> {
    let letters = [
        ("ß", "ss"),
        ("ß", "ẞ"),
        ("ς", "σ"),
        ("ς", "Σ"),
        ("ﬁ", "fi"),
        ("K", "\u{212a}"),
        ("k", "\u{212a}"),
        ("s", "ſ"),
        ("ı", "i"),
    ];
    let mut spellings = vec![name.to_string()];
    for (letter, other) in letters {
        spellings.push(name.replace(letter, other));
    }
    for spelling in spellings.clone() {
        spellings.push(spelling.to_lowercase());
        spellings.push(spelling.to_uppercase());
    }
    for spelling in spellings.clone() {
        spellings.push(vapor_shared::paths::compose_name(&spelling));
        spellings.push(vapor_shared::paths::take_name_apart(&spelling));
    }
    spellings.retain(|spelling| key_of_a_name(spelling) == key_of_a_name(name));
    spellings.sort();
    spellings.dedup();
    spellings
}

/// One of `names`, plain or with a wildcard in the place of its first
/// letter, of one letter in it, or of its end.
fn name_in_a_rule(names: Vec<String>, is_plain: bool) -> impl Strategy<Value = String> {
    let (first, rest) = match is_plain {
        true => (vec!["FIRST"], vec![""]),
        false => (
            vec![
                "FIRST",
                "FIRST",
                "FIRST",
                "?",
                "??",
                "???",
                "???",
                "???",
                "[a-z]",
                "[A-Z]",
                "[FIRST]",
                "[xFIRST]",
                "[!a-z]",
                "[!A-Z]",
                "[!FIRST]",
                "[!x]",
                "[\u{c0}-\u{ff}]",
                "[!\u{e9}]",
                "*",
            ],
            vec!["", "", "", "one letter", "a class", "a class", "star"],
        ),
    };
    let parts = (
        prop::sample::select(names),
        prop::sample::select(first),
        prop::sample::select(rest),
        any::<prop::sample::Index>(),
    );
    parts.prop_map(|(name, first, rest, at)| {
        let letters: Vec<char> = name.chars().collect();
        let at = 1 + at.index(letters.len() - 1);
        let text = |letters: &[char]| letters.iter().collect::<String>();
        let rest = match rest {
            "one letter" => format!("{}?{}", text(&letters[1..at]), text(&letters[at + 1..])),
            "a class" => format!("{}*[\u{e9}\u{e8}]*", text(&letters[1..at])),
            "star" => format!("{}*", text(&letters[1..at])),
            _ => text(&letters[1..]),
        };
        format!("{}{rest}", first.replace("FIRST", &letters[0].to_string()))
    })
}

/// An ignore rule or a `!` rule about `names`: anywhere or from the root
/// down, for a folder, for what is in it, or for all names.
fn rule_about(names: Vec<String>, is_plain: bool) -> impl Strategy<Value = String> {
    let place = prop::sample::select(vec!["", "", "/", "**/"]);
    let kind = prop::sample::select(vec!["", "", "/", "/*"]);
    let name = || name_in_a_rule(names.clone(), is_plain);
    let about = prop_oneof![
        6 => (place, name(), kind).prop_map(|(place, name, kind)| format!("{place}{name}{kind}")),
        2 => (name(), name()).prop_map(|(folder, name)| format!("{folder}/{name}")),
        1 => Just("*".to_string()),
        2 => Just("/*".to_string()),
        4 => Just(if is_plain { "/*/*" } else { "*[\u{e9}\u{e8}\u{e0}]*" }.to_string()),
    ];
    (prop::sample::select(vec!["", "", "!"]), about)
        .prop_map(|(sign, rule)| format!("{sign}{rule}"))
}

/// Two names, for a folder and an entry in it, and rules about spellings of
/// them. One rule can open the look at the disk for all the others. So most
/// cases have one rule only, and in half of them no rule has a wildcard in a
/// name.
fn names_and_rules_about_them() -> impl Strategy<Value = (&'static str, &'static str, Vec<String>)>
{
    let name = || prop::sample::select(NAMES.to_vec());
    (name(), name(), any::<bool>()).prop_flat_map(|(folder, name, is_plain)| {
        let spellings = [spellings_of(folder), spellings_of(name)].concat();
        let rule = || rule_about(spellings.clone(), is_plain);
        let rules = prop_oneof![
            2 => prop::collection::vec(rule(), 1..2),
            1 => prop::collection::vec(rule(), 2..6),
        ];
        (Just(folder), Just(name), rules)
    })
}

/// The path and every folder above it, the shortest first.
fn path_and_folders_above(segments: &[&str]) -> Vec<PathBuf> {
    (1..=segments.len())
        .map(|length| segments[..length].iter().collect())
        .collect()
}

/// A peer of the handshake: the version it speaks and the lowest one
/// it still reads. Most peers are a few versions from the daemon, with
/// a floor at or below their version; some are anything at all.
fn handshake_peer() -> impl Strategy<Value = (u32, u32)> {
    let (current, _) = vapor_ipc::daemon_supported_versions();
    let version = prop_oneof![
        8 => current.saturating_sub(3)..=current.saturating_add(3),
        1 => any::<u32>(),
    ];
    (version, 0u32..=3, any::<u32>(), 0u8..10).prop_map(|(version, gap, wild, pick)| {
        let floor = if pick == 0 {
            wild
        } else {
            version.saturating_sub(gap)
        };
        (version, floor)
    })
}

/// What the daemon does with a session that opens with `hello` and
/// then asks for the status: whether the session ended in a refusal,
/// and every answer it wrote.
fn serve_hello(hello: &[u8]) -> (bool, Vec<vapor_ipc::Response>) {
    struct Answers;
    impl vapor_ipc::Service for Answers {
        fn status(&self) -> vapor_ipc::StatusResponse {
            vapor_ipc::StatusResponse::default()
        }
    }
    let mut frames = Vec::new();
    vapor_ipc::write_frame(&mut frames, hello).expect("hello frame");
    let status = serde_json::to_vec(&vapor_ipc::Request::Call {
        method: vapor_ipc::Method::Status,
        profile: None,
        after: None,
    })
    .expect("status request");
    vapor_ipc::write_frame(&mut frames, &status).expect("status frame");
    let mut written = Vec::new();
    let served =
        vapor_ipc::serve_connection(&mut std::io::Cursor::new(frames), &mut written, &Answers);
    let refused = match served {
        Ok(()) => false,
        Err(vapor_ipc::ServeError::HandshakeIncompatible(_)) => true,
        Err(other) => panic!("the session ended with {other}"),
    };
    let mut reader = std::io::Cursor::new(written);
    let mut answers = Vec::new();
    while let Some(frame) = vapor_ipc::read_frame(&mut reader).expect("answer frame") {
        answers.push(serde_json::from_slice(&frame).expect("answer"));
    }
    (refused, answers)
}

/// 256 cases for each property, or what `PROPTEST_CASES` says.
fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(256)
}

/// The counts of a few files, each with its parts, its wait next to a free
/// place, and its size.
fn counts_of_files() -> impl Strategy<Value = Counts> {
    let part = || 0u64..200_000;
    let file = (
        prop::array::uniform7(part()),
        part(),
        prop::option::of(0u64..100_000_000),
    );
    (
        prop::collection::vec(file, 0..6),
        prop::array::uniform4(0u64..1_000),
    )
        .prop_map(|(files, requests)| {
            let mut counts = Counts::default();
            for (parts, free, size) in files {
                counts.up.added += 1;
                counts.up.times.record(parts, free, size);
            }
            counts.requests[1] = requests.into();
            counts.usage.memory_most_bytes = requests[0];
            counts
        })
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
            let slice = state_db.lease_ready_batch(now, batch, now).expect("lease");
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
        use vapor_shared::{ThermalPressure, ThrottleState};
        let thermal_rank = |pressure: ThermalPressure| match pressure {
            ThermalPressure::Nominal => 0,
            ThermalPressure::Fair => 1,
            ThermalPressure::Serious => 2,
            ThermalPressure::Critical => 3,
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

    /// Where an ignore rule is written (the rules of `vapor.json` that
    /// come first, a `.gitignore`, a `.vaporignore`, the rules that come
    /// last) changes nothing but its place in the order. The same rules,
    /// cut in four parts in that order, decide every path as they do
    /// when all of them stand in one place.
    #[test]
    fn where_an_ignore_rule_is_written_changes_only_its_place_in_the_order(
        rules in prop::collection::vec(ignore_rule(), 0..10),
        cuts in prop::collection::vec(any::<prop::sample::Index>(), 3),
        paths in prop::collection::vec(sync_path(), 1..8),
    ) {
        let mut cuts: Vec<usize> = cuts.iter().map(|cut| cut.index(rules.len() + 1)).collect();
        cuts.sort_unstable();
        let (first, rest) = rules.split_at(cuts[0]);
        let (git, rest) = rest.split_at(cuts[1] - cuts[0]);
        let (vapor, last) = rest.split_at(cuts[2] - cuts[1]);
        let temp = tempfile::TempDir::new().expect("temp");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical root");
        std::fs::write(root.join(".gitignore"), git.join("\n")).expect(".gitignore");
        std::fs::write(root.join(".vaporignore"), vapor.join("\n")).expect(".vaporignore");
        let spread = EventPathFilter::for_watch_root(
            &root,
            &EventPathFilterOptions {
                use_gitignore: true,
                use_vaporignore: true,
                pre_user_rules: first.to_vec(),
                post_user_rules: last.to_vec(),
            },
        );
        let in_one_place = filter_of(&root, &rules);
        for segments in &paths {
            for path in path_and_folders_above(segments) {
                for is_folder in [false, true] {
                    prop_assert_eq!(
                        spread.should_ignore_kind(&root.join(&path), is_folder),
                        in_one_place.should_ignore_kind(&root.join(&path), is_folder),
                        "{} (folder: {}) with {:?}, .gitignore {:?}, .vaporignore {:?}, then {:?}",
                        path.display(), is_folder, first, git, vapor, last
                    );
                }
            }
        }
    }

    /// The disk holds one file, and it is asked for by any spelling of its
    /// name and of the folders above it. When the disk finds the file, the
    /// answer names the stored path, and is "exact" for the stored spelling
    /// alone. When it finds none, nothing is there.
    #[test]
    fn a_path_is_exact_only_as_the_disk_spells_it(
        names in prop::collection::vec(prop::sample::select(NAMES.to_vec()), 1..4),
        picks in prop::collection::vec(any::<(prop::sample::Index, prop::sample::Index)>(), 4),
    ) {
        use vapor_shared::paths::{StoredSpelling, stored_spelling};
        let temp = tempfile::TempDir::new().expect("temp");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical root");
        let (mut stored, mut asked) = (root.clone(), root.clone());
        for (name, (one, other)) in names.iter().zip(&picks) {
            let spellings = spellings_of(name);
            stored.push(one.get(&spellings));
            asked.push(other.get(&spellings));
        }
        std::fs::create_dir_all(stored.parent().expect("folder")).expect("folders");
        std::fs::write(&stored, b"x").expect("file");
        let expected = match std::fs::symlink_metadata(&asked) {
            Err(_) => StoredSpelling::Absent,
            Ok(_) if asked == stored => StoredSpelling::Exact,
            Ok(_) => StoredSpelling::Other(stored.clone()),
        };
        prop_assert_eq!(
            stored_spelling(&asked), expected,
            "{:?} on a disk that holds {:?}", asked, stored
        );
    }

    /// The rules can hide one spelling of a name and show another, which
    /// the volume takes for the same name. A file of the cloud under the
    /// shown one would land in the hidden entry, so the filter must ask for
    /// a look at how the disk spells the path. It must not miss one.
    #[test]
    fn a_shown_spelling_of_a_hidden_name_asks_for_a_look_at_the_disk(
        (folder, name, rules) in names_and_rules_about_them(),
        is_folder in any::<bool>(),
    ) {
        // The disk is asked how it folds names, and holds no file.
        static ROOT: std::sync::LazyLock<(tempfile::TempDir, PathBuf)> =
            std::sync::LazyLock::new(|| {
                let temp = tempfile::TempDir::new().expect("temp");
                let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical root");
                (temp, root)
            });
        let root = &ROOT.1;
        if !vapor_daemon::name_collision::folds_case_at(root) {
            // Two spellings are two names on this volume.
            return Ok(());
        }
        let filter = filter_of(root, &rules);
        let names = spellings_of(name);
        let (hidden, shown): (Vec<String>, Vec<String>) = spellings_of(folder)
            .iter()
            .flat_map(|folder| names.iter().map(move |name| format!("{folder}/{name}")))
            .partition(|path| filter.should_ignore_kind(&root.join(path), is_folder));
        let Some(hidden) = hidden.first() else {
            return Ok(());
        };
        for shown in shown {
            prop_assert!(
                filter.may_hide_another_spelling_of(&root.join(&shown)),
                "{:?} hide {:?} and show {:?}, with no look at the disk",
                rules, hidden, shown
            );
        }
    }

    /// The last rule that names a path decides it, unless a folder
    /// above the path is excluded. That is git's rule: the reconcile
    /// walk never enters an excluded folder, so the watcher must not
    /// let anything under it through either. A rule added for the path
    /// changes nothing above it.
    #[test]
    fn the_last_rule_that_names_a_path_decides_it_unless_a_folder_above_it_is_excluded(
        rules in prop::collection::vec(ignore_rule(), 0..10),
        segments in sync_path(),
        is_folder in any::<bool>(),
    ) {
        let root = PathBuf::from("/sync");
        let path: PathBuf = segments.iter().collect();
        let named = format!("/{}", segments.join("/"));
        let with_last = |last: String| {
            let mut all = rules.clone();
            all.push(last);
            filter_of(&root, &all)
        };
        let before = filter_of(&root, &rules);
        let ignored = with_last(named.clone());
        let included = with_last(format!("!{named}"));
        let mut folders_above = path_and_folders_above(&segments);
        folders_above.pop();
        let excluded_above = folders_above
            .iter()
            .any(|folder| before.should_ignore_kind(&root.join(folder), true));

        if excluded_above {
            prop_assert!(
                before.should_ignore_kind(&root.join(&path), is_folder),
                "{} is under an excluded folder and syncs, with {:?}", path.display(), rules
            );
        }
        prop_assert!(
            ignored.should_ignore_kind(&root.join(&path), is_folder),
            "{named} came last and {} syncs, with {:?}", path.display(), rules
        );
        prop_assert_eq!(
            included.should_ignore_kind(&root.join(&path), is_folder),
            excluded_above,
            "!{} came last, with {:?}", named, rules
        );
        for folder in &folders_above {
            for after in [&ignored, &included] {
                prop_assert_eq!(
                    after.should_ignore_kind(&root.join(folder), true),
                    before.should_ignore_kind(&root.join(folder), true),
                    "a rule for {} changed {}, with {:?}", named, folder.display(), rules
                );
            }
        }
    }

    /// The daemon serves a peer exactly when each of the two reads the
    /// version the other speaks and they are at most one version apart
    /// (`docs/architecture/ipc-contracts.md`). Any other peer gets
    /// `IncompatibleVersion` with both versions, so a surface can say
    /// which side to update, and the session ends with no request
    /// served. Builds before schema 4 spelled the keys of their hello
    /// in snake_case, and the spelling never changes the answer.
    #[test]
    fn the_daemon_serves_a_peer_exactly_when_each_reads_the_other_within_one_version(
        (version, floor) in handshake_peer(),
    ) {
        use vapor_ipc::{ErrorBody, Response, ResponseBody};
        let (current, lowest) = vapor_ipc::daemon_supported_versions();
        let compatible = version >= lowest && floor <= current && version.abs_diff(current) <= 1;
        let camel = format!(
            r#"{{"kind":"Hello","payload":{{"schemaVersion":{version},"supportedMinVersion":{floor},"clientId":"vapor-cli/property"}}}}"#
        );
        let snake = format!(
            r#"{{"kind":"Hello","payload":{{"schema_version":{version},"supported_min_version":{floor},"client_id":"vapor-cli/property"}}}}"#
        );
        let (refused, answers) = serve_hello(camel.as_bytes());
        prop_assert_eq!(
            serve_hello(snake.as_bytes()),
            (refused, answers.clone()),
            "the spelling of the keys changed the answer"
        );
        prop_assert_eq!(refused, !compatible, "peer {} reading from {}: {:?}", version, floor, answers);
        if compatible {
            prop_assert!(
                matches!(
                    answers.as_slice(),
                    [Response::Ok(ResponseBody::HelloAck(_)), Response::Ok(ResponseBody::Status(_))]
                ),
                "peer {} reading from {}: {:?}", version, floor, answers
            );
        } else if let [Response::Err(ErrorBody::IncompatibleVersion(refusal))] = answers.as_slice() {
            prop_assert_eq!(refusal.peer_version, version);
            prop_assert_eq!(refusal.local_version, current);
        } else {
            prop_assert!(false, "peer {} reading from {}: {:?}", version, floor, answers);
        }
    }

    /// The lane of small work of a paced provider stays between the
    /// slots of the throttle state and the lane that the state allows,
    /// whatever the state, the jobs, and the rate-limit answers do. An
    /// answer never widens it, and the answers of one second halve it
    /// one time.
    #[test]
    fn a_paced_lane_stays_in_its_bounds_and_halves_at_most_once_a_second(
        steps in prop::collection::vec((0u64..1_500, 0usize..=8, 0u64..3, 0usize..60), 1..64),
    ) {
        let mut pace = LanePace::default();
        let mut at = Instant::now();
        let mut answers = 0;
        let mut extra_before = 0;
        let mut last_halving: Option<Instant> = None;
        for (index, (gap_ms, slots, new_answers, ended)) in steps.into_iter().enumerate() {
            at += Duration::from_millis(gap_ms);
            answers += new_answers;
            let halved = pace.observe(at, slots, answers, ended);
            let lane = pace.width();
            prop_assert_eq!(lane.floor, slots);
            prop_assert_eq!(lane.cap, slots * (1 + vapor_shared::constants::engine::SMALL_TRANSFERS_PER_SLOT));
            prop_assert!(lane.floor <= lane.width && lane.width <= lane.cap, "{:?}", lane);
            // The answers before the first look are no signal.
            let answered = index > 0 && new_answers > 0;
            if answered {
                prop_assert!(lane.width - lane.floor <= extra_before, "an answer widened the lane: {:?}", lane);
            }
            if let Some(halved) = halved {
                prop_assert!(answered, "a halving with no new answer");
                prop_assert_eq!(halved, lane);
                if let Some(before) = last_halving {
                    prop_assert!(at.duration_since(before) >= HALVING_GAP, "two halvings in one second");
                }
                last_halving = Some(at);
            }
            extra_before = lane.width - lane.floor;
        }
    }
    /// A range of the statistics is the sum of its rows, and a row holds
    /// what several spans added to it. So the order in which counts come
    /// together changes nothing, and neither does a trip through the JSON
    /// of the file.
    #[test]
    fn the_counts_of_a_time_are_the_same_in_whatever_order_they_come_together(
        parts in prop::collection::vec(counts_of_files(), 1..6),
        cut in 0usize..6,
    ) {
        let sum = |parts: &[Counts]| {
            let mut sum = Counts::default();
            parts.iter().for_each(|part| sum.add(part));
            sum
        };
        let forward = sum(&parts);
        let backward: Vec<Counts> = parts.iter().rev().cloned().collect();
        prop_assert_eq!(&sum(&backward), &forward);
        let (first, second) = parts.split_at(cut.min(parts.len()));
        let stored = |counts: Counts| -> Counts {
            let text = serde_json::to_string(&counts).expect("json");
            serde_json::from_str(&text).expect("counts")
        };
        prop_assert_eq!(&sum(&[stored(sum(first)), stored(sum(second))]), &forward);
    }

    /// The median of the statistics comes from the steps of a histogram. It
    /// is never further from the median of the files than the step that
    /// holds that one is wide.
    #[test]
    fn the_median_of_the_statistics_is_in_the_step_of_the_real_one(
        mut times in prop::collection::vec(0u64..2_000_000, 1..60),
    ) {
        use vapor_shared::constants::statistics::{HOUR_SPAN_SECONDS, STEP_ENDS_MILLIS};
        use vapor_shared::statistics::{Now, Period, Range, Row};
        let mut counts = Counts::default();
        for time in &times {
            counts.up.times.record([0, 0, 0, 0, 0, 0, *time], 0, None);
        }
        times.sort_unstable();
        let real = times[times.len().div_ceil(2) - 1];
        let row = Row {
            profile: "one".to_string(),
            span_seconds: HOUR_SPAN_SECONDS,
            began_ms: 0,
            counts,
        };
        let detail = Period::of(Range::Today, &[row], None, Now::default()).detail();
        let told = detail.device_to_cloud.median.expect("a median").as_f64() * 1_000.0;
        let step = STEP_ENDS_MILLIS.partition_point(|end| *end < real);
        let begin = step.checked_sub(1).map_or(0, |before| STEP_ENDS_MILLIS[before]) as f64;
        let end = STEP_ENDS_MILLIS[step] as f64;
        // The number is told in tenths of a second.
        prop_assert!(told >= begin - 50.0 && told <= end + 50.0, "{} for {}", told, real);
    }
}
