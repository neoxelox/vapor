# The Mac app: a new design

Status: built. The judgement of the owner about the look is open.

## Goal

The owner tried the app in a guest on 2026-12-25. It was ugly, and it had
too many words for a simple user. The owner asked for a complete new
design: beautiful, like an app of Apple, with short texts. The states, the
actions, and the rules of the app stay as `2026-11-29-mac-app-ux.md`
records them. This spec records how the app looks, what each place is for,
and which words it uses.

## Facts

Read from the tree at `ce5644fc9`, and from a tour of 64 screens of the
app in a guest.

- The app had five places, a Settings window with four tabs, and a setup
  window. The catalog had 609 texts with 3,384 words. 63 texts had more
  than 12 words.
- Many screens showed the words of the daemon as they are: paths, states
  of the engine, and commands for a terminal.
- macOS 27.2 reports a corner of 16 points for each kind of window, with
  and without a toolbar. The app asks AppKit and sets no radius itself.
- `NavigationSplitView` draws a material behind the sidebar and a line
  between its two sides. The app cannot turn either of them off.
- The `List` of SwiftUI draws its own mark behind the selected row. The
  app cannot turn it off.
- A page of SwiftUI that needs more height than the window has moves the
  whole content of the window. So the page lies on its panel, and the
  panel alone has a size.
- White text on the brand colour #FF4F00 has a contrast of 3.3 to 1. Near
  black has 5.9 to 1. White on #C23B00 has 5.4 to 1.

## What others do

| Source | What we took |
|---|---|
| Human Interface Guidelines, Time Machine, System Settings | The words for places and dates, one button that matters on a screen, a setting as one row |
| Apple Design Awards 2026, Things | One thing on each screen, much air, one accent |
| The bento pages of Apple | Tiles of different sizes, one gap, one idea in each tile |
| Linear, Vercel (Geist) | Greys in steps with a role for each, depth from steps and hairlines, headings in semibold, quiet rows that are not selected |
| shadcn | The profile switcher at the bottom of the sidebar |

## Decisions of the owner

| # | Decision |
|---|---|
| D1 | The app gets a complete new design. It is modern, matte, and elegant, and it still feels like an app of Apple. Its texts are short (owner, 2026-12-25). |
| D2 | Settings is a place in the main window, not a window of its own. It replaces D3 of `2026-11-29-mac-app-ux.md` (owner, 2026-12-25). |
| D3 | The first profile shows as "Main". Its id stays `main`. The app, `vapor init`, and each command show that name. It replaces the name in D84 of `2026-11-29-mac-app-ux.md` (owner, 2026-12-25). |
| D4 | Google Drive shows with its own logo, and its sign-in has the button "Sign in with Google" of Google. Both are the files of Google, unchanged. One place in the code says which icon a provider has (owner, 2026-12-25). D109 replaces it for the button. |
| D5 | The window is one grey surface. The sidebar lies on it with no line and no other colour. The page is a panel with rounded corners and a small gap around it. The selected row has the material of the panel (owner, 2026-12-25). D63 replaces the material of the selected row. |
| D6 | The icons are quiet: thin lines in one grey, with no tile and no colour behind them (owner, 2026-12-25). D29 replaces the thin lines. |
| D7 | The profile switcher always shows, also with one profile, at the bottom of the sidebar. A click opens a list of all profiles and "Add Profile…". Each profile has an orb of its own. It replaces D8 and D9 of `2026-11-29-mac-app-ux.md`, and it keeps D10 (owner, 2026-12-25). In the same evening the owner had first asked to hide it with one profile. For a profile with an account, D111 replaces the orb. |
| D8 | Home and Analytics are bentos: tiles of different sizes on one grid (owner, 2026-12-25). |
| D9 | The app has a place "Analytics". It says how Vapor does, in few tiles that a user understands at once, each with one good chart. The full numbers are in an export that the user can share (owner, 2026-12-25). |
| D10 | All corners are continuous, with the generous radii of Apple (owner, 2026-12-25). |
| D11 | The accent is the brand colour. The rest is matte neutral tones for a light and a dark theme, a little like Linear or Vercel. The app draws no Liquid Glass of its own (owner, 2026-12-25). D30 adds a hint of it to the tiles. |
| D12 | The icons do not come from SF Symbols (owner, 2026-12-25). |
| D29 | The icons are filled, in one grey (owner, 2026-12-25). |
| D30 | The tiles are a little more special: a hint of glass, very translucent (owner, 2026-12-25). D43 replaces "a hint". |
| D31 | The switcher names the provider of the profile in a smaller font, with the small icon of that provider (owner, 2026-12-25). |
| D32 | The title of a place and of a page is one word: Home, Review, Activity, Analytics, Trash, Settings, Performance, Ignored, Help (owner, 2026-12-25). |
| D33 | The menu bar item opens a small window in the design of the app, in place of a menu. It shows the state, the latest files, a button that opens the app, and one that quits it. It replaces D4 and D5 of `2026-11-29-mac-app-ux.md` (owner, 2026-12-25). |
| D34 | The orbs are balls in the material of the mark: a figure with depth, light, and a glow (owner, 2026-12-25). |
| D35 | The sign of the menu bar for "syncing" has no arrows. They were too close to each other (owner, 2026-12-25). |
| D43 | Every card of the app has the look of glass, and not the main ones only: on Home, in Analytics, Review, Activity, Trash, Settings, and the setup, and in the window of the menu bar. It has the strongest of the three strengths that the owner saw next to each other, in the light and in the dark theme. It replaces the strength in D38 (owner, 2026-12-26). |

## Decisions on the way

The owner asked the coordinator to run this work. The report names these
decisions to the owner, who judges them with the pictures.

| # | Decision |
|---|---|
| D13 | The places are Home, Review, Activity, Analytics, Trash, and Settings. Review shows only while something waits for the user. What was in Diagnostics is the page Help in Settings, because nobody looks there on a normal day. It replaces D1 of `2026-11-29-mac-app-ux.md` (coordinator, 2026-12-26). |
| D14 | Home shows the profile that the window shows, not all of them. The others are one click away in the switcher, and a dot on its orb says that one of them needs the user. A state of the whole install shows on each Home. It replaces the overview in D2 and D9 of `2026-11-29-mac-app-ux.md` (coordinator, 2026-12-26). |
| D15 | Pause and Sync Now on Home are for the profile that it shows. The menu bar still pauses all profiles (coordinator, 2026-12-26). D36 replaces the second sentence. |
| D16 | The split of the window is the app's own. The reason is in the facts: the one of the system draws what D5 takes away. The rows are an `NSTableView`, as the list of the system is one, so the arrow keys, the focus, and VoiceOver work as before (coordinator, 2026-12-26). |
| D17 | The radii are one scale: panel 18, tile 16, card 12, row 10, small 6. The panel is rounder than "corner of the window minus the gap", because that gives 8, and 8 looks square. The gaps are one scale too: 4, 8, 12, 16, 24 (coordinator, 2026-12-26). |
| D18 | The greys have a trace of warmth. Three temperatures were compared next to each other: with more warmth the dark theme looked brown, and with none the orange looked foreign (coordinator, 2026-12-26). |
| D19 | The text on the accent is white in semibold. "Increase contrast" of macOS gives a darker orange, with 5.4 to 1. The accent is only for the one button that matters, for what needs the user, and for the part of a chart that a person should look at. Red is only for a loss that has no undo (coordinator, 2026-12-26). The rule about the accent is replaced by D53. |
| D20 | The icons are Lucide, at 18 points. The set was compared with Phosphor and Tabler in the same menu, and its forms are the calmest. The trash can is the one of release 0.468.0, which has no lines inside. The menu of the menu bar has no icons (coordinator, 2026-12-26). D37 replaces it. |
| D21 | An orb comes from the id of its profile alone. Its hues are chosen in OKLCH, and none is near the orange of the mark. When two profiles of one device get the same colours, the later one takes the next free ones. The price is that such a profile can have another colour on another device (coordinator, 2026-12-26). |
| D22 | The mark is grey only when nothing syncs. It moves only while something syncs and somebody sees it. "Reduce motion" and Low Power Mode stop it. It has a soft light on a dark tile, and none on a light one (coordinator, 2026-12-26). |
| D23 | The app words a state, a question, and a file that cannot sync by its code, in its own short sentence. The words of the daemon stay one step away: in a tooltip, under "More", and on the page Help. The last window before a one-way mode shows the whole warning of the daemon (coordinator, 2026-12-26). |
| D24 | The answers to a question have shorter labels: "Keep the Cloud's Version", "Make the Folder Again", "Use This Folder", "Enable Pull-Only". The daemon words them, so `vapor decisions` has them too. The question says what an answer removes (coordinator, 2026-12-26). |
| D25 | The app offers only the answers that the daemon offers. Another way out, such as the settings of the profile, is a link and no answer (coordinator, 2026-12-26). |
| D26 | The setup keeps the steps and the order of `vapor init`. Its sign-in has one button, and Continue comes after it. "Advanced" with the direction stays closed (coordinator, 2026-12-26). |
| D27 | The limits have a page of their own, "Performance". It replaces the place of the limits in D27 of `2026-11-29-mac-app-ux.md` (coordinator, 2026-12-26). |
| D28 | Analytics asks five questions: "Is everything fine?", "How fast?", "Is it gentle?", "Does it slow down?", "How much?". The core computes every number and every verdict. The app only words and draws them. A bar or a day in which Vapor did not run shows as empty, never as a zero (coordinator, 2026-12-26). Its names are replaced by D107. |
| D36 | A pause button does the same in both places: it holds the profile that the place shows. With more than one profile its words say which one: "Pause Main". "Pause All" is in the Profile menu of the app (coordinator, 2026-12-26). D65 replaces the words on Home. |
| D37 | The icons are Phosphor in its filled form, release 2.1.1, at 18 points. It was compared with Phosphor Duotone, Heroicons Solid, and Tabler Filled in the same menu. It is the only one of them that has every icon in one weight. The signs of the menu bar stay Lucide (coordinator, 2026-12-26). |
| D38 | The glass of a tile is light alone: a soft light from the upper left, and a fine bright line at the upper edge. It draws no blur, and it is flat with "Reduce transparency" and "Increase contrast". Three strengths were compared, and the middle one is in the app (coordinator, 2026-12-26). D43 replaces the strength. |
| D39 | The orb has the light of the mark: a soft shine from the upper left, a broad deep valley, and an edge that glows. A small dark spot is wrong, because it makes an eye of the ball. The first twelve profiles differ in colour, and the next ones take the same colours, turned a little (coordinator, 2026-12-26). |
| D40 | The sign for "syncing" is an open ring that turns slowly, with 1.4 points of air around it. A dot and a mark that flows were compared with it: the dot looks like a count of news, and the flow cannot be seen at 18 points (coordinator, 2026-12-26). |
| D41 | The window of the menu bar shows one profile. What needs the user comes first, else it is the profile of the main window. The orbs above switch it, and the main window stays on its own profile. "Start at login" and Sync Now are no longer there: they are in Settings and on Home. The rules of the menu stay: Quit stops the sync, Open Vapor focuses the window that is open, Escape and a click elsewhere close it, and the arrow keys go through it (coordinator, 2026-12-26). |
| D42 | The line of "How fast?" goes over the hours in which nothing synced. Such an hour has no value, and a broken line says that something was wrong (coordinator, 2026-12-26). |
| D44 | One surface draws every card, so that no two look different. Its light has the same size on each card and does not stretch with it. A list draws one card over all its rows. With "Reduce transparency" and "Increase contrast" a card is flat, with a clear line around it. The panel of a page, the sidebar, and the menu bar window itself are no cards. The open list of the switcher lies over cards and has their edge (coordinator, 2026-12-26). |
| D45 | A time has one short form in a list, "Just now", "12 sec", "6 min", "2 hr", and one long form in a sentence, "Last change 2 minutes ago" (coordinator, 2026-12-26).Its short form is replaced by D98. |
| D46 | In the first minutes of a profile Home has its full height too: the place of the files says "Put a file into “Photos” and watch it sync." and has a button that opens the folder (coordinator, 2026-12-26). |
| D47 | The second version of a file, which a conflict made, shows under the name of the file with the words "Second version kept". Its own name is in the tooltip (coordinator, 2026-12-26). The words are replaced by D56. |
| D48 | The page Help uses the words of the app too: for a state that is well, for the pace, and for "Faster while you're away". The words of the daemon are in the tooltip. They stand on the page, whole, for a state that is not well, because only they say what is wrong. The speed of the link shows for a cloud, and not for a folder on a disk. The rules that win over all others have the name "Exceptions" (coordinator, 2026-12-26). It changes D23 for this page. |
| D49 | The chart of "Is it gentle?" reaches up to the limit, which is a thin line. So a small share of the processor lies low and looks calm (coordinator, 2026-12-26). |
| D50 | The window server moves what moves, and the app draws nothing for it. The sign on the mark says what the words next to it say. What else waits for the user, such as a restart, has a line of its own (coordinator, 2026-12-26). D57 takes the sign away. |
| D51 | A cloud that is out of reach has its own words wherever a state shows, "Can't reach the cloud", also when the profile has nothing to do. The mark stands still, because nobody has to do something. A file that cannot sync comes first (coordinator, 2026-12-26). |
| D52 | The sentence of the app is "Background cloud sync that won't melt your device." It stands on the first page of the setup and on Home while there is no profile (owner, 2026-12-26). |
| D53 | The accent is also for what a person selected or switched on: the selected card with an orange border and a soft orange tint over its glass, radio buttons, switches, sliders, a selected option in a list or a segment, the icon of the selected place in the sidebar, and the mark of the keyboard. The row of the sidebar stays neutral, and so do the charts (owner, 2026-12-26). A radio button has the brand colour also for a person who chose another accent in macOS (coordinator, 2026-12-26). D73 replaces the border and the flat tint. |
| D54 | The window of the setup is as high as its page needs, with about the same space over and under the content. It changes its height smoothly between two pages (owner, 2026-12-26). The first page has its full height from the first frame, before the list of providers is read (coordinator, 2026-12-26). D74 gives it a limit. |
| D55 | The name of an option, or of a switch, that has a line under it is semibold, and the line is regular (owner, 2026-12-26). |
| D56 | The two folders are "the folder on this Mac" and "the folder in the cloud", never the local or the cloud directory, or the first and the second folder (owner, 2026-12-26). A folder on a disk or on a server is in no cloud: it is "the folder on the disk". With Google Drive the place says which cloud, "Folder in Google Drive". The questions of the daemon say "on this device" and "in the cloud", because every system shows them. A conflict that made a copy says "Both versions kept" in the list of files (coordinator, 2026-12-26). |
| D57 | The sculpture has no sign. Its tone and its movement say the state: as it is for all in sync, with flowing tails while something syncs, with a soft orange light that breathes behind it when Vapor needs the user, red for an error or a folder that is gone, grey for a pause and for a cloud out of reach, and the same grey at 34 % when sync is off. The shadow under it stays as faint as it was (owner, 2026-12-26). |
| D58 | The mark in the menu bar has a disc for each state but all in sync: plain while something syncs, a filled pause for paused and for off, a filled hand palm in orange when Vapor needs the user, and the filled prohibit icon with one line for an error in red, with a thicker line than the icon has. Nothing in the menu bar moves (owner, 2026-12-26). A cloud out of reach has the sign of an error in the colour of the menu bar. The clear band around the disc is 1.05 points on a light menu bar and 1.4 on a dark one, because a light band looks wider (coordinator, 2026-12-26). |
| D59 | Only the tails of the flame flow while something syncs. The head stands almost still, the wave runs to the tips and gets larger, and there is no vapor and no line behind it (owner, 2026-12-26). The one picture is cut into slices that the window server bends. In a guest that takes 3.9 % of one core of the window server, next to 3.6 % for the drift before it, and no video is in the app. |
| D60 | A folder on a disk is not called a cloud in an answer or in the list of files: "Keep the Disk's Version", "Added to the disk". The app says "this Mac" where the daemon says "this device". The row of the provider in Settings is "Synced with" (coordinator, 2026-12-26). |
| D61 | One rule names the place that is not this Mac in every text: "the disk" for a folder on a disk, "Google Drive" for Google Drive, and "the cloud" when no profile says which one. The catalog has a token in the place of the name, one function puts the words in, and a test walks the catalog for the word "cloud" (coordinator, 2026-12-26). |
| D62 | Analytics: no old number without its time. While Vapor is off, the page says from when the last numbers are, which is the last time that Vapor ran, and after a read that failed it shows none. The choice of the time stays while a time is read and after a failure. "Copy" takes the profile and the time of the page, and Save takes everything, with "Numbers, your Mac model, and the macOS version. No file names." The limit of the processor names the higher one for the time in which nobody uses the Mac (coordinator, 2026-12-26). |
| D63 | One ground lies under what is selected, and it slides from one choice to the next: in the sidebar, in the row of profiles of the menu bar window, and in the bar with the times of Analytics. The icon of the place takes the orange on the way. The list of the switcher opens out of its button and closes faster. The ground, the open list, and the button of the switcher have the glass of the cards (owner, 2026-12-26). |
| D64 | A disk and the logo of a provider show at one visible size, with the same space to the word next to them (owner, 2026-12-26). |
| D65 | The pause button of Home is the icon alone. Its tooltip and what assistive tools read name the profile (owner, 2026-12-26). It replaces the words of D36 on Home. |
| D66 | A refresh icon turns after a press while its work runs, one whole turn at least, and the button is off until it stands still (owner, 2026-12-26). With several profiles each one has its own turn (coordinator, 2026-12-26). |
| D67 | A card that a click opens or selects answers to the pointer in one way everywhere: the glass gets a little lighter, an arrow on it goes to orange, and a press moves it in by a hair. A card that does nothing has none of it (owner, 2026-12-26). A row that opens something is no card: only its arrow goes to orange (coordinator, 2026-12-26). |
| D68 | A click on the mark does nothing. The small clouds and the jump are gone (owner, 2026-12-26). |
| D69 | The sign between the two folder cards stands in a round cut out of both cards. The line, the bright edge, and the shadow of the glass follow the cut. There is no disc under the sign, and the words keep clear of the cut. With no sign the cards are whole (owner, 2026-12-26). |
| D70 | The menu bar window shows the last known state at once and refreshes it in place. In the first moment after a start it has soft forms in the place of the words. Its buttons are there from the first frame, and it changes its height with one movement (owner, 2026-12-26). Activity opens with its last list too. While the daemon gives no answer, the list says so and from when it is (coordinator, 2026-12-26). |
| D71 | The button that opens the app from the menu bar window is "Open" with an arrow to the upper right (owner, 2026-12-26). |
| D72 | A movement that a person starts takes 0.14 to 0.3 seconds and does not swing over its end. With Reduce Motion nothing moves, and nothing runs by itself for a decoration (owner, 2026-12-26). |
| D73 | What a person selected stands on one surface: the glass of the cards with a soft tint of the brand colour in it, thin where the light falls in and deeper on the other side, with an edge that has a trace of orange. It is under the selected card of the setup, the selected profile in the switcher and in the menu bar window, the selected time of Analytics and stage of the page Help, and the chosen folder of a cloud. A few choices next to each other stand on a track of glass that lies lower than the page. The sidebar keeps its white glass (owner, 2026-12-26). |
| D74 | A window that takes its height from what it shows is never higher than the visible part of the screen, and its buttons stay in sight: the setup, the menu bar window, and the list of the switcher. What has no room scrolls. The list of the folders of a cloud shows six rows and has one height, for no folder and for hundreds, and while it is read (coordinator, 2026-12-26). |
| D75 | The last page of the setup has the card of Settings with "Start at login" and "Language", as wide as the two folders, and no other words. It is one component. The language counts at once (owner, 2026-12-26). `vapor init` has no step for it: its text is English only, and `vapor config set language` sets the one of the app (coordinator, 2026-12-26). A third row asks for the speed of the first sync since 2026-12-30, also for a second profile, which has only this row (`2026-12-29-the-first-sync-ends-soon.md` D15). |
| D76 | A paused profile, and one with no running daemon, has no button that syncs by hand (owner, 2026-12-26). |
| D77 | The sign between the two folder cards is 18 points. While it syncs, the two arrows of the refresh button turn there, with the same movement (owner, 2026-12-26). It replaces the open ring. |
| D78 | The line under the name of a profile has the folder on this Mac, an arrow the way the changes go, the icon of the provider, and the folder there. Each name gets shorter in its middle. The open list of the switcher keeps the state in that line (owner, 2026-12-26). |
| D79 | The orb of a profile is in the row "Color" under its name, where a person chooses one of twelve, and no longer large on top of the page (owner, 2026-12-26). `state/app.json` keeps the choice by the id of the profile, because it is the look of this app alone. An unknown value is no choice, and a removed profile takes its value along (coordinator, 2026-12-26). A choice also writes the orb that each other profile shows, so that none of them changes. For a profile with an account, D111 replaces the orb. |
| D80 | "Appearance" in Settings is Auto, Light, or Dark, for every window, sheet, and alert. Auto follows macOS. The sign in the menu bar follows the menu bar (owner, 2026-12-26). `state/app.json` keeps it (coordinator, 2026-12-26). |
| D81 | The same three arrows stand between the two folders on the last page of the setup and of Add Profile, with the direction as a sentence under them. As a label or a value a direction is "Two-way", "Pull only", or "Push only", and in the title of a button "Pull Only" (owner, 2026-12-26). |
| D82 | The question of a one-way profile is a small centered sheet: the two folders with the source on the left and a grey arrow, the title, two short sentences, Cancel, and Replace. Return and Escape are Cancel. The whole text of the daemon no longer stands in it (owner, 2026-12-26). It replaces that part of D23. |
| D83 | A mirror from a folder with no file that syncs has words of its own: the folder is empty, every file of the other one is deleted, and whether the right disk is connected. It says "has nothing to sync" and not "is empty", because the folder can hold hidden files (coordinator, 2026-12-26). Its button is Replace Anyway. The app reads the reason from `asksAgain` in the evidence, never from the text (owner, 2026-12-26). |
| D84 | Review shows every question under the other, each on a plain card with a hairline: the title, two sentences at most, the picture or the versions on glass, and the buttons at the lower right, the main one last. A card names no profile, because the page has only the questions of the selected one (owner, 2026-12-26). |
| D85 | A click on a version or a side selects it, and only the button acts. The newest version is selected at the start (owner, 2026-12-26). Of a file against a folder it is the folder, which can hold more. |
| D86 | "More" is gone. A kind that the app does not know has the whole text of the daemon as its text. Replace on the page acts at once, because its card has the whole warning. Each other answer with no undo asks once more, in the sheet of D82 (owner, 2026-12-26). |
| D87 | What needs the user has the brand colour, as an icon, a badge, or a fill, and never as small text. The red is a rose, for an error and for a button that takes something away for good: #FFE1E6 with #D42247, and #43202A with #FF7E95 in the dark theme (owner, 2026-12-26). It replaces both reds of before. |
| D88 | A question in Activity has the title that it has in Review and one short line. Every other sentence of the daemon has two lines at most there, and the whole text in the tooltip (owner, 2026-12-26). A question of an earlier start of the app has no title in the row, because the row of the daemon has only its text (coordinator, 2026-12-26). |
| D89 | A scroll bar shows only while the content is higher than the most that its view may take, and never for a size that is in motion. What fits does not scroll (owner, 2026-12-26). |
| D90 | The sign between the two folders has the colour of the second line of a text. In the dark theme the page is as far from the sidebar as in the light one, and the cards go up by the same step (owner, 2026-12-26). |
| D91 | What is selected has one look. The pointer, the keys, and an open list change nothing on it, in any list of the app. Two rows of the switcher have 4 points between them, and the ground under the pointer is a light one (owner, 2026-12-26). |
| D92 | A button and a tag are clear glass, thin, in the shape of a capsule: the card shines through, light falls on the upper edge, and a hair of shadow lies around it. The main button is the same glass in the brand colour, and the one that takes something away for good in rose. An icon on a card gets its glass with the pointer, and next to a button with words it has it always, as in the menu bar window (owner, 2026-12-26: “i like the clear glass”). It replaces the flat grey capsules. The words of the main button stand where the orange is as deep as one flat ground of it, so they stay as clear as before. Every button is 28 points high (coordinator, 2026-12-26). |
| D93 | In Analytics nothing moves when a person chooses another time. The numbers from before stay, under their own name, until the new ones are there, and the choice and Export keep their places. The cards stand from the first moment, and a sign of a read shows in one of them only when it takes long (owner, 2026-12-26). A day that is too young to say something keeps the way back to the week. |
| D94 | The menu of Export has two lines: Copy and Save… (owner, 2026-12-26). |
| D95 | The window is 820 by 612 points at its first start, so that Settings with two profiles needs no scroll (coordinator, 2026-12-26). |
| D96 | Every question of the app uses the sheet of D82: the uninstall, the removal of a profile, a sign-out, another folder, and Empty Trash. It has one picture, a short title, two short sentences at most, Cancel, and the answer, in rose when something goes for good and in orange when nothing is lost. No question lists what goes and what stays any more: `vapor uninstall` in a terminal keeps that list. Something that a person only has to read, as a folder that Vapor cannot use, is the same sheet with one button (owner, 2026-12-26; the words: coordinator, 2026-12-26). It replaces the alerts of D26 and D46 of `2026-11-29-mac-app-ux.md`. |
| D97 | The question of the uninstall has a switch for Vapor's own trash, off at the start, when that trash holds something. One more line comes only for what is unusual: a trash that Vapor cannot read, and a file in Vapor's folder that is not a part of it (coordinator, 2026-12-26). |
| D98 | A length of time has its two largest units of s, min, h, d, mo, and yr, without a zero: "45 s", "2 h 5 min", "3 d 4 h". How long ago something was has one unit in a list: "Just now", "12 s", "6 min", "2 h". A count above 99 999 is short, "122k" or "1.2M", and the whole number is under the pointer. One place words both for the app, and the text of the CLI follows the same rules. `--json` keeps exact numbers (owner, 2026-12-28; that a zero is left out, and the one unit in a list: coordinator, 2026-12-29). It replaces the short form of D45. |
| D99 | A sync that goes on and a question show at the same time, on Home and in the window of the menu bar. The numbers of the sync are the large words: the files that are done and all of them, the bytes and the time that are left, and a bar. The question stands under them, in one line with the button Review. All of it uses the glass of the app: the bar is a track that lies lower than its card, with the glass of the main button in it, and the line is a card of glass with a tint of the brand colour and a clear button (owner, 2026-12-29). The card of the state is as high as what is in it ("should be better "sized" to really fit its content", owner, 2026-12-29). While files are on their way, the free rows of Recent have the shape of a file ("some kind of loading skeleton rather than being blank", owner, 2026-12-29), and so has Home before its first file. A subtitle has no dot at its end ("i dont like having that "." dot in subtitles", owner, 2026-12-29). |
| D100 | These numbers are whole, "78,204 of 121,599 files", and not short as D98 says: a person watches the digits move, and "122k" stands still (coordinator, 2026-12-29). |
| D101 | The numbers come for a sync of 50 files or more, and for a smaller one when the daemon knows a time that is left, which takes a minute, or when nothing moves. A few saved files keep "Syncing 3 items", so Home does not change its form for each save. While a scan still finds files, there is no total, no time, and no bar: "700 files synced", "Still finding files". When nothing moves, the sentence says for how long and why, in short words of the app, and gives no time that is left (coordinator, 2026-12-29). A cloud or a Mac with no room has its own words in place of "Something went wrong": "Google Drive is full", "Make some room, and the sync goes on by itself". While files still move in the other direction, the numbers stay, and the line under them says what is full (coordinator, 2026-12-29). Next to something that waits for the user, D113 replaces the limit of 50 files. |
| D102 | Files that cannot sync do not hide the numbers of the others. They get the same line, "3 files can’t sync" with Show Files, on glass with no tint. There is never more than one line: with a question next to them it has both, "12 questions, 3 files can’t sync", and its button is Review (coordinator, 2026-12-29). |
| D103 | The arrows between the two folders turn while files move, also in a short sync and next to a question, and stand still when nothing moved for some minutes (coordinator, 2026-12-29). |
| D104 | From the start of a sync the window of the menu bar has room for all of its files, so that no button moves under the pointer. "Open Vapor" stays its main button next to a sync (coordinator, 2026-12-29). |
| D105 | The switch "Sync this folder" of a profile goes ("Q16. ok", owner, 2026-12-29). Pause does the same thing, and lasts until Resume: also over a restart of the daemon and of the Mac. `state/pause.json` keeps it. A pause works at once, also when that file cannot be written; then the answer, `vapor status`, and Home say that it does not last, and the daemon tries again. A file that cannot be read counts as a pause of everything, and shows as something that needs the user (coordinator, 2026-12-29). |
| D106 | `enabled` in `vapor.json` stays the key of the user, and no surface of the app writes `false` any more. A profile that is off there, as the switch of `1.0.0-alpha.2` left it, shows as paused, and Resume switches it on. `vapor profiles enable` and `disable` stay for the terminal (coordinator, 2026-12-29). |
| D107 | Each chart of Analytics has a name that says what it measures: Sync health, Time to sync, Time in each step, Processor use, Processor and memory, Time slowed down, Data synced, Sent and received ("Q15. ok", owner, 2026-12-29). The steps are Waiting for the save, Finding the change, In the queue, Slowed down, and Sending. It replaces the names of D28. The bars of every chart are round at both ends, as those of Sync health (owner, 2026-12-30). |
| D108 | A click on a row of the trash shows the item in the Finder, and so does the one arrow of the row. The app has no preview of a deleted file: "no need to make a in-app preview of the files, remove all of that ... if the row is clicked just open the folder where it is ... so you dont need 2 icons, just the arrow right icon" (owner, 2026-12-30). A day before, the owner had said yes to a preview. No published version has one. An action that did not work says so on a card, as each note of a page does, and never in a loose line on the page (owner, 2026-12-30). Inside the card of its control it stays a line. |
| D109 | The button that starts a sign-in with Google is one of the app: its glass, its font, and the words "Continue with Google", with the coloured G of Google unchanged in it. The owner put this look over Google's rules for its button ("dont worry about google rules", owner, 2026-12-29). It is so in the setup, on Home, and in the settings. In the window of the menu bar it has the full width, in place of the orange button there, and a press starts the sign-in at once (coordinator, 2026-12-30). |
| D110 | At the end of a sign-in the browser shows a page of Vapor: "You’re signed in", "That didn’t work", or "That took too long", with one short line, in light and in dark. The mark is orange when it worked and grey else. A page loads nothing, runs no script, and says nothing about the account, because the browser keeps it. A request that belongs to no sign-in gets a grey page too (owner, 2026-12-29, with the mockup). |
| D111 | A profile that is signed in to an account shows the picture of that account in place of its orb, round and with the light of the orbs on it. The owner asked for it on 2026-12-28 (task M3-33). Nobody changes it by hand: the row "Color" is not there for such a profile, and each new sign-in fetches the picture again. The daemon binary fetches it with the permission that Vapor has. It lies on this device only and goes at the sign-out. With no picture and with no connection the profile keeps its orb (coordinator, 2026-12-30). The setup shows the orb, because there is no profile yet. It replaces D7 and D79 for such a profile. |
| D112 | When macOS keeps Vapor out of a synced folder, Home and the menu say "Vapor can’t read your folder" and "macOS keeps Vapor out of “Documents”", with the button "Open System Settings". It opens Privacy & Security, Files and Folders. macOS asks about Documents, Desktop, and Downloads as a whole, so the sentence names that folder. After the permission sync goes on by itself. When the permissions of the folder refuse the read, the title is the same, the sentence is "The permissions of “Vapor” don’t allow it", and the button is "See Why". An update without a Developer ID can lose the answer that a person gave to macOS, so this can be the first thing that they see (owner, 2026-12-30) |
| D113 | While a sync or a scan runs, its words are the large ones on Home and in the window of the menu bar item, also for three files and for a scan that found none yet. A question, or files that cannot sync, are the one line under them, as D99 and D102 say: "didnt we make an improvement that even if vapor needed me and i had questions to resolve, it still showed the sycning in process? and just a banner on the bottom showing the cta to the questions??" (owner, 2026-12-31). With nothing that waits, a small sync keeps "Syncing 3 items". With nothing that runs, "Vapor needs you" has the large words. Home stays calm: the numbers of a sync stay for 10 seconds after its last file, which is when the daemon ends it, and neither of the two forms goes before it was there for 5 seconds. A pause, a needed sign-in, and each other hold of the whole profile end the words of the sync at once. Under "160 questions wait for you" the button says Review, as in the line under a sync, and with one question it stays as it was (coordinator, 2026-12-31). |
| D114 | "Synced ⇄ Synced" is whole in the profile switcher: two folders with names of six letters have room at the normal width of the sidebar (owner, 2026-12-31). For that, the icon that opens the list stands next to the name of the profile, and the two folders have the whole width under it. Two equal names that are too long for that stand there one time, before the arrows and the logo. Of two other names each one is cut at its end, and the tooltip has both (coordinator, 2026-12-31). |
| D115 | A picture of an account with clear parts has the ground of the theme under it, light in the light theme and dark in the dark one: "it should pick the correct background color for dark/light theme" (owner, 2026-12-31). A sign that is about as dark or as light as that ground gets a grey on which both can be seen, for example a black one in the dark theme (coordinator, 2026-12-31). |

## The places

| Before | Now |
|---|---|
| Overview: the state, the reason, the profiles, the sign-ins | Home: the state in the large tile with one button, the two folders, the files of today, the last three files |
| Overview: notices | One line under the tiles of Home |
| Activity | Activity: the files. A filter shows what Vapor notes about itself too |
| Decisions | Review: each question with a short title, pictures of what to choose from, and the answers |
| Trash | Trash |
| Diagnostics: limits and pace, files that cannot sync, work, version | Settings, Help |
| Diagnostics: ignored paths | Settings, Ignored |
| Settings, General | Settings: start at login, language; Performance: the limits |
| Settings, Ignore rules | Settings, Ignored |
| Settings, Profiles | Settings: one row for each profile, and its page |
| Settings, Trash | Settings, Trash |
| The menu of the menu bar: ten items | A small window: the state with one button, the last four files, Open, pause, Quit |
| The setup: seven text screens | The setup: one decision on each screen, with the mark, the logo of the provider, or the orb |

## The words

- A title has two to four words. One short sentence can follow it, with no
  "." at its end. Two sentences or more keep their punctuation (owner,
  2026-12-29).
- No path, no word of the engine, and no command where a person did not
  ask for it.
- A sentence is true in each case that shows it. Where the app cannot tell
  the cause, it does not name one.
- The two texts that protect files keep their full length: the warning
  before a one-way mode, and what an unreadable ignore file does.

| Before | Now |
|---|---|
| "Idle", "No pending work" | "Up to date", "Last change 2 minutes ago" |
| "Throttled", "Deferred because system is active" | "Syncing 3 items", "Going easy on this Mac." |
| "Sync folder not found" | "Folder not found", "“Photos” was moved, or its disk isn't connected." |
| "Nothing is lost: your changes wait and sync as soon as you are back in." | "Your changes are safe until then." |
| "Applied last so you can add final excludes or !unignore overrides." | "These rules win over all others. !name brings a file back." |

20 texts have more than 12 words now, before 63. The catalog has as many
words as before, because Analytics, the questions, and the short sentence
for each cause are new.

## What the app cannot say yet

The CLI gives no code for these, so the app shows a general sentence, with
the words of the daemon next to it or in the tooltip:

- why one file cannot sync (no permission, no room in the cloud);
- why sync is slow at this moment;
- why a mirror asks for its confirmation again.

## Open

- The owner judges the look with the pictures of a guest, and the points
  D13, D14, D19, and D27 in particular.
- Analytics needs `vapor stats`, which another change builds.
