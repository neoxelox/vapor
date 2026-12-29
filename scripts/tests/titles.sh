#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/tests/cases.sh
source "$ROOT_DIR/scripts/tests/cases.sh"
explain_failures

fixtures="$(mktemp -d)"
trap 'rm -rf "$fixtures"' EXIT
mkdir "$fixtures/logs"

# usage: check <case> <Swift source> <catalog> [other Swift source]
#
# The script reads the tree next to its own scripts/ directory, so a copy
# in a fixture reads the fixture. The source goes into the file that
# holds the menu, where each pattern of the script applies, and the other
# one into a file next to it.
check() {
  local tree="$fixtures/$1"
  mkdir -p "$tree/scripts" "$tree/assets/locales" "$tree/apps/macos/Sources"
  cp "$ROOT_DIR/scripts/titles.sh" "$tree/scripts/titles.sh"
  printf '%s\n' "$2" >"$tree/apps/macos/Sources/MenuContent.swift"
  printf '%s\n' "${4:-}" >"$tree/apps/macos/Sources/Other.swift"
  printf '%s\n' "$3" >"$tree/assets/locales/en.json"
  bash "$tree/scripts/titles.sh"
}

each_kind_of_title_is_checked() {
  local source='
    Button(viewModel.localized("a_button"), role: .cancel) { act("not_a_key") }
    Button(
      viewModel.localized("a_button_with_a_value", viewModel.modeTitle(mode))
    ) { act() }
    Button(viewModel.localized(goOnKey)) { act() }
    var goOnKey: String { isLast ? "a_property" : "another_property" }
    Button(label(of: step)) { act() }
    func label(of step: Step) -> String { localized("a_function") }
    alert.addButton(withTitle: viewModel.localized("an_alert_button"))
    show(title: "a_sentence", button: "a_named_button")
    NSMenuItem(title: localized("a_menu_item"), action: nil, keyEquivalent: "")
    syncItem("a_sync_item", [.pause], hint: localized("a_sentence"))
    .settings: .init(title: localized("a_menu_title"), detail: localized("a_sentence"))
    GeneralTab().tabItem { Label(viewModel.localized("a_tab"), systemImage: "gearshape") }
    Text(viewModel.localized("a_choice")).tag(Mode.first)
    Text(
      viewModel.localized("a_long_choice", name)
    )
    .tag(Mode.second)
    Button(isLast ? viewModel.localized("one_way") : otherWay) { act() }
    var otherWay: String { localized("other_way") }
    Button(viewModel.fromAnotherFile(step)) { act() }
    Content(aField: viewModel.localized("a_field"), label: localized("a_sentence"))
    NSMenuItem(title: content.aField, action: nil, keyEquivalent: "")
    Window(viewModel.localized("a_window"), id: "main") { content }
    content.navigationTitle(viewModel.localized("a_window_title"))
    Section(viewModel.localized("a_section")) { content }
    RowGroup(viewModel.localized("a_group")) { content }
    PageHeader(viewModel.localized("a_page")) { content }'
  local keys=(a_button a_button_with_a_value a_property another_property a_function
    an_alert_button a_named_button a_menu_item a_sync_item a_menu_title a_tab a_choice
    a_long_choice one_way other_way another_file a_field a_window a_window_title a_section
    a_group a_page
    notification_question_title notification_blocked_title_format)
  local other='func fromAnotherFile(_ step: Step) -> String { localized("another_file") }'
  local key catalog='{"a_sentence": "This is no title"' output status=0
  for key in "${keys[@]}"; do catalog+=", \"$key\": \"Sync now\""; done
  output="$(check kinds "$source" "$catalog}" "$other" 2>&1)" || status=$?
  [[ "$status" == 1 ]] || fail "titles in sentence case must fail: status $status, $output"
  for key in "${keys[@]}"; do
    [[ "$output" == *"the title \"Sync now\" ($key) must be \"Sync Now\""* ]] ||
      fail "$key is a title: $output"
  done
  [[ "$output" != *a_sentence* ]] || fail "a sentence is no title: $output"
  [[ "$output" == *"apps/macos/Sources/MenuContent.swift:2: the title"* ]] ||
    fail "the message names the file and the line: $output"
  [[ "$output" == *"AGENTS.md §8.7"* && "$output" == *"PHRASAL_VERBS in scripts/titles.sh"* ]] ||
    fail "the message names the rule and the list: $output"

  check kinds "$source" "${catalog//Sync now/Sync Now}}" "$other"
}

labels_and_sentences_are_no_titles() {
  check labels '
    Button(viewModel.localized("a_button")) { act() }
      .help(viewModel.localized("a_text"))
    Toggle(viewModel.localized("a_text"), isOn: isOn)
    TextField(viewModel.localized("a_text"), text: $text)
    Text(viewModel.localized("a_text"))
    LabeledContent(viewModel.localized("a_text")) { content }
    // Button(localized("a_text")) is no control, and "this quote is open.
    /* Section(localized("a_text"))
       Window(localized("a_text")) */
    Button(
      // The name of the server ("https://example.com").
      localized("a_button")
    ) { say(localized("a_text")) }
    Button(action: { say(localized("a_text")) }) { icon }
    Section(footer: Text(localized("a_text"))) { content }
    Button(answer.option.label) { act() }' \
    '{"a_button": "Sync Now", "a_text": "Keep items for", "notification_question_body": "Sync waits"}' \
    'Message(title: viewModel.localized("a_text"), symbolName: "tray")
    Item(title: localized("a_text"))
    var label: String { localized("a_text") }
    var option: String { localized("a_text") }'
}

each_word_follows_the_rule() {
  local good=("Sign In to %@…" "Turn On Start Vapor at Login" "Show in Finder" "Use Two-Way"
    "Acknowledge and Resume" "%lld Files Cannot Sync" "Open macOS Settings…" "Edit vapor.json"
    "Export as a PDF" "What to Sign In To" "OK" "Re-create the Folder")
  local bad=("Sign in to %@…" "Turn on Start Vapor at Login" "Show In Finder" "Use Two-way"
    "Acknowledge And Resume" "%lld files Cannot Sync" "Remove This profile" "sync Now")
  local index=0 text catalog='{"' source=''
  for text in "${good[@]}"; do
    index=$((index + 1))
    source+="Button(localized(\"key_$index\")) { }"$'\n'
    catalog+="key_$index\": \"$text\", \""
  done
  check good "$source" "${catalog%, \"}}"
  for text in "${bad[@]}"; do
    index=$((index + 1))
    if check "bad_$index" 'Button(localized("key")) { }' "{\"key\": \"$text\"}"; then
      fail "\"$text\" is not in title case"
    fi
  done
}

a_text_ends_as_its_sentences_say() {
  local button='Button(localized("a_button")) { }' index=0 text output
  local good=("Nothing waits" "Taking a break…" "Is it gone?" "Nothing waits. Sync goes on."
    "Look for “a.b” there" "Vapor keeps “%@.” It stays." "Nothing goes.\\nSync stops.")
  local bad=("Nothing waits." "Nothing waits. Sync goes on" "“%@” is gone.")
  for text in "${good[@]}"; do
    index=$((index + 1))
    check "ends_well_$index" "$button" "{\"a_button\": \"Sync Now\", \"a_text\": \"$text\"}"
  done
  for text in "${bad[@]}"; do
    index=$((index + 1))
    if output="$(check "ends_badly_$index" "$button" \
      "{\"a_button\": \"Sync Now\", \"a_text\": \"$text\"}" 2>&1)"; then
      fail "\"$text\" has the wrong end"
    fi
    [[ "$output" == *"(a_text)"* && "$output" == *"AGENTS.md §8.7"* ]] ||
      fail "the message names the text and the rule: $output"
  done
}

sources_with_no_control_fail() {
  if check none 'struct Empty {}' '{"key": "Sync Now"}'; then
    fail "a check that finds no control checks nothing, and must say so"
  fi
}

run_cases titles-test "$fixtures/logs" \
  each_kind_of_title_is_checked \
  labels_and_sentences_are_no_titles \
  each_word_follows_the_rule \
  a_text_ends_as_its_sentences_say \
  sources_with_no_control_fail

echo "[titles-test] all checks passed"
