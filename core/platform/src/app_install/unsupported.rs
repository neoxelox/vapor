//! `AppInstall` on an OS that Vapor ships no install package for yet.

use super::{AppInstall, AppInstallError, AskAt, AuthorizedRemoval, Look};

const REASON: &str =
    "Vapor has no install package on this system yet, so there is no app to remove";

#[derive(Debug)]
pub struct NativeAppInstall {
    _not_constructed: (),
}

impl NativeAppInstall {
    pub fn for_current_user() -> Result<Self, AppInstallError> {
        Err(AppInstallError::Unsupported(REASON))
    }
}

impl AppInstall for NativeAppInstall {
    fn look(&self) -> Result<Look, AppInstallError> {
        Err(AppInstallError::Unsupported(REASON))
    }
    fn end_app(&self) -> Result<(), AppInstallError> {
        Err(AppInstallError::Unsupported(REASON))
    }
    fn remove_login_item(&self) -> Result<bool, AppInstallError> {
        Err(AppInstallError::Unsupported(REASON))
    }
    fn remove_preferences(&self) -> Result<(), AppInstallError> {
        Err(AppInstallError::Unsupported(REASON))
    }
    fn authorize(&self, _ask: AskAt) -> Result<Box<dyn AuthorizedRemoval>, AppInstallError> {
        Err(AppInstallError::Unsupported(REASON))
    }
}
