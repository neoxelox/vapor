//! The figures of the gate: what each one measures, its unit, and
//! which way is better. A figure has one id everywhere: in the report,
//! in the budgets file, and in the budgets document.

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Better {
    Lower,
    Higher,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unit {
    Seconds,
    Millis,
    Percent,
    Mebibytes,
    MebibytesPerSecond,
    KibibytesPerSecond,
    KibibytesPerMinute,
    FilesPerSecond,
    Ratio,
}

impl Unit {
    pub fn label(self) -> &'static str {
        match self {
            Unit::Seconds => "s",
            Unit::Millis => "ms",
            Unit::Percent => "%",
            Unit::Mebibytes => "MiB",
            Unit::MebibytesPerSecond => "MiB/s",
            Unit::KibibytesPerSecond => "KiB/s",
            Unit::KibibytesPerMinute => "KiB/min",
            Unit::FilesPerSecond => "files/s",
            Unit::Ratio => "x",
        }
    }
}

/// The cases that share one sandbox and one daemon. `--only` takes
/// these names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Group {
    /// One change at a time, the catch-ups, the restart, the question.
    Changes,
    /// The busy folder, the bursts, the large files.
    Bulk,
    /// 10 000 files: the replay after a kill, and the idle cost after.
    TenThousand,
    /// Batches of changes that arrive from the cloud folder.
    RemoteApply,
    /// The one-change cases with the cloud folder in the Google Drive
    /// test account. Only `--provider gdrive` runs them, never a run of
    /// all the groups.
    DriveChanges,
    /// The provider against plain writes, in this process.
    Adapter,
    /// A crashed daemon that the supervisor of an install starts again.
    /// It installs a real service, so it runs on a GitHub-hosted runner
    /// only, and never in a run of all the groups.
    Supervisor,
    /// Figures of the soak cell, read from its report.
    SoakCell,
    /// The host itself, with no daemon in the path.
    Host,
}

impl Group {
    pub const RUNNABLE: &'static [Group] = &[
        Group::Changes,
        Group::Bulk,
        Group::TenThousand,
        Group::RemoteApply,
        Group::Adapter,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Group::Changes => "changes",
            Group::Bulk => "bulk",
            Group::TenThousand => "ten-thousand",
            Group::RemoteApply => "remote-apply",
            Group::DriveChanges => "drive-changes",
            Group::Adapter => "adapter",
            Group::Supervisor => "supervisor",
            Group::SoakCell => "soak-cell",
            Group::Host => "host",
        }
    }

    pub fn named(name: &str) -> Option<Group> {
        Group::RUNNABLE
            .iter()
            .copied()
            .find(|group| group.label() == name)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub id: &'static str,
    pub group: Group,
    pub what: &'static str,
    pub unit: Unit,
    pub better: Better,
}

impl Spec {
    /// A host control says how busy the host was. It fails no run; it
    /// says whether a failed run is a verdict on the build.
    pub fn is_control(&self) -> bool {
        self.group == Group::Host
    }
}

const fn lower(id: &'static str, group: Group, unit: Unit, what: &'static str) -> Spec {
    Spec {
        id,
        group,
        what,
        unit,
        better: Better::Lower,
    }
}

const fn higher(id: &'static str, group: Group, unit: Unit, what: &'static str) -> Spec {
    Spec {
        id,
        group,
        what,
        unit,
        better: Better::Higher,
    }
}

pub const SPECS: &[Spec] = &[
    lower(
        "new-file-up",
        Group::Changes,
        Unit::Seconds,
        "a new small file, this device to the cloud folder",
    ),
    lower(
        "new-file-down",
        Group::Changes,
        Unit::Seconds,
        "a new small file, the cloud folder to this device",
    ),
    lower(
        "edit-up",
        Group::Changes,
        Unit::Seconds,
        "an edit of a small file, this device to the cloud folder",
    ),
    lower(
        "edit-down",
        Group::Changes,
        Unit::Seconds,
        "an edit of a small file, the cloud folder to this device",
    ),
    lower(
        "file-5mb-up",
        Group::Changes,
        Unit::Seconds,
        "a new 5 MB file, this device to the cloud folder",
    ),
    lower(
        "file-5mb-down",
        Group::Changes,
        Unit::Seconds,
        "a new 5 MB file, the cloud folder to this device",
    ),
    lower(
        "rename-up",
        Group::Changes,
        Unit::Seconds,
        "a rename, this device to the cloud folder",
    ),
    lower(
        "rename-down",
        Group::Changes,
        Unit::Seconds,
        "a rename, the cloud folder to this device",
    ),
    lower(
        "delete-up",
        Group::Changes,
        Unit::Seconds,
        "a deletion, this device to the cloud folder",
    ),
    lower(
        "delete-down",
        Group::Changes,
        Unit::Seconds,
        "a deletion, the cloud folder to this device",
    ),
    lower(
        "queued-p95",
        Group::Changes,
        Unit::Seconds,
        "a change on this device to its row in the durable queue, 95th percentile",
    ),
    lower(
        "in-use-new-file-up",
        Group::Changes,
        Unit::Seconds,
        "a new small file with a user at the device, to the cloud folder",
    ),
    lower(
        "in-use-new-file-down",
        Group::Changes,
        Unit::Seconds,
        "a new small file with a user at the device, from the cloud folder",
    ),
    lower(
        "catch-up-pause",
        Group::Changes,
        Unit::Seconds,
        "40 changes on both sides during a pause, from the resume",
    ),
    lower(
        "catch-up-stop",
        Group::Changes,
        Unit::Seconds,
        "40 changes on both sides while the daemon was stopped, from its start",
    ),
    lower(
        "restart-running",
        Group::Changes,
        Unit::Seconds,
        "a killed daemon answers as running again, from its start",
    ),
    lower(
        "restart-first-sync",
        Group::Changes,
        Unit::Seconds,
        "a change on each side while the daemon was dead, from its start",
    ),
    lower(
        "question-cpu",
        Group::Changes,
        Unit::Percent,
        "CPU of a daemon with two open questions and nothing to sync, average",
    ),
    lower(
        "question-rss-growth",
        Group::Changes,
        Unit::Mebibytes,
        "growth of its resident memory over that window",
    ),
    lower(
        "busy-neighbour-first",
        Group::Bulk,
        Unit::Seconds,
        "the first save next to a folder where a storm of writes just began",
    ),
    lower(
        "busy-neighbour-save",
        Group::Bulk,
        Unit::Seconds,
        "one later save next to that folder, while the storm goes on",
    ),
    lower(
        "burst-first",
        Group::Bulk,
        Unit::Seconds,
        "the first file of a burst of 1 500 in the cloud folder",
    ),
    lower(
        "burst-last",
        Group::Bulk,
        Unit::Seconds,
        "the last file of a burst of 1 500 in the cloud folder",
    ),
    higher(
        "small-files-rate",
        Group::Bulk,
        Unit::FilesPerSecond,
        "6 000 files of 100 bytes to the cloud folder",
    ),
    lower(
        "small-files-cpu",
        Group::Bulk,
        Unit::Percent,
        "CPU of the daemon during that burst, from its first write until the last file is in the cloud folder, as a share of the whole host",
    ),
    lower(
        "storm-drained",
        Group::Bulk,
        Unit::Seconds,
        "the queue is empty after that burst of 6 000",
    ),
    higher(
        "large-file-up",
        Group::Bulk,
        Unit::MebibytesPerSecond,
        "one 256 MiB file, this device to the cloud folder",
    ),
    higher(
        "large-file-down",
        Group::Bulk,
        Unit::MebibytesPerSecond,
        "one 256 MiB file, the cloud folder to this device",
    ),
    higher(
        "small-files-ratio",
        Group::Bulk,
        Unit::Ratio,
        "small-files-rate against the rate at which the host creates small files, taken next to it",
    ),
    lower(
        "storm-drained-ratio",
        Group::Bulk,
        Unit::Ratio,
        "storm-drained against the time the host takes to create 6 000 small files, taken next to it",
    ),
    higher(
        "large-file-down-ratio",
        Group::Bulk,
        Unit::Ratio,
        "large-file-down against the write rate of the host's disk, taken next to it",
    ),
    lower(
        "replay-begins",
        Group::TenThousand,
        Unit::Seconds,
        "the first file of 10 000 queued moves after a kill, from the start",
    ),
    lower(
        "replay-95",
        Group::TenThousand,
        Unit::Seconds,
        "9 500 of those 10 000 files are in the cloud folder, from the start",
    ),
    lower(
        "sync-10k",
        Group::TenThousand,
        Unit::Seconds,
        "all 10 000 files are in the cloud folder, from the start",
    ),
    lower(
        "sync-10k-rss",
        Group::TenThousand,
        Unit::Mebibytes,
        "resident memory of the daemon during that sync, maximum",
    ),
    lower(
        "idle-10k-cpu-avg",
        Group::TenThousand,
        Unit::Percent,
        "CPU of an idle daemon that holds 10 000 files, average",
    ),
    lower(
        "idle-10k-cpu-p95",
        Group::TenThousand,
        Unit::Percent,
        "CPU of an idle daemon that holds 10 000 files, 95th percentile",
    ),
    lower(
        "idle-10k-disk-p95",
        Group::TenThousand,
        Unit::KibibytesPerSecond,
        "disk reads and writes of an idle daemon that holds 10 000 files, 95th percentile",
    ),
    lower(
        "idle-suspended",
        Group::TenThousand,
        Unit::Percent,
        "share of an idle window in `Suspended`, on the inputs of the host",
    ),
    lower(
        "remote-apply-8k",
        Group::RemoteApply,
        Unit::Seconds,
        "8 000 new files of the cloud folder are on this device",
    ),
    lower(
        "remote-apply-growth",
        Group::RemoteApply,
        Unit::Ratio,
        "time of the last quarter of that batch against its second quarter",
    ),
    lower(
        "adapter-upload",
        Group::Adapter,
        Unit::Millis,
        "one small upload through the provider",
    ),
    lower(
        "adapter-overhead",
        Group::Adapter,
        Unit::Ratio,
        "that upload against a plain durable write of the same bytes",
    ),
    lower(
        "drive-new-file-up",
        Group::DriveChanges,
        Unit::Seconds,
        "a new small file, this device to a cloud folder in Google Drive",
    ),
    lower(
        "drive-new-file-down",
        Group::DriveChanges,
        Unit::Seconds,
        "a new small file, a cloud folder in Google Drive to this device",
    ),
    lower(
        "drive-edit-up",
        Group::DriveChanges,
        Unit::Seconds,
        "an edit of a small file, this device to Google Drive",
    ),
    lower(
        "drive-edit-down",
        Group::DriveChanges,
        Unit::Seconds,
        "an edit of a small file, Google Drive to this device",
    ),
    lower(
        "drive-file-5mb-up",
        Group::DriveChanges,
        Unit::Seconds,
        "a new file of 5 MB, this device to Google Drive",
    ),
    lower(
        "drive-file-5mb-down",
        Group::DriveChanges,
        Unit::Seconds,
        "a new file of 5 MB, Google Drive to this device",
    ),
    lower(
        "drive-rename-up",
        Group::DriveChanges,
        Unit::Seconds,
        "a rename of a small file, this device to Google Drive",
    ),
    lower(
        "drive-rename-down",
        Group::DriveChanges,
        Unit::Seconds,
        "a rename of a small file, Google Drive to this device",
    ),
    lower(
        "drive-delete-up",
        Group::DriveChanges,
        Unit::Seconds,
        "a deletion of a small file, this device to Google Drive",
    ),
    lower(
        "drive-delete-down",
        Group::DriveChanges,
        Unit::Seconds,
        "a deletion of a small file, Google Drive to this device",
    ),
    lower(
        "supervisor-restart",
        Group::Supervisor,
        Unit::Seconds,
        "a daemon killed under the supervisor of an install answers as running again",
    ),
    lower(
        "cell-cpu-p95",
        Group::SoakCell,
        Unit::Percent,
        "CPU of the daemon across the soak cell, 95th percentile",
    ),
    lower(
        "quiet-cpu-avg",
        Group::SoakCell,
        Unit::Percent,
        "CPU of the daemon in the quiet phases of the soak cell, average",
    ),
    lower(
        "quiet-cpu-p95",
        Group::SoakCell,
        Unit::Percent,
        "CPU of the daemon in the quiet phases, 95th percentile",
    ),
    lower(
        "quiet-disk-minute",
        Group::SoakCell,
        Unit::KibibytesPerMinute,
        "disk reads and writes of the daemon in one minute of the quiet phases, average",
    ),
    lower(
        "host-timer-delay",
        Group::Host,
        Unit::Millis,
        "how late a 20 ms sleep of the tool ends, 95th percentile",
    ),
    lower(
        "host-fsync",
        Group::Host,
        Unit::Millis,
        "a 4 KiB write with a flush to the drive, median",
    ),
    higher(
        "host-disk-write",
        Group::Host,
        Unit::MebibytesPerSecond,
        "a 128 MiB write with a flush to the drive, median",
    ),
    higher(
        "host-file-create",
        Group::Host,
        Unit::FilesPerSecond,
        "1 000 files of 100 bytes written in one folder, then one flush of the drive, median",
    ),
];

pub fn spec(id: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|spec| spec.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_figure_has_one_spec() {
        let mut ids: Vec<&str> = SPECS.iter().map(|spec| spec.id).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), before, "two specs share an id");
    }
}
