# Names that one side cannot hold, twins, and capitals

Status: built. The names are D1 to D8, the twins D9 to D13, and the capitals
D17 and D18. D16 is one question at a time, and D19 is the card of two files of
one name. D17 replaces D14 and D15.

## Goal

In the first real sync the owner got many questions about names. Each had one
answer that helped little: "Skip This Name", or "Keep Only", which removes a
file. Each such question is one click now. It shows what happens before it
happens, and it loses nothing.

The owner, 2026-12-29: "do similar "quick resolves" for this type of
"decisions" the user must take for common unsaveable names in mac, i mean, if
mac cant save a name because of X then make so the user has it easy for vapor
to rename the file accordingly with a click".

## Facts

Forced on 2026-12-29 with the Google Drive test account, on a Mac with APFS,
and in a macOS guest with APFS, APFS that keeps capitals apart, exFAT, FAT32,
and HFS+.

- Google Drive keeps every name as it is asked for: with a `/` or a `\`, `.`
  and `..`, a NUL, control characters, and 304 letters. Only an empty name
  changes, to "Untitled".
- A disk takes 255 UTF-16 units, and not 255 bytes. 255 Chinese letters fit
  (765 bytes), and 128 emoji do not. All five disks agree.
- APFS refuses a letter that the system does not know, as an emoji of a newer
  Unicode. A look at such a name says that nothing is there. Only the create
  or the rename fails, so a download failed after its last byte.
- Control characters, a space or a dot at the end, and `:`, `?`, `*`, `<`,
  `>`, `"`, `|` need no question on a Mac, also on exFAT and FAT32.
- On APFS two names that differ only in capitals, or in the form of an
  accent, are one name.
- Before this work a name that was too long, an unknown letter, and a NUL
  got no question. The download counted as blocked and was tried again.

## Decisions

| # | Decision |
|---|---|
| D1 | One answer renames all names of a folder that one side cannot hold, for each reason and not only for the `/`. The question shows the old and the new names first (owner, 2026-12-29). |
| D2 | One question for each folder, and not one for each file. The answer does exactly the list that the question shows: a file that changed its name or went away since is left out, and one that came new asks again (coordinator, 2026-12-29). |
| D3 | A `-` takes the place of each sign that cannot be saved. A name that is taken gets a number before its ending: `plan 3-4 (2).pdf`. A name that is too long is cut to 200, between whole letters, so that a number and the name of a conflict copy fit (coordinator, 2026-12-29; the example `plan 3-4.pdf` is the owner's, 2026-12-28). |
| D4 | A rename never replaces a file. In the cloud it goes by the id of the object, so the versions, the shares, and the link stay (coordinator, 2026-12-29). |
| D5 | `pull-only` changes nothing in the cloud and nothing here, so it offers only "Skip". So does `push-only` for a name in the cloud: the mirror would remove the renamed file (coordinator, 2026-12-29). |
| D6 | Vapor tries a name with an empty file in a folder of its own before it downloads, and only when a letter of it can be unknown to the system: outside of the basic plane of Unicode, or not assigned in the table that Vapor has. A letter that the volume took is not tried again, so 10,000 names with an emoji cost one file. A name with accents costs nothing (coordinator, 2026-12-29). |
| D7 | A question about one file that `1.0.0-alpha.2` left open goes away when the question of its folder is there. A "Skip" of before counts on (coordinator, 2026-12-29). |
| D8 | A name that is taken keeps a question of its own, because a scan has to follow that one name: one that a cloud folder on a disk holds in other capitals, and one that a hidden cloud folder has. They get the same one click, "Rename" (coordinator, 2026-12-29). |
| D9 | Two files of one name in one folder of Google Drive, with the same content: one goes to the trash of Google with no question. With other content the question shows the folder, the size, and the date of both, and the user chooses "Keep Both" or one of them (owner, 2026-12-29). |
| D10 | The one that Google made first stays, on every device. Two devices can have different index rows, and each would else remove the file of the other. While the row of this device names the other one, Vapor waits, and that wait has an end (coordinator, 2026-12-29). |
| D11 | An equal pair stands for 10 minutes first, because a program that puts a backup under the name for a moment makes such a pair. Both are read again right before the removal, and none goes while Vapor sends, fetches, or moves one of them. D9 to D11 replace D94 of `2026-11-29-core-cli-round-four.md` for equal files that a person or another program made. Its rule for a new file of this device stays, and so do D95 to D98 (coordinator, 2026-12-29). |
| D12 | When the one that would go belongs to somebody else, or is shared while the other one is not, Vapor asks and removes nothing. A link that somebody has does not die in silence (coordinator, 2026-12-29). |
| D13 | Two folders of one name: "Keep Both" gives the second one a number. No merge, and no answer that removes one. With several pairs in one folder the question is a list with "Keep Both"; files also get "Keep the Newer of Each", which asks one time more and says how many go to the trash (coordinator, 2026-12-29). |
| D14 | Two files whose names differ only in capitals: "Keep Both" is the first answer, and one gets a number (owner, 2026-12-29). Replaced by D17: the answer is called "Rename". |
| D15 | The answer that keeps one of the two says that the other one is another file. With several pairs in one folder there is only "Keep Both": newer means nothing between a source and what a compiler made of it (coordinator, 2026-12-29). Replaced by D17. |
| D16 | An entry is in one question at a time. A folder that the user removed here, and that stays in the cloud because it holds files that cannot sync, has the question about these files. The question about its names leaves them out until that one is over, whichever came first (coordinator, 2026-12-30). |
| D17 | Names that differ only in capitals, or in the form of an accent, are in the question of the names of their folder (D1, D2), and look like the others there. The owner, 2026-12-30: "this case should raise a review question similar to the case where the file name is not compatible with Mac, it should show you a question and a button to rename one of the two". So the title is "“start.s” and “start.S” can’t both be on this Mac", with one row, `start.S` to `start (2).S`, and the answers Skip and Rename. No answer is called "Keep Both". Several pairs of one folder are several rows of one card, which says why: "2 names in “Notes” clash with others", and under it "Only the capitals differ". The second file is the one that came later here, so the file that a program uses keeps its name, and it stays the same object in the cloud. No answer removes a file: who wants only one deletes the other. An open question of `1.0.0-alpha.2` that would remove the second file goes, also with an answer that was not carried out (coordinator, 2026-12-30). |
| D18 | Vapor renames nothing by itself, also when the other file is gone. The second file is here as a conflict copy only because its name could not stand next to the other one, so it is another file and no version. Once its real name is free, the same question asks: the row shows the name of now and the real name, with Rename (coordinator, 2026-12-30, from the words of the owner in D17). |
| D19 | The card for two files of one name says it of two files, and not of two places. The owner, 2026-12-30, about the card with "is in Google Drive twice" and with "Also on this Mac" and "Only in Google Drive" on the two tiles: "it says garden.txt is in google drive twice, but below that it shows me 'also on this mac' and 'only in google drive' options? i dont understand the options with the question". So the title is "Two files are named “Garden.txt”", and the line under it names the folder in Google Drive. Each tile has the name, the date, and the size of its file, and the file that syncs has the tag "On this Mac". What the main button does stands on the file that it changes: "Becomes “Garden (2).txt”", and with the other one selected "Goes to Trash in Google Drive" (coordinator, 2026-12-30). |

## Design

- `core/shared/src/new_name.rs` makes the new name.
- `FilesystemCapabilities::refuses_name` in `core/platform/src/fs_caps.rs` asks
  the disk.
- `Provider::rename_objects` in `core/providers/src/lib.rs` renames in the
  cloud by the key of each object.
- `core/daemon/src/folder_names.rs` holds the question and its answer. A scan
  finds the names (`core/daemon/src/reconcile_walk.rs`). A second spelling of a
  name is found by the record of its conflict copy, `name_aliases`
  (`BadName::of_a_copy`), and not by the name of the copy: an ordinary copy of a
  file that got other capitals is no second file.
- `DaemonRuntime::ask_about_real_names` finds the copies whose other file is gone,
  and takes the name that the user gave a copy.
- `core/daemon/src/folder_twins.rs` holds the wait of equal files, the question
  about the others, and its answers.
- `core/providers/src/gdrive/twins/equal.rs` looks at who the equal files belong
  to and leaves a record for each that goes. The checks of
  `core/providers/src/gdrive/twins.rs` do the removal.
