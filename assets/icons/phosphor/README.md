# Icons of the interface and of the menu bar

SVG files of the [Phosphor](https://phosphoricons.com) set, release 2.1.1
of `@phosphor-icons/core`, as the set has them.
`scripts/swift/resources.sh` mirrors them into the Mac app, and
`apps/macos/Sources/Vapor/Design/Pictogram.swift` names what each one is
for. `LICENSE` is the one of the set (MIT). The app carries it in its
acknowledgements.

The files that end in `-fill` are for things and places. The ones that
end in `-bold` are for a direction or a mark, such as an arrow, a check, or
a plus: their filled form is a box with a hole.

`pause-fill`, `hand-palm-fill`, and `prohibit-inset-fill` are also the
glyphs of the signs in the menu bar, which
`assets/source/tools/menubar.cjs` draws. The line of `prohibit-inset-fill`
is thicker there than in the file, 28 units in place of 16, because the
sign is 9 points wide (owner, 2026-12-26).

Nobody draws an icon, and nobody changes a file: another icon comes from
the same set (`AGENTS.md` §8.8).
