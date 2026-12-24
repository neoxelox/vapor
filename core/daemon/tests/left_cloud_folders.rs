//! A profile leaves a cloud folder on a disk in which a stopped
//! deletion had taken a file out to compare: the file goes back to its
//! name there, whatever the profile syncs with next.
//!
//! The comparing area is named after the device id of the process, so
//! each test sets the same one first, and no test of another kind lives
//! in this file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use vapor_daemon::clock::{Clock, ManualClock};
use vapor_daemon::metrics::StaticMetricsSampler;
use vapor_daemon::multi_runtime::MultiProfileRuntime;
use vapor_daemon::path_filter::EventPathFilterOptions;
use vapor_daemon::profile_removal::{RemovalOrder, carry_out};
use vapor_daemon::resource_budget::EffectiveBudgetConfig;
use vapor_daemon::root_identity::adopt_cloud_on;
use vapor_daemon::runtime::DaemonRuntime;
use vapor_daemon::state_db::DurableStateDb;
use vapor_daemon::sync_directories::SyncScope;
use vapor_providers::root_marker;
use vapor_shared::constants;

const DEVICE_ID: &str = "testdev";
const PROFILE: &str = constants::profile::DEFAULT_PROFILE_ID;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

struct Fixture {
    temp: TempDir,
    clock: Arc<ManualClock>,
}

impl Fixture {
    fn new() -> Self {
        vapor_shared::device_id::use_for_process(DEVICE_ID, true);
        assert!(vapor_shared::device_id::process_id_is_stored());
        Self {
            temp: TempDir::new().expect("temp dir"),
            clock: Arc::new(ManualClock::at_now()),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    /// A cloud folder with a marker. Returns its identity.
    fn cloud_folder(&self, name: &str) -> String {
        std::fs::create_dir_all(self.path(name)).expect("cloud folder");
        root_marker::adopt(&self.path(name), DEVICE_ID, SystemTime::now())
            .expect("marker")
            .root_id
    }

    /// What a stop in the middle of a deletion of `file` by `profile`
    /// leaves in the cloud folder `cloud`. Returns where the file is.
    fn stopped_deletion(&self, cloud: &str, profile: &str, file: &str) -> PathBuf {
        let install = vapor_shared::runtime_paths::volume_trash_scope(DEVICE_ID).expect("install");
        let taken = vapor_providers::filesystem::cloud_trash_root(&self.path(cloud))
            .join(constants::provider::CLOUD_TRASH_COMPARING_DIRECTORY)
            .join(install)
            .join(profile)
            .join("0123456789abcdef-0")
            .join(file);
        std::fs::create_dir_all(taken.parent().expect("parent")).expect("entry");
        std::fs::write(&taken, b"taken out").expect("taken out");
        taken
    }

    fn database_path(&self) -> PathBuf {
        vapor_shared::runtime_paths::profile_database_path_in(&self.path("state"), PROFILE)
    }

    fn open_database(&self) -> DurableStateDb {
        let path = self.database_path();
        std::fs::create_dir_all(path.parent().expect("parent")).expect("state");
        DurableStateDb::open(path).expect("db")
    }

    /// The state database of a profile that synced with the cloud
    /// folder `cloud`, and then adopted one of Google Drive.
    fn database_after_a_change_to_drive(&self, cloud: &str, identity: &str) -> DurableStateDb {
        let mut database = self.open_database();
        let now = self.clock.now_system();
        let cloud = self.path(cloud).to_string_lossy().into_owned();
        adopt_cloud_on(
            &mut database,
            "filesystem",
            &cloud,
            identity,
            &Default::default(),
            None,
            now,
        )
        .expect("adopt");
        adopt_cloud_on(
            &mut database,
            "gdrive",
            "/Vapor",
            "drive-id",
            &Default::default(),
            None,
            now,
        )
        .expect("adopt");
        database
    }

    /// A run of the profile whose provider does nothing, as the one of
    /// Google Drive with no route to it.
    fn run(&self, database: DurableStateDb) -> DaemonRuntime {
        std::fs::create_dir_all(self.path("local")).expect("local");
        DaemonRuntime::start_with_sampler_and_clock(
            SyncScope {
                local_root: Some(self.path("local")),
                cloud_root: "/Vapor".to_string(),
                sync_mode: vapor_shared::SyncMode::TwoWay,
            },
            database,
            Box::new(vapor_providers::SuspendedProvider),
            Arc::new(StaticMetricsSampler::default()),
            self.clock.clone(),
        )
        .expect("runtime")
    }

    fn pass(&self, time: Duration) {
        self.clock.advance(time);
        self.clock.advance_system(time);
    }

    /// The next look of `run` into the folders that the profile left.
    fn look(&self, run: &mut DaemonRuntime) {
        self.pass(Duration::from_secs(
            constants::state::LEFT_CLOUD_FOLDER_LOOK_INTERVAL_SECONDS,
        ));
        for _ in 0..2 {
            run.tick(self.clock.now_system()).expect("tick");
        }
    }
}

fn notes(database: &DurableStateDb) -> usize {
    database
        .states_with_prefix(constants::state::LEFT_CLOUD_FOLDER_KEY_PREFIX)
        .expect("notes")
        .len()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn a_file_of_a_stopped_deletion_goes_back_after_a_change_to_another_folder_on_a_disk() {
    let fixture = Fixture::new();
    for folder in ["local", "cloud-a"] {
        std::fs::create_dir_all(fixture.path(folder)).expect("folder");
    }
    std::fs::write(fixture.path("local/kept.txt"), b"kept").expect("file");
    let config_path = fixture.path("vapor.json");
    let write_config = |cloud: &str, step: u64| {
        let config = serde_json::json!({
            "provider": "filesystem",
            "localRoot": fixture.path("local"),
            "cloudRoot": fixture.path(cloud),
        });
        std::fs::write(&config_path, config.to_string()).expect("config");
        std::fs::File::options()
            .write(true)
            .open(&config_path)
            .and_then(|file| file.set_modified(SystemTime::now() + Duration::from_secs(step * 10)))
            .expect("advance mtime");
    };
    write_config("cloud-a", 0);
    let loaded = vapor_daemon::config_reload::file_stamp(&config_path);
    let load = vapor_shared::config::load_from(&config_path);
    let mut multi = MultiProfileRuntime::start_with_state_root(
        vapor_daemon::profiles::resolve_profile_set(&load).profiles,
        EventPathFilterOptions::default(),
        Arc::new(StaticMetricsSampler::default()),
        fixture.clock.clone(),
        vapor_shared::device_id::DeviceId::stored(DEVICE_ID),
        false,
        Some(fixture.path("state")),
        EffectiveBudgetConfig::resolve(&load.config),
    )
    .expect("multi runtime");
    multi.watch_config(&config_path, load.config, loaded);
    let mut tick_until = |done: &dyn Fn() -> bool| {
        for _ in 0..80 {
            if done() {
                return true;
            }
            fixture.pass(Duration::from_secs(6));
            multi.tick_all(fixture.clock.now_system());
        }
        done()
    };
    assert!(tick_until(&|| fixture.path("cloud-a/kept.txt").is_file()));

    // The run had its one look into its own folder. A file of another
    // profile there is not of this one.
    let taken = fixture.stopped_deletion("cloud-a", PROFILE, "docs/gone.txt");
    let taken_from_a_new_file = fixture.stopped_deletion("cloud-a", PROFILE, "kept.txt");
    let of_another = fixture.stopped_deletion("cloud-a", "work", "other.txt");
    let marker = fixture
        .path("cloud-a")
        .join(constants::provider::ROOT_MARKER_FILE_NAME);
    let marked = read(&marker);

    write_config("cloud-b", 1);
    assert!(
        tick_until(&|| fixture.path("cloud-b/kept.txt").is_file() && !taken.exists()),
        "the profile syncs the new folder, and the old one has its file back"
    );
    assert_eq!(read(&fixture.path("cloud-a/docs/gone.txt")), "taken out");
    assert!(!taken_from_a_new_file.exists());
    assert_eq!(
        read(&fixture.path("cloud-a/kept.txt")),
        "kept",
        "nothing is replaced"
    );
    let beside: Vec<String> = std::fs::read_dir(fixture.path("cloud-a"))
        .expect("cloud folder")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| read(path) == "taken out")
        .map(|path| {
            path.file_name()
                .expect("name")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(
        beside.len() == 1 && beside[0].starts_with("kept~restored-"),
        "{beside:?}"
    );
    assert!(of_another.is_file());
    assert_eq!(read(&marker), marked);
    assert!(!fixture.path("cloud-b/docs").exists());
}

#[test]
fn a_file_of_a_stopped_deletion_goes_back_after_a_change_to_another_provider() {
    let fixture = Fixture::new();
    let identity = fixture.cloud_folder("cloud");
    fixture.stopped_deletion("cloud", PROFILE, "gone.txt");
    let database = fixture.database_after_a_change_to_drive("cloud", &identity);
    assert_eq!(notes(&database), 1);
    // The disk is away at the first look, and then another one is at
    // its path.
    std::fs::rename(fixture.path("cloud"), fixture.path("away")).expect("away");
    let mut run = fixture.run(database);
    fixture.look(&mut run);
    assert!(!fixture.path("cloud").exists(), "a look makes no folder");
    std::fs::create_dir(fixture.path("cloud")).expect("another disk");
    fixture.look(&mut run);
    assert_eq!(
        std::fs::read_dir(fixture.path("cloud"))
            .expect("the other disk")
            .count(),
        0,
        "a look writes nothing to another disk"
    );
    let strange = fixture.cloud_folder("cloud");
    let on_the_other_disk = fixture.stopped_deletion("cloud", PROFILE, "strange.txt");
    fixture.look(&mut run);
    assert!(on_the_other_disk.is_file(), "{strange} is not {identity}");
    assert_eq!(notes(run.state_db()), 1);

    std::fs::rename(fixture.path("cloud"), fixture.path("other")).expect("the other disk leaves");
    std::fs::rename(fixture.path("away"), fixture.path("cloud")).expect("the disk is back");
    fixture.look(&mut run);
    assert_eq!(read(&fixture.path("cloud/gone.txt")), "taken out");
    assert_eq!(notes(run.state_db()), 0);
}

#[test]
fn the_look_for_a_disk_that_never_comes_back_ends() {
    let fixture = Fixture::new();
    let identity = fixture.cloud_folder("cloud");
    let taken = fixture.stopped_deletion("cloud", PROFILE, "gone.txt");
    let database = fixture.database_after_a_change_to_drive("cloud", &identity);
    std::fs::rename(fixture.path("cloud"), fixture.path("away")).expect("away");
    let mut run = fixture.run(database);
    fixture.pass(29 * DAY);
    fixture.look(&mut run);
    assert_eq!(notes(run.state_db()), 1, "the disk can still come back");
    fixture.pass(DAY);
    fixture.look(&mut run);
    assert_eq!(notes(run.state_db()), 0);

    std::fs::rename(fixture.path("away"), fixture.path("cloud")).expect("back too late");
    fixture.look(&mut run);
    assert!(taken.is_file(), "what waits there stays in its place");
}

#[test]
fn the_removal_of_a_profile_looks_into_the_folders_that_it_left() {
    let fixture = Fixture::new();
    let identity = fixture.cloud_folder("cloud");
    fixture.stopped_deletion("cloud", PROFILE, "gone.txt");
    drop(fixture.database_after_a_change_to_drive("cloud", &identity));
    let order = RemovalOrder {
        profile_id: PROFILE.to_string(),
        provider: Some("gdrive".to_string()),
        cloud_root: Some("/Vapor".to_string()),
        committed: true,
        ..RemovalOrder::default()
    };
    let no_store = || Err(vapor_platform::SecretStoreError::Unsupported("no store"));
    carry_out(&fixture.path("state"), &order, &no_store).expect("removed");
    assert_eq!(read(&fixture.path("cloud/gone.txt")), "taken out");
    assert!(!fixture.database_path().exists());
}

#[test]
fn the_removal_of_a_profile_looks_where_the_user_moved_its_cloud_folder() {
    let fixture = Fixture::new();
    let identity = fixture.cloud_folder("cloud");
    fixture.stopped_deletion("cloud", PROFILE, "gone.txt");
    let mut database = fixture.open_database();
    let path = |name: &str| fixture.path(name).to_string_lossy().into_owned();
    let now = fixture.clock.now_system();
    adopt_cloud_on(
        &mut database,
        "filesystem",
        &path("cloud"),
        &identity,
        &Default::default(),
        None,
        now,
    )
    .expect("adopt");
    drop(database);
    // The profile did not run since, so the database names the old path.
    std::fs::rename(fixture.path("cloud"), fixture.path("moved")).expect("moved");
    let order = RemovalOrder {
        profile_id: PROFILE.to_string(),
        provider: Some("filesystem".to_string()),
        cloud_root: Some(path("moved")),
        committed: true,
        ..RemovalOrder::default()
    };
    let no_store = || Err(vapor_platform::SecretStoreError::Unsupported("no store"));
    carry_out(&fixture.path("state"), &order, &no_store).expect("removed");
    assert_eq!(read(&fixture.path("moved/gone.txt")), "taken out");
    assert!(!fixture.path("cloud").exists());
}
