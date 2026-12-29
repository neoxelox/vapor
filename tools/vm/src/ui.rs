//! What a scenario sees and does on the screen of a guest, through the
//! driver. A control is named by a selector, `<attribute>=<text>`; a
//! scenario uses the accessibility identifiers of the app
//! (`id=overview.sync-now`) so that a change of copy or of language
//! does not break it.

use std::time::Duration;

use serde::Deserialize;
use vapor_e2e::wait::wait_for;
use vapor_e2e::{Failure, ensure};

use crate::guest::{Guest, guest_stage};

/// The file name of the driver inside the stage share.
pub const DRIVER: &str = "vapor-vm-driver";

/// How long a control gets to appear after the action that causes it.
pub const APPEAR_TIMEOUT: Duration = Duration::from_secs(15);

/// The driver's exit code for "no control matches".
const EXIT_NOT_FOUND: i32 = 4;
/// The driver's exit code for "the app does not run".
const EXIT_APP_NOT_RUNNING: i32 = 3;

/// One control, as accessibility describes it.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
pub struct Node {
    #[serde(default)]
    pub depth: u32,
    #[serde(default)]
    pub role: String,
    pub subrole: Option<String>,
    pub id: Option<String>,
    pub title: Option<String>,
    pub desc: Option<String>,
    pub value: Option<String>,
    /// What the control shows under the pointer after a moment.
    pub help: Option<String>,
    pub enabled: Option<bool>,
    /// `x, y, width, height` in screen points.
    pub frame: Option<[i64; 4]>,
    /// How long the pointer button was down, in milliseconds. Only the
    /// answer to a click has it.
    #[serde(rename = "pressMs")]
    pub press_ms: Option<u64>,
    /// Whether the app answered the accessibility press that opens a
    /// menu, and after how many milliseconds the driver had the answer
    /// or gave up. Only the answer to [`Ui::open_menu`] has them. An
    /// app does not answer the press that opens its menu.
    pub answered: Option<bool>,
    #[serde(rename = "answerMs")]
    pub answer_ms: Option<u64>,
    /// The title of each notification of macOS that covered the control
    /// and that the driver closed before the click.
    #[serde(default, rename = "closedNotifications")]
    pub closed_notifications: Vec<String>,
}

impl Node {
    /// The text a user reads on the control: the value of a text, or
    /// the title or the label of a button.
    pub fn text(&self) -> &str {
        self.value
            .as_deref()
            .or(self.title.as_deref())
            .or(self.desc.as_deref())
            .unwrap_or_default()
    }

    /// The name of the control for assistive tools, next to its value.
    pub fn label(&self) -> &str {
        self.desc.as_deref().unwrap_or_default()
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// Whether a checkbox or a toggle is on.
    pub fn is_on(&self) -> bool {
        self.value.as_deref() == Some("1")
    }

    /// The left edge, the top edge, the width, and the height, in screen
    /// points.
    pub fn area(&self) -> Result<[i64; 4], Failure> {
        self.frame
            .ok_or_else(|| Failure::new(format!("`{}` has no area on the screen", self.text())))
    }

    /// The top left corner of the control, in screen points.
    pub fn corner(&self) -> Result<[i64; 2], Failure> {
        let [x, y, _, _] = self.area()?;
        Ok([x, y])
    }

    /// The middle of the control, in screen points. A click goes there.
    pub fn middle(&self) -> Result<[i64; 2], Failure> {
        let [x, y, width, height] = self.area()?;
        Ok([x + width / 2, y + height / 2])
    }

    /// Whether the control takes space on the screen right now. An
    /// item of a closed menu exists but has no area.
    pub fn is_on_screen(&self) -> bool {
        self.frame.is_some_and(|frame| frame[2] > 0 && frame[3] > 0)
    }

    /// What is known about the press, for the message of a failure.
    pub fn press_text(&self) -> String {
        let time = |value: Option<u64>| match value {
            Some(milliseconds) => format!("{milliseconds} ms"),
            None => "an unknown time".to_string(),
        };
        match self.answered {
            Some(true) => format!(
                "an accessibility press that the app answered in {}",
                time(self.answer_ms)
            ),
            Some(false) => format!(
                "an accessibility press that the app did not answer in {}",
                time(self.answer_ms)
            ),
            None => format!("a click of {}", time(self.press_ms)),
        }
    }
}

/// A notification that macOS shows on the screen.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
pub struct Notification {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// `x, y, width, height` in screen points.
    #[serde(default)]
    pub frame: [i64; 4],
}

/// The driver, bound to one app of one guest.
pub struct Ui<'a> {
    guest: &'a Guest,
    app: String,
    /// How long each click holds the button. `None` is the short click
    /// of the driver.
    hold: Option<Duration>,
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

impl<'a> Ui<'a> {
    pub fn new(guest: &'a Guest, app: &str) -> Self {
        Self {
            guest,
            app: app.to_string(),
            hold: None,
        }
    }

    /// The same app, with clicks that hold the button for `hold`.
    pub fn holding(self, hold: Option<Duration>) -> Self {
        Self { hold, ..self }
    }

    fn command(&self, verb: &str, selector: Option<&str>, within: Option<&str>) -> String {
        let mut command = format!("'{}/{DRIVER}' {verb}", guest_stage());
        if !self.app.is_empty() {
            command.push(' ');
            command.push_str(&quote(&self.app));
        }
        if let Some(selector) = selector {
            command.push(' ');
            command.push_str(&quote(selector));
        }
        if let Some(within) = within {
            command.push_str(" --within ");
            command.push_str(&quote(within));
        }
        command
    }

    /// Every control of the app, in the order accessibility lists them.
    pub fn tree(&self) -> Result<Vec<Node>, Failure> {
        let text = self.guest.sh_ok(&self.command("tree", None, None))?;
        Ok(serde_json::from_str(&text)?)
    }

    /// The first control that matches, or `None` when the app runs and
    /// has no such control. `within` narrows the search to the controls
    /// under another one, for a control that more than one window
    /// shows.
    pub fn find(&self, selector: &str, within: Option<&str>) -> Result<Option<Node>, Failure> {
        let command = self.command("find", Some(selector), within);
        let output = self.guest.sh(&command)?;
        match output.status.code() {
            Some(0) => Ok(Some(serde_json::from_slice(&output.stdout)?)),
            Some(EXIT_NOT_FOUND) => Ok(None),
            // Not "no control": a scenario that asserts that a window
            // is absent must not pass because the app crashed.
            Some(EXIT_APP_NOT_RUNNING) => Err(Failure::new(format!(
                "the app `{}` does not run in the guest",
                self.app
            ))),
            _ => Err(Failure::new(format!(
                "the driver failed on `{command}`: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))),
        }
    }

    pub fn exists(&self, selector: &str, within: Option<&str>) -> bool {
        matches!(self.find(selector, within), Ok(Some(_)))
    }

    /// Whether the app runs and has no control that matches. An app
    /// that does not run, or a driver that fails, is not an answer.
    pub fn lacks(&self, selector: &str, within: Option<&str>) -> bool {
        matches!(self.find(selector, within), Ok(None))
    }

    /// Whether a control says `text` and no more. macOS gives the words of a
    /// heading as its label, and those of any other text as its value.
    pub fn says(&self, text: &str, within: Option<&str>) -> bool {
        ["value", "desc"]
            .iter()
            .any(|attribute| self.exists(&format!("{attribute}={text}"), within))
    }

    /// Waits until a control says `text` and no more.
    pub fn wait_says(&self, text: &str, within: Option<&str>) -> Result<(), Failure> {
        vapor_e2e::wait::wait_until(
            APPEAR_TIMEOUT,
            &format!("a control to say \"{text}\""),
            || self.says(text, within),
        )
    }

    /// Waits until a control matches and `accept` takes it.
    pub fn wait(
        &self,
        selector: &str,
        within: Option<&str>,
        timeout: Duration,
        what: &str,
        accept: impl Fn(&Node) -> bool,
    ) -> Result<Node, Failure> {
        let mut last = None;
        wait_for(timeout, what, || {
            let node = self.find(selector, within).ok().flatten();
            last = node.clone();
            node.filter(|node| accept(node))
        })
        .map_err(|failure| {
            Failure::new(match &last {
                Some(node) => format!("{failure}; `{selector}` last read \"{}\"", node.text()),
                None => format!("{failure}; no control matched `{selector}`"),
            })
        })
    }

    /// Waits until a control matches.
    pub fn wait_for(&self, selector: &str, within: Option<&str>) -> Result<Node, Failure> {
        self.wait(
            selector,
            within,
            APPEAR_TIMEOUT,
            &format!("the control `{selector}` to appear"),
            |_| true,
        )
    }

    /// Waits until no control matches.
    pub fn wait_gone(&self, selector: &str, within: Option<&str>) -> Result<(), Failure> {
        vapor_e2e::wait::wait_until(
            APPEAR_TIMEOUT,
            &format!("the control `{selector}` to go away"),
            || matches!(self.find(selector, within), Ok(None)),
        )
    }

    /// Sends a pointer click to the middle of a control, as a user does.
    ///
    /// The driver clicks only where macOS has that control. It closes a
    /// notification of macOS that covers it. When something else covers
    /// it for longer than [`APPEAR_TIMEOUT`], the click fails and names
    /// what macOS has there.
    ///
    /// The time between the two events of a click is not certain: a
    /// guest on a loaded Mac can stand still between them. A button, a
    /// toggle, and an item of an open menu act at the release, whatever
    /// that time is. A menu does not open this way; see
    /// [`Ui::open_menu`].
    pub fn click(&self, selector: &str, within: Option<&str>) -> Result<Node, Failure> {
        self.click_until(selector, within, None)
    }

    /// The same click, with the button down until `until`, a control of
    /// the app, is on the screen too.
    pub fn click_until(
        &self,
        selector: &str,
        within: Option<&str>,
        until: Option<&str>,
    ) -> Result<Node, Failure> {
        self.wait_enabled(selector, within)?;
        let mut command = self.command("click", Some(selector), within);
        command.push_str(&format!(" --limit {}", APPEAR_TIMEOUT.as_millis()));
        if let Some(hold) = self.hold {
            command.push_str(&format!(" --hold {}", hold.as_millis()));
        }
        if let Some(until) = until {
            command.push_str(&format!(" --until {}", quote(until)));
        }
        let text = self.guest.sh_ok(&command)?;
        let clicked: Node = serde_json::from_str(&text)?;
        if !clicked.closed_notifications.is_empty() {
            println!(
                "[vm] closed what covered `{selector}`, a notification of macOS: {}",
                clicked.closed_notifications.join(", ")
            );
        }
        Ok(clicked)
    }

    /// Moves a window so that its top left corner is at a point of the
    /// screen.
    pub fn move_window(&self, selector: &str, [x, y]: [i64; 2]) -> Result<Node, Failure> {
        let command = format!("{} {x} {y}", self.command("move", Some(selector), None));
        Ok(serde_json::from_str(&self.guest.sh_ok(&command)?)?)
    }

    /// Gives a window a size. A window takes no size under its smallest
    /// one: the answer has the size that it took.
    pub fn resize_window(
        &self,
        selector: &str,
        [width, height]: [i64; 2],
    ) -> Result<Node, Failure> {
        let command = format!(
            "{} {width} {height}",
            self.command("resize", Some(selector), None)
        );
        Ok(serde_json::from_str(&self.guest.sh_ok(&command)?)?)
    }

    /// Clicks a control and stops the process of the app at the moment
    /// the app adds `text` to its log. `SIGCONT` lets it go on.
    pub fn click_and_stop_at(
        &self,
        selector: &str,
        within: Option<&str>,
        text: &str,
    ) -> Result<(), Failure> {
        self.wait_enabled(selector, within)?;
        self.guest
            .sh_ok(&format!(
                "{} --stop-at {} \"$HOME/.vapor/logs/vapor.log\"",
                self.command("click", Some(selector), within),
                quote(text)
            ))
            .map(drop)
    }

    /// Opens the menu of a menu bar item through accessibility. macOS
    /// closes a menu at the release of a pointer button that was down
    /// for more than about half a second, and this press has no length.
    pub fn open_menu(&self, selector: &str) -> Result<Node, Failure> {
        self.wait_enabled(selector, None)?;
        let text = self
            .guest
            .sh_ok(&self.command("open-menu", Some(selector), None))?;
        Ok(serde_json::from_str(&text)?)
    }

    /// Waits until a control is on the screen, and fails when it is
    /// disabled.
    fn wait_enabled(&self, selector: &str, within: Option<&str>) -> Result<(), Failure> {
        let node = self.wait(
            selector,
            within,
            APPEAR_TIMEOUT,
            &format!("the control `{selector}` to be on the screen"),
            Node::is_on_screen,
        )?;
        ensure!(node.is_enabled(), "the control `{selector}` is disabled");
        Ok(())
    }

    /// Turns the wheel by `lines` with the pointer on a control, or a
    /// few points inside its left edge with `edge`. A positive count
    /// shows what is below. The view under the pointer takes the wheel.
    pub fn scroll(
        &self,
        selector: &str,
        within: Option<&str>,
        lines: i32,
        edge: bool,
    ) -> Result<Node, Failure> {
        let mut command = self.command("scroll", Some(selector), within);
        command.push_str(&format!(" --lines {lines}"));
        if edge {
            command.push_str(" --edge");
        }
        let text = self.guest.sh_ok(&command)?;
        Ok(serde_json::from_str(&text)?)
    }

    /// Puts `text` in place of the text of a field, as a user does: a
    /// click into the field, ⌘A, and the typing.
    pub fn set_text(
        &self,
        selector: &str,
        within: Option<&str>,
        text: &str,
    ) -> Result<(), Failure> {
        self.click(selector, within)?;
        press_key(self.guest, "a", &["--command"])?;
        write_text(self.guest, text)?;
        let expected = text.to_string();
        self.wait(
            selector,
            within,
            APPEAR_TIMEOUT,
            &format!("`{selector}` to hold \"{text}\""),
            |node| node.text() == expected,
        )
        .map(drop)
    }

    /// Presses a control through accessibility, with no pointer. For a
    /// control the pointer cannot reach, such as a dialog of macOS.
    pub fn press(&self, selector: &str, within: Option<&str>) -> Result<Node, Failure> {
        let text = self
            .guest
            .sh_ok(&self.command("press", Some(selector), within))?;
        Ok(serde_json::from_str(&text)?)
    }
}

/// A window on the screen of the guest, of any app.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
pub struct Window {
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub layer: i64,
}

/// Every window that is on the screen of the guest.
pub fn windows(guest: &Guest) -> Result<Vec<Window>, Failure> {
    let text = guest.sh_ok(&format!("'{}/{DRIVER}' windows", guest_stage()))?;
    Ok(serde_json::from_str(&text)?)
}

/// The part of the screen without the menu bar and the Dock.
pub fn visible_screen(guest: &Guest) -> Result<[i64; 4], Failure> {
    let text = guest.sh_ok(&format!("'{}/{DRIVER}' screen", guest_stage()))?;
    Ok(serde_json::from_str(&text)?)
}

/// Moves the pointer to a point of the screen, as a hand does: from a place
/// next to it, so the view there hears that it came.
pub fn point_at(guest: &Guest, [x, y]: [i64; 2]) -> Result<(), Failure> {
    guest
        .sh_ok(&format!("'{}/{DRIVER}' point {x} {y}", guest_stage()))
        .map(drop)
}

/// Types `text`, lowercase letters, into the control that has the focus.
pub fn type_text(guest: &Guest, text: &str) -> Result<(), Failure> {
    guest
        .sh_ok(&format!(
            "'{}/{DRIVER}' type {}",
            guest_stage(),
            quote(text)
        ))
        .map(drop)
}

/// Presses the Escape key for the control that has the focus.
pub fn press_escape(guest: &Guest) -> Result<(), Failure> {
    press_key(guest, "escape", &[])
}

/// Presses a key of the driver, `escape`, `return`, `a`, or `g`, with
/// the modifiers `--command` and `--shift`, for the control that has
/// the focus.
pub fn press_key(guest: &Guest, key: &str, modifiers: &[&str]) -> Result<(), Failure> {
    let mut command = format!("'{}/{DRIVER}' key {key}", guest_stage());
    for modifier in modifiers {
        command.push(' ');
        command.push_str(modifier);
    }
    guest.sh_ok(&command).map(drop)
}

/// Writes any text, such as a path, into the control that has the
/// focus, as typing does.
pub fn write_text(guest: &Guest, text: &str) -> Result<(), Failure> {
    guest
        .sh_ok(&format!(
            "'{}/{DRIVER}' write {}",
            guest_stage(),
            quote(text)
        ))
        .map(drop)
}

/// Presses the Return key for the control that has the focus: in an
/// sheet, its default button.
pub fn press_return(guest: &Guest) -> Result<(), Failure> {
    press_key(guest, "return", &[])
}

/// The notifications of macOS that are on the screen of the guest.
pub fn notifications(guest: &Guest) -> Result<Vec<Notification>, Failure> {
    let text = guest.sh_ok(&format!("'{}/{DRIVER}' notifications", guest_stage()))?;
    Ok(serde_json::from_str(&text)?)
}

/// The title of the question in which macOS asks whether Vapor may
/// notify. macOS names the app in it.
pub const NOTIFICATIONS_QUESTION: &str = "“Vapor” Notifications";

/// Performs `action` on the first notification of macOS whose
/// description holds `desc`: "Allow" or "Don’t Allow" on the question
/// about notifications, AXPress on a banner. Returns false when no such
/// notification is on the screen, and an error when macOS refused the
/// action, so a wait for it tries again and never counts it as done.
pub fn notification_action(guest: &Guest, desc: &str, action: &str) -> Result<bool, Failure> {
    let command = format!(
        "'{}/{DRIVER}' notification-action {} {}",
        guest_stage(),
        quote(desc),
        quote(action)
    );
    let output = guest.sh(&command)?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(EXIT_NOT_FOUND) => Ok(false),
        _ => Err(Failure::new(format!(
            "the driver failed on `{command}`: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
    }
}

/// Closes the notifications of macOS, so that they do not cover the
/// app in a screenshot. Best effort: a guest with none is fine.
pub fn close_notifications(guest: &Guest) {
    let _ = guest.sh(&format!("'{}/{DRIVER}' close-notifications", guest_stage()));
}

/// Gives the whole guest the dark or the light theme, while its apps run.
pub fn set_dark(guest: &Guest, is_dark: bool) -> Result<(), Failure> {
    guest
        .sh_ok(&format!(
            "'{}/{DRIVER}' theme {}",
            guest_stage(),
            if is_dark { "dark" } else { "light" }
        ))
        .map(drop)
}

/// Accepts the dialog in which macOS asks whether the guest agent may
/// capture the screen. Returns whether the dialog was there.
pub fn allow_screen_capture(guest: &Guest) -> bool {
    guest
        .sh(&format!(
            "'{}/{DRIVER}' allow-screen-capture",
            guest_stage()
        ))
        .ok()
        .and_then(|output| serde_json::from_slice::<serde_json::Value>(&output.stdout).ok())
        .is_some_and(|value| value["pressed"] == true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_reads_what_the_user_reads() {
        let nodes: Vec<Node> = serde_json::from_str(
            r#"[
              {"depth":2,"role":"AXStaticText","id":"overview.status","value":"Idle · filesystem","frame":[509,368,91,19]},
              {"depth":2,"role":"AXCheckBox","id":"overview.autolaunch","desc":"Start Vapor at login","value":"1","enabled":true},
              {"depth":3,"role":"AXMenuItem","title":"Sync Now","enabled":false,"frame":[0,900,0,0]}
            ]"#,
        )
        .expect("the driver output parses");
        assert_eq!(nodes[0].text(), "Idle · filesystem");
        assert!(nodes[0].is_on_screen());
        assert!(nodes[1].is_on() && nodes[1].is_enabled());
        assert_eq!(nodes[2].text(), "Sync Now");
        assert!(!nodes[2].is_enabled() && !nodes[2].is_on_screen());
    }

    #[test]
    fn a_selector_with_a_quote_stays_one_argument() {
        assert_eq!(quote("title=Don't"), r"'title=Don'\''t'");
    }
}
