//! `vapor providers`: the providers of this build, with what the first
//! step of an onboarding needs to know about each.

use serde::Serialize;
use vapor_providers::ProviderCapabilities;
use vapor_providers::gdrive::oauth;
use vapor_shared::constants::{filtering, provider as kinds};

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRow {
    pub id: &'static str,
    /// The name that a user reads.
    pub name: &'static str,
    /// The provider has an account, so `vapor auth login` comes first.
    pub sign_in: bool,
    /// Whether this build can sync with the provider.
    pub available: bool,
    /// Why it cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The cloud folder that an onboarding offers.
    pub cloud_root: &'static str,
    /// The cloud folder is a folder of this device, which the folder
    /// panel of the system can choose.
    pub cloud_on_device: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ProvidersReport {
    pub providers: Vec<ProviderRow>,
    /// The provider that an onboarding offers.
    pub default: &'static str,
}

impl ProvidersReport {
    pub fn render_text(&self) -> String {
        self.providers
            .iter()
            .map(|provider| {
                let state = match (&provider.reason, provider.sign_in) {
                    (Some(reason), _) => format!("not available: {reason}"),
                    (None, true) => format!(
                        "needs a sign-in: vapor auth login --provider {}",
                        provider.id
                    ),
                    (None, false) => "needs no sign-in".to_string(),
                };
                format!("{} ({}): {state}\n", provider.id, provider.name)
            })
            .collect()
    }
}

/// `google_client` says whether this build can sign in to Google Drive.
fn report(google_client: bool) -> ProvidersReport {
    ProvidersReport {
        providers: kinds::ALL
            .iter()
            .copied()
            .map(|id| {
                let reason = (id == kinds::GDRIVE && !google_client).then(oauth::no_client);
                ProviderRow {
                    id,
                    name: kinds::display_name(id),
                    sign_in: kinds::SIGN_IN_REQUIRED.contains(&id),
                    available: reason.is_none(),
                    reason,
                    cloud_root: filtering::default_cloud_root(id),
                    cloud_on_device: ProviderCapabilities::of_kind(id)
                        .is_some_and(|capabilities| capabilities.cloud_on_device),
                }
            })
            .collect(),
        default: kinds::DEFAULT,
    }
}

/// `vapor providers`.
pub fn list() -> ProvidersReport {
    report(oauth::client_credentials().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_json_shape_is_stable() {
        assert_eq!(
            serde_json::to_string(&report(true)).expect("json"),
            concat!(
                r#"{"providers":["#,
                r#"{"id":"filesystem","name":"Filesystem","signIn":false,"available":true,"#,
                r#""cloudRoot":"~/cloud/Vapor","cloudOnDevice":true},"#,
                r#"{"id":"gdrive","name":"Google Drive","signIn":true,"available":true,"#,
                r#""cloudRoot":"/Vapor","cloudOnDevice":false}],"#,
                r#""default":"filesystem"}"#
            )
        );
    }

    #[test]
    fn a_build_with_no_google_client_says_so_before_a_sign_in() {
        let report = report(false);
        let gdrive = &report.providers[1];
        assert!(!gdrive.available);
        assert!(
            gdrive
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("VAPOR_GDRIVE_CLIENT_ID")),
            "{gdrive:?}"
        );
        assert!(report.providers[0].available);
    }
}
