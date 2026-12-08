//! The signed-in session: restored from disk at launch, created from a device-code sign-in, switched between
//! profiles. Crunchyroll rotates the refresh token on every sign-in, so the new one is saved each time.

use anyhow::{Context, Result};
use crunchyroll_rs::auth::{DeviceIdentifier, SessionToken};
use crunchyroll_rs::error::ErrorKind;
use crunchyroll_rs::profile::Profile;
use crunchyroll_rs::{Crunchyroll, Locale};

use crate::platform::Platform;
use crate::store::{Saved, Store};

pub struct Session {
    pub crunchy: Crunchyroll,
    platform: Platform,
    locale: Locale,
    store: Store,
    saved: Saved,
}

/// How the app introduces itself: as an Android TV, like the credentials crunchyroll-rs signs in with.
pub fn device_identifier(saved: &Saved) -> DeviceIdentifier {
    DeviceIdentifier {
        device_id: saved.device_id.clone(),
        device_type: "ANDROIDTV".to_string(),
        device_name: Some("LG webOS TV".to_string()),
    }
}

/// Whether the token in use is a new one worth saving (never an empty one in place of a saved one).
fn token_changed(saved: Option<&str>, current: Option<&str>) -> bool {
    matches!(current, Some(current) if !current.is_empty() && Some(current) != saved)
}

/// Whether a sign-in error is Crunchyroll refusing the token, so that signing in again is the only way on. Anything
/// else (no network, a TLS failure from a wrong clock, a timeout, a 5xx, Cloudflare, an answer that didn't parse)
/// says nothing about the token: treating it as signed out would send a working session to the sign-in screen.
pub fn refused(kind: &ErrorKind) -> bool {
    match kind {
        ErrorKind::Authentication => true,
        // invalid_grant and the like come back as 400/401 (403 can be Cloudflare: that's ErrorKind::Block)
        ErrorKind::Request { status: Some(status) } => matches!(status.as_u16(), 400 | 401 | 403),
        _ => false,
    }
}

impl Session {
    /// The session saved last time, or `None` when there's none (or it no longer works).
    pub async fn restore(store: Store, platform: Platform, locale: Locale) -> Result<Option<Session>> {
        let saved = store.try_load().context("reading the saved session")?;
        let Some(refresh_token) = saved.refresh_token.clone() else {
            return Ok(None);
        };
        let device = device_identifier(&saved);
        let builder = platform.builder().locale(locale.clone());
        let login = match saved.profile_id.clone() {
            Some(profile_id) => builder.login_with_refresh_token_profile_id(refresh_token, profile_id, device).await,
            None => builder.login_with_refresh_token(refresh_token, device).await,
        };
        match login {
            Ok(crunchy) => {
                let mut session = Session { crunchy, platform, locale, store, saved };
                session.persist().await?;
                Ok(Some(session))
            }
            Err(error) => {
                let refused = refused(error.kind());
                let error = anyhow::Error::from(error);
                if crate::platform::is_inactive_client(&error) {
                    return Err(error.context("the app credentials were switched off"));
                }
                if refused {
                    // expired or revoked: sign in again
                    return Ok(None);
                }
                // not an answer about the token (no network, the clock, Crunchyroll down): the session stays saved
                Err(error.context("checking the saved session"))
            }
        }
    }

    /// After the code was entered (see [`crate::auth`]).
    pub async fn from_refresh_token(
        store: Store,
        platform: Platform,
        locale: Locale,
        refresh_token: String,
    ) -> Result<Session> {
        let mut saved = store.try_load().context("reading the saved session")?;
        let crunchy = platform
            .builder()
            .locale(locale.clone())
            .login_with_refresh_token(refresh_token, device_identifier(&saved))
            .await
            .context("signing in with the new token")?;
        saved.profile_id = None;
        let mut session = Session { crunchy, platform, locale, store, saved };
        session.persist().await?;
        Ok(session)
    }

    /// The device identity to sign in with, the same one a restored session will use.
    pub fn device_for(store: &Store) -> Result<DeviceIdentifier> {
        let saved = store.try_load().context("reading the saved session")?;
        // keep the device id from the first launch: tokens are bound to it
        store.save(&saved).context("saving the device id")?;
        Ok(device_identifier(&saved))
    }

    pub async fn profiles(&self) -> Result<Vec<Profile>> {
        Ok(self.crunchy.profiles().await?.profiles)
    }

    /// Continues as this profile (its watch history, list and languages).
    pub async fn select_profile(&mut self, profile_id: &str) -> Result<()> {
        let refresh_token = self.refresh_token().await.context("no refresh token")?;
        self.crunchy = self
            .platform
            .builder()
            .locale(self.locale.clone())
            .login_with_refresh_token_profile_id(refresh_token, profile_id.to_string(), device_identifier(&self.saved))
            .await
            .context("switching profile")?;
        self.saved.profile_id = Some(profile_id.to_string());
        self.persist().await
    }

    pub fn profile_id(&self) -> Option<&str> {
        self.saved.profile_id.as_deref()
    }

    pub fn sign_out(self) -> Result<()> {
        let saved = Saved { device_id: self.saved.device_id.clone(), ..Default::default() };
        self.store.save(&saved).context("forgetting the session")
    }

    async fn refresh_token(&self) -> Option<String> {
        match self.crunchy.session_token().await {
            SessionToken::RefreshToken(token) => Some(token),
            _ => None,
        }
    }

    /// Saves the refresh token if it changed since it was saved: renewing the access token while the app runs
    /// (crunchyroll-rs does it by itself every few minutes) hands back a new refresh token, and a session that only
    /// saved the one it started with could find it refused at the next launch. Whether it saved.
    pub async fn save_rotated_token(&mut self) -> Result<bool> {
        let current = self.refresh_token().await;
        if !token_changed(self.saved.refresh_token.as_deref(), current.as_deref()) {
            return Ok(false);
        }
        self.saved.refresh_token = current;
        self.store.save(&self.saved).context("saving the renewed session")?;
        Ok(true)
    }

    /// Saves the current (rotated) refresh token.
    pub async fn persist(&mut self) -> Result<()> {
        if let Some(token) = self.refresh_token().await {
            self.saved.refresh_token = Some(token);
        }
        self.store.save(&self.saved).context("saving the session")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    #[test]
    fn a_renewed_token_is_saved_and_nothing_else_is() {
        assert!(token_changed(Some("old"), Some("new")), "renewed while the app ran");
        assert!(token_changed(None, Some("new")));
        assert!(!token_changed(Some("same"), Some("same")), "no write every tick");
        assert!(!token_changed(Some("old"), None), "a session without one doesn't erase the saved one");
        assert!(!token_changed(Some("old"), Some("")), "nor does an empty one");
    }

    #[test]
    fn only_a_refused_token_means_signing_in_again() {
        // Crunchyroll saying no to the token
        assert!(refused(&ErrorKind::Authentication));
        assert!(refused(&ErrorKind::Request { status: Some(StatusCode::BAD_REQUEST) }));
        assert!(refused(&ErrorKind::Request { status: Some(StatusCode::UNAUTHORIZED) }));
        // no answer about the token: the session stays (this is the wrong-clock TLS failure, a dropped connection,
        // a timeout)
        assert!(!refused(&ErrorKind::Request { status: None }));
        assert!(!refused(&ErrorKind::Request { status: Some(StatusCode::INTERNAL_SERVER_ERROR) }));
        assert!(!refused(&ErrorKind::Request { status: Some(StatusCode::BAD_GATEWAY) }));
        assert!(!refused(&ErrorKind::Request { status: Some(StatusCode::TOO_MANY_REQUESTS) }));
        assert!(!refused(&ErrorKind::Request { status: Some(StatusCode::REQUEST_TIMEOUT) }));
        assert!(!refused(&ErrorKind::Block { body: String::new() }));
        assert!(!refused(&ErrorKind::Decode { content: None }));
        assert!(!refused(&ErrorKind::Internal));
    }
}
