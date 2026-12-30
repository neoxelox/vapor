//! What the browser shows at the end of a sign-in. A page loads nothing, runs
//! nothing, and says nothing about the account: the browser keeps it.

use vapor_providers::gdrive::oauth::base64_url_no_pad;

/// The sculpture of the app icon with no ground under it.
static MARK: &[u8] = include_bytes!("../../../../assets/windows/unplated/vapor-256.png");

/// With these headers a browser loads nothing for a page, and sends nobody the
/// address, which has the code of the sign-in in it.
pub const HEADERS: &str = "Content-Type: text/html; charset=utf-8\r\n\
     Content-Security-Policy: default-src 'none'; img-src data:; style-src 'unsafe-inline'\r\n\
     Referrer-Policy: no-referrer\r\n\
     Cache-Control: no-store\r\n";

/// The colours are those of the Mac app, and so is the grey of the mark.
const STYLE: &str = "\
:root{color-scheme:light dark;--page:#f7f5f4;--card:#fffefd;--line:#e4e2e0;--text:#1a1919;--soft:#656464}\
@media(prefers-color-scheme:dark){\
:root{--page:#191817;--card:#252423;--line:#393736;--text:#eeeceb;--soft:#a7a6a5}}\
*{box-sizing:border-box}\
body{margin:0;min-height:100vh;display:grid;place-items:center;padding:24px;\
background:var(--page);color:var(--text);\
font:15px/1.45 -apple-system,BlinkMacSystemFont,'Segoe UI',system-ui,sans-serif}\
main{width:100%;max-width:380px;padding:36px 32px 44px;text-align:center;\
background:var(--card);border:1px solid var(--line);border-radius:24px}\
img{display:block;width:140px;height:140px;margin:-8px auto -12px}\
.still img{filter:grayscale(1) contrast(.417) brightness(1.32)}\
h1{margin:0;font-size:24px;line-height:1.25;letter-spacing:-.4px}\
p{margin:6px 0 0;color:var(--soft)}";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignInPage {
    SignedIn,
    /// The person said no, or the code or its sign-in was refused.
    Failed,
    /// Vapor stopped waiting before the person was done.
    TooLate,
    /// A request that belongs to no sign-in that runs.
    Unknown,
}

impl SignInPage {
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::SignedIn => (
                "You’re signed in",
                "Go back to Vapor. You can close this tab.",
            ),
            Self::Failed => (
                "That didn’t work",
                "Vapor shows the reason. Try again there.",
            ),
            Self::TooLate => ("That took too long", "Start the sign-in again in Vapor"),
            Self::Unknown => ("Nothing to do here", "This page belongs to no sign-in"),
        }
    }

    pub fn html(self) -> String {
        let (title, detail) = self.words();
        // A page of a browser reads the other alphabet, with or without the
        // signs at the end.
        let mark = base64_url_no_pad(MARK).replace('-', "+").replace('_', "/");
        let look = if self == Self::SignedIn { "" } else { "still" };
        format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width\">\
             <title>{title}</title><style>{STYLE}</style></head>\
             <body><main class=\"{look}\"><img alt=\"\" src=\"data:image/png;base64,{mark}\">\
             <h1>{title}</h1><p>{detail}</p></main></body></html>"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_loads_nothing_and_runs_nothing() {
        for page in [
            SignInPage::SignedIn,
            SignInPage::Failed,
            SignInPage::TooLate,
            SignInPage::Unknown,
        ] {
            let html = page.html();
            for loads in [
                "http:", "https:", "//", "<script", "<link", "url(", "@import",
            ] {
                let without_the_mark = html
                    .split_once("base64,")
                    .and_then(|(before, rest)| Some((before, rest.split_once('"')?.1)))
                    .map(|(before, after)| format!("{before}{after}"))
                    .expect("the mark");
                assert!(!without_the_mark.contains(loads), "{page:?}: {loads}");
            }
        }
    }

    /// The address of the page has the code of the sign-in in it.
    #[test]
    fn a_browser_loads_nothing_for_a_page_keeps_none_and_tells_nobody_its_address() {
        let has = |line: &str| {
            HEADERS
                .split_terminator("\r\n")
                .any(|header| header == line)
        };
        assert!(has("Content-Type: text/html; charset=utf-8"));
        assert!(has(
            "Content-Security-Policy: default-src 'none'; img-src data:; style-src 'unsafe-inline'"
        ));
        assert!(has("Referrer-Policy: no-referrer") && has("Cache-Control: no-store"));
    }

    /// The signature of a PNG in the alphabet that a browser reads.
    #[test]
    fn the_mark_is_in_the_page_and_grey_unless_it_worked() {
        let signed_in = SignInPage::SignedIn.html();
        assert!(signed_in.contains("data:image/png;base64,iVBORw0KGgo"));
        assert!(!signed_in.contains("class=\"still\""));
        assert!(SignInPage::Failed.html().contains("class=\"still\""));
        let mark = signed_in.split("base64,").nth(1).expect("the mark");
        let mark = mark.split('"').next().expect("its end");
        assert!(
            mark.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
        );
    }
}
