mod auth;
mod chrome;
mod cli;
mod config;
mod error;
mod firefox;
mod splice;

use std::io::{self, Write};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Parser;
use serde_json::{Value, json};

use crate::auth::{OsKeyring, Sources};
use crate::cli::{AuthCommand, Cli, Command};
use crate::config::Config;
use crate::error::AppError;
use crate::firefox::{
    Locations, Session, TokenOrigin, firefox_executable_present, firefox_present, read_session,
};
use crate::splice::{
    MediaChoice, SourcePlan, catalog_uuid, download_file, fetch_account, fetch_asset,
    output_file_name, plan_source, purchase, purchase_required, search,
};

fn success(command: &str, summary: &str, data: Value) -> Value {
    json!({
        "ok": true,
        "command": command,
        "cliVersion": env!("CARGO_PKG_VERSION"),
        "summary": summary,
        "data": data
    })
}

fn failure(command: &str, error: &AppError) -> Value {
    json!({
        "ok": false,
        "command": command,
        "cliVersion": env!("CARGO_PKG_VERSION"),
        "summary": error.message,
        "error": error,
        "hints": [error.hint]
    })
}

fn now_seconds() -> Result<u64, AppError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| {
            AppError::new(
                "clock_invalid",
                "The current time is outside the supported range.",
                "Check the OS clock.",
            )
        })
}

fn require_live(live: bool) -> Result<(), AppError> {
    if live {
        Ok(())
    } else {
        Err(AppError::new(
            "live_required",
            "This command contacts Splice only when --live is set.",
            "Add --live. Cookies are still not printed.",
        ))
    }
}

fn category(value: &str) -> Result<Option<&str>, AppError> {
    match value {
        "oneshot" | "loop" => Ok(Some(value)),
        "any" => Ok(None),
        _ => Err(AppError::new(
            "category_invalid",
            "The sample category must be oneshot, loop, or any.",
            "Use --category oneshot for sound effects.",
        )),
    }
}

fn search_query(value: &str) -> Result<&str, AppError> {
    let query = value.trim();
    if query.is_empty() || query.len() > 80 || query.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return Err(AppError::new(
            "query_invalid",
            "The search text is empty or too long.",
            "Use a short term such as footstep.",
        ));
    }
    Ok(query)
}

fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn chrome_target(config: &Config) -> Result<chrome::Chrome, AppError> {
    chrome::select(&config.chrome, std::env::consts::OS, &process_env)
}

fn session(cli: &Cli, config: &Config, locations: &Locations) -> Result<Session, AppError> {
    let now = now_seconds()?;
    let chrome = || chrome::read_session(&chrome_target(config)?, now);
    let firefox = |profile: Option<&str>| read_session(&locations.firefox, profile, now);
    auth::resolve(
        config,
        cli.profile.as_deref(),
        &Sources {
            env: &process_env,
            store: &OsKeyring,
            chrome: &chrome,
            firefox: &firefox,
            now,
        },
    )
}

/// Loopback only: whether Chrome answers. No DevTools session is opened and no cookie is requested.
fn chrome_report(config: &Config) -> Value {
    if !config.splice.token_source.uses_chrome() {
        return json!({ "checked": false });
    }
    match chrome_target(config) {
        Ok(chrome) => {
            let mut report = chrome::probe(&chrome);
            report["mode"] = json!(chrome.mode());
            report["location"] = json!(chrome.location());
            report
        }
        Err(error) => json!({ "error": error.code }),
    }
}

fn run(cli: &Cli) -> Result<Value, AppError> {
    let command = cli.command.label();
    let (config_path, config_origin) =
        config::resolve_path(cli.config.as_deref(), std::env::consts::OS, |key| {
            std::env::var_os(key)
        })?;
    if let Command::Init { force } = &cli.command {
        let replaced = config::write_default(&config_path, *force)?;
        return Ok(success(
            command,
            "Wrote the default config. It names token sources and holds no token.",
            json!({
                "configPath": config_path,
                "configOrigin": config_origin,
                "replaced": replaced
            }),
        ));
    }
    let loaded = config::load(config_path, config_origin)?;
    let config = &loaded.config;
    let locations = Locations::discover()?;
    match &cli.command {
        Command::Init { .. } => unreachable!(),
        Command::Doctor => Ok(success(
            command,
            "Local transport presence only. Token and cookie values were not printed.",
            json!({
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "config": {
                    "path": loaded.path,
                    "origin": loaded.origin,
                    "present": loaded.present
                },
                "token": auth::diagnostics(config, &process_env, &OsKeyring),
                "chromeCdp": chrome_report(config),
                "firefoxConfig": firefox_present(&locations.firefox),
                "firefoxExecutable": firefox_executable_present(),
                "envToken": process_env(&config.splice.token_env)
                    .is_some_and(|value| !value.trim().is_empty())
            }),
        )),
        Command::Auth {
            command:
                AuthCommand::Login {
                    with_token,
                    from_chrome,
                    from_firefox,
                },
        } => {
            let session = if *from_chrome {
                chrome::read_session(&chrome_target(config)?, now_seconds()?)?
            } else if *from_firefox {
                read_session(
                    &locations.firefox,
                    cli.profile.as_deref().or(config.firefox.profile()),
                    now_seconds()?,
                )?
            } else {
                debug_assert!(*with_token);
                // Read first: the pipe may stay open for a while, so check expiry after EOF.
                let token = auth::read_stdin_token()?;
                Session::from_token(
                    TokenOrigin::Keyring,
                    config.splice.keyring_path(),
                    token,
                    now_seconds()?,
                )?
            };
            auth::save(config, &OsKeyring, &session)?;
            Ok(success(
                command,
                "Stored the Splice token in the OS keyring. The value was not printed. Splice was not contacted.",
                json!({
                    "from": if *from_chrome { "chrome" } else if *from_firefox { "firefox" } else { "stdin" },
                    "chrome": from_chrome.then(|| session.location.clone()),
                    "firefoxProfile": session.firefox_profile(),
                    "keyring": {
                        "service": config.splice.token_keyring_service,
                        "account": config.splice.token_keyring_account
                    },
                    "expiresAt": session.expires_at(),
                    "tokenSource": config.splice.token_source
                }),
            ))
        }
        Command::Auth {
            command: AuthCommand::Open,
        } => {
            let chrome = chrome_target(config)?;
            chrome::open_sign_in(&chrome)?;
            Ok(success(
                command,
                "Opened splice.com in Chrome. Sign in there, then run spliceclaw auth status --live. Nothing was read.",
                json!({
                    "mode": chrome.mode(),
                    "chrome": chrome.location(),
                    "url": chrome::SIGN_IN_URL
                }),
            ))
        }
        Command::Auth {
            command: AuthCommand::Logout,
        } => {
            let removed = auth::forget(config, &OsKeyring)?;
            Ok(success(
                command,
                if removed {
                    "Removed the Splice token from the OS keyring. The browsers were not touched."
                } else {
                    "No Splice token was stored in the OS keyring. The browsers were not touched."
                },
                json!({
                    "removed": removed,
                    "keyring": {
                        "service": config.splice.token_keyring_service,
                        "account": config.splice.token_keyring_account
                    }
                }),
            ))
        }
        Command::Auth {
            command: AuthCommand::Status,
        } => {
            let session = session(cli, config, &locations)?;
            if !cli.live {
                return Ok(success(
                    command,
                    "Splice session is present. Splice was not contacted.",
                    json!({
                        "token": session.describe(),
                        "firefoxProfile": session.firefox_profile(),
                        "expiresAt": session.expires_at(),
                        "live": false,
                        "session": "present"
                    }),
                ));
            }
            let account = fetch_account(&session)?;
            Ok(success(
                command,
                "Read the Splice account with one request. No sample was purchased.",
                json!({
                    "token": session.describe(),
                    "firefoxProfile": session.firefox_profile(),
                    "live": true,
                    "account": account
                }),
            ))
        }
        Command::Search {
            query,
            category: category_name,
            limit,
        } => {
            require_live(cli.live)?;
            if !(1..=20).contains(limit) {
                return Err(AppError::new(
                    "limit_invalid",
                    "The result limit must be from 1 to 20.",
                    "Run search again with --limit 8.",
                ));
            }
            let session = session(cli, config, &locations)?;
            let (records, hits) = search(
                &session,
                search_query(query)?,
                category(category_name)?,
                *limit,
            )?;
            Ok(success(
                command,
                "Searched samples. No credit was spent.",
                json!({
                    "token": session.describe(),
                    "records": records,
                    "category": category_name,
                    "samples": hits
                }),
            ))
        }
        Command::Link {
            uuid,
            preview,
            confirm,
        } => {
            require_live(cli.live)?;
            catalog_uuid(uuid)?;
            let session = session(cli, config, &locations)?;
            let asset = resolve_asset(&session, uuid, *preview, *confirm)?;
            Ok(success(
                command,
                "Returned one sample URL. The file was not saved.",
                asset,
            ))
        }
        Command::Download {
            uuid,
            preview,
            confirm,
            out,
        } => {
            require_live(cli.live)?;
            catalog_uuid(uuid)?;
            let session = session(cli, config, &locations)?;
            let asset = resolve_asset(&session, uuid, *preview, *confirm)?;
            let url = asset
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(purchase_required)?;
            let name = asset
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("sample");
            let file_name = output_file_name(name, *preview);
            let path = download_file(url, out, &file_name)?;
            Ok(success(
                command,
                "Saved one audio file.",
                json!({
                    "name": name,
                    "kind": asset.get("kind"),
                    "purchased": asset.get("purchased"),
                    "path": path
                }),
            ))
        }
    }
}

fn resolve_asset(
    session: &Session,
    uuid: &str,
    preview: bool,
    confirm: bool,
) -> Result<Value, AppError> {
    let mut asset = fetch_asset(session, uuid)?;
    let choice = if preview {
        MediaChoice::Preview
    } else {
        MediaChoice::Source
    };
    let plan = plan_source(choice, asset.licensed, asset.source_url.is_some(), confirm);
    let purchased = match plan {
        SourcePlan::NeedConfirm => return Err(purchase_required()),
        SourcePlan::PurchaseThenSource => {
            purchase(session, uuid)?;
            asset = fetch_asset(session, uuid)?;
            true
        }
        SourcePlan::Preview | SourcePlan::Source => false,
    };
    let (kind, url) = match plan {
        SourcePlan::Preview => ("preview_mp3", asset.preview_url),
        SourcePlan::Source | SourcePlan::PurchaseThenSource => (
            asset.source_kind.as_deref().unwrap_or("source"),
            asset.source_url,
        ),
        SourcePlan::NeedConfirm => unreachable!(),
    };
    let Some(url) = url else {
        return Err(AppError::new(
            "media_missing",
            "Splice did not return a usable audio URL.",
            "Try --preview, or --confirm if the source file is not licensed yet.",
        ));
    };
    Ok(json!({
        "name": asset.name,
        "licensed": asset.licensed,
        "purchased": purchased,
        "kind": kind,
        "url": url
    }))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let command = cli.command.label();
    match run(&cli) {
        Ok(value) => {
            emit(&value);
            ExitCode::SUCCESS
        }
        Err(error) => {
            let code = error.exit_code;
            emit(&failure(command, &error));
            ExitCode::from(code)
        }
    }
}

fn emit(value: &Value) {
    let mut stdout = io::stdout().lock();
    let _ = serde_json::to_writer_pretty(&mut stdout, value);
    let _ = writeln!(stdout);
}
