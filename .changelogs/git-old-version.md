### Fixed

- A list that git keeps of the packs of one device (`multi-pack-index`) no longer goes to the others, where git could fail over it with "cannot read commit object". If git fails like that already, see `docs/product/what-syncs.md`. A commit no longer leaves changes that wait for 30 seconds.
