//! Crawl-app style configuration: `~/.config/spliceclaw/config.toml`,
//! overridden by `SPLICECLAW_CONFIG` and then `--config`.
//! The config names where the token lives. It never holds the token.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::chrome::{DEFAULT_ENDPOINT, Endpoint};
use crate::error::AppError;

pub(crate) const APP: &str = "spliceclaw";
pub(crate) const CONFIG_ENV: &str = "SPLICECLAW_CONFIG";
pub(crate) const DEFAULT_TOKEN_ENV: &str = "SPLICECLAW_TOKEN";
pub(crate) const DEFAULT_KEYRING_SERVICE: &str = "spliceclaw";
pub(crate) const DEFAULT_KEYRING_ACCOUNT: &str = "splice_token";
const MAX_CONFIG_BYTES: u64 = 65_536;

pub(crate) const DEFAULT_CONFIG: &str = r#"version = 1

[splice]
# Where the Splice session token comes from. The token is never written here.
#   auto     SPLICECLAW_TOKEN, the OS keyring item, the resident Chrome, then Firefox (default)
#   env      the environment variable, then the OS keyring item
#   keyring  the OS keyring item only
#   chrome   the resident Chrome only
#   firefox  the Firefox cookie only
#   none     no live Splice access
token_source = "auto"
token_env = "SPLICECLAW_TOKEN"
token_keyring_service = "spliceclaw"
token_keyring_account = "splice_token"

[chrome]
# DevTools port of the resident Chrome (--remote-debugging-port), shared with fabcli.
# Loopback http only. SPLICECLAW_CDP overrides it and user_data_dir.
endpoint = "http://127.0.0.1:9223"
# Set to read your everyday Chrome instead, after "Allow remote debugging" at
# chrome://inspect/#remote-debugging. "default" is the OS's standard Chrome
# directory; an absolute path picks another. Chrome asks for permission on every
# connection, so store the token once with spliceclaw auth login --from-chrome.
user_data_dir = ""

[firefox]
# Firefox profile name from profiles.ini. Empty selects the default profile.
profile = ""
"#;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TokenSource {
    #[default]
    Auto,
    Env,
    Keyring,
    Chrome,
    Firefox,
    None,
}

impl TokenSource {
    pub fn uses_keyring(self) -> bool {
        matches!(self, Self::Auto | Self::Env | Self::Keyring)
    }

    pub fn uses_chrome(self) -> bool {
        matches!(self, Self::Auto | Self::Chrome)
    }

    pub fn uses_env(self) -> bool {
        matches!(self, Self::Auto | Self::Env)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct Config {
    pub version: u32,
    pub splice: SpliceConfig,
    pub chrome: ChromeConfig,
    pub firefox: FirefoxConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: 1,
            splice: SpliceConfig::default(),
            chrome: ChromeConfig::default(),
            firefox: FirefoxConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct SpliceConfig {
    pub token_source: TokenSource,
    pub token_env: String,
    pub token_keyring_service: String,
    pub token_keyring_account: String,
}

impl Default for SpliceConfig {
    fn default() -> Self {
        Self {
            token_source: TokenSource::Auto,
            token_env: DEFAULT_TOKEN_ENV.to_owned(),
            token_keyring_service: DEFAULT_KEYRING_SERVICE.to_owned(),
            token_keyring_account: DEFAULT_KEYRING_ACCOUNT.to_owned(),
        }
    }
}

impl SpliceConfig {
    pub fn keyring_path(&self) -> String {
        format!(
            "{}/{}",
            self.token_keyring_service, self.token_keyring_account
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct ChromeConfig {
    pub endpoint: String,
    pub user_data_dir: String,
}

impl Default for ChromeConfig {
    fn default() -> Self {
        Self {
            endpoint: DEFAULT_ENDPOINT.to_owned(),
            user_data_dir: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct FirefoxConfig {
    pub profile: String,
}

impl FirefoxConfig {
    pub fn profile(&self) -> Option<&str> {
        let profile = self.profile.trim();
        (!profile.is_empty()).then_some(profile)
    }
}

/// Where the config path came from, like crawlkit's flag > env > default order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PathOrigin {
    Flag,
    Env,
    Default,
}

#[derive(Debug)]
pub(crate) struct Loaded {
    pub config: Config,
    pub path: PathBuf,
    pub origin: PathOrigin,
    pub present: bool,
}

fn home_missing() -> AppError {
    AppError::new(
        "config_home_missing",
        "Cannot locate the home directory for the spliceclaw config.",
        "Pass --config with a path, or set SPLICECLAW_CONFIG.",
    )
}

fn home_dir(os: &str, env: &impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let key = if os == "windows" {
        "USERPROFILE"
    } else {
        "HOME"
    };
    env(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn expand_home(
    raw: &Path,
    os: &str,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, AppError> {
    // Only a leading `~` is rewritten. Other characters, including spaces, are kept.
    let Some(text) = raw.to_str() else {
        return Ok(raw.to_path_buf());
    };
    if text == "~" {
        return home_dir(os, env).ok_or_else(home_missing);
    }
    if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        return Ok(home_dir(os, env).ok_or_else(home_missing)?.join(rest));
    }
    Ok(raw.to_path_buf())
}

pub(crate) fn resolve_path(
    flag: Option<&Path>,
    os: &str,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<(PathBuf, PathOrigin), AppError> {
    if let Some(path) = flag.filter(|path| !path.as_os_str().is_empty()) {
        return Ok((expand_home(path, os, &env)?, PathOrigin::Flag));
    }
    if let Some(path) = env(CONFIG_ENV).filter(|value| !value.is_empty()) {
        return Ok((expand_home(Path::new(&path), os, &env)?, PathOrigin::Env));
    }
    let home = home_dir(os, &env).ok_or_else(home_missing)?;
    Ok((
        home.join(".config").join(APP).join("config.toml"),
        PathOrigin::Default,
    ))
}

fn invalid() -> AppError {
    AppError::new(
        "config_invalid",
        "The spliceclaw config is not valid.",
        "Fix the TOML, or rewrite it with spliceclaw init --force. Do not put a token in the config.",
    )
}

pub(crate) fn parse(text: &str) -> Result<Config, AppError> {
    let config: Config = toml::from_str(text).map_err(|_| invalid())?;
    validate(&config)?;
    Ok(config)
}

fn env_name_ok(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && name.len() <= 128
}

fn label_ok(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

/// Windows Credential Manager names an item `account.service`. A dot in the
/// service would let two configs share one item, so it is refused everywhere.
fn service_ok(value: &str) -> bool {
    label_ok(value) && !value.contains('.')
}

fn validate(config: &Config) -> Result<(), AppError> {
    let splice = &config.splice;
    if config.version != 1
        || !env_name_ok(&splice.token_env)
        || !service_ok(&splice.token_keyring_service)
        || !label_ok(&splice.token_keyring_account)
        || Endpoint::parse(&config.chrome.endpoint).is_none()
        || config.chrome.user_data_dir.len() > 1_024
        || config.chrome.user_data_dir.chars().any(char::is_control)
        || config.firefox.profile.len() > 256
        || config.firefox.profile.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn load(path: PathBuf, origin: PathOrigin) -> Result<Loaded, AppError> {
    let unreadable = || {
        AppError::new(
            "config_unreadable",
            "Cannot read the spliceclaw config.",
            "Check the config path and its permissions.",
        )
    };
    match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_CONFIG_BYTES => {}
        Ok(_) => return Err(unreadable()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Like crawl apps: an absent config means normalized defaults.
            return Ok(Loaded {
                config: Config::default(),
                path,
                origin,
                present: false,
            });
        }
        Err(_) => return Err(unreadable()),
    }
    let text = std::fs::read_to_string(&path).map_err(|_| unreadable())?;
    Ok(Loaded {
        config: parse(&text)?,
        path,
        origin,
        present: true,
    })
}

/// Write the default config. Refuses to replace an existing file unless `force`.
pub(crate) fn write_default(path: &Path, force: bool) -> Result<bool, AppError> {
    let failed = || {
        AppError::new(
            "config_write_failed",
            "Cannot write the spliceclaw config.",
            "Check that the config directory is writable.",
        )
    };
    let exists = || {
        AppError::new(
            "config_exists",
            "A spliceclaw config already exists.",
            "Keep it, or add --force to replace it with the defaults.",
        )
    };
    let existed = path.exists();
    if existed && !force {
        return Err(exists());
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|_| failed())?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if force {
        options.create(true).truncate(true);
    } else {
        // Atomic: never truncate a config that appeared after the check above.
        options.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            exists()
        } else {
            failed()
        }
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|_| failed())?;
    }
    file.write_all(DEFAULT_CONFIG.as_bytes())
        .map_err(|_| failed())?;
    Ok(existed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn default_text_matches_default_struct() {
        assert_eq!(parse(DEFAULT_CONFIG).unwrap(), Config::default());
    }

    #[test]
    fn empty_text_uses_defaults() {
        assert_eq!(parse("").unwrap(), Config::default());
    }

    #[test]
    fn rejects_unknown_keys_and_bad_values() {
        assert!(parse("[splice]\ntoken = \"secret\"\n").is_err());
        assert!(parse("[splice]\ntoken_source = \"cookie\"\n").is_err());
        assert!(parse("[splice]\ntoken_env = \"1BAD\"\n").is_err());
        assert!(parse("version = 2\n").is_err());
        assert!(parse("[splice]\ntoken_keyring_service = \"a.a\"\n").is_err());
        assert!(parse("[splice]\ntoken_keyring_account = \"b.a\"\n").is_ok());
        assert!(parse("[chrome]\nendpoint = \"http://10.0.0.5:9223\"\n").is_err());
        assert!(parse("[chrome]\nport = 9223\n").is_err());
    }

    #[test]
    fn reads_chrome_source_and_endpoint() {
        let config = parse(
            "[splice]\ntoken_source = \"chrome\"\n[chrome]\nendpoint = \"http://localhost:9222\"\n",
        )
        .unwrap();
        assert_eq!(config.splice.token_source, TokenSource::Chrome);
        assert!(config.splice.token_source.uses_chrome());
        assert!(!config.splice.token_source.uses_keyring());
        assert_eq!(config.chrome.endpoint, "http://localhost:9222");
        assert_eq!(parse("").unwrap().chrome.endpoint, DEFAULT_ENDPOINT);
        assert_eq!(parse("").unwrap().chrome.user_data_dir, "");
        assert!(parse("[chrome]\nuser_data_dir = \"a\\u0007b\"\n").is_err());
    }

    #[test]
    fn reads_token_source_and_profile() {
        let config = parse(
            "[splice]\ntoken_source = \"keyring\"\ntoken_keyring_account = \"work\"\n[firefox]\nprofile = \"default-release\"\n",
        )
        .unwrap();
        assert_eq!(config.splice.token_source, TokenSource::Keyring);
        assert_eq!(config.splice.keyring_path(), "spliceclaw/work");
        assert_eq!(config.firefox.profile(), Some("default-release"));
    }

    #[test]
    fn path_order_is_flag_then_env_then_default() {
        let env = env_of(&[("HOME", "/home/me"), (CONFIG_ENV, "~/alt.toml")]);
        assert_eq!(
            resolve_path(Some(Path::new("/tmp/flag.toml")), "linux", &env).unwrap(),
            (PathBuf::from("/tmp/flag.toml"), PathOrigin::Flag)
        );
        assert_eq!(
            resolve_path(None, "linux", &env).unwrap(),
            (PathBuf::from("/home/me").join("alt.toml"), PathOrigin::Env)
        );
        assert_eq!(
            resolve_path(Some(Path::new(" work.toml")), "linux", &env).unwrap(),
            (PathBuf::from(" work.toml"), PathOrigin::Flag)
        );
        let env = env_of(&[("USERPROFILE", "C:\\Users\\me")]);
        assert_eq!(
            resolve_path(None, "windows", &env).unwrap(),
            (
                PathBuf::from("C:\\Users\\me")
                    .join(".config")
                    .join("spliceclaw")
                    .join("config.toml"),
                PathOrigin::Default
            )
        );
    }

    #[test]
    fn absent_config_loads_defaults_and_init_refuses_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("config.toml");
        let loaded = load(path.clone(), PathOrigin::Flag).unwrap();
        assert!(!loaded.present);
        assert_eq!(loaded.config, Config::default());

        assert!(!write_default(&path, false).unwrap());
        assert_eq!(
            write_default(&path, false).unwrap_err().code,
            "config_exists"
        );
        assert!(write_default(&path, true).unwrap());
        let loaded = load(path, PathOrigin::Flag).unwrap();
        assert!(loaded.present);
        assert_eq!(loaded.config, Config::default());
    }
}
