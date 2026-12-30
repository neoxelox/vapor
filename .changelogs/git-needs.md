### Fixed

- A `git gc` on one device no longer takes objects away from another one that still needs them. A copy of a repository after a `git gc` is one that git takes: the folder `refs` could be missing.
