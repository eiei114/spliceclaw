//! Token resolution in the style of crawlkit apps (discrawl, slacrawl):
//! the config names a `token_source`, an env var, and an OS keyring item.
//! `doctor` reports where a token would come from, never its value.
//! The browser session comes from the resident Chrome over CDP, with Firefox as the fallback.

use std::io::{IsTerminal, Read};

use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::chrome;
use crate::config::{Config, TokenSource};
use crate::error::AppError;
use crate::firefox::{Session, TokenOrigin};

const MAX_STDIN_BYTES: u64 = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreError {
    Unavailable,
    TooLong,
}

/// OS credential store seam. Tests use an in-memory fake.
pub(crate) trait TokenStore {
    fn get(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, StoreError>;
    fn set(&self, service: &str, account: &str, token: &str) -> Result<(), StoreError>;
    /// Returns whether an item was removed.
    fn delete(&self, service: &str, account: &str) -> Result<bool, StoreError>;
}

/// macOS Keychain, Windows Credential Manager, or Secret Service on Linux.
pub(crate) struct OsKeyring;

fn store_error(error: &keyring::Error) -> StoreError {
    match error {
        keyring::Error::TooLong(..) => StoreError::TooLong,
        _ => StoreError::Unavailable,
    }
}

/// UTF-8 is what `auth login` writes. UTF-16LE covers items made with `cmdkey`.
fn decode_secret(bytes: Vec<u8>) -> Zeroizing<String> {
    let bytes = Zeroizing::new(bytes);
    if bytes.contains(&0) && bytes.len().is_multiple_of(2) {
        let units: Zeroizing<Vec<u16>> = Zeroizing::new(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect(),
        );
        if let Ok(text) = String::from_utf16(&units) {
            let text = Zeroizing::new(text);
            return Zeroizing::new(text.trim_end_matches('\0').trim().to_owned());
        }
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => Zeroizing::new(text.trim().to_owned()),
        Err(_) => Zeroizing::new(String::new()),
    }
}

impl TokenStore for OsKeyring {
    fn get(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, StoreError> {
        let entry = keyring::Entry::new(service, account).map_err(|error| store_error(&error))?;
        match entry.get_secret() {
            Ok(bytes) => Ok(Some(decode_secret(bytes))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(store_error(&error)),
        }
    }

    fn set(&self, service: &str, account: &str, token: &str) -> Result<(), StoreError> {
        let entry = keyring::Entry::new(service, account).map_err(|error| store_error(&error))?;
        // Raw UTF-8 bytes. Windows would double the size for UTF-16 passwords.
        entry
            .set_secret(token.as_bytes())
            .map_err(|error| store_error(&error))
    }

    fn delete(&self, service: &str, account: &str) -> Result<bool, StoreError> {
        let entry = keyring::Entry::new(service, account).map_err(|error| store_error(&error))?;
        match entry.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(error) => Err(store_error(&error)),
        }
    }
}

fn keyring_error(error: StoreError) -> AppError {
    match error {
        StoreError::Unavailable => AppError::new(
            "keyring_unavailable",
            "The OS keyring cannot be used.",
            "Unlock the OS keyring, or use SPLICECLAW_TOKEN, the resident Chrome, or Firefox instead.",
        ),
        StoreError::TooLong => AppError::new(
            "keyring_too_long",
            "The Splice token is too long for the OS keyring.",
            "Use SPLICECLAW_TOKEN, the resident Chrome, or Firefox instead.",
        ),
    }
}

fn keyring_missing() -> AppError {
    AppError::new(
        "keyring_missing",
        "No Splice token is stored in the OS keyring item.",
        "Run spliceclaw auth login --from-chrome or --from-firefox, or pipe a token to spliceclaw auth login --with-token.",
    )
}

fn token_missing() -> AppError {
    AppError::new(
        "token_missing",
        "No Splice token was found in the token environment variable or the OS keyring item.",
        "Set the environment variable named by token_env, or run spliceclaw auth login.",
    )
}

fn auth_disabled() -> AppError {
    AppError::new(
        "auth_disabled",
        "Live Splice access is disabled by token_source = \"none\".",
        "Change token_source in the spliceclaw config.",
    )
}

/// Inputs for resolution. Real runs pass the process env, the OS keyring, the resident Chrome, and Firefox.
pub(crate) struct Sources<'a> {
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub store: &'a dyn TokenStore,
    pub chrome: &'a dyn Fn() -> Result<Session, AppError>,
    pub firefox: &'a dyn Fn(Option<&str>) -> Result<Session, AppError>,
    pub now: u64,
}

fn env_session(config: &Config, sources: &Sources) -> Result<Option<Session>, AppError> {
    let name = &config.splice.token_env;
    match (sources.env)(name) {
        Some(value) if !value.trim().is_empty() => Session::from_token(
            TokenOrigin::Env,
            name.clone(),
            value.trim().to_owned(),
            sources.now,
        )
        .map(Some),
        _ => Ok(None),
    }
}

fn keyring_session(config: &Config, sources: &Sources) -> Result<Option<Session>, AppError> {
    let splice = &config.splice;
    let Some(mut token) = sources
        .store
        .get(&splice.token_keyring_service, &splice.token_keyring_account)
        .map_err(keyring_error)?
    else {
        return Ok(None);
    };
    Session::from_token(
        TokenOrigin::Keyring,
        splice.keyring_path(),
        std::mem::take(&mut *token),
        sources.now,
    )
    .map(Some)
}

/// `--profile` forces Firefox. Otherwise `token_source` decides:
/// auto = env, keyring, Chrome, Firefox; env = env, keyring; keyring; chrome; firefox; none.
pub(crate) fn resolve(
    config: &Config,
    profile_flag: Option<&str>,
    sources: &Sources,
) -> Result<Session, AppError> {
    if let Some(profile) = profile_flag {
        return (sources.firefox)(Some(profile));
    }
    let firefox_profile = config.firefox.profile();
    match config.splice.token_source {
        TokenSource::None => Err(auth_disabled()),
        TokenSource::Chrome => (sources.chrome)(),
        TokenSource::Firefox => (sources.firefox)(firefox_profile),
        TokenSource::Keyring => keyring_session(config, sources)?.ok_or_else(keyring_missing),
        TokenSource::Env => {
            if let Some(session) = env_session(config, sources)? {
                return Ok(session);
            }
            keyring_session(config, sources)?.ok_or_else(token_missing)
        }
        TokenSource::Auto => {
            if let Some(session) = env_session(config, sources)? {
                return Ok(session);
            }
            // A stale keyring item must not hide a fresh browser session.
            // An unavailable keyring is skipped so browser-only hosts keep working.
            let mut stale = None;
            match keyring_session(config, sources) {
                Ok(Some(session)) => return Ok(session),
                Ok(None) => {}
                Err(error) if error.code == "keyring_unavailable" => {}
                Err(error) => stale = Some(error),
            }
            // When both browsers fail, Chrome speaks: it is the primary browser path.
            // token_source = "firefox" shows Firefox's own error.
            let chrome = match (sources.chrome)() {
                Ok(session) => return Ok(session),
                Err(error) => error,
            };
            (sources.firefox)(firefox_profile).map_err(|_| stale.unwrap_or(chrome))
        }
    }
}

/// Read one token from a pipe. A terminal is refused so the cookie is never typed or pasted.
pub(crate) fn read_stdin_token() -> Result<String, AppError> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(AppError::new(
            "stdin_terminal",
            "auth login --with-token reads the token from a pipe, not the terminal.",
            "Pipe it from a local helper, for example: helper | spliceclaw auth login --with-token. Do not paste the cookie.",
        ));
    }
    let mut buffer = Zeroizing::new(Vec::new());
    stdin
        .lock()
        .take(MAX_STDIN_BYTES + 1)
        .read_to_end(&mut buffer)
        .map_err(|_| {
            AppError::new(
                "stdin_unreadable",
                "Cannot read the token from standard input.",
                "Pipe exactly one token into spliceclaw auth login --with-token.",
            )
        })?;
    let invalid = || {
        AppError::new(
            "session_invalid",
            "The piped Splice token cannot be used.",
            "Pipe the _splice_token_prod value only, with no other text.",
        )
    };
    if buffer.len() as u64 > MAX_STDIN_BYTES {
        return Err(invalid());
    }
    let text = std::str::from_utf8(&buffer).map_err(|_| invalid())?;
    Ok(text.trim().to_owned())
}

/// Store a validated session token in the configured OS keyring item.
pub(crate) fn save(
    config: &Config,
    store: &dyn TokenStore,
    session: &Session,
) -> Result<(), AppError> {
    let splice = &config.splice;
    store
        .set(
            &splice.token_keyring_service,
            &splice.token_keyring_account,
            session.secret(),
        )
        .map_err(keyring_error)
}

pub(crate) fn forget(config: &Config, store: &dyn TokenStore) -> Result<bool, AppError> {
    let splice = &config.splice;
    store
        .delete(&splice.token_keyring_service, &splice.token_keyring_account)
        .map_err(keyring_error)
}

/// crawlkit-style token diagnostics: names and presence only.
pub(crate) fn diagnostics(
    config: &Config,
    env: &dyn Fn(&str) -> Option<String>,
    store: &dyn TokenStore,
) -> Value {
    let splice = &config.splice;
    let source = splice.token_source;
    let env_present = env(&splice.token_env).is_some_and(|value| !value.trim().is_empty());
    let mut env_diagnostic = json!({ "env": splice.token_env, "present": env_present });
    if env_present {
        env_diagnostic["source"] = json!("env");
    }
    let keyring = if source.uses_keyring() {
        match store.get(&splice.token_keyring_service, &splice.token_keyring_account) {
            Ok(token) => json!({
                "service": splice.token_keyring_service,
                "account": splice.token_keyring_account,
                "checked": true,
                "present": token.is_some_and(|token| !token.is_empty())
            }),
            Err(error) => json!({
                "service": splice.token_keyring_service,
                "account": splice.token_keyring_account,
                "checked": true,
                "present": false,
                "error": keyring_error(error).code
            }),
        }
    } else {
        json!({
            "service": splice.token_keyring_service,
            "account": splice.token_keyring_account,
            "checked": false
        })
    };
    let chrome = match chrome::select(&config.chrome, std::env::consts::OS, env) {
        Ok(chrome) => json!({
            "mode": chrome.mode(),
            "location": chrome.location(),
            "checked": source.uses_chrome()
        }),
        Err(error) => json!({ "checked": source.uses_chrome(), "error": error.code }),
    };
    json!({
        "tokenSource": source,
        "env": if source.uses_env() { env_diagnostic } else { json!({ "env": splice.token_env, "checked": false }) },
        "keyring": keyring,
        "chrome": chrome,
        "firefoxProfile": config.firefox.profile()
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;
    use crate::config::parse;
    use crate::firefox::sample_token;

    #[derive(Default)]
    struct FakeStore {
        items: RefCell<BTreeMap<(String, String), String>>,
        unavailable: bool,
    }

    impl TokenStore for FakeStore {
        fn get(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<Zeroizing<String>>, StoreError> {
            if self.unavailable {
                return Err(StoreError::Unavailable);
            }
            Ok(self
                .items
                .borrow()
                .get(&(service.to_owned(), account.to_owned()))
                .map(|value| Zeroizing::new(value.clone())))
        }

        fn set(&self, service: &str, account: &str, token: &str) -> Result<(), StoreError> {
            if self.unavailable {
                return Err(StoreError::Unavailable);
            }
            self.items
                .borrow_mut()
                .insert((service.to_owned(), account.to_owned()), token.to_owned());
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<bool, StoreError> {
            Ok(self
                .items
                .borrow_mut()
                .remove(&(service.to_owned(), account.to_owned()))
                .is_some())
        }
    }

    fn with_item(token: &str) -> FakeStore {
        let store = FakeStore::default();
        store.set("spliceclaw", "splice_token", token).unwrap();
        store
    }

    const NOW: u64 = 1_000;
    const LATER: u64 = 4_000_000_000;

    fn firefox_ok(profile: Option<&str>) -> Result<Session, AppError> {
        Session::from_token(
            TokenOrigin::Firefox,
            profile.unwrap_or("default-release"),
            sample_token(LATER),
            NOW,
        )
    }

    fn firefox_missing(_: Option<&str>) -> Result<Session, AppError> {
        Err(AppError::new("session_missing", "missing", "hint"))
    }

    fn firefox_locked(_: Option<&str>) -> Result<Session, AppError> {
        Err(AppError::new("cookie_read_failed", "locked", "hint"))
    }

    fn chrome_ok() -> Result<Session, AppError> {
        Session::from_token(
            TokenOrigin::Chrome,
            "http://127.0.0.1:9223",
            sample_token(LATER),
            NOW,
        )
    }

    fn chrome_down() -> Result<Session, AppError> {
        Err(AppError::new("cdp_unreachable", "down", "hint"))
    }

    fn chrome_signed_out() -> Result<Session, AppError> {
        Err(AppError::new("session_missing", "signed out", "hint"))
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    /// Chrome is not running unless a test passes it through `resolve_browsers`.
    fn resolve_with(
        config_text: &str,
        profile: Option<&str>,
        env: &dyn Fn(&str) -> Option<String>,
        store: &dyn TokenStore,
        firefox: &dyn Fn(Option<&str>) -> Result<Session, AppError>,
    ) -> Result<Session, AppError> {
        resolve_browsers(config_text, profile, env, store, &chrome_down, firefox)
    }

    fn resolve_browsers(
        config_text: &str,
        profile: Option<&str>,
        env: &dyn Fn(&str) -> Option<String>,
        store: &dyn TokenStore,
        chrome: &dyn Fn() -> Result<Session, AppError>,
        firefox: &dyn Fn(Option<&str>) -> Result<Session, AppError>,
    ) -> Result<Session, AppError> {
        let config = parse(config_text).unwrap();
        resolve(
            &config,
            profile,
            &Sources {
                env,
                store,
                chrome,
                firefox,
                now: NOW,
            },
        )
    }

    #[test]
    fn auto_reads_chrome_after_keyring_and_before_firefox() {
        let empty = FakeStore::default();
        let session = resolve_browsers("", None, &no_env, &empty, &chrome_ok, &firefox_ok).unwrap();
        assert_eq!(session.origin, TokenOrigin::Chrome);
        assert_eq!(session.location, "http://127.0.0.1:9223");
        assert_eq!(session.firefox_profile(), None);

        let store = with_item(&sample_token(LATER));
        let session = resolve_browsers("", None, &no_env, &store, &chrome_ok, &firefox_ok).unwrap();
        assert_eq!(session.origin, TokenOrigin::Keyring);

        let stale = with_item(&sample_token(10));
        let session =
            resolve_browsers("", None, &no_env, &stale, &chrome_ok, &firefox_missing).unwrap();
        assert_eq!(session.origin, TokenOrigin::Chrome);

        let session =
            resolve_browsers("", None, &no_env, &empty, &chrome_down, &firefox_ok).unwrap();
        assert_eq!(session.origin, TokenOrigin::Firefox);
    }

    #[test]
    fn auto_reports_the_chrome_error_when_both_browsers_fail() {
        let empty = FakeStore::default();
        let error = resolve_browsers("", None, &no_env, &empty, &chrome_down, &firefox_missing)
            .unwrap_err();
        assert_eq!(error.code, "cdp_unreachable");

        let error =
            resolve_browsers("", None, &no_env, &empty, &chrome_down, &firefox_locked).unwrap_err();
        assert_eq!(error.code, "cdp_unreachable");

        let stale = with_item(&sample_token(10));
        let error =
            resolve_browsers("", None, &no_env, &stale, &chrome_down, &firefox_locked).unwrap_err();
        assert_eq!(error.code, "session_expired");

        let error = resolve_browsers(
            "",
            None,
            &no_env,
            &empty,
            &chrome_signed_out,
            &firefox_locked,
        )
        .unwrap_err();
        assert_eq!(error.message, "signed out");
    }

    #[test]
    fn chrome_source_does_not_fall_through() {
        let token = sample_token(LATER);
        let env = |_: &str| Some(token.clone());
        let store = with_item(&sample_token(LATER));
        let config = "[splice]\ntoken_source = \"chrome\"\n";
        let session =
            resolve_browsers(config, None, &env, &store, &chrome_ok, &firefox_ok).unwrap();
        assert_eq!(session.origin, TokenOrigin::Chrome);
        let error =
            resolve_browsers(config, None, &env, &store, &chrome_down, &firefox_ok).unwrap_err();
        assert_eq!(error.code, "cdp_unreachable");

        let session =
            resolve_browsers(config, Some("work"), &env, &store, &chrome_ok, &firefox_ok).unwrap();
        assert_eq!(session.firefox_profile(), Some("work"));
    }

    #[test]
    fn auto_prefers_env_then_keyring_then_firefox() {
        let token = sample_token(LATER);
        let env = |name: &str| (name == "SPLICECLAW_TOKEN").then(|| token.clone());
        let store = with_item(&sample_token(LATER));
        let session = resolve_with("", None, &env, &store, &firefox_ok).unwrap();
        assert_eq!(session.origin, TokenOrigin::Env);
        assert_eq!(session.location, "SPLICECLAW_TOKEN");

        let session = resolve_with("", None, &no_env, &store, &firefox_ok).unwrap();
        assert_eq!(session.origin, TokenOrigin::Keyring);
        assert_eq!(session.location, "spliceclaw/splice_token");

        let empty = FakeStore::default();
        let session = resolve_with("", None, &no_env, &empty, &firefox_ok).unwrap();
        assert_eq!(session.origin, TokenOrigin::Firefox);
    }

    #[test]
    fn auto_skips_unavailable_keyring_and_stale_item() {
        let unavailable = FakeStore {
            unavailable: true,
            ..FakeStore::default()
        };
        let session = resolve_with("", None, &no_env, &unavailable, &firefox_ok).unwrap();
        assert_eq!(session.origin, TokenOrigin::Firefox);

        let stale = with_item(&sample_token(10));
        let session = resolve_with("", None, &no_env, &stale, &firefox_ok).unwrap();
        assert_eq!(session.origin, TokenOrigin::Firefox);
        let error = resolve_with("", None, &no_env, &stale, &firefox_missing).unwrap_err();
        assert_eq!(error.code, "session_expired");
    }

    #[test]
    fn expired_hints_follow_the_source() {
        let stale = sample_token(10);
        let env = |_: &str| Some(stale.clone());
        let error = resolve_with("", None, &env, &FakeStore::default(), &firefox_ok).unwrap_err();
        assert_eq!(error.code, "session_expired");
        assert!(error.hint.contains("token_env"));

        let store = with_item(&sample_token(10));
        let error = resolve_with(
            "[splice]\ntoken_source = \"keyring\"\n",
            None,
            &no_env,
            &store,
            &firefox_ok,
        )
        .unwrap_err();
        assert!(error.hint.contains("auth login --from-firefox"));
    }

    #[test]
    fn profile_flag_forces_firefox() {
        let token = sample_token(LATER);
        let env = |_: &str| Some(token.clone());
        let store = with_item(&sample_token(LATER));
        let session = resolve_with(
            "[splice]\ntoken_source = \"keyring\"\n",
            Some("work"),
            &env,
            &store,
            &firefox_ok,
        )
        .unwrap();
        assert_eq!(session.firefox_profile(), Some("work"));
    }

    #[test]
    fn explicit_sources_do_not_fall_through() {
        let token = sample_token(LATER);
        let env = |_: &str| Some(token.clone());
        let empty = FakeStore::default();
        let error = resolve_with(
            "[splice]\ntoken_source = \"keyring\"\n",
            None,
            &env,
            &empty,
            &firefox_ok,
        )
        .unwrap_err();
        assert_eq!(error.code, "keyring_missing");

        let error = resolve_with(
            "[splice]\ntoken_source = \"env\"\n",
            None,
            &no_env,
            &empty,
            &firefox_ok,
        )
        .unwrap_err();
        assert_eq!(error.code, "token_missing");

        let error = resolve_with(
            "[splice]\ntoken_source = \"none\"\n",
            None,
            &env,
            &empty,
            &firefox_ok,
        )
        .unwrap_err();
        assert_eq!(error.code, "auth_disabled");

        let session = resolve_with(
            "[splice]\ntoken_source = \"firefox\"\n[firefox]\nprofile = \"main\"\n",
            None,
            &env,
            &empty,
            &firefox_ok,
        )
        .unwrap();
        assert_eq!(session.firefox_profile(), Some("main"));
    }

    #[test]
    fn custom_env_name_and_keyring_item_are_used() {
        let token = sample_token(LATER);
        let env = |name: &str| (name == "SPLICE_WORK_TOKEN").then(|| token.clone());
        let empty = FakeStore::default();
        let session = resolve_with(
            "[splice]\ntoken_source = \"env\"\ntoken_env = \"SPLICE_WORK_TOKEN\"\n",
            None,
            &env,
            &empty,
            &firefox_missing,
        )
        .unwrap();
        assert_eq!(session.location, "SPLICE_WORK_TOKEN");

        let store = FakeStore::default();
        store
            .set("splice-work", "me", &sample_token(LATER))
            .unwrap();
        let session = resolve_with(
            "[splice]\ntoken_source = \"keyring\"\ntoken_keyring_service = \"splice-work\"\ntoken_keyring_account = \"me\"\n",
            None,
            &no_env,
            &store,
            &firefox_missing,
        )
        .unwrap();
        assert_eq!(session.location, "splice-work/me");
    }

    #[test]
    fn save_and_forget_round_trip() {
        let config = parse("").unwrap();
        let store = FakeStore::default();
        let session = firefox_ok(None).unwrap();
        save(&config, &store, &session).unwrap();
        let resolved = resolve_with("", None, &no_env, &store, &firefox_missing).unwrap();
        assert_eq!(resolved.origin, TokenOrigin::Keyring);
        assert!(forget(&config, &store).unwrap());
        assert!(!forget(&config, &store).unwrap());
    }

    #[test]
    fn diagnostics_report_presence_not_values() {
        let config = parse("").unwrap();
        let token = sample_token(LATER);
        let env = |_: &str| Some(token.clone());
        let store = with_item(&token);
        let report = diagnostics(&config, &env, &store);
        let text = report.to_string();
        assert!(!text.contains(&token));
        assert_eq!(report["env"]["present"], true);
        assert_eq!(report["env"]["source"], "env");
        assert_eq!(report["keyring"]["present"], true);
        assert_eq!(report["tokenSource"], "auto");
        // This env answers every name, so SPLICECLAW_CDP holds a non-URL.
        assert_eq!(report["chrome"]["checked"], true);
        assert_eq!(report["chrome"]["error"], "cdp_endpoint_invalid");
        let report = diagnostics(&config, &no_env, &store);
        assert_eq!(report["chrome"]["mode"], "port");
        assert_eq!(report["chrome"]["location"], "http://127.0.0.1:9223");

        let config = parse("[splice]\ntoken_source = \"firefox\"\n").unwrap();
        let report = diagnostics(&config, &env, &store);
        assert_eq!(report["keyring"]["checked"], false);
        assert_eq!(report["env"]["checked"], false);
        assert_eq!(report["chrome"]["checked"], false);
    }

    #[test]
    fn decodes_utf8_and_utf16_items() {
        let token = sample_token(LATER);
        assert_eq!(*decode_secret(token.clone().into_bytes()), token);
        let utf16: Vec<u8> = token.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(*decode_secret(utf16), token);
    }
}
