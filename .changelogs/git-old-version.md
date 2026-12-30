### Fixed

- A list that git keeps of the packs of one device (`multi-pack-index`) no longer goes to the others, where git could fail over it with "cannot read commit object". If git fails like that already, `docs/product/what-syncs.md` says how to repair it.
