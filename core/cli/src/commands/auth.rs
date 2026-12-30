//! `vapor auth login|logout|status|account`.
//!
//! A profile's provider decides what signing in means: Google Drive runs
//! an OAuth-PKCE browser flow (or reads a token for a headless host), the
//! filesystem provider needs no sign-in. Tokens live in the platform
//! secret store under the profile's namespace, never in `vapor.json`.
//!
//! A sign-in can come before its profile: an onboarding signs in first,
//! and `vapor.json` holds nothing until the user starts Vapor. The
//! sign-in is stored under the id that the profile then gets, so
//! nothing moves when the profile is written. A sign-in for another
//! provider of a profile that exists waits in the same way, for the
//! change of the provider (`vapor profiles set --provider`).

use std::error::Error;
use std::fmt::{self, Display};
use std::path::{Path, PathBuf};

use serde::Serialize;
use vapor_daemon::account_picture;
use vapor_daemon::cloud_look::{CloudAnswer, CloudLook, CloudRefusal, CloudRequest};
use vapor_daemon::profile_removal::{RemovalOrder, SignInRefused, SignInWatch};
use vapor_daemon::profiles::{
    ResolvedProfile, profile_id_problem, resolve_profiles, secret_key_parts,
};
use vapor_platform::{InMemorySecretStore, SecretStore, SecretStoreError};
use vapor_shared::config::VaporConfig;
use vapor_shared::constants;
use vapor_shared::constants::auth as codes;

use super::cloud::Ask;
use super::folders::not_the_answer;
use super::refusal::Refusal;
use super::sign_in_page::{self, SignInPage};

/// What a sign-in is for. The profile can be one that does not exist
/// yet.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub profile_id: String,
    pub provider: String,
}

impl Account {
    pub fn of(profile: &ResolvedProfile) -> Self {
        Self {
            profile_id: profile.id.clone(),
            provider: profile.provider_kind.clone(),
        }
    }
}

#[derive(Debug)]
pub enum AuthError {
    /// No profile has this id.
    UnknownProfile {
        requested: String,
        known: Vec<String>,
    },
    /// Several profiles exist and none was named.
    AmbiguousProfile(Vec<String>),
    /// No profile exists yet: there is nothing to sign in for.
    NoProfile,
    /// No profile has the id, or no profile exists and none was named,
    /// and no sign-in waits for it. Holds the id that was named.
    NotSignedIn(Option<String>),
    /// The profile's provider has nothing to sign in to.
    NoSignIn {
        profile: String,
        provider: String,
    },
    /// The profile exists, with another provider than the one given,
    /// and no id was named.
    OtherProvider {
        profile: String,
        provider: String,
        requested: String,
    },
    /// No profile can have this id, or Vapor has no such provider; the
    /// text says which.
    Invalid(String),
    /// The store cannot take the sign-in of this profile now, and says
    /// why: a locked login keychain, or none.
    CannotStoreNow {
        profile: String,
        reason: String,
    },
    /// The store refused the sign-in of this profile, and says why.
    CannotStore {
        profile: String,
        reason: String,
    },
    /// The profile was removed, so its sign-in is not kept.
    Removed(SignInRefused),
    Store(SecretStoreError),
}

impl Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownProfile { requested, known } => write!(
                f,
                "no profile '{requested}' (profiles: {})",
                known.join(", ")
            ),
            Self::NoProfile => write!(
                f,
                "no sync profile yet; set Vapor up with `vapor init`, or name the provider to \
                 sign in to before that: --provider <provider>"
            ),
            Self::NotSignedIn(None) => write!(
                f,
                "no sync profile and no sign-in yet; sign in with `vapor auth login --provider \
                 <provider>`, or set Vapor up with `vapor init`"
            ),
            Self::NotSignedIn(Some(id)) => write!(
                f,
                "no profile '{id}' and no sign-in for it yet; sign in first: `vapor auth login \
                 --profile {id} --provider <provider>`"
            ),
            Self::AmbiguousProfile(known) => write!(
                f,
                "several profiles exist; pass --profile <id> ({})",
                known.join(", ")
            ),
            Self::NoSignIn { profile, provider } => write!(
                f,
                "the {} provider needs no sign-in, also not for profile '{profile}'",
                constants::provider::display_name(provider)
            ),
            Self::OtherProvider {
                profile,
                provider,
                requested,
            } => write!(
                f,
                "profile '{profile}' uses the {} provider, not {}; to sign in \
                 for a new profile, give the id that it will have: --profile <new id>; to change \
                 the provider of this profile, give its id: --profile {profile}",
                constants::provider::display_name(provider),
                constants::provider::display_name(requested)
            ),
            Self::Invalid(reason) => write!(f, "{reason}"),
            Self::CannotStoreNow { profile, reason } => write!(
                f,
                "the sign-in of profile '{profile}' cannot be stored now: {reason}"
            ),
            Self::CannotStore { profile, reason } => write!(
                f,
                "the sign-in of profile '{profile}' cannot be stored: {reason}"
            ),
            Self::Removed(refused) => write!(f, "{refused}"),
            Self::Store(error) => write!(f, "secret store error: {error}"),
        }
    }
}

impl Error for AuthError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SecretStoreError> for AuthError {
    fn from(error: SecretStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<SignInRefused> for AuthError {
    fn from(refused: SignInRefused) -> Self {
        Self::Removed(refused)
    }
}

impl From<AuthError> for Refusal {
    fn from(error: AuthError) -> Self {
        let code = match &error {
            AuthError::CannotStoreNow { .. }
            | AuthError::Store(SecretStoreError::Unavailable(_)) => {
                codes::REFUSAL_STORE_UNAVAILABLE
            }
            AuthError::CannotStore { .. } | AuthError::Store(_) => codes::REFUSAL_STORE_FAILED,
            AuthError::Removed(SignInRefused::RemovalOpen { .. }) => {
                constants::profile::REFUSED_REMOVAL_OPEN
            }
            AuthError::Removed(SignInRefused::ProfileRemoved { .. }) => {
                codes::REFUSAL_SIGN_IN_FAILED
            }
            AuthError::NotSignedIn(_) => constants::folders::REFUSAL_SIGN_IN_REQUIRED,
            AuthError::UnknownProfile { .. }
            | AuthError::AmbiguousProfile(_)
            | AuthError::NoProfile
            | AuthError::NoSignIn { .. }
            | AuthError::OtherProvider { .. }
            | AuthError::Invalid(_) => codes::REFUSAL_INVALID_REQUEST,
        };
        Self {
            code,
            message: error.to_string(),
        }
    }
}

/// A sign-in that did not come to an end, for a cause that no other
/// code names.
fn not_signed_in(message: impl Display) -> Refusal {
    Refusal {
        code: codes::REFUSAL_SIGN_IN_FAILED,
        message: message.to_string(),
    }
}

/// The name of the secret that holds the sign-in of a profile.
pub fn token_name(profile_id: &str, provider: &str) -> String {
    key(profile_id, provider)
}

fn key(profile_id: &str, provider: &str) -> String {
    vapor_daemon::profiles::secret_key(profile_id, provider, vapor_daemon::profiles::TOKEN)
}

pub(super) fn needs_sign_in(provider: &str) -> bool {
    constants::provider::SIGN_IN_REQUIRED.contains(&provider)
}

/// The profile a command that acts on exactly one profile targets:
/// `--profile` when given, otherwise the only profile there is. With
/// several profiles and no `--profile`, the command refuses and lists
/// them rather than guessing.
pub fn select_profile(
    config: &VaporConfig,
    requested: Option<&str>,
) -> Result<ResolvedProfile, AuthError> {
    let profiles = resolve_profiles(config);
    let ids = || profiles.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    match requested {
        Some(id) => profiles
            .iter()
            .find(|profile| profile.id == id)
            .cloned()
            .ok_or_else(|| AuthError::UnknownProfile {
                requested: id.to_string(),
                known: ids(),
            }),
        None => match profiles.as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(AuthError::NoProfile),
            _ => Err(AuthError::AmbiguousProfile(ids())),
        },
    }
}

/// What a sign-in is for ([`target`]), when its provider has one.
pub fn login_target(
    config: &VaporConfig,
    requested: Option<&str>,
    provider: Option<&str>,
) -> Result<Account, AuthError> {
    let account = target(config, requested, provider)?;
    require_sign_in(&account)?;
    Ok(account)
}

/// The profile as [`select_profile`] finds it, or with `provider` a
/// profile that does not exist yet. That one has the id given, or the
/// id of the first profile while the install has none. A profile that
/// exists and was named, with another provider than its own, is the
/// sign-in that waits for the change of its provider.
pub fn target(
    config: &VaporConfig,
    requested: Option<&str>,
    provider: Option<&str>,
) -> Result<Account, AuthError> {
    let provider = provider
        .map(super::profiles::known_provider)
        .transpose()
        .map_err(|error| AuthError::Invalid(error.to_string()))?;
    match (select_profile(config, requested), provider) {
        (Ok(profile), Some(provider)) if provider != profile.provider_kind.trim() => {
            // With no id, a new profile and a change of the provider of
            // the only one read the same.
            if requested.is_none() {
                return Err(AuthError::OtherProvider {
                    profile: profile.id,
                    provider: profile.provider_kind,
                    requested: provider,
                });
            }
            Ok(Account {
                profile_id: profile.id,
                provider,
            })
        }
        (Ok(profile), _) => Ok(Account::of(&profile)),
        (Err(AuthError::UnknownProfile { .. } | AuthError::NoProfile), Some(provider)) => {
            let id = requested.unwrap_or(constants::profile::DEFAULT_PROFILE_ID);
            if let Some(problem) = profile_id_problem(id) {
                return Err(AuthError::Invalid(problem));
            }
            Ok(Account {
                profile_id: id.to_string(),
                provider,
            })
        }
        (Err(error), _) => Err(error),
    }
}

/// The sign-ins in the store that are for no profile of `config`: an
/// onboarding signed in, and did not write the profile yet.
fn pending_sign_ins(stored: &[String], config: &VaporConfig) -> Vec<Account> {
    let profiles = resolve_profiles(config);
    stored
        .iter()
        .filter_map(|name| secret_key_parts(name))
        .filter(|(profile_id, provider, item)| {
            *item == vapor_daemon::profiles::TOKEN
                && needs_sign_in(provider)
                && !profiles.iter().any(|profile| profile.id == *profile_id)
        })
        .map(|(profile_id, provider, _)| Account {
            profile_id: profile_id.to_string(),
            provider: provider.to_string(),
        })
        .collect()
}

/// The sign-ins in the store for a profile of `config` and another
/// provider than its own: each waits for the change of the provider.
fn switching_sign_ins(stored: &[String], config: &VaporConfig) -> Vec<Account> {
    let profiles = resolve_profiles(config);
    stored
        .iter()
        .filter_map(|name| secret_key_parts(name))
        .filter(|(profile_id, provider, item)| {
            *item == vapor_daemon::profiles::TOKEN
                && needs_sign_in(provider)
                && profiles.iter().any(|profile| {
                    profile.id == *profile_id && profile.provider_kind.trim() != *provider
                })
        })
        .map(|(profile_id, provider, _)| Account {
            profile_id: profile_id.to_string(),
            provider: provider.to_string(),
        })
        .collect()
}

/// The provider that an onboarding signed in to for `profile_id`, when
/// the profile does not exist yet.
pub fn pending_provider(
    store: &dyn SecretStore,
    config: &VaporConfig,
    profile_id: &str,
) -> Result<Option<String>, AuthError> {
    Ok(pending_sign_ins(&stored_names(store)?, config)
        .into_iter()
        .find(|account| account.profile_id == profile_id)
        .map(|account| account.provider))
}

/// What `vapor auth logout --json` did. Each sign-in of the profile is
/// gone either way; `removed` says whether there was one.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedOut {
    pub profile_id: String,
    pub removed: bool,
}

/// Whose account a profile is signed in to. No log has it, and no file has the
/// address.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountReport {
    pub profile_id: String,
    pub provider: String,
    /// `null` when the provider does not say.
    pub email: Option<String>,
    /// The picture of the account, a file on this device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<PathBuf>,
}

impl AccountReport {
    pub fn render_text(&self) -> String {
        let provider = constants::provider::display_name(&self.provider);
        match &self.email {
            Some(email) => format!(
                "Profile {} is signed in to {provider} as {email}.",
                self.profile_id
            ),
            None if !needs_sign_in(&self.provider) => format!(
                "{provider} has no account, so profile {} needs no sign-in to it.",
                self.profile_id
            ),
            None => format!(
                "Profile {} is signed in to {provider}, which does not say whose account it is.",
                self.profile_id
            ),
        }
    }
}

/// The profile that `vapor auth account` is about: one that exists, or,
/// when no profile has the id, the sign-in that waits for it. With no
/// profile at all, an id is one that a sign-in can be for. With
/// `provider`, the account of that provider, as [`target`] takes it: a
/// sign-in that waits for the change of the provider of a profile has
/// an account too. A sign-in of one of the `removals` waits for no
/// profile. `no_store` is why the host has no store, when it has none.
pub fn account_target(
    store: &dyn SecretStore,
    no_store: Option<&str>,
    config: &VaporConfig,
    removals: &[RemovalOrder],
    requested: Option<&str>,
    provider: Option<&str>,
) -> Result<Account, AuthError> {
    let error = match select_profile(config, requested) {
        // An account is read and never made, so with no id the only
        // profile is the one that is meant.
        Ok(profile) => return target(config, Some(&profile.id), provider),
        Err(error @ (AuthError::UnknownProfile { .. } | AuthError::NoProfile)) => error,
        Err(error) => return Err(error),
    };
    if let Some(reason) = no_store {
        return Err(AuthError::Store(SecretStoreError::Unavailable(
            reason.to_string(),
        )));
    }
    let id = requested.unwrap_or(constants::profile::DEFAULT_PROFILE_ID);
    let waiting = pending_sign_ins(&stored_names(store)?, config)
        .into_iter()
        .filter(|account| {
            !removals
                .iter()
                .any(|removal| removal.profile_id == account.profile_id)
        })
        .find(|account| {
            account.profile_id == id && provider.is_none_or(|provider| account.provider == provider)
        });
    match (waiting, error) {
        (Some(account), _) => Ok(account),
        (None, AuthError::NoProfile) => Err(AuthError::NotSignedIn(None)),
        (None, AuthError::UnknownProfile { requested, known }) if known.is_empty() => {
            Err(AuthError::NotSignedIn(Some(requested)))
        }
        (None, error) => Err(error),
    }
}

/// `vapor auth account`. A provider with no sign-in has no account, and
/// nothing is asked. The picture of the account stays in `state_directory`. One
/// that cannot be kept, or that did not come, takes nothing away, and one that
/// comes after another sign-in is not kept.
pub fn account_report(
    account: Account,
    state_directory: &Path,
    ask: &mut Ask<'_>,
) -> Result<AccountReport, CloudRefusal> {
    if !needs_sign_in(&account.provider) {
        return Ok(AccountReport {
            profile_id: account.profile_id,
            provider: account.provider,
            email: None,
            picture: None,
        });
    }
    // With no mark no picture is kept, and the address comes all the same.
    let mark = account_picture::begin_a_look(state_directory, &account.profile_id).ok();
    let answer = ask(&CloudRequest {
        provider: account.provider.clone(),
        profile_id: account.profile_id.clone(),
        look: CloudLook::Account,
    });
    match answer {
        CloudAnswer::Account { email, picture } => {
            let id = &account.profile_id;
            let kept = picture.zip(mark.as_ref()).and_then(|(picture, mark)| {
                account_picture::keep(state_directory, id, mark, &picture).ok()?
            });
            let is_current = mark.is_some_and(|mark| mark.is_current(state_directory, id));
            let picture = kept
                .or_else(|| account_picture::of(state_directory, id))
                .filter(|_| is_current);
            Ok(AccountReport {
                picture,
                profile_id: account.profile_id,
                provider: account.provider,
                email,
            })
        }
        other => Err(not_the_answer(other)),
    }
}

/// The profile id a sign-out acts on. It is [`select_profile`], with
/// one more case: a sign-in that is for no profile yet goes too. Its id
/// can be given, and an install with no profile needs none.
pub fn logout_target(
    store: &dyn SecretStore,
    config: &VaporConfig,
    requested: Option<&str>,
) -> Result<String, AuthError> {
    let error = match select_profile(config, requested) {
        Ok(profile) => return Ok(profile.id),
        Err(error @ (AuthError::UnknownProfile { .. } | AuthError::NoProfile)) => error,
        Err(error) => return Err(error),
    };
    let pending = pending_sign_ins(&stored_names(store)?, config);
    match requested {
        Some(id) if pending.iter().any(|account| account.profile_id == id) => Ok(id.to_string()),
        Some(_) => Err(error),
        None => match pending.as_slice() {
            [] => Ok(constants::profile::DEFAULT_PROFILE_ID.to_string()),
            [only] => Ok(only.profile_id.clone()),
            several => Err(AuthError::AmbiguousProfile(
                several
                    .iter()
                    .map(|account| account.profile_id.clone())
                    .collect(),
            )),
        },
    }
}

/// Whether the provider needs a sign-in, for `login` to refuse early
/// instead of storing a credential nothing reads.
fn require_sign_in(account: &Account) -> Result<(), AuthError> {
    if needs_sign_in(&account.provider) {
        Ok(())
    } else {
        Err(AuthError::NoSignIn {
            profile: account.profile_id.clone(),
            provider: account.provider.clone(),
        })
    }
}

/// A sign-in that is not stored yet: its token, and the browser that
/// waits for the page that says how it ended. A drop tells the browser
/// that the sign-in did not complete.
pub struct NewSignIn {
    token: String,
    browser: WaitingBrowser,
}

impl NewSignIn {
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Tells the browser that the sign-in is stored.
    pub fn stored(self) {
        self.browser.signed_in();
    }
}

/// A token that came with no browser.
impl From<String> for NewSignIn {
    fn from(token: String) -> Self {
        Self {
            token,
            browser: WaitingBrowser(None),
        }
    }
}

/// Signs in for `account` with what `sign_in` gets: the browser
/// sign-in, or a read of stdin. The store is asked first, so a store
/// that cannot take the sign-in now says why before the browser opens
/// or a token is read. The write refuses it all the same when the store
/// changed in the meantime, and `watch` refuses it when the profile was
/// removed. The browser hears that it is signed in when the store holds
/// the sign-in. The picture of the account of before goes; when it cannot, the
/// caller gets the line to show.
pub fn login_with(
    store: &dyn SecretStore,
    account: &Account,
    watch: &SignInWatch,
    sign_in: impl FnOnce() -> Result<NewSignIn, Refusal>,
) -> Result<Option<String>, Refusal> {
    store
        .ready_for_write()
        .map_err(|error| refused(&account.profile_id, error))?;
    let sign_in = sign_in()?;
    let stored = key(&account.profile_id, &account.provider);
    let state_directory = watch.state_directory();
    let ((), left) = without_the_picture(state_directory, &account.profile_id, || {
        watch.keep(
            || {
                store
                    .set(&stored, sign_in.token())
                    .map_err(|error| refused(&account.profile_id, error))
            },
            || match store.delete(&stored) {
                Ok(()) | Err(SecretStoreError::NotFound(_)) => Ok(()),
                Err(error) => Err(AuthError::Store(error)),
            },
        )
    })?;
    sign_in.stored();
    Ok(left)
}

/// Runs `change`, which changes the sign-in of the profile. The picture of the
/// account goes before it, for a command that is stopped right after it, and
/// again after it, for a look that began with the sign-in of before. Gives the
/// line of [`forget_the_picture`] too.
pub fn without_the_picture<T, E>(
    state_directory: &Path,
    profile_id: &str,
    change: impl FnOnce() -> Result<T, E>,
) -> Result<(T, Option<String>), E> {
    let _ = forget_the_picture(state_directory, profile_id);
    let changed = change()?;
    Ok((changed, forget_the_picture(state_directory, profile_id)))
}

/// The picture of the account goes with the sign-in. The next `vapor auth
/// account` brings the one of a new sign-in. Gives the line to show when it can
/// not go.
pub fn forget_the_picture(state_directory: &Path, profile_id: &str) -> Option<String> {
    let forgotten = account_picture::forget(state_directory, profile_id);
    forgotten
        .err()
        .map(|error| format!("the picture of the account can be left on this device: {error}"))
}

fn refused(profile_id: &str, error: SecretStoreError) -> AuthError {
    match error {
        SecretStoreError::Unavailable(reason) => AuthError::CannotStoreNow {
            profile: profile_id.to_string(),
            reason,
        },
        SecretStoreError::Backend(reason) => AuthError::CannotStore {
            profile: profile_id.to_string(),
            reason: reason.to_string(),
        },
        error => AuthError::Store(error),
    }
}

/// Whether a sign-in is stored for this account. The store is asked for
/// names only; no secret is read.
pub fn signed_in(store: &dyn SecretStore, account: &Account) -> Result<bool, AuthError> {
    Ok(stored_names(store)?.contains(&key(&account.profile_id, &account.provider)))
}

/// Refuses the change of the provider of `profile_id` to `provider`
/// while no sign-in waits for it, when the provider has one. Without
/// the sign-in the profile would wait for a cloud that it cannot open,
/// and the sign-in of the provider before would be gone. `no_store` is
/// why the host has no store, when it has none.
pub fn require_switch_sign_in(
    store: &dyn SecretStore,
    no_store: Option<&str>,
    profile_id: &str,
    provider: &str,
) -> Result<(), Refusal> {
    if !needs_sign_in(provider) {
        return Ok(());
    }
    if let Some(reason) = no_store {
        return Err(Refusal {
            code: codes::REFUSAL_STORE_UNAVAILABLE,
            message: format!("this host keeps no sign-in: {reason}"),
        });
    }
    let account = Account {
        profile_id: profile_id.to_string(),
        provider: provider.to_string(),
    };
    if signed_in(store, &account)? {
        return Ok(());
    }
    Err(Refusal {
        code: constants::folders::REFUSAL_SIGN_IN_REQUIRED,
        message: format!(
            "profile '{profile_id}' has no sign-in to {} yet; sign in first: vapor auth \
             login --profile {profile_id} --provider {provider}",
            constants::provider::display_name(provider)
        ),
    })
}

/// Removes the sign-in of `before`, the provider that a `set` replaced:
/// it is of no use to the profile now. The configuration is read again,
/// because another command can have given the profile that provider back
/// since. The change is written by then, so what stops the removal
/// fails nothing: the caller gets the line to show. `no_store` is why
/// the host has no store, when it has none.
pub fn forget_the_provider_before(
    store: &dyn SecretStore,
    no_store: Option<&str>,
    config: &VaporConfig,
    profile_id: &str,
    before: &str,
) -> Option<String> {
    // A profile that is gone took its sign-ins with it.
    let has_another = select_profile(config, Some(profile_id))
        .is_ok_and(|profile| profile.provider_kind.trim() != before);
    if !needs_sign_in(before) || !has_another {
        return None;
    }
    let reason = match no_store {
        Some(reason) => reason.to_string(),
        None => logout_from(store, profile_id, Some(before))
            .err()?
            .to_string(),
    };
    Some(format!(
        "the sign-in of profile {profile_id} to {} can be left in the secret store: {reason}; \
         remove it with: vapor auth logout --profile {profile_id} --provider {before}",
        constants::provider::display_name(before)
    ))
}

/// Removes the sign-ins a profile id holds for every provider but
/// `keep`: what a sign-in made before the profile existed leaves behind
/// when the profile is then written for another provider. The profile is
/// written by then, so a store that does not answer fails nothing: the
/// caller gets the line to show.
pub fn forget_other_providers(
    store: &dyn SecretStore,
    state_directory: &Path,
    profile_id: &str,
    keep: &str,
) -> Option<String> {
    let forget = || -> Result<(), SecretStoreError> {
        let stored = store.list()?;
        for provider in constants::provider::ALL {
            let name = key(profile_id, provider);
            if *provider == keep || !stored.contains(&name) {
                continue;
            }
            match store.delete(&name) {
                Ok(()) | Err(SecretStoreError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    };
    let left = forget().err().map(|error| {
        format!("A sign-in to another provider can be left in the secret store: {error}")
    });
    // The picture is of the sign-in that stays, when the provider has one.
    let picture = (!needs_sign_in(keep))
        .then(|| forget_the_picture(state_directory, profile_id))
        .flatten();
    left.or(picture)
}

/// The names the store holds. The store answers this from the items'
/// attributes: no secret is read, so no keychain dialog opens.
fn stored_names(store: &dyn SecretStore) -> Result<Vec<String>, AuthError> {
    Ok(store.list()?)
}

/// Removes the credentials the profile holds: the one of `provider`,
/// or with `None` the one of every provider, so a profile that switched
/// providers leaves nothing behind and a sign-in that waits for a
/// change of the provider goes too. Returns whether anything was
/// removed. A credential that is there and cannot be removed is an
/// error, never "was not signed in".
pub fn logout_from(
    store: &dyn SecretStore,
    profile_id: &str,
    provider: Option<&str>,
) -> Result<bool, AuthError> {
    let stored = stored_names(store)?;
    let mut removed = false;
    for kind in constants::provider::ALL {
        if provider.is_some_and(|provider| provider != *kind) {
            continue;
        }
        let name = key(profile_id, kind);
        if !stored.contains(&name) {
            continue;
        }
        match store.delete(&name) {
            Ok(()) | Err(SecretStoreError::NotFound(_)) => removed = true,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(removed)
}

/// Whether a sign-out of `profile_id` from `provider`, or from each one,
/// takes the sign-in that the profile syncs with: not one that waits for
/// a change of the provider, and not one of a profile that needs none.
pub fn is_the_sign_in_in_use(
    config: &VaporConfig,
    profile_id: &str,
    provider: Option<&str>,
) -> bool {
    resolve_profiles(config).iter().any(|profile| {
        let current = profile.provider_kind.trim();
        profile.id == profile_id
            && needs_sign_in(current)
            && provider.is_none_or(|provider| provider == current)
    })
}

/// One profile's sign-in state; never the token itself.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatusEntry {
    pub profile_id: String,
    pub provider: String,
    /// One of `constants::auth::STATE_*`.
    pub state: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatusReport {
    pub profiles: Vec<AuthStatusEntry>,
    /// The sign-ins that are for no profile yet. An onboarding that
    /// stopped after its sign-in goes on from here.
    pub pending: Vec<Account>,
    /// The sign-ins for a profile and another provider than its own:
    /// each waits for the change of the provider.
    pub switching: Vec<Account>,
    /// Why this host keeps no sign-in, when it has no secret store. No
    /// sign-in can be made here until that is fixed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// The sign-in state of `profile`, or of every profile when `None`.
/// A sign-in of one of the `removals` waits for no profile: it goes when
/// the removal ends.
pub fn status_from(
    store: &dyn SecretStore,
    config: &VaporConfig,
    removals: &[RemovalOrder],
    profile: Option<&str>,
) -> Result<AuthStatusReport, AuthError> {
    // Whether a credential is stored, and never the credential: the
    // store is asked for names only.
    let stored = stored_names(store)?;
    let mut pending = pending_sign_ins(&stored, config);
    pending.retain(|account| {
        !removals
            .iter()
            .any(|removal| removal.profile_id == account.profile_id)
    });
    let mut switching = switching_sign_ins(&stored, config);
    let profiles = match profile {
        Some(id) => {
            pending.retain(|account| account.profile_id == id);
            switching.retain(|account| account.profile_id == id);
            match select_profile(config, Some(id)) {
                Ok(profile) => vec![profile],
                Err(AuthError::UnknownProfile { .. }) if !pending.is_empty() => Vec::new(),
                Err(error) => return Err(error),
            }
        }
        None => resolve_profiles(config),
    };
    let entries = profiles
        .into_iter()
        .map(|profile| {
            let state = if !needs_sign_in(&profile.provider_kind) {
                constants::auth::STATE_NOT_NEEDED
            } else if stored.contains(&key(&profile.id, &profile.provider_kind)) {
                constants::auth::STATE_SIGNED_IN
            } else {
                constants::auth::STATE_SIGNED_OUT
            };
            AuthStatusEntry {
                profile_id: profile.id,
                provider: profile.provider_kind,
                state,
            }
        })
        .collect();
    Ok(AuthStatusReport {
        profiles: entries,
        pending,
        switching,
        problem: None,
    })
}

/// The command that uses a sign-in which waits for the change of the
/// provider of its profile.
fn switch_command(account: &Account) -> String {
    format!(
        "vapor profiles set {} --provider {} --cloud <folder>",
        account.profile_id, account.provider
    )
}

/// What `vapor auth login` says once the sign-in is stored.
pub fn render_login(config: &VaporConfig, account: &Account) -> String {
    let said = format!(
        "Signed profile {} in to {}.",
        account.profile_id,
        constants::provider::display_name(&account.provider)
    );
    match select_profile(config, Some(&account.profile_id)) {
        Ok(profile) if profile.provider_kind.trim() != account.provider => format!(
            "{said} It still syncs with {}; change that with: {}",
            constants::provider::display_name(profile.provider_kind.trim()),
            switch_command(account)
        ),
        _ => said,
    }
}

/// What `vapor auth logout` says: about the sign-in to `provider`, or
/// about every one of the profile.
pub fn render_logout(profile_id: &str, provider: Option<&str>, removed: bool) -> String {
    match (removed, provider.map(constants::provider::display_name)) {
        (true, None) => format!("Signed profile {profile_id} out."),
        (true, Some(provider)) => format!("Signed profile {profile_id} out of {provider}."),
        (false, None) => format!("Profile {profile_id} was not signed in."),
        (false, Some(provider)) => {
            format!("Profile {profile_id} was not signed in to {provider}.")
        }
    }
}

pub fn render_status(report: &AuthStatusReport) -> String {
    if report.profiles.is_empty() && report.pending.is_empty() {
        return "No sync profile yet, and no sign-in. Set Vapor up with: vapor init".to_string();
    }
    let name = constants::provider::display_name;
    let profiles = report.profiles.iter().map(|entry| {
        let provider = name(&entry.provider);
        format!("{} ({provider}): {}", entry.profile_id, entry.state)
    });
    let pending = report.pending.iter().map(|account| {
        format!(
            "{} ({}): {}, for a profile that does not exist yet",
            account.profile_id,
            name(&account.provider),
            constants::auth::STATE_SIGNED_IN
        )
    });
    let switching = report.switching.iter().map(|account| {
        format!(
            "{} ({}): {}, for the change of the provider: {}",
            account.profile_id,
            name(&account.provider),
            constants::auth::STATE_SIGNED_IN,
            switch_command(account)
        )
    });
    profiles
        .chain(pending)
        .chain(switching)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Production constructor for the native secret store (the login
/// keychain on macOS, the Secret Service or the command shim on
/// Linux). When the host has no usable store it falls back to the
/// in-process [`InMemorySecretStore`] and returns why, so the caller
/// can warn the user with the way out.
pub fn build_native_store() -> (Box<dyn SecretStore>, Option<String>) {
    match vapor_platform::open_store(vapor_platform::SecretAccess::Interactive) {
        Ok(store) => (store, None),
        Err(error) => (
            Box::new(InMemorySecretStore::new()),
            Some(error.to_string()),
        ),
    }
}

/// Interactive OAuth-PKCE login for Google Drive: a loopback
/// redirect listener plus the system browser. Blocking by design: the
/// CLI waits for the consent hop. Returns the stored-token JSON that
/// goes into the secret store, with the browser that waits for its page.
pub fn run_gdrive_pkce_flow() -> Result<NewSignIn, Refusal> {
    use vapor_providers::gdrive::oauth;

    let oauth::ClientCredentials {
        client_id,
        client_secret,
        ..
    } = oauth::client_credentials().ok_or_else(|| Refusal {
        code: codes::REFUSAL_PROVIDER_UNAVAILABLE,
        message: oauth::no_client(),
    })?;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|error| {
        not_signed_in(format!(
            "cannot bind the loopback redirect listener: {error}"
        ))
    })?;
    let port = listener
        .local_addr()
        .map_err(|error| not_signed_in(format!("cannot resolve listener address: {error}")))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}");

    let verifier = oauth::generate_code_verifier();
    let challenge = oauth::code_challenge(&verifier);
    let state = oauth::generate_state();
    let url = oauth::authorization_url(&client_id, &redirect_uri, &challenge, &state);

    eprintln!("Open this URL in your browser to authorize Vapor:");
    eprintln!("  {url}");
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(&url).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(&url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    let wait = std::time::Duration::from_secs(
        vapor_shared::constants::provider::BROWSER_SIGN_IN_TIMEOUT_SECONDS,
    );
    eprintln!(
        "Waiting up to {} minutes for the authorization redirect on {redirect_uri} ...",
        wait.as_secs() / 60
    );
    let redirect = wait_for_redirect(&listener, &state, std::time::Instant::now() + wait);
    let (code, browser) = match redirect {
        Ok(redirect) => redirect,
        Err(RedirectError::TimedOut) => {
            // The consent page is still open in the browser. Whoever
            // signs in on it now is told to start again, by a process
            // that outlives this one.
            drop(listener);
            leave_expired_page(port);
            return Err(RedirectError::TimedOut.into());
        }
        Err(error) => return Err(error.into()),
    };

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let tokens = oauth::exchange_code(
        &vapor_providers::http::NativeHttpTransport::default(),
        &client_id,
        client_secret.as_deref(),
        &code,
        &verifier,
        &redirect_uri,
        now_ms,
    )
    .map_err(not_signed_in)?;
    Ok(NewSignIn {
        token: serde_json::to_string(&tokens).map_err(not_signed_in)?,
        browser,
    })
}

/// Why a wait for the redirect of the provider ended with no code.
#[derive(Debug, Eq, PartialEq)]
enum RedirectError {
    TimedOut,
    Denied(String),
    Listener(String),
}

impl fmt::Display for RedirectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimedOut => write!(
                f,
                "timed out waiting for the authorization redirect; run `vapor auth login` again"
            ),
            // The code of the provider for a person who says no.
            Self::Denied(error) if error == "access_denied" => {
                write!(f, "you gave Vapor no access in the browser")
            }
            Self::Denied(error) => write!(f, "the sign-in page answered `{error}`"),
            Self::Listener(error) => write!(f, "redirect listener failed: {error}"),
        }
    }
}

impl From<RedirectError> for Refusal {
    fn from(error: RedirectError) -> Self {
        Self {
            code: match &error {
                RedirectError::TimedOut => codes::REFUSAL_TIMED_OUT,
                RedirectError::Denied(_) => codes::REFUSAL_DENIED,
                RedirectError::Listener(_) => codes::REFUSAL_SIGN_IN_FAILED,
            },
            message: error.to_string(),
        }
    }
}

/// The browser that brought the code of a sign-in and waits for its
/// page, if there is one. A drop is each end but a stored sign-in: the
/// provider refused the code, or the store refused the token.
struct WaitingBrowser(Option<std::net::TcpStream>);

impl WaitingBrowser {
    fn signed_in(mut self) {
        self.answer(SignInPage::SignedIn);
    }

    /// A browser that went away is no error of the sign-in.
    fn answer(&mut self, page: SignInPage) {
        if let Some(stream) = self.0.take() {
            let _ = write_redirect_response(&stream, page);
        }
    }
}

impl Drop for WaitingBrowser {
    fn drop(&mut self) {
        self.answer(SignInPage::Failed);
    }
}

/// Waits on the loopback listener for the redirect that carries our
/// `state` and a code, until `deadline`. The browser that brought it
/// gets its page later, when the sign-in has ended.
///
/// A stray or speculative connection (a browser preconnect, a local
/// probe) must not use up the wait and end the sign-in, so each
/// connection has its own read timeout, and a request whose `state` is
/// not ours is answered and ignored.
fn wait_for_redirect(
    listener: &std::net::TcpListener,
    state: &str,
    deadline: std::time::Instant,
) -> Result<(String, WaitingBrowser), RedirectError> {
    listener
        .set_nonblocking(true)
        .map_err(|error| RedirectError::Listener(error.to_string()))?;
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(RedirectError::TimedOut);
        }
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
            Err(error) => return Err(RedirectError::Listener(error.to_string())),
        };
        // An accepted connection can inherit the listener's mode.
        let _ = stream.set_nonblocking(false);
        // A connection that sends nothing (or times out) is a stray probe;
        // discard it and keep waiting for the real redirect.
        let request_line = read_request_line(&stream);
        if request_line.trim().is_empty() {
            continue;
        }
        // GET /?code=...&state=... HTTP/1.1
        let query = request_line
            .split_whitespace()
            .nth(1)
            .and_then(|path| path.split('?').nth(1))
            .unwrap_or("");
        if query_param(query, "state").as_deref() != Some(state) {
            let _ = write_redirect_response(&stream, SignInPage::Unknown);
            continue;
        }
        if let Some(error) = query_param(query, "error") {
            let _ = write_redirect_response(&stream, SignInPage::Failed);
            let code = vapor_providers::gdrive::oauth::shown_error_code(&error);
            return Err(RedirectError::Denied(code.to_string()));
        }
        // Google authorization codes contain '/' ("4/0A..."), which arrives
        // percent-encoded; decode before exchange (re-encoding a still-
        // encoded value yields invalid_grant).
        if let Some(code) = query_param(query, "code").filter(|code| !code.is_empty()) {
            return Ok((code, WaitingBrowser(Some(stream))));
        }
    }
}

/// Starts a process that answers on the redirect port of a sign-in
/// that timed out. Nothing depends on it: when it cannot start, the
/// browser gets a refused connection, as before.
fn leave_expired_page(port: u16) {
    let Ok(vapor) = std::env::current_exe() else {
        return;
    };
    let _ = std::process::Command::new(vapor)
        .args(["auth", "expired", "--port", &port.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// `vapor auth expired`: answers every request on the loopback `port`
/// with the page of an expired sign-in, until `until`. The command
/// that timed out starts it and exits.
pub fn serve_expired_page(port: u16, until: std::time::Instant) -> Result<(), String> {
    // The command that started this one may still hold the port.
    let bind_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let listener = loop {
        match std::net::TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => break listener,
            Err(error) if std::time::Instant::now() >= bind_deadline => {
                return Err(format!("cannot bind 127.0.0.1:{port}: {error}"));
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    };
    answer_with_expired_page(&listener, until).map_err(|error| error.to_string())
}

fn answer_with_expired_page(
    listener: &std::net::TcpListener,
    until: std::time::Instant,
) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    while std::time::Instant::now() < until {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(250));
                continue;
            }
            Err(error) => return Err(error),
        };
        let _ = stream.set_nonblocking(false);
        // The request is read before the answer goes out: a browser
        // shows an answer that comes before its request as an error.
        let _ = read_request_line(&stream);
        let _ = write_redirect_response(&stream, SignInPage::TooLate);
    }
    Ok(())
}

/// Reads a request on the redirect address to the end of its headers
/// and returns its first line: 8 KiB at most, and twelve seconds at
/// most, ten and the last read. One connection at a time is served, so
/// a client that sends a byte now and then, or a line with no end, must
/// not hold the listener or grow the line.
fn read_request_line(stream: &std::net::TcpStream) -> String {
    use std::io::Read;
    const MOST_BYTES: usize = 8 * 1024;
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut request: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 512];
    let mut reader = stream;
    while request.len() < MOST_BYTES
        && !request.windows(4).any(|bytes| bytes == b"\r\n\r\n")
        && std::time::Instant::now() < end
    {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => request.extend_from_slice(&chunk[..read]),
        }
    }
    let line = match request.iter().position(|byte| *byte == b'\n') {
        Some(end_of_line) => &request[..end_of_line],
        None => &request[..],
    };
    String::from_utf8_lossy(line).into_owned()
}

/// Returns the percent-decoded value of `key` from a URL query string.
fn query_param(query: &str, key: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, _)| *name == key)
        .map(|(_, value)| percent_decode(value))
}

/// Answers the redirect connection with a page and ends it.
/// A close with a part of the request unread resets the connection, and
/// the browser shows an error in place of the page. So only this side
/// ends, and the rest of the request is read and dropped until the
/// browser ends its side, for two seconds at most.
fn write_redirect_response(
    mut stream: &std::net::TcpStream,
    page: SignInPage,
) -> std::io::Result<()> {
    use std::io::{Read, Write};
    const ONE_SECOND: std::time::Duration = std::time::Duration::from_secs(1);
    let body = page.html();
    let answer = format!(
        "HTTP/1.1 200 OK\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        sign_in_page::HEADERS,
        body.len(),
        body
    );
    // A program that reads nothing, or little by little, must not hold the
    // sign-in.
    stream.set_write_timeout(Some(ONE_SECOND))?;
    let end = std::time::Instant::now() + 2 * ONE_SECOND;
    let mut left = answer.as_bytes();
    while !left.is_empty() {
        let written = stream.write(left)?;
        if written == 0 || std::time::Instant::now() >= end {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        left = &left[written..];
    }
    // Before the end of this side: macOS takes no option of a socket
    // whose two sides have ended.
    stream.set_read_timeout(Some(ONE_SECOND))?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let end = std::time::Instant::now() + ONE_SECOND;
    let mut rest = [0u8; 4096];
    while std::time::Instant::now() < end && stream.read(&mut rest)? > 0 {}
    Ok(())
}

/// Decodes `application/x-www-form-urlencoded` query values (`%XX` and
/// `+`). An incomplete/invalid escape is passed through literally.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hi = (bytes[index + 1] as char).to_digit(16);
                let lo = (bytes[index + 2] as char).to_digit(16);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push((hi * 16 + lo) as u8);
                    index += 3;
                    continue;
                }
                out.push(b'%');
                index += 1;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The id of the first profile.
    const FIRST: &str = constants::profile::DEFAULT_PROFILE_ID;

    pub fn account(profile_id: &str, provider: &str) -> Account {
        Account {
            profile_id: profile_id.to_string(),
            provider: provider.to_string(),
        }
    }

    /// Puts a sign-in into the store.
    pub fn signed_in_as(store: &dyn SecretStore, account: &Account, token: &str) {
        let name = token_name(&account.profile_id, &account.provider);
        store.set(&name, token).expect("stored");
    }

    /// A sign-in whose browser waits, and the page that it gets in the
    /// end.
    pub fn sign_in_of_a_browser(token: &str) -> (NewSignIn, std::thread::JoinHandle<String>) {
        let (listener, address) = loopback();
        let page = std::thread::spawn(move || {
            request(address, "GET /?code=4%2F0Aabc&state=ours HTTP/1.1")
        });
        (redirected(&listener, token), page)
    }

    /// The sign-in of the redirect that comes to `listener`.
    fn redirected(listener: &std::net::TcpListener, token: &str) -> NewSignIn {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let Ok((_, browser)) = wait_for_redirect(listener, "ours", deadline) else {
            panic!("the redirect did not come");
        };
        NewSignIn {
            token: token.to_string(),
            browser,
        }
    }

    /// A store that answers and refuses the write.
    pub struct Refusing(pub InMemorySecretStore);

    impl SecretStore for Refusing {
        fn get(&self, name: &str) -> Result<String, SecretStoreError> {
            self.0.get(name)
        }
        fn set(&self, _: &str, _: &str) -> Result<(), SecretStoreError> {
            Err(SecretStoreError::Backend("remove the item first".into()))
        }
        fn delete(&self, name: &str) -> Result<(), SecretStoreError> {
            self.0.delete(name)
        }
        fn list(&self) -> Result<Vec<String>, SecretStoreError> {
            self.0.list()
        }
    }

    fn loopback() -> (std::net::TcpListener, std::net::SocketAddr) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        (listener, address)
    }

    /// Sends a request as a browser does and returns the whole answer.
    /// The headers are long: cookies belong to a host and not to a
    /// port, so those of every local web server come along. After a
    /// reset a browser shows an error, so the connection must end well.
    fn request(address: std::net::SocketAddr, line: &str) -> String {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(address).expect("connect");
        let cookies = "c".repeat(16 * 1024);
        stream
            .write_all(format!("{line}\r\nHost: {address}\r\nCookie: {cookies}\r\n\r\n").as_bytes())
            .expect("send");
        let mut answer = String::new();
        stream
            .read_to_string(&mut answer)
            .expect("the whole answer, with no reset");
        let (head, body) = answer.split_once("\r\n\r\n").expect("a head");
        let length = format!("Content-Length: {}", body.len());
        assert!(head.lines().any(|line| line == length), "{head}");
        answer
    }

    #[test]
    fn a_request_line_on_the_redirect_address_is_read_up_to_a_bound() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        let line_of = |sent: Vec<u8>| {
            let mut client = std::net::TcpStream::connect(address).expect("connect");
            client.write_all(&sent).expect("send");
            let (server, _) = listener.accept().expect("accept");
            // The client stays open: the read ends by itself.
            let line = read_request_line(&server);
            drop(client);
            line
        };
        assert_eq!(
            line_of(b"GET /?code=abc&state=s HTTP/1.1\r\nHost: x\r\n\r\n".to_vec()).trim(),
            "GET /?code=abc&state=s HTTP/1.1"
        );
        // A line with no end stops at the bound, with the client still
        // connected and silent.
        let endless = line_of(vec![b'a'; 64 * 1024]);
        assert!(endless.len() <= 8 * 1024 + 512, "{}", endless.len());
    }

    #[test]
    fn a_client_that_never_stops_sending_does_not_hold_the_redirect_address() {
        use std::io::Write;
        let (listener, address) = loopback();
        let mut client = std::net::TcpStream::connect(address).expect("connect");
        let (server, _) = listener.accept().expect("accept");
        std::thread::spawn(move || while client.write_all(&[b'a'; 4096]).is_ok() {});

        let (ended, end) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = read_request_line(&server);
            let _ = write_redirect_response(&server, SignInPage::SignedIn);
            let _ = ended.send(());
        });

        end.recv_timeout(std::time::Duration::from_secs(60))
            .expect("the answer ends with the client still sending");
    }

    #[test]
    fn the_redirect_wait_takes_the_code_with_our_state_and_ignores_the_rest() {
        let (listener, address) = loopback();
        let browser = std::thread::spawn(move || {
            // A probe that sends nothing, a request with a state that
            // is not ours, then the redirect.
            drop(std::net::TcpStream::connect(address).expect("probe"));
            let stranger = request(address, "GET /?code=stolen&state=other HTTP/1.1");
            let ours = request(address, "GET /?code=4%2F0Aabc&state=ours HTTP/1.1");
            (stranger, ours)
        });
        let code = wait_for_redirect(
            &listener,
            "ours",
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        )
        .map(|(code, _)| code);
        assert_eq!(code, Ok("4/0Aabc".to_string()));
        let (stranger, ours) = browser.join().expect("browser");
        assert!(stranger.contains("belongs to no sign-in"), "{stranger}");
        // Nothing made a sign-in of the code, as when the provider
        // refuses it.
        assert!(ours.contains("That didn’t work"), "{ours}");
    }

    #[test]
    fn a_browser_that_went_away_takes_nothing_from_the_sign_in() {
        use std::io::Write;
        let (listener, address) = loopback();
        let mut browser = std::net::TcpStream::connect(address).expect("connect");
        browser
            .write_all(b"GET /?code=abc&state=ours HTTP/1.1\r\n\r\n")
            .expect("send");
        let sign_in = redirected(&listener, "ya29.test");
        drop(browser);

        let store = InMemorySecretStore::new();
        let temp = tempfile::TempDir::new().expect("temp");
        let work = account("work", "gdrive");
        login_with(&store, &work, &watch_in(&temp), || Ok(sign_in)).expect("login");
        assert!(signed_in(&store, &work).expect("store"));
    }

    #[test]
    fn a_refused_consent_ends_the_wait_and_a_deadline_that_passed_is_a_timeout() {
        let (listener, address) = loopback();
        let browser = std::thread::spawn(move || {
            request(address, "GET /?error=access_denied&state=ours HTTP/1.1")
        });
        let denied = wait_for_redirect(
            &listener,
            "ours",
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        )
        .map(|(code, _)| code);
        assert_eq!(
            denied,
            Err(RedirectError::Denied("access_denied".to_string()))
        );
        let page = browser.join().expect("browser");
        assert!(page.contains("That didn’t work"), "{page}");

        // Any program of this device can send a request to the address.
        let browser = std::thread::spawn(move || {
            request(address, "GET /?error=%1B%5B2JCall+us&state=ours HTTP/1.1")
        });
        let odd = wait_for_redirect(
            &listener,
            "ours",
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        )
        .map(|(code, _)| code);
        assert_eq!(odd, Err(RedirectError::Denied("unknown error".to_string())));
        let page = browser.join().expect("browser");
        assert!(
            page.contains("That didn’t work") && !page.contains("Call us"),
            "{page}"
        );

        let timed_out =
            wait_for_redirect(&listener, "ours", std::time::Instant::now()).map(|(code, _)| code);
        assert_eq!(timed_out, Err(RedirectError::TimedOut));
        // A surface offers another try after one, and not after a no.
        assert_eq!(
            [
                Refusal::from(RedirectError::Denied("access_denied".to_string())).code,
                Refusal::from(RedirectError::TimedOut).code,
            ],
            ["sign-in-denied", "sign-in-timed-out"]
        );
        // The app shows these words under its button.
        assert_eq!(
            ["access_denied", "admin_policy_enforced"]
                .map(|code| RedirectError::Denied(code.to_string()).to_string()),
            [
                "you gave Vapor no access in the browser",
                "the sign-in page answered `admin_policy_enforced`",
            ]
        );
        assert!(
            RedirectError::TimedOut
                .to_string()
                .contains("run `vapor auth login` again")
        );
    }

    #[test]
    fn a_late_redirect_gets_the_page_of_an_expired_sign_in() {
        let (listener, address) = loopback();
        let server = std::thread::spawn(move || {
            answer_with_expired_page(
                &listener,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
            )
        });
        let late = request(address, "GET /?code=late&state=ours HTTP/1.1");
        assert!(late.starts_with("HTTP/1.1 200 OK"), "{late}");
        assert!(late.contains("That took too long"), "{late}");
        drop(server);
    }

    #[test]
    fn percent_decode_restores_reserved_characters_in_auth_codes() {
        // A Google authorization code arrives percent-encoded.
        assert_eq!(percent_decode("4%2F0Axyz"), "4/0Axyz");
        assert_eq!(percent_decode("a+b%20c"), "a b c");
        // Malformed escapes pass through literally.
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    fn config_with(profiles: &[(&str, &str)]) -> VaporConfig {
        VaporConfig {
            profiles: profiles
                .iter()
                .map(|(id, provider)| vapor_shared::config::ProfileConfig {
                    id: id.to_string(),
                    provider: Some(provider.to_string()),
                    local_root: Some(format!("/tmp/vapor-auth-test/{id}")),
                    cloud_root: Some(format!("/{id}")),
                    ..Default::default()
                })
                .collect(),
            ..VaporConfig::default()
        }
    }

    /// The implicit profile: the two top-level roots, set.
    fn configured_default() -> VaporConfig {
        VaporConfig {
            local_root: Some("/tmp/vapor-auth-test/local".to_string()),
            cloud_root: Some("/tmp/vapor-auth-test/cloud".to_string()),
            ..VaporConfig::default()
        }
    }

    /// A sign-out waits for the daemon only when it takes the sign-in
    /// that the profile syncs with.
    #[test]
    fn a_sign_in_that_waits_for_another_provider_is_not_the_one_in_use() {
        let config = config_with(&[("drive", "gdrive"), ("disk", "filesystem")]);
        assert!(is_the_sign_in_in_use(&config, "drive", None));
        assert!(is_the_sign_in_in_use(&config, "drive", Some("gdrive")));
        assert!(!is_the_sign_in_in_use(&config, "drive", Some("another")));
        assert!(!is_the_sign_in_in_use(&config, "disk", None));
        assert!(!is_the_sign_in_in_use(&config, "disk", Some("gdrive")));
        assert!(!is_the_sign_in_in_use(&config, "nobody", None));
    }

    #[test]
    fn the_only_profile_is_selected_without_a_flag() {
        let config = configured_default();
        let profile = select_profile(&config, None).expect("single profile");
        assert_eq!(profile.id, FIRST);
    }

    #[test]
    fn an_install_with_no_profile_is_told_how_to_add_one() {
        let error = select_profile(&VaporConfig::default(), None).expect_err("no profile");
        assert!(matches!(error, AuthError::NoProfile));
        assert!(error.to_string().contains("vapor init"));
    }

    /// What a sign-in for a profile that does not exist is stored
    /// under, and what is refused, with the code that a surface reads.
    #[test]
    fn a_sign_in_before_its_profile_names_the_provider() {
        let target = |config: &VaporConfig, profile, provider| {
            login_target(config, profile, provider).map_err(|error| {
                let refusal = Refusal::from(error);
                assert_eq!(refusal.code, codes::REFUSAL_INVALID_REQUEST);
                refusal.message
            })
        };
        let none = VaporConfig::default();
        assert_eq!(
            target(&none, None, Some("gdrive")),
            Ok(account(FIRST, "gdrive"))
        );
        assert_eq!(
            target(&none, Some("photos"), Some("gdrive")),
            Ok(account("photos", "gdrive"))
        );

        // Next to a profile, the new one is named.
        let one = config_with(&[("work", "gdrive")]);
        assert_eq!(target(&one, None, None), Ok(account("work", "gdrive")));
        assert_eq!(
            target(&one, Some("photos"), Some("gdrive")),
            Ok(account("photos", "gdrive"))
        );
        let other = config_with(&[("work", "filesystem")]);
        // A profile that is named takes a sign-in for another provider:
        // it waits for the change of the provider.
        assert_eq!(
            target(&other, Some("work"), Some("gdrive")),
            Ok(account("work", "gdrive"))
        );

        for (config, profile, provider, says) in [
            (&none, None, None, "--provider"),
            (&none, Some("photos"), None, "no profile 'photos'"),
            (&none, None, Some("filesystem"), "needs no sign-in"),
            (&none, None, Some("dropbox"), "unknown provider"),
            (&none, Some("Not An Id"), Some("gdrive"), "not a profile id"),
            // With no id, the command cannot tell a new profile from a
            // change of the provider, and says how to give each one.
            (&other, None, Some("gdrive"), "--profile <new id>"),
            (&other, None, Some("gdrive"), "--profile work"),
            (&one, Some("work"), Some("filesystem"), "needs no sign-in"),
        ] {
            let refused = target(config, profile, provider).expect_err(says);
            assert!(refused.contains(says), "{refused}");
        }
    }

    /// A sign-in for another provider of a profile that exists waits
    /// for the change of the provider: the status shows it, and the
    /// profile keeps the state of its own sign-in.
    #[test]
    fn a_sign_in_for_another_provider_of_a_profile_waits_for_the_change() {
        let store = InMemorySecretStore::new();
        let config = config_with(&[("work", "filesystem"), ("home", "gdrive")]);
        signed_in_as(&store, &account("work", "gdrive"), "ya29.test");

        let report = status_from(&store, &config, &[], None).expect("status");
        assert_eq!(report.switching, [account("work", "gdrive")]);
        assert!(report.pending.is_empty(), "{report:?}");
        assert_eq!(report.profiles[0].state, constants::auth::STATE_NOT_NEEDED);
        assert_eq!(report.profiles[1].state, constants::auth::STATE_SIGNED_OUT);
        let text = render_status(&report);
        assert!(
            text.contains("vapor profiles set work --provider gdrive --cloud <folder>"),
            "{text}"
        );
        let home = status_from(&store, &config, &[], Some("home")).expect("status");
        assert!(home.switching.is_empty(), "{home:?}");
        let work = status_from(&store, &config, &[], Some("work")).expect("status");
        assert_eq!(work.switching, report.switching);

        // The account of the sign-in that waits, and of the profile.
        let found =
            |profile, provider| account_target(&store, None, &config, &[], profile, provider);
        assert_eq!(
            found(Some("work"), Some("gdrive")).expect("waits"),
            account("work", "gdrive")
        );
        assert_eq!(
            found(Some("work"), None).expect("the profile"),
            account("work", "filesystem")
        );
        let refused = found(None, Some("gdrive")).expect_err("two profiles");
        assert!(
            matches!(refused, AuthError::AmbiguousProfile(_)),
            "{refused}"
        );

        // Once the profile has the provider, the sign-in is its own.
        let switched = config_with(&[("work", "gdrive"), ("home", "gdrive")]);
        let report = status_from(&store, &switched, &[], None).expect("status");
        assert!(report.switching.is_empty(), "{report:?}");
        assert_eq!(report.profiles[0].state, constants::auth::STATE_SIGNED_IN);
    }

    /// The change of the provider needs the sign-in first, and a host
    /// that keeps none says why. A provider with no sign-in needs none.
    #[test]
    fn a_change_of_the_provider_needs_its_sign_in_first() {
        let store = InMemorySecretStore::new();
        let refused = require_switch_sign_in(&store, None, "work", "gdrive").expect_err("none");
        assert_eq!(refused.code, constants::folders::REFUSAL_SIGN_IN_REQUIRED);
        assert!(
            refused
                .message
                .contains("vapor auth login --profile work --provider gdrive"),
            "{}",
            refused.message
        );
        signed_in_as(&store, &account("work", "gdrive"), "ya29.test");
        require_switch_sign_in(&store, None, "work", "gdrive").expect("signed in");
        let refused = require_switch_sign_in(&store, Some("no keychain"), "work", "gdrive")
            .expect_err("no store");
        assert_eq!(refused.code, codes::REFUSAL_STORE_UNAVAILABLE);
        let locked = Locked;
        let refused = require_switch_sign_in(&locked, None, "work", "gdrive").expect_err("locked");
        assert_eq!(refused.code, codes::REFUSAL_STORE_UNAVAILABLE);
        require_switch_sign_in(&locked, Some("no keychain"), "work", "filesystem")
            .expect("a folder on a disk needs no sign-in");
    }

    /// A store that does not answer, as a locked keychain.
    struct Locked;

    impl SecretStore for Locked {
        fn get(&self, _name: &str) -> Result<String, SecretStoreError> {
            Err(SecretStoreError::Unavailable(
                "the keychain is locked".into(),
            ))
        }
        fn set(&self, _name: &str, _value: &str) -> Result<(), SecretStoreError> {
            Err(SecretStoreError::Unavailable(
                "the keychain is locked".into(),
            ))
        }
        fn delete(&self, _name: &str) -> Result<(), SecretStoreError> {
            Err(SecretStoreError::Unavailable(
                "the keychain is locked".into(),
            ))
        }
        fn list(&self) -> Result<Vec<String>, SecretStoreError> {
            Err(SecretStoreError::Unavailable(
                "the keychain is locked".into(),
            ))
        }
    }

    #[test]
    fn a_sign_in_before_its_profile_shows_until_the_profile_exists() {
        let store = InMemorySecretStore::new();
        signed_in_as(&store, &account(FIRST, "gdrive"), "ya29.test");
        store.set("device", "not a sign-in").expect("set");

        let none = VaporConfig::default();
        let report = status_from(&store, &none, &[], None).expect("status");
        assert_eq!(
            serde_json::to_string(&report).expect("json"),
            format!(
                r#"{{"profiles":[],"pending":[{{"profileId":"{FIRST}","provider":"gdrive"}}],"switching":[]}}"#
            )
        );
        assert!(
            render_status(&report).contains("does not exist yet"),
            "{}",
            render_status(&report)
        );
        assert_eq!(
            pending_provider(&store, &none, FIRST).expect("store"),
            Some("gdrive".to_string())
        );
        assert_eq!(
            pending_provider(&store, &none, "photos").expect("store"),
            None
        );
        // One id alone can be asked for, with a profile or with none.
        let one = status_from(&store, &none, &[], Some(FIRST)).expect("status");
        assert_eq!(one.pending, report.pending);
        assert!(status_from(&store, &none, &[], Some("photos")).is_err());

        // The removal of a profile with this id is not over: the sign-in
        // is the one of that profile, and nothing goes on from it.
        let leaving = [RemovalOrder {
            profile_id: FIRST.to_string(),
            ..RemovalOrder::default()
        }];
        let report = status_from(&store, &none, &leaving, None).expect("status");
        assert!(report.pending.is_empty(), "{report:?}");
        assert!(status_from(&store, &none, &leaving, Some(FIRST)).is_err());

        let written = config_with(&[(FIRST, "gdrive")]);
        let report = status_from(&store, &written, &[], None).expect("status");
        assert!(report.pending.is_empty(), "{report:?}");
        assert_eq!(report.profiles[0].state, constants::auth::STATE_SIGNED_IN);
    }

    #[test]
    fn a_sign_out_removes_a_sign_in_that_is_for_no_profile_yet() {
        let store = InMemorySecretStore::new();
        let (first, photos) = (account(FIRST, "gdrive"), account("photos", "gdrive"));
        let none = VaporConfig::default();
        assert_eq!(
            logout_target(&store, &none, None).expect("nothing is signed in"),
            FIRST
        );
        signed_in_as(&store, &photos, "ya29.test");
        let target = logout_target(&store, &none, None).expect("the only one");
        assert_eq!(target, "photos");

        signed_in_as(&store, &first, "ya29.test");
        assert!(matches!(
            logout_target(&store, &none, None),
            Err(AuthError::AmbiguousProfile(ref ids)) if ids.len() == 2
        ));
        // With a profile it is the profile that is signed out, and the
        // other one has to be named.
        let config = config_with(&[("work", "gdrive")]);
        assert_eq!(logout_target(&store, &config, None).expect("work"), "work");
        let target = logout_target(&store, &config, Some("photos")).expect("photos");
        assert!(logout_from(&store, &target, None).expect("logout"));
        assert!(!signed_in(&store, &photos).expect("signed out"));
        assert!(signed_in(&store, &first).expect("kept"));
        assert!(matches!(
            logout_target(&store, &config, Some("photos")),
            Err(AuthError::UnknownProfile { .. })
        ));
    }

    #[test]
    fn a_profile_keeps_only_the_sign_in_of_its_provider() {
        let store = InMemorySecretStore::new();
        for provider in constants::provider::ALL {
            signed_in_as(&store, &account(FIRST, provider), "ya29.test");
        }
        let state = tempfile::TempDir::new().expect("temp");
        let state = state.path();
        keep_a_picture(state, FIRST);
        let forget = |keep| forget_other_providers(&store, state, FIRST, keep);
        assert_eq!(forget(constants::provider::GDRIVE), None);
        assert!(account_picture::of(state, FIRST).is_some());
        let kept = |provider| signed_in(&store, &account(FIRST, provider)).expect("store");
        assert!(kept(constants::provider::GDRIVE));
        assert!(!kept(constants::provider::FILESYSTEM));
        // A provider with no account has no picture of one.
        assert_eq!(forget(constants::provider::FILESYSTEM), None);
        assert_eq!(account_picture::of(state, FIRST), None);
    }

    fn keep_a_picture(state: &Path, profile_id: &str) {
        let mark = account_picture::begin_a_look(state, profile_id).expect("a mark");
        let picture = account_picture::keep(state, profile_id, &mark, b"\xff\xd8\xff a");
        assert!(picture.expect("keep").is_some());
    }

    #[test]
    fn a_change_of_the_sign_in_leaves_no_picture_of_the_account_before() {
        let state = tempfile::TempDir::new().expect("temp");
        let state = state.path();
        keep_a_picture(state, "work");
        let (look, left) = without_the_picture(state, "work", || {
            // The command can be stopped from here on.
            assert_eq!(account_picture::of(state, "work"), None);
            // A look begins with the sign-in of before.
            account_picture::begin_a_look(state, "work")
        })
        .expect("a change");
        assert_eq!(left, None);
        let late = account_picture::keep(state, "work", &look, b"\xff\xd8\xff a");
        assert_eq!(late.expect("keep"), None);
        assert_eq!(account_picture::of(state, "work"), None);
    }

    #[test]
    fn a_change_of_the_provider_forgets_the_sign_in_before_and_says_when_it_cannot() {
        let store = InMemorySecretStore::new();
        let drive = account("work", "gdrive");
        signed_in_as(&store, &drive, "ya29.test");
        let on = |provider| config_with(&[("work", provider)]);
        let forget = |no_store, config: &VaporConfig, before| {
            forget_the_provider_before(&store, no_store, config, "work", before)
        };

        // Another command gave the profile the provider back, or
        // removed the profile.
        assert_eq!(forget(None, &on("gdrive"), "gdrive"), None);
        assert_eq!(forget(None, &VaporConfig::default(), "gdrive"), None);
        assert!(signed_in(&store, &drive).expect("store"));

        let note = forget(Some("no keychain"), &on("filesystem"), "gdrive").expect("a note");
        for part in [
            "no keychain",
            "vapor auth logout --profile work --provider gdrive",
        ] {
            assert!(note.contains(part), "{note}");
        }
        assert_eq!(
            forget(Some("no keychain"), &on("gdrive"), "filesystem"),
            None,
            "a folder on a disk has no sign-in"
        );

        assert_eq!(forget(None, &on("filesystem"), "gdrive"), None);
        assert!(!signed_in(&store, &drive).expect("store"));
    }

    #[test]
    fn the_texts_of_a_sign_in_and_a_sign_out_name_the_provider() {
        let config = config_with(&[("work", "filesystem")]);
        let said = render_login(&config, &account("work", "gdrive"));
        for part in [
            "still syncs with Filesystem",
            "vapor profiles set work --provider gdrive --cloud <folder>",
        ] {
            assert!(said.contains(part), "{said}");
        }
        for config in [config_with(&[("work", "gdrive")]), VaporConfig::default()] {
            assert_eq!(
                render_login(&config, &account("work", "gdrive")),
                "Signed profile work in to Google Drive."
            );
        }
        assert_eq!(
            render_logout("work", Some("gdrive"), false),
            "Profile work was not signed in to Google Drive."
        );
    }

    #[test]
    fn several_profiles_need_an_explicit_profile() {
        let config = config_with(&[("work", "gdrive"), ("home", "gdrive")]);
        let error = select_profile(&config, None).expect_err("ambiguous");
        assert!(matches!(error, AuthError::AmbiguousProfile(ref ids) if ids.len() == 2));
        let error = select_profile(&config, Some("play")).expect_err("unknown");
        assert!(matches!(error, AuthError::UnknownProfile { .. }));
        assert_eq!(
            select_profile(&config, Some("home")).expect("named").id,
            "home"
        );
    }

    #[test]
    fn status_json_shape_is_locked() {
        let mut report = AuthStatusReport {
            profiles: vec![AuthStatusEntry {
                profile_id: "work".into(),
                provider: "gdrive".into(),
                state: constants::auth::STATE_SIGNED_IN,
            }],
            pending: vec![account("photos", "gdrive")],
            switching: vec![account("home", "gdrive")],
            problem: None,
        };
        let fields = concat!(
            r#""profiles":[{"profileId":"work","provider":"gdrive","state":"signed-in"}],"#,
            r#""pending":[{"profileId":"photos","provider":"gdrive"}],"#,
            r#""switching":[{"profileId":"home","provider":"gdrive"}]"#
        );
        let shape = |report: &AuthStatusReport| serde_json::to_string(report).expect("serialize");
        assert_eq!(shape(&report), format!("{{{fields}}}"));
        report.problem = Some("this host keeps no sign-in".into());
        assert_eq!(
            shape(&report),
            format!(r#"{{{fields},"problem":"this host keeps no sign-in"}}"#)
        );
    }

    #[test]
    fn login_uses_the_profile_provider_and_status_reports_it() {
        let store = InMemorySecretStore::new();
        let config = config_with(&[("work", "gdrive"), ("local", "filesystem")]);
        let work = login_target(&config, Some("work"), None).expect("work");
        signed_in_as(&store, &work, "ya29.work");

        let report = status_from(&store, &config, &[], None).expect("status");
        let states: Vec<_> = report
            .profiles
            .iter()
            .map(|entry| {
                (
                    entry.profile_id.as_str(),
                    entry.provider.as_str(),
                    entry.state,
                )
            })
            .collect();
        assert_eq!(
            states,
            vec![
                ("work", "gdrive", constants::auth::STATE_SIGNED_IN),
                ("local", "filesystem", constants::auth::STATE_NOT_NEEDED),
            ]
        );
    }

    /// A sign-in for `work`, which `vapor.json` names.
    fn watch_in(temp: &tempfile::TempDir) -> SignInWatch {
        let config_path = temp.path().join("vapor.json");
        std::fs::write(&config_path, r#"{"profiles": [{"id": "work"}]}"#).expect("config");
        SignInWatch::begin(&temp.path().join("state"), &config_path, "work", true).expect("watch")
    }

    #[test]
    fn a_sign_in_whose_profile_was_removed_meanwhile_is_not_kept() {
        let temp = tempfile::TempDir::new().expect("temp");
        let store = InMemorySecretStore::new();
        let (sign_in, page) = sign_in_of_a_browser("ya29.late");
        let work = account("work", "gdrive");
        let refused = login_with(&store, &work, &watch_in(&temp), || {
            std::fs::write(temp.path().join("vapor.json"), "{}").expect("removed");
            Ok(sign_in)
        })
        .expect_err("the profile is gone");
        let page = page.join().expect("browser");
        assert!(page.contains("That didn’t work"), "{page}");
        assert_eq!(refused.code, codes::REFUSAL_SIGN_IN_FAILED);
        assert!(refused.message.contains("was removed"), "{refused:?}");
        assert!(store.list().expect("names").is_empty());
    }

    #[test]
    fn a_store_that_cannot_take_the_sign_in_says_so_before_the_token() {
        let temp = tempfile::TempDir::new().expect("temp");
        let watch = watch_in(&temp);
        let store = InMemorySecretStore::new();
        let work = account("work", "gdrive");
        signed_in_as(&store, &work, "ya29.before");
        store.refuse_writes(Some("the login keychain is locked"));

        let refused = login_with(&store, &work, &watch, || {
            panic!("no browser opens and no token is read")
        })
        .expect_err("the store refuses");
        assert_eq!(refused.code, codes::REFUSAL_STORE_UNAVAILABLE);
        assert_eq!(
            refused.message,
            "the sign-in of profile 'work' cannot be stored now: the login keychain is locked"
        );
        assert_eq!(
            store.get(&token_name("work", "gdrive")).expect("kept"),
            "ya29.before",
            "the sign-in that was stored stays"
        );

        store.refuse_writes(None);
        keep_a_picture(watch.state_directory(), "work");
        let (sign_in, page) = sign_in_of_a_browser("ya29.after");
        let note = login_with(&store, &work, &watch, || Ok(sign_in)).expect("login");
        assert_eq!(note, None);
        assert_eq!(
            account_picture::of(watch.state_directory(), "work"),
            None,
            "the picture of the account before"
        );
        let page = page.join().expect("browser");
        assert!(page.contains("You’re signed in"), "{page}");
        assert_eq!(
            store.get(&token_name("work", "gdrive")).expect("stored"),
            "ya29.after"
        );
    }

    /// One sentence with the reason of the store, the browser hears of
    /// it, and the sign-in that the store holds stays.
    #[test]
    fn a_refused_write_is_one_sentence_with_the_reason_of_the_store() {
        let store = Refusing(InMemorySecretStore::new());
        let work = account("work", "gdrive");
        signed_in_as(&store.0, &work, "ya29.before");

        let temp = tempfile::TempDir::new().expect("temp");
        let (sign_in, page) = sign_in_of_a_browser("ya29.after");
        let refused = login_with(&store, &work, &watch_in(&temp), || Ok(sign_in))
            .expect_err("the store refuses");
        let page = page.join().expect("browser");
        assert!(page.contains("That didn’t work"), "{page}");
        assert_eq!(refused.code, codes::REFUSAL_STORE_FAILED);
        assert_eq!(
            refused.message,
            "the sign-in of profile 'work' cannot be stored: remove the item first"
        );
        assert_eq!(
            store.get(&token_name("work", "gdrive")).expect("kept"),
            "ya29.before"
        );
    }

    #[test]
    fn a_profile_of_a_provider_without_an_account_refuses_login() {
        let error = login_target(&configured_default(), None, None)
            .expect_err("filesystem needs no sign-in");
        assert!(matches!(error, AuthError::NoSignIn { .. }));
    }

    #[test]
    fn logout_removes_every_credential_of_the_profile_only() {
        let store = InMemorySecretStore::new();
        let config = config_with(&[("work", "gdrive"), ("home", "gdrive")]);
        for id in ["work", "home"] {
            signed_in_as(&store, &account(id, "gdrive"), "token");
        }
        assert!(logout_from(&store, "work", None).expect("logout"));
        assert!(!logout_from(&store, "work", None).expect("second logout"));

        let report = status_from(&store, &config, &[], None).expect("status");
        let signed_in: Vec<_> = report
            .profiles
            .iter()
            .filter(|entry| entry.state == constants::auth::STATE_SIGNED_IN)
            .map(|entry| entry.profile_id.as_str())
            .collect();
        assert_eq!(signed_in, vec!["home"]);
    }

    /// A sign-out with a provider removes the sign-in of that provider
    /// alone: a setup that is cancelled takes back the sign-in that it
    /// made, and the profile stays signed in to its own provider.
    #[test]
    fn a_sign_out_of_one_provider_keeps_the_other_sign_in() {
        let store = InMemorySecretStore::new();
        let (own, waits) = (account("work", "gdrive"), account("work", "filesystem"));
        signed_in_as(&store, &own, "ya29.own");
        signed_in_as(&store, &waits, "a sign-in that no provider reads");
        assert!(logout_from(&store, "work", Some("filesystem")).expect("logout"));
        assert!(!signed_in(&store, &waits).expect("gone"));
        assert!(signed_in(&store, &own).expect("kept"));
        assert!(!logout_from(&store, "work", Some("filesystem")).expect("none left"));

        // With no provider, the sign-in that waits goes too.
        signed_in_as(&store, &waits, "a sign-in that no provider reads");
        assert!(logout_from(&store, "work", None).expect("logout"));
        assert!(store.list().expect("names").is_empty());
    }

    /// A store that holds credentials and refuses to give or remove
    /// them, the way a keychain does when it would have to ask.
    struct Guarded {
        inner: InMemorySecretStore,
        refuse_delete: bool,
    }

    impl SecretStore for Guarded {
        fn get(&self, name: &str) -> Result<String, SecretStoreError> {
            panic!("the secret {name} was read; status and logout ask for names only")
        }
        fn set(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
            self.inner.set(name, value)
        }
        fn delete(&self, name: &str) -> Result<(), SecretStoreError> {
            if self.refuse_delete {
                return Err(SecretStoreError::Backend("the keychain refused".into()));
            }
            self.inner.delete(name)
        }
        fn list(&self) -> Result<Vec<String>, SecretStoreError> {
            self.inner.list()
        }
    }

    #[test]
    fn status_and_logout_never_read_a_secret_and_a_refused_logout_is_an_error() {
        let config = config_with(&[("work", "gdrive")]);
        let mut store = Guarded {
            inner: InMemorySecretStore::new(),
            refuse_delete: true,
        };
        signed_in_as(&store, &account("work", "gdrive"), "ya29.test");

        let report = status_from(&store, &config, &[], None).expect("status");
        assert_eq!(report.profiles[0].state, constants::auth::STATE_SIGNED_IN);

        // The credential is there and cannot be removed: that is not
        // "was not signed in".
        let refused = logout_from(&store, "work", None).expect_err("the store refused");
        assert!(refused.to_string().contains("refused"), "{refused}");
        store.refuse_delete = false;
        assert!(logout_from(&store, "work", None).expect("logout"));
        let report = status_from(&store, &config, &[], None).expect("status");
        assert_eq!(report.profiles[0].state, constants::auth::STATE_SIGNED_OUT);
    }

    #[test]
    fn status_never_carries_the_token() {
        let store = InMemorySecretStore::new();
        let config = config_with(&[("work", "gdrive")]);
        signed_in_as(&store, &account("work", "gdrive"), "ya29.secret-value");
        let report = status_from(&store, &config, &[], None).expect("status");
        let json = serde_json::to_string(&report).expect("serialize");
        assert!(!json.contains("ya29"), "{json}");
    }

    /// The shape of `vapor auth account --json`.
    #[test]
    fn the_account_of_a_profile_has_the_address_that_the_provider_gives() {
        let work = || account("work", "gdrive");
        for (email, text) in [
            (Some("a@example.test"), "as a@example.test."),
            (None, "does not say whose account"),
        ] {
            let email = email.map(str::to_string);
            let state = tempfile::TempDir::new().expect("temp");
            let report = account_report(work(), state.path(), &mut |request| {
                assert_eq!(request.look, CloudLook::Account);
                assert_eq!(request.profile_id, "work");
                CloudAnswer::Account {
                    email: email.clone(),
                    picture: None,
                }
            })
            .expect("an account");
            assert_eq!(
                serde_json::to_value(&report).expect("json"),
                serde_json::json!({
                    "profileId": "work", "provider": "gdrive", "email": email,
                })
            );
            assert!(report.render_text().contains(text));
        }
        let refusal = CloudRefusal::new(constants::folders::REFUSAL_SIGN_IN_REQUIRED, "expired");
        let state = tempfile::TempDir::new().expect("temp");
        let refused = account_report(work(), state.path(), &mut |_| {
            CloudAnswer::Refused(refusal.clone())
        });
        assert_eq!(refused, Err(refusal));

        // The picture stays on this device, also when the next answer has none.
        for picture in [Some(b"\xff\xd8\xff a".to_vec()), None] {
            let report = account_report(work(), state.path(), &mut |_| CloudAnswer::Account {
                email: None,
                picture: picture.clone(),
            })
            .expect("an account");
            let file = report.picture.expect("a picture");
            assert_eq!(std::fs::read(file).expect("read"), b"\xff\xd8\xff a");
        }

        // Another account signs in while the cloud answers for this one.
        let report = account_report(work(), state.path(), &mut |_| {
            forget_the_picture(state.path(), "work");
            keep_a_picture(state.path(), "work");
            CloudAnswer::Account {
                email: None,
                picture: Some(b"\xff\xd8\xff b".to_vec()),
            }
        });
        assert_eq!(report.expect("an account").picture, None);
        let kept = account_picture::of(state.path(), "work").expect("the new one");
        assert_eq!(std::fs::read(kept).expect("read"), b"\xff\xd8\xff a");

        // A folder on a disk has no account, and nobody is asked.
        let home = account("home", "filesystem");
        let report = account_report(home, state.path(), &mut |request| {
            panic!("a provider with no account was asked: {request:?}")
        })
        .expect("no account");
        assert_eq!(
            serde_json::to_value(&report).expect("json"),
            serde_json::json!({ "profileId": "home", "provider": "filesystem", "email": null })
        );
        assert!(report.render_text().contains("has no account"));
    }

    /// A profile that exists comes first. With none, the sign-in that
    /// waits for the id, but not one whose profile is being removed.
    #[test]
    fn the_account_is_of_the_profile_or_of_the_sign_in_that_waits_for_it() {
        let store = InMemorySecretStore::new();
        signed_in_as(&store, &account(FIRST, "gdrive"), "ya29.test");
        let none = VaporConfig::default();
        let home = config_with(&[("home", "filesystem")]);

        let found = |config, removals: &[RemovalOrder], profile| {
            account_target(&store, None, config, removals, profile, None)
        };
        assert_eq!(
            found(&none, &[], None).expect("waits"),
            account(FIRST, "gdrive")
        );
        assert_eq!(
            found(&home, &[], None).expect("exists"),
            account("home", "filesystem")
        );
        assert_eq!(
            found(&home, &[], Some(FIRST)).expect("waits"),
            account(FIRST, "gdrive")
        );
        assert_eq!(
            account_target(&store, None, &home, &[], None, Some("gdrive")).expect("the only one"),
            account("home", "gdrive")
        );
        let leaving = [RemovalOrder {
            profile_id: FIRST.to_string(),
            ..RemovalOrder::default()
        }];
        let refused = found(&none, &leaving, None).expect_err("removed");
        assert_eq!(
            Refusal::from(refused).code,
            constants::folders::REFUSAL_SIGN_IN_REQUIRED
        );
        // Next to other profiles an unknown id is a mistake. With no
        // profile at all it is one that a sign-in can be for.
        let refused = found(&home, &[], Some("photos")).expect_err("no such profile");
        assert_eq!(Refusal::from(refused).code, codes::REFUSAL_INVALID_REQUEST);
        let refused = Refusal::from(found(&none, &[], Some("photos")).expect_err("no sign-in"));
        assert_eq!(refused.code, constants::folders::REFUSAL_SIGN_IN_REQUIRED);
        assert!(
            refused
                .message
                .contains("vapor auth login --profile photos --provider"),
            "{}",
            refused.message
        );

        // A host with no store cannot say what waits.
        let refused = account_target(&store, Some("no keychain"), &none, &[], None, None)
            .expect_err("no store");
        let refused = Refusal::from(refused);
        assert_eq!(refused.code, codes::REFUSAL_STORE_UNAVAILABLE);
        assert!(
            refused.message.contains("no keychain"),
            "{}",
            refused.message
        );
        assert_eq!(
            account_target(&store, Some("no keychain"), &home, &[], None, None).expect("exists"),
            account("home", "filesystem")
        );
    }
}
