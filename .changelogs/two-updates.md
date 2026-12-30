### Fixed

- When two devices both moved a branch of a git repository before they synced, git still works: the branch has the commit of one device, and the other commit is under `remotes/<device>/`. Before, a conflict copy made `git fetch` and `git gc` fail.
