//! In-memory `AppInstall` for tests.

use std::sync::{Arc, Mutex};

use super::{AppInstall, AppInstallError, AppProcess, AskAt, AuthorizedRemoval, Command, Look};

/// An `AppInstall` that keeps its state in memory, records each
/// operation that changes something, and fails where a test says.
#[derive(Clone, Debug, Default)]
pub struct InMemoryAppInstall {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    look: Look,
    operations: Vec<&'static str>,
    authorize_fails: Option<AppInstallError>,
    end_app_fails: bool,
    /// The login item of the app, which no look can see.
    login_item: bool,
    login_item_fails: bool,
    preferences_fail: bool,
    /// What of the install a removal cannot take.
    stays: Look,
}

impl InMemoryAppInstall {
    pub fn with(look: Look) -> Self {
        let install = Self::default();
        install.set_look(look);
        install
    }

    /// The whole install, with the app that runs and its login item.
    pub fn whole() -> Self {
        let install = Self::with(Look {
            app: true,
            command: Command::OfTheApp,
            package_record: true,
            preferences: true,
            app_process: AppProcess::Runs,
            ..Look::default()
        });
        install.set_login_item(true);
        install
    }

    pub fn set_login_item(&self, there: bool) {
        self.lock().login_item = there;
    }

    pub fn has_login_item(&self) -> bool {
        self.lock().login_item
    }

    pub fn fail_login_item(&self, fails: bool) {
        self.lock().login_item_fails = fails;
    }

    pub fn set_look(&self, look: Look) {
        self.lock().look = look;
    }

    /// The operations so far, in order: `end-app`, `remove-login-item`,
    /// `remove-preferences`, `authorize`, `remove`, and `give-back` for
    /// rights that were dropped.
    pub fn operations(&self) -> Vec<&'static str> {
        self.lock().operations.clone()
    }

    pub fn fail_authorize(&self, error: Option<AppInstallError>) {
        self.lock().authorize_fails = error;
    }

    pub fn fail_end_app(&self, fails: bool) {
        self.lock().end_app_fails = fails;
    }

    pub fn fail_preferences(&self, fails: bool) {
        self.lock().preferences_fail = fails;
    }

    /// Each removal fails at the record and at the app when `stays` has
    /// them, and takes the rest.
    pub fn fail_removal_of(&self, stays: Look) {
        self.lock().stays = stays;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .expect("InMemoryAppInstall mutex poisoned")
    }
}

impl AppInstall for InMemoryAppInstall {
    fn look(&self) -> Result<Look, AppInstallError> {
        Ok(self.lock().look)
    }

    fn end_app(&self) -> Result<(), AppInstallError> {
        let mut state = self.lock();
        state.operations.push("end-app");
        if state.end_app_fails {
            return Err(AppInstallError::Failed("the app does not end".to_string()));
        }
        if state.look.app_process == AppProcess::Runs {
            state.look.app_process = AppProcess::None;
        }
        Ok(())
    }

    fn remove_login_item(&self) -> Result<bool, AppInstallError> {
        let mut state = self.lock();
        state.operations.push("remove-login-item");
        if state.login_item_fails {
            return Err(AppInstallError::Failed(
                "the login item cannot be removed".to_string(),
            ));
        }
        Ok(std::mem::take(&mut state.login_item))
    }

    fn remove_preferences(&self) -> Result<(), AppInstallError> {
        let mut state = self.lock();
        state.operations.push("remove-preferences");
        if state.preferences_fail {
            return Err(AppInstallError::Failed(
                "the preferences cannot be removed".to_string(),
            ));
        }
        state.look.preferences = false;
        Ok(())
    }

    fn authorize(&self, _ask: AskAt) -> Result<Box<dyn AuthorizedRemoval>, AppInstallError> {
        let mut state = self.lock();
        state.operations.push("authorize");
        match &state.authorize_fails {
            Some(error) => Err(error.clone()),
            None => Ok(Box::new(Rights {
                install: self.clone(),
                used: false,
            })),
        }
    }
}

struct Rights {
    install: InMemoryAppInstall,
    used: bool,
}

impl AuthorizedRemoval for Rights {
    fn remove(mut self: Box<Self>) -> Result<(), AppInstallError> {
        self.used = true;
        let mut state = self.install.lock();
        state.operations.push("remove");
        state.look.package_record &= state.stays.package_record;
        state.look.app &= state.stays.app;
        if state.look.command == Command::OfTheApp {
            state.look.command = Command::Absent;
        }
        if state.look.package_record || state.look.app {
            return Err(AppInstallError::Failed("Permission denied".to_string()));
        }
        Ok(())
    }
}

impl Drop for Rights {
    fn drop(&mut self) {
        if !self.used {
            self.install.lock().operations.push("give-back");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::super::contract::{AppInstallHost, POINTS, run};
    use super::*;

    /// A device that exists in memory only.
    #[derive(Default)]
    struct Device {
        install: InMemoryAppInstall,
        app_behind_a_link: Mutex<bool>,
    }

    impl AppInstallHost for Device {
        type Install = InMemoryAppInstall;

        fn app_install(&self) -> &InMemoryAppInstall {
            &self.install
        }

        fn install(&self) -> Result<(), String> {
            self.install
                .set_look(InMemoryAppInstall::whole().lock().look);
            self.install.set_login_item(true);
            Ok(())
        }

        fn login_item_registered(&self) -> bool {
            self.install.has_login_item()
        }

        fn put_another_command(&self) -> Result<(), String> {
            self.install.lock().look.command = Command::OfAnotherProgram;
            Ok(())
        }

        fn put_the_app_behind_a_link(&self) -> Result<(), String> {
            *self.app_behind_a_link.lock().expect("lock") = true;
            Ok(())
        }

        fn the_app_behind_the_link_is_whole(&self) -> bool {
            *self.app_behind_a_link.lock().expect("lock")
        }
    }

    #[test]
    fn the_fake_satisfies_the_contract() {
        let failures: Vec<String> = run(&Device::default())
            .into_iter()
            .filter_map(|verdict| Some(format!("{}: {}", verdict.point, verdict.failure?)))
            .collect();
        assert_eq!(failures, Vec::<String>::new());
        assert_eq!(POINTS.len(), 9);
    }
}
