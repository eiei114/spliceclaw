//! Read the Splice token from Chrome over the DevTools protocol (CDP).
//!
//! Two ways to reach Chrome:
//! - `Port`: a resident Chrome started with `--remote-debugging-port` and its own
//!   `--user-data-dir`, the browser fabcli, sfabcli, and mixamocli share. Its
//!   `/json` HTTP side lists the tabs.
//! - `Profile`: your everyday Chrome after "Allow remote debugging" at
//!   chrome://inspect/#remote-debugging (Chrome 144+). Chrome writes its browser
//!   socket to `DevToolsActivePort` in the user data directory, serves no `/json`,
//!   and asks for permission on every connection.
//!
//! Chrome keeps its own cookie encryption. Apart from `DevToolsActivePort`, no
//! Chrome file is opened: one open tab is asked for the cookies of
//! https://splice.com/ only. Sockets stay on the loopback address.

use std::collections::BTreeSet;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Url;
use reqwest::blocking::{Client, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

use crate::config::ChromeConfig;
use crate::error::AppError;
use crate::firefox::{Session, TokenOrigin};

/// The resident-Chrome port fabcli, sfabcli, and mixamocli share.
pub(crate) const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:9223";
pub(crate) const ENDPOINT_ENV: &str = "SPLICECLAW_CDP";
/// `[chrome] user_data_dir` value for the OS's standard Chrome directory.
pub(crate) const DEFAULT_PROFILE: &str = "default";
/// Opened by `auth open`. The sign-in button is on this page.
pub(crate) const SIGN_IN_URL: &str = "https://splice.com/sounds";
const COOKIE_URL: &str = "https://splice.com/";
const COOKIE_NAME: &str = "_splice_token_prod";
const ACTIVE_PORT_FILE: &str = "DevToolsActivePort";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const TIMEOUT: Duration = Duration::from_secs(5);
/// Everyday Chrome holds the socket while its permission dialog is open.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_BODY: u64 = 1 << 20;
const MAX_MESSAGES: usize = 256;

/// A validated loopback DevTools address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    /// As written in a URL: `127.0.0.1`, `localhost`, or `[::1]`.
    host: String,
    port: u16,
}

impl Endpoint {
    /// Accept `http://<loopback>:<port>` with no path, query, or credentials.
    pub fn parse(text: &str) -> Option<Self> {
        let url = Url::parse(text.trim()).ok()?;
        if url.scheme() != "http"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !matches!(url.path(), "" | "/")
        {
            return None;
        }
        let host = url.host_str()?;
        let host = if host.eq_ignore_ascii_case("localhost") {
            "localhost".to_owned()
        } else {
            let ip: IpAddr = host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse()
                .ok()?;
            if !ip.is_loopback() {
                return None;
            }
            match ip {
                IpAddr::V4(ip) => ip.to_string(),
                IpAddr::V6(ip) => format!("[{ip}]"),
            }
        };
        Some(Self {
            host,
            port: url.port_or_known_default()?,
        })
    }

    pub fn url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    fn socket_addrs(&self) -> Vec<SocketAddr> {
        let host = self.host.trim_start_matches('[').trim_end_matches(']');
        (host, self.port)
            .to_socket_addrs()
            .map(|addrs| addrs.filter(|addr| addr.ip().is_loopback()).collect())
            .unwrap_or_default()
    }
}

/// Which Chrome to ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Chrome {
    /// A resident Chrome with `--remote-debugging-port`.
    Port(Endpoint),
    /// Everyday Chrome, found through `DevToolsActivePort` in this user data directory.
    Profile(PathBuf),
}

impl Chrome {
    /// Endpoint URL or user data directory. Never a cookie.
    pub fn location(&self) -> String {
        match self {
            Self::Port(endpoint) => endpoint.url(),
            Self::Profile(dir) => dir.display().to_string(),
        }
    }

    pub fn mode(&self) -> &'static str {
        match self {
            Self::Port(_) => "port",
            Self::Profile(_) => "profile",
        }
    }
}

/// The OS's standard Chrome user data directory.
fn standard_profile(os: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let var = |key: &str| {
        env(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    match os {
        "windows" => {
            var("LOCALAPPDATA").map(|dir| dir.join("Google").join("Chrome").join("User Data"))
        }
        "macos" => var("HOME").map(|home| {
            home.join("Library")
                .join("Application Support")
                .join("Google")
                .join("Chrome")
        }),
        _ => var("HOME").map(|home| home.join(".config").join("google-chrome")),
    }
}

/// `SPLICECLAW_CDP`, then `[chrome] user_data_dir`, then `[chrome] endpoint`.
pub(crate) fn select(
    config: &ChromeConfig,
    os: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Chrome, AppError> {
    let invalid_endpoint = || {
        AppError::new(
            "cdp_endpoint_invalid",
            "The Chrome DevTools endpoint must be a loopback http address.",
            "Use http://127.0.0.1:<port> in [chrome] endpoint or in SPLICECLAW_CDP.",
        )
    };
    if let Some(text) = env(ENDPOINT_ENV).filter(|value| !value.trim().is_empty()) {
        return Endpoint::parse(&text)
            .map(Chrome::Port)
            .ok_or_else(invalid_endpoint);
    }
    let dir = config.user_data_dir.trim();
    if !dir.is_empty() {
        let path = if dir == DEFAULT_PROFILE {
            standard_profile(os, env)
        } else {
            Some(PathBuf::from(dir)).filter(|path| path.is_absolute())
        };
        return path
            .map(Chrome::Profile)
            .ok_or_else(|| {
                AppError::new(
                    "cdp_profile_invalid",
                    "The Chrome user data directory must be an absolute path or \"default\".",
                    "Set [chrome] user_data_dir to \"default\" for your everyday Chrome, or leave it empty for the resident Chrome.",
                )
            });
    }
    Endpoint::parse(&config.endpoint)
        .map(Chrome::Port)
        .ok_or_else(invalid_endpoint)
}

fn unreachable(chrome: &Chrome) -> AppError {
    match chrome {
        Chrome::Port(_) => AppError::new(
            "cdp_unreachable",
            "Cannot reach the resident Chrome over the DevTools protocol.",
            "Start Chrome with --remote-debugging-port=9223 and its own --user-data-dir (the browser fabcli uses), then sign in to splice.com there with spliceclaw auth open. Set SPLICECLAW_CDP or [chrome] endpoint for another port. token_source = \"auto\" also tried Firefox; token_source = \"firefox\" shows its own error.",
        ),
        Chrome::Profile(_) => AppError::new(
            "cdp_unreachable",
            "Cannot reach your everyday Chrome over the DevTools protocol.",
            "Start Chrome, open chrome://inspect/#remote-debugging, and allow remote debugging. Chrome then writes DevToolsActivePort in its user data directory.",
        ),
    }
}

fn refused() -> AppError {
    AppError::new(
        "cdp_refused",
        "Chrome did not allow the debugging connection.",
        "Click Allow in the dialog Chrome shows, within 60 seconds. Run spliceclaw auth login --from-chrome once so later commands read the OS keyring and Chrome does not ask each time.",
    )
}

fn failed() -> AppError {
    AppError::new(
        "cdp_failed",
        "Chrome did not answer the cookie request.",
        "Check that the endpoint is a Chrome DevTools port, then retry.",
    )
}

fn no_page() -> AppError {
    AppError::new(
        "cdp_no_page",
        "Chrome has no open tab to ask for the Splice cookie.",
        "Open any tab in that Chrome, or run spliceclaw auth open.",
    )
}

fn http(chrome: &Chrome) -> Result<Client, AppError> {
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TIMEOUT)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| unreachable(chrome))
}

fn body_json(response: Response) -> Result<Value, AppError> {
    if !response.status().is_success() {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_BODY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failed())?;
    if bytes.len() as u64 > MAX_BODY {
        return Err(failed());
    }
    serde_json::from_slice(&bytes).map_err(|_| failed())
}

fn get_json(chrome: &Chrome, endpoint: &Endpoint, path: &str) -> Result<Value, AppError> {
    let response = http(chrome)?
        .get(format!("{}{path}", endpoint.url()))
        .send()
        .map_err(|_| unreachable(chrome))?;
    body_json(response)
}

fn on_splice(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| host == "splice.com" || host.ends_with(".splice.com"))
}

/// Any page answers for any URL. A splice.com tab is preferred when one is open.
fn prefer_splice<T>(pages: Vec<&T>, url: impl Fn(&T) -> &str) -> Option<&T> {
    pages
        .iter()
        .find(|page| on_splice(url(page)))
        .or_else(|| pages.first())
        .copied()
}

/// A tab as listed by `/json/list` on a resident Chrome.
#[derive(Deserialize)]
struct ListedPage {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    ws_url: String,
}

/// A tab as listed by `Target.getTargets` on a browser socket.
#[derive(Deserialize)]
struct TargetInfo {
    #[serde(rename = "targetId")]
    id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: String,
}

/// The page socket must stay on the endpoint's own host and port.
fn socket_url(endpoint: &Endpoint, ws_url: &str) -> Option<String> {
    let url = Url::parse(ws_url).ok()?;
    let same_host = url
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case(&endpoint.host));
    (url.scheme() == "ws"
        && same_host
        && url.port_or_known_default() == Some(endpoint.port)
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

/// The browser socket from `DevToolsActivePort`: a port line, then a `/devtools/browser/<id>` line.
fn active_socket(chrome: &Chrome, dir: &Path) -> Result<(SocketAddr, String), AppError> {
    let mut text = String::new();
    std::fs::File::open(dir.join(ACTIVE_PORT_FILE))
        .and_then(|file| file.take(4_096).read_to_string(&mut text))
        .map_err(|_| unreachable(chrome))?;
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let port = lines
        .next()
        .and_then(|line| line.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .ok_or_else(failed)?;
    let path = lines
        .next()
        .filter(|path| {
            path.len() <= 200
                && path.strip_prefix("/devtools/browser/").is_some_and(|id| {
                    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        })
        .ok_or_else(failed)?;
    Ok((
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        format!("ws://127.0.0.1:{port}{path}"),
    ))
}

/// One CDP websocket. Calls are answered by id; events in between are skipped.
struct Cdp {
    socket: WebSocket<TcpStream>,
    next_id: u64,
}

impl Cdp {
    fn open(
        addrs: &[SocketAddr],
        ws_url: &str,
        wait: Duration,
        unreachable: impl Fn() -> AppError,
        refused: impl Fn() -> AppError,
    ) -> Result<Self, AppError> {
        let stream = addrs
            .iter()
            .find_map(|addr| TcpStream::connect_timeout(addr, CONNECT_TIMEOUT).ok())
            .ok_or_else(&unreachable)?;
        stream
            .set_read_timeout(Some(wait))
            .and_then(|()| stream.set_write_timeout(Some(TIMEOUT)))
            .map_err(|_| failed())?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_BODY as usize))
            .max_frame_size(Some(MAX_BODY as usize));
        let (socket, _) = tungstenite::client::client_with_config(ws_url, stream, Some(config))
            .map_err(|_| refused())?;
        Ok(Self { socket, next_id: 0 })
    }

    /// Send one command, optionally to an attached session, and return its `result`.
    fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, AppError> {
        self.next_id += 1;
        let id = self.next_id;
        let mut request = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            request["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::text(request.to_string()))
            .map_err(|_| failed())?;
        for _ in 0..MAX_MESSAGES {
            let text = match self.socket.read().map_err(|_| failed())? {
                Message::Text(text) => text,
                Message::Close(_) => return Err(failed()),
                _ => continue,
            };
            let mut message: Value = serde_json::from_str(text.as_str()).map_err(|_| failed())?;
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if message.get("error").is_some() {
                return Err(failed());
            }
            return Ok(message["result"].take());
        }
        Err(failed())
    }
}

impl Drop for Cdp {
    fn drop(&mut self) {
        let _ = self.socket.close(None);
    }
}

fn cookie_params() -> Value {
    json!({ "urls": [COOKIE_URL] })
}

fn cookies_of(result: &mut Value) -> Result<Vec<Value>, AppError> {
    match result["cookies"].take() {
        Value::Array(cookies) => Ok(cookies),
        _ => Err(failed()),
    }
}

/// Resident Chrome: pick a tab from `/json/list` and ask it directly.
fn port_cookies(chrome: &Chrome, endpoint: &Endpoint) -> Result<Vec<Value>, AppError> {
    let pages: Vec<ListedPage> =
        serde_json::from_value(get_json(chrome, endpoint, "/json/list")?).map_err(|_| failed())?;
    let pages: Vec<&ListedPage> = pages
        .iter()
        .filter(|page| page.kind == "page" && !page.ws_url.is_empty())
        .collect();
    let page = prefer_splice(pages, |page| &page.url).ok_or_else(no_page)?;
    let ws_url = socket_url(endpoint, &page.ws_url).ok_or_else(failed)?;
    let mut cdp = Cdp::open(
        &endpoint.socket_addrs(),
        &ws_url,
        TIMEOUT,
        || unreachable(chrome),
        failed,
    )?;
    cookies_of(&mut cdp.call(None, "Network.getCookies", cookie_params())?)
}

fn browser_socket(chrome: &Chrome, dir: &Path) -> Result<Cdp, AppError> {
    let (addr, ws_url) = active_socket(chrome, dir)?;
    Cdp::open(
        &[addr],
        &ws_url,
        PROMPT_TIMEOUT,
        || unreachable(chrome),
        refused,
    )
}

/// Everyday Chrome: attach to one tab through the browser socket, ask it, then detach.
fn profile_cookies(chrome: &Chrome, dir: &Path) -> Result<Vec<Value>, AppError> {
    let mut cdp = browser_socket(chrome, dir)?;
    let mut targets = cdp.call(None, "Target.getTargets", json!({}))?;
    let targets: Vec<TargetInfo> =
        serde_json::from_value(targets["targetInfos"].take()).map_err(|_| failed())?;
    let pages: Vec<&TargetInfo> = targets
        .iter()
        .filter(|target| target.kind == "page")
        .collect();
    let page = prefer_splice(pages, |page| &page.url).ok_or_else(no_page)?;
    let attached = cdp.call(
        None,
        "Target.attachToTarget",
        json!({ "targetId": page.id, "flatten": true }),
    )?;
    let session = attached
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(failed)?
        .to_owned();
    let cookies = cdp.call(Some(&session), "Network.getCookies", cookie_params());
    let _ = cdp.call(
        None,
        "Target.detachFromTarget",
        json!({ "sessionId": session }),
    );
    cookies_of(&mut cookies?)
}

/// The single unexpired, unpartitioned `_splice_token_prod` on splice.com.
pub(crate) fn pick_token(cookies: &[Value], now_seconds: u64) -> Result<String, AppError> {
    let mut values = BTreeSet::new();
    for cookie in cookies {
        let text = |key: &str| cookie.get(key).and_then(Value::as_str);
        let partitioned = cookie.get("partitionKey").is_some_and(|key| !key.is_null());
        if text("name") != Some(COOKIE_NAME)
            || !matches!(text("domain"), Some(".splice.com" | "splice.com"))
            || text("path") != Some("/")
            || partitioned
        {
            continue;
        }
        let session = cookie
            .get("session")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let expires = cookie
            .get("expires")
            .and_then(Value::as_f64)
            .unwrap_or(-1.0);
        if !session && expires >= 0.0 && expires <= now_seconds as f64 {
            continue;
        }
        if let Some(value) = text("value") {
            values.insert(value.to_owned());
        }
    }
    if values.len() != 1 {
        let code = if values.is_empty() {
            "session_missing"
        } else {
            "session_ambiguous"
        };
        return Err(AppError::new(
            code,
            "No unique unexpired Splice session was found in Chrome.",
            "Run spliceclaw auth open, sign in to splice.com in that Chrome, then retry. Do not paste the cookie into the terminal.",
        ));
    }
    Ok(values.pop_first().unwrap())
}

pub(crate) fn read_session(chrome: &Chrome, now_seconds: u64) -> Result<Session, AppError> {
    let cookies = match chrome {
        Chrome::Port(endpoint) => port_cookies(chrome, endpoint)?,
        Chrome::Profile(dir) => profile_cookies(chrome, dir)?,
    };
    let token = pick_token(&cookies, now_seconds)?;
    Session::from_token(TokenOrigin::Chrome, chrome.location(), token, now_seconds)
}

/// Open the Splice page in a new tab. Nothing is read.
pub(crate) fn open_sign_in(chrome: &Chrome) -> Result<(), AppError> {
    let target = match chrome {
        Chrome::Port(endpoint) => {
            let response = http(chrome)?
                .put(format!("{}/json/new?{SIGN_IN_URL}", endpoint.url()))
                .send()
                .map_err(|_| unreachable(chrome))?;
            body_json(response)?
        }
        Chrome::Profile(dir) => browser_socket(chrome, dir)?.call(
            None,
            "Target.createTarget",
            json!({ "url": SIGN_IN_URL }),
        )?,
    };
    let opened = target
        .get("id")
        .or_else(|| target.get("targetId"))
        .and_then(Value::as_str)
        .is_some();
    if opened { Ok(()) } else { Err(failed()) }
}

/// For `doctor`. Never opens a DevTools session, so everyday Chrome shows no dialog.
pub(crate) fn probe(chrome: &Chrome) -> Value {
    match chrome {
        Chrome::Port(endpoint) => match get_json(chrome, endpoint, "/json/version") {
            Ok(version) => json!({
                "reachable": true,
                "browser": version.get("Browser").and_then(Value::as_str)
            }),
            Err(_) => json!({ "reachable": false }),
        },
        Chrome::Profile(dir) => match active_socket(chrome, dir) {
            Ok((addr, _)) => json!({
                "activePortFile": true,
                "reachable": TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).is_ok()
            }),
            Err(_) => json!({ "activePortFile": false, "reachable": false }),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    use super::*;
    use crate::config::parse;
    use crate::firefox::sample_token;

    const NOW: u64 = 1_000;
    const LATER: u64 = 4_000_000_000;

    fn cookie(name: &str, domain: &str, value: &str, expires: f64) -> Value {
        json!({
            "name": name,
            "domain": domain,
            "path": "/",
            "value": value,
            "expires": expires,
            "session": expires < 0.0
        })
    }

    fn port_of(listener: &TcpListener) -> u16 {
        listener.local_addr().unwrap().port()
    }

    /// Wait until the request line is readable without consuming it.
    fn peek_line(stream: &TcpStream) -> Vec<u8> {
        let mut peek = [0u8; 32];
        let mut read = 0;
        for _ in 0..200 {
            read = stream.peek(&mut peek).unwrap_or(0);
            if read == peek.len() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        peek[..read].to_vec()
    }

    fn read_head(stream: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        String::from_utf8_lossy(&head).into_owned()
    }

    fn respond(stream: &mut TcpStream, status: &str, body: &Value) {
        let body = body.to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }

    struct FakePort {
        cookies: Vec<Value>,
        /// Host and port written into webSocketDebuggerUrl. None uses the fake itself.
        ws_host: Option<String>,
        pages: bool,
    }

    impl FakePort {
        fn with(cookies: Vec<Value>) -> Self {
            Self {
                cookies,
                ws_host: None,
                pages: true,
            }
        }
    }

    /// A fake resident Chrome. Request lines and CDP calls are sent back to the test.
    fn serve_port(fake: FakePort) -> (Chrome, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = port_of(&listener);
        let ws_host = fake.ws_host.unwrap_or_else(|| format!("127.0.0.1:{port}"));
        let (seen, requests) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                if peek_line(&stream).starts_with(b"GET /devtools/") {
                    let mut socket = tungstenite::accept(stream).unwrap();
                    let call = socket.read().unwrap().into_text().unwrap();
                    let _ = seen.send(call.as_str().to_owned());
                    let id = serde_json::from_str::<Value>(call.as_str()).unwrap()["id"].clone();
                    let event = json!({ "method": "Network.dataReceived", "params": {} });
                    socket.send(Message::text(event.to_string())).unwrap();
                    let reply = json!({ "id": id, "result": { "cookies": fake.cookies } });
                    socket.send(Message::text(reply.to_string())).unwrap();
                    let _ = socket.read();
                    continue;
                }
                let head = read_head(&mut stream);
                let line = head.lines().next().unwrap_or_default().to_owned();
                let _ = seen.send(line.clone());
                if line.starts_with("GET /json/list ") {
                    let mut targets = vec![json!({
                        "type": "service_worker",
                        "url": "https://splice.com/sw.js",
                        "webSocketDebuggerUrl": format!("ws://{ws_host}/devtools/page/SW")
                    })];
                    if fake.pages {
                        targets.push(json!({
                            "type": "page",
                            "url": "https://www.fab.com/",
                            "webSocketDebuggerUrl": format!("ws://{ws_host}/devtools/page/FAB")
                        }));
                    }
                    respond(&mut stream, "200 OK", &json!(targets));
                } else if line.starts_with("GET /json/version ") {
                    respond(&mut stream, "200 OK", &json!({ "Browser": "Chrome/150.0" }));
                } else if line.starts_with("PUT /json/new?") {
                    respond(&mut stream, "200 OK", &json!({ "id": "NEW" }));
                } else {
                    respond(&mut stream, "404 Not Found", &json!({}));
                }
            }
        });
        let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        (Chrome::Port(endpoint), requests)
    }

    const BROWSER_PATH: &str = "/devtools/browser/0a1b-2c3d";

    /// A fake everyday Chrome: a browser socket only, found through DevToolsActivePort.
    /// `refuse` answers the handshake with 403, as when the permission dialog is denied.
    fn serve_profile(
        cookies: Vec<Value>,
        refuse: bool,
    ) -> (Chrome, tempfile::TempDir, mpsc::Receiver<Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(ACTIVE_PORT_FILE),
            format!("{}\n{BROWSER_PATH}", port_of(&listener)),
        )
        .unwrap();
        let (seen, calls) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                if refuse
                    || !peek_line(&stream).starts_with(format!("GET {BROWSER_PATH}").as_bytes())
                {
                    read_head(&mut stream);
                    let _ = stream.write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                }
                let mut socket = tungstenite::accept(stream).unwrap();
                while let Ok(Message::Text(text)) = socket.read() {
                    let call: Value = serde_json::from_str(text.as_str()).unwrap();
                    let _ = seen.send(call.clone());
                    let session = call.get("sessionId").and_then(Value::as_str);
                    let result = match (call["method"].as_str().unwrap(), session) {
                        ("Target.getTargets", None) => json!({ "targetInfos": [
                            { "targetId": "SW", "type": "service_worker", "url": "https://splice.com/sw.js" },
                            { "targetId": "MAIL", "type": "page", "url": "https://mail.google.com/" },
                            { "targetId": "SPLICE", "type": "page", "url": "https://splice.com/sounds" }
                        ] }),
                        ("Target.attachToTarget", None) => json!({ "sessionId": "S1" }),
                        ("Network.getCookies", Some("S1")) => json!({ "cookies": cookies }),
                        ("Target.detachFromTarget", None) => json!({}),
                        ("Target.createTarget", None) => json!({ "targetId": "NEW" }),
                        _ => {
                            let error = json!({ "id": call["id"], "error": { "code": -32601 } });
                            socket.send(Message::text(error.to_string())).unwrap();
                            continue;
                        }
                    };
                    let event = json!({ "method": "Target.targetInfoChanged", "params": {} });
                    socket.send(Message::text(event.to_string())).unwrap();
                    let reply = json!({ "id": call["id"], "result": result });
                    socket.send(Message::text(reply.to_string())).unwrap();
                }
            }
        });
        (Chrome::Profile(dir.path().to_path_buf()), dir, calls)
    }

    #[test]
    fn endpoint_accepts_loopback_http_only() {
        for good in [
            "http://127.0.0.1:9223",
            "http://127.0.0.1:9223/",
            " http://localhost:9222 ",
            "http://[::1]:9223",
            "http://127.0.0.2:9223",
        ] {
            assert!(Endpoint::parse(good).is_some(), "{good}");
        }
        for bad in [
            "https://127.0.0.1:9223",
            "http://192.168.1.10:9223",
            "http://example.com:9223",
            "http://127.0.0.1:9223/json",
            "http://user:pw@127.0.0.1:9223",
            "http://127.0.0.1:9223?x=1",
            "ws://127.0.0.1:9223",
            "127.0.0.1:9223",
        ] {
            assert!(Endpoint::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(
            Endpoint::parse("http://LOCALHOST:9223").unwrap().url(),
            "http://localhost:9223"
        );
    }

    #[test]
    fn select_prefers_env_then_profile_then_endpoint() {
        let none = |_: &str| None;
        let config = parse("").unwrap().chrome;
        assert_eq!(
            select(&config, "linux", &none).unwrap().location(),
            DEFAULT_ENDPOINT
        );

        let config = parse("[chrome]\nuser_data_dir = \"default\"\n")
            .unwrap()
            .chrome;
        let windows =
            |key: &str| (key == "LOCALAPPDATA").then(|| "C:\\Users\\me\\AppData\\Local".to_owned());
        let chrome = select(&config, "windows", &windows).unwrap();
        assert_eq!(chrome.mode(), "profile");
        assert_eq!(
            chrome,
            Chrome::Profile(
                PathBuf::from("C:\\Users\\me\\AppData\\Local")
                    .join("Google")
                    .join("Chrome")
                    .join("User Data")
            )
        );
        let linux = |key: &str| (key == "HOME").then(|| "/home/me".to_owned());
        assert_eq!(
            select(&config, "linux", &linux).unwrap(),
            Chrome::Profile(PathBuf::from("/home/me/.config/google-chrome"))
        );

        let env = |name: &str| (name == ENDPOINT_ENV).then(|| "http://127.0.0.1:9333".to_owned());
        assert_eq!(
            select(&config, "linux", &env).unwrap().location(),
            "http://127.0.0.1:9333"
        );
        let remote = |_: &str| Some("http://10.0.0.5:9223".to_owned());
        assert_eq!(
            select(&config, "linux", &remote).unwrap_err().code,
            "cdp_endpoint_invalid"
        );

        let relative = parse("[chrome]\nuser_data_dir = \"Chrome/User Data\"\n")
            .unwrap()
            .chrome;
        assert_eq!(
            select(&relative, "linux", &none).unwrap_err().code,
            "cdp_profile_invalid"
        );
    }

    #[test]
    fn picks_one_unexpired_unpartitioned_cookie() {
        let token = sample_token(LATER);
        let mut partitioned = cookie(COOKIE_NAME, ".splice.com", "other", 5_000.0);
        partitioned["partitionKey"] = json!({ "topLevelSite": "https://example.com" });
        let cookies = vec![
            cookie(COOKIE_NAME, ".splice.com", &token, 5_000.0),
            cookie(COOKIE_NAME, ".splice.com", &token, 6_000.0),
            cookie(COOKIE_NAME, ".splice.com", "stale", 10.0),
            cookie(COOKIE_NAME, ".example.com", "elsewhere", 5_000.0),
            cookie("_other", ".splice.com", "other", 5_000.0),
            partitioned,
        ];
        assert_eq!(pick_token(&cookies, NOW).unwrap(), token);

        let session_cookie = vec![cookie(COOKIE_NAME, "splice.com", &token, -1.0)];
        assert_eq!(pick_token(&session_cookie, NOW).unwrap(), token);

        let two = vec![
            cookie(COOKIE_NAME, ".splice.com", "a.b.c", 5_000.0),
            cookie(COOKIE_NAME, "splice.com", "d.e.f", 5_000.0),
        ];
        assert_eq!(pick_token(&two, NOW).unwrap_err().code, "session_ambiguous");
        assert_eq!(
            pick_token(&cookies[2..], NOW).unwrap_err().code,
            "session_missing"
        );
    }

    #[test]
    fn port_reads_the_token_without_printing_it() {
        let token = sample_token(LATER);
        let (chrome, requests) = serve_port(FakePort::with(vec![
            cookie("_other", ".splice.com", "x", 5_000.0),
            cookie(COOKIE_NAME, ".splice.com", &token, 5_000.0),
        ]));
        let session = read_session(&chrome, NOW).unwrap();
        assert_eq!(session.origin, TokenOrigin::Chrome);
        assert_eq!(session.location, chrome.location());
        assert!(!format!("{session:?}").contains(&token));
        assert_eq!(requests.recv().unwrap(), "GET /json/list HTTP/1.1");
        let call: Value = serde_json::from_str(&requests.recv().unwrap()).unwrap();
        assert_eq!(call["method"], "Network.getCookies");
        assert_eq!(call["params"]["urls"], json!([COOKIE_URL]));
    }

    #[test]
    fn expired_jwt_gets_the_chrome_hint() {
        let (chrome, _requests) = serve_port(FakePort::with(vec![cookie(
            COOKIE_NAME,
            ".splice.com",
            &sample_token(10),
            5_000.0,
        )]));
        let error = read_session(&chrome, NOW).unwrap_err();
        assert_eq!(error.code, "session_expired");
        assert!(error.hint.contains("Chrome"));
    }

    #[test]
    fn port_refuses_a_socket_off_the_endpoint() {
        let mut fake = FakePort::with(vec![]);
        fake.ws_host = Some("evil.example:80".to_owned());
        let (chrome, _requests) = serve_port(fake);
        assert_eq!(read_session(&chrome, NOW).unwrap_err().code, "cdp_failed");
    }

    #[test]
    fn port_needs_an_open_page() {
        let mut fake = FakePort::with(vec![]);
        fake.pages = false;
        let (chrome, _requests) = serve_port(fake);
        assert_eq!(read_session(&chrome, NOW).unwrap_err().code, "cdp_no_page");
    }

    #[test]
    fn closed_port_is_unreachable() {
        let port = port_of(&TcpListener::bind("127.0.0.1:0").unwrap());
        let chrome = Chrome::Port(Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap());
        assert_eq!(
            read_session(&chrome, NOW).unwrap_err().code,
            "cdp_unreachable"
        );
        assert_eq!(probe(&chrome)["reachable"], false);
    }

    #[test]
    fn port_open_and_probe_use_the_http_side() {
        let (chrome, requests) = serve_port(FakePort::with(vec![]));
        open_sign_in(&chrome).unwrap();
        assert_eq!(
            requests.recv().unwrap(),
            format!("PUT /json/new?{SIGN_IN_URL} HTTP/1.1")
        );
        let report = probe(&chrome);
        assert_eq!(report["reachable"], true);
        assert_eq!(report["browser"], "Chrome/150.0");
    }

    #[test]
    fn profile_attaches_to_a_splice_tab_and_detaches() {
        let token = sample_token(LATER);
        let (chrome, _dir, calls) = serve_profile(
            vec![cookie(COOKIE_NAME, ".splice.com", &token, 5_000.0)],
            false,
        );
        let session = read_session(&chrome, NOW).unwrap();
        assert_eq!(session.origin, TokenOrigin::Chrome);
        assert_eq!(session.location, chrome.location());
        assert!(!format!("{session:?}").contains(&token));
        let calls: Vec<Value> = calls.try_iter().collect();
        let methods: Vec<&str> = calls
            .iter()
            .map(|call| call["method"].as_str().unwrap())
            .collect();
        assert_eq!(
            methods,
            [
                "Target.getTargets",
                "Target.attachToTarget",
                "Network.getCookies",
                "Target.detachFromTarget"
            ]
        );
        assert_eq!(calls[1]["params"]["targetId"], "SPLICE");
        assert_eq!(calls[2]["sessionId"], "S1");
        assert_eq!(calls[2]["params"]["urls"], json!([COOKIE_URL]));
    }

    #[test]
    fn profile_open_creates_a_tab() {
        let (chrome, _dir, calls) = serve_profile(vec![], false);
        open_sign_in(&chrome).unwrap();
        let call = calls.recv().unwrap();
        assert_eq!(call["method"], "Target.createTarget");
        assert_eq!(call["params"]["url"], SIGN_IN_URL);
        assert_eq!(probe(&chrome)["reachable"], true);
    }

    #[test]
    fn profile_denied_dialog_is_refused() {
        let (chrome, _dir, _calls) = serve_profile(vec![], true);
        assert_eq!(read_session(&chrome, NOW).unwrap_err().code, "cdp_refused");
    }

    #[test]
    fn profile_needs_a_valid_active_port_file() {
        let dir = tempfile::tempdir().unwrap();
        let chrome = Chrome::Profile(dir.path().to_path_buf());
        assert_eq!(
            read_session(&chrome, NOW).unwrap_err().code,
            "cdp_unreachable"
        );
        assert_eq!(probe(&chrome)["activePortFile"], false);

        for bad in [
            "9223\n/devtools/page/x",
            "0\n/devtools/browser/x",
            "9223\n/devtools/browser/../x",
            "9223",
        ] {
            std::fs::write(dir.path().join(ACTIVE_PORT_FILE), bad).unwrap();
            assert_eq!(
                read_session(&chrome, NOW).unwrap_err().code,
                "cdp_failed",
                "{bad}"
            );
        }
    }
}
