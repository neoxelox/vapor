//! A host whose system settings name no proxy that Vapor reads: Linux
//! (the environment of the service carries it, and the HTTP transport
//! reads that) and Windows (not a shipping surface yet).

use std::sync::mpsc::{self, Receiver};

use super::{HttpsProxy, ProxySettings, ScriptAnswer};

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeProxySettings;

impl NativeProxySettings {
    pub fn for_current_host() -> Self {
        Self
    }
}

impl ProxySettings for NativeProxySettings {
    fn https_proxy(&self) -> HttpsProxy {
        HttpsProxy::None
    }

    /// Never called here: these settings name no script.
    fn run_script(&self, _script: &str, _host: &str) -> Receiver<ScriptAnswer> {
        let (answer, answers) = mpsc::channel();
        let _ = answer.send(ScriptAnswer::Failed(
            "this system runs no proxy script".to_string(),
        ));
        answers
    }
}
