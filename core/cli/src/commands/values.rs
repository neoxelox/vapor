//! `--stdin`: the values of a command as one JSON object on standard
//! input, under the names of the options.
//!
//! A path with an accent needs it. On macOS an app decomposes the
//! accents of each argument that it gives to a process, and a cloud can
//! hold the two forms of a name as two folders. On standard input the
//! letters stay as they are.

use std::io::Read;

use serde_json::{Map, Value};
use vapor_shared::constants::auth::REFUSAL_INVALID_REQUEST;

use super::refusal::Refusal;

/// Fills `options`, each with the name of its option, from the object
/// in `input`. A value that is an option on the command line too, and a
/// name that the command does not have, are refused.
pub fn fill_from(
    input: &mut dyn Read,
    options: &mut [(&str, &mut Option<String>)],
) -> Result<(), Refusal> {
    let refused = |message: String| Refusal {
        code: REFUSAL_INVALID_REQUEST,
        message,
    };
    let given: Map<String, Value> = serde_json::from_reader(input)
        .map_err(|error| refused(format!("--stdin takes one JSON object: {error}")))?;
    for (name, value) in given {
        let Some((_, option)) = options.iter_mut().find(|(option, _)| *option == name) else {
            let known: Vec<&str> = options.iter().map(|(option, _)| *option).collect();
            return Err(refused(format!(
                "--stdin has no value `{name}` (values: {})",
                known.join(", ")
            )));
        };
        let value = match value {
            Value::String(value) => value,
            Value::Null => continue,
            _ => return Err(refused(format!("the value `{name}` of --stdin is no text"))),
        };
        if option.is_some() {
            return Err(refused(format!(
                "`{name}` is an option and a value of --stdin; give it one time"
            )));
        }
        **option = Some(value);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_values_keep_their_letters_and_each_is_given_one_time() {
        let fill = |text: &str, local: Option<&str>| {
            let mut local = local.map(str::to_string);
            let mut cloud = None;
            fill_from(
                &mut text.as_bytes(),
                &mut [("local", &mut local), ("cloud", &mut cloud)],
            )
            .map(|()| (local, cloud))
            .map_err(|refusal| refusal.message)
        };
        // An accent in its two forms.
        for name in ["/Caf\u{e9}", "/Cafe\u{301}"] {
            let text = serde_json::json!({ "cloud": name, "local": null }).to_string();
            assert_eq!(fill(&text, None), Ok((None, Some(name.to_string()))));
        }
        for (text, local, says) in [
            (r#"{"local":"/a"}"#, Some("/b"), "one time"),
            (r#"{"folder":"/a"}"#, None, "no value `folder`"),
            (r#"{"local":7}"#, None, "no text"),
            (r#"["/a"]"#, None, "one JSON object"),
            ("", None, "one JSON object"),
        ] {
            let refused = fill(text, local).expect_err(text);
            assert!(refused.contains(says), "{text}: {refused}");
        }
    }
}
