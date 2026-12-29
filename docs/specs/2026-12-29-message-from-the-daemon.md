# The daemon tells the app that something changed

Status: built for macOS. Linux and Windows get their form with their app
(`docs/tasks/core.md` P-349 and P-350).

## Goal

The owner saw old numbers for half a minute, on Home, in Analytics, and in
Activity (2026-12-28). The app asked the daemon on a timer of 30 seconds, and
Home each 4 seconds while files moved. A change has to be on the screen in
about a second, and an idle Mac must not work more than before.

## Facts

- One read of the app is two `vapor` processes, `service status` and
  `status`. A shorter timer costs that much more often, also on a Mac that
  does nothing: 5 seconds are 17,000 reads in a day.
- The daemon publishes its status in one place, at the end of a pass.
- macOS has a message with a name and no content (`man 3 notify`). A name
  that begins with `user.uid.<uid>` belongs to the processes of that user.
  macOS can join messages that come fast one after the other.
- macOS does not hold such a message back for an app in the background. In
  a guest with macOS 27.2, on power, 24 messages to an app with a menu bar
  item and 6 to an app in App Nap were all heard within 1 ms, and the
  answer of `vapor status` was there after 83 ms at most (2026-12-29). A
  Mac on battery was not tried.

## Decisions

| # | Decision |
|---|---|
| D1 | The daemon tells the app at once that something changed. The timer stays as the safety net (owner, 2026-12-29). |
| D2 | A message has no content. It says only "read again", and every answer still comes from the bundled CLI. So no path, no account, and no state leaves the daemon this way (coordinator, 2026-12-29). |
| D3 | There are two messages. `state` is what the app shows also with no window: the state of a profile and its reason, a question, files that cannot sync, a needed sign-in, and work that waits, with its pace. `progress` is what only a person who looks sees: files that synced, the queue, a scan. The app listens to `progress` only while such a place is on the screen (coordinator, 2026-12-29). |
| D4 | A figure that moves all the time sends nothing: processor, memory, the rate of the link, the requests to a cloud, and a figure inside a text, such as the seconds until the next try (coordinator, 2026-12-29). |
| D5 | Work counts for `state` when it lasts 2 seconds, so one saved file does not move the icon two times. The pace counts only next to such work: with nothing to do it changes all day with the load of the Mac, and the app shows it nowhere (coordinator, 2026-12-29). |
| D6 | Each message goes out at most one time in 1.5 seconds, the first change at once, and the last change always. `progress` waits a quarter of a second first: a small file is queued and done in a moment, and one message says both. The design had 4 seconds, and a file that finishes in a running sync has to show within 2 (coordinator, 2026-12-29). |
| D7 | One message goes out with the first answer of a daemon, and one at the end of an orderly stop. A daemon that crashed says nothing, and the timer finds it (coordinator, 2026-12-29). |
| D8 | The name of a message holds a tag of the runtime directory, so a sandbox or a checkout never wakes the app of the real install. The app gets the names from `vapor service status --json`, which answers with the daemon stopped too (coordinator, 2026-12-29). |
| D9 | After a message the app reads `vapor status` alone. It makes the whole read when the last one is 30 seconds old, when no daemon ran, or when the status fails (coordinator, 2026-12-29). |
| D10 | Home no longer asks each 4 seconds (coordinator, 2026-12-29). |
| D11 | Activity asks only for the entries after the ones that it has. A first sync of many files gives a message each 1.5 seconds, and none of them reads the whole timeline again (coordinator, 2026-12-29). |

## Rejected

- **A file that the app watches.** The daemon would write to the disk at each
  change, and wake the file watcher of macOS.
- **A `vapor status --follow` that stays.** One more process and one more
  connection all day, on a Mac that does nothing.
- **A shorter timer.** See the facts.

## Open points

1. A longer timer. It stays at 30 seconds until the messages have proved
   themselves.
