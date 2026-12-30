### Fixed

- On a Mac, a git branch that another device renames from `Fix/one` to `fix` comes under its new name when the cloud is a folder on a disk. Before, it came as a conflict copy inside the `.git`, where git does not find it.
