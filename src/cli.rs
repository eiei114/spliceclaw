use std::path::PathBuf;

use clap::{ArgGroup, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "spliceclaw",
    version,
    about = "Search your own Splice Sounds samples from your own Splice session"
)]
#[command(
    after_help = "Offline unless --live is set.\nsearch does not spend credits. link prints a URL and does not save a file.\ndownload saves one audio file. An unlicensed source file needs --confirm and spends 1 credit.\n--preview uses the preview MP3 and never purchases.\n\nAuth works like crawlkit apps. The config (~/.config/spliceclaw/config.toml, SPLICECLAW_CONFIG, or --config) names the token source and never holds the token.\ntoken_source = auto reads SPLICECLAW_TOKEN, then the OS keyring item spliceclaw/splice_token, then the resident Chrome, then the Firefox cookie.\nChrome is either the resident one fabcli uses, started with --remote-debugging-port (default http://127.0.0.1:9223, SPLICECLAW_CDP overrides), or your everyday Chrome when [chrome] user_data_dir is set and remote debugging is allowed at chrome://inspect/#remote-debugging. Everyday Chrome asks for permission on every connection. Only splice.com cookies are requested.\nauth open opens splice.com in that Chrome for sign-in. auth login stores the token in the OS keyring from Chrome, Firefox, or a pipe. doctor reports where a token is, never its value.\nCookies are never printed or accepted as CLI arguments. --profile forces Firefox."
)]
pub(crate) struct Cli {
    /// Contact Splice. Without this flag, only local session presence is checked.
    #[arg(long, global = true)]
    pub live: bool,

    /// Firefox profile name from profiles.ini. Not a cookie value. Forces Firefox over env, keyring, and Chrome.
    #[arg(long, global = true)]
    pub profile: Option<String>,

    /// Config file. Default: SPLICECLAW_CONFIG, then ~/.config/spliceclaw/config.toml.
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Check, store, or remove the Splice session.
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Report the config and where a token would come from. Values and cookies are not printed.
    Doctor,
    /// Write the default config. The config never holds a token.
    Init {
        /// Replace an existing config with the defaults.
        #[arg(long)]
        force: bool,
    },
    /// Search samples. Does not purchase.
    Search {
        /// Search text, for example footstep.
        query: String,
        /// oneshot, loop, or any.
        #[arg(long, default_value = "oneshot")]
        category: String,
        /// Maximum results, 1 through 20.
        #[arg(long, default_value_t = 8)]
        limit: u8,
    },
    /// Print one sample URL. Does not save a file.
    Link {
        /// Catalog UUID from search.
        uuid: String,
        /// Use the preview MP3 and do not purchase.
        #[arg(long)]
        preview: bool,
        /// Spend 1 credit when the source file is not licensed yet.
        #[arg(long)]
        confirm: bool,
    },
    /// Save one sample audio file.
    Download {
        /// Catalog UUID from search.
        uuid: String,
        /// Save the preview MP3 and do not purchase.
        #[arg(long)]
        preview: bool,
        /// Spend 1 credit when the source file is not licensed yet.
        #[arg(long)]
        confirm: bool,
        /// Directory for the saved file.
        #[arg(long, default_value = "splice-downloads")]
        out: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum AuthCommand {
    /// Report session presence and source, or with --live the username and credits.
    Status,
    /// Store the Splice token in the OS keyring item from the config.
    #[command(group(ArgGroup::new("input").required(true).args(["with_token", "from_chrome", "from_firefox"])))]
    Login {
        /// Read the token from a pipe on standard input. A terminal is refused.
        #[arg(long)]
        with_token: bool,
        /// Copy the token from Chrome over the DevTools protocol.
        #[arg(long)]
        from_chrome: bool,
        /// Copy the token from the Firefox cookie. Use --profile to pick a profile.
        #[arg(long)]
        from_firefox: bool,
    },
    /// Open splice.com in Chrome so you can sign in. Nothing is read.
    Open,
    /// Remove the Splice token from the OS keyring item. The browsers are not touched.
    Logout,
}

impl Command {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Auth { command } => match command {
                AuthCommand::Status => "auth status",
                AuthCommand::Login { .. } => "auth login",
                AuthCommand::Open => "auth open",
                AuthCommand::Logout => "auth logout",
            },
            Self::Doctor => "doctor",
            Self::Init { .. } => "init",
            Self::Search { .. } => "search",
            Self::Link { .. } => "link",
            Self::Download { .. } => "download",
        }
    }
}
