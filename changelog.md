# Changelog

## Unreleased

- Read the Splice token from the resident Chrome that fabcli, sfabcli, and mixamocli share, over the DevTools protocol (default `http://127.0.0.1:9223`, `[chrome] endpoint` or `SPLICECLAW_CDP`). Only the `https://splice.com/` cookies are requested with `Network.getCookies`; no Chrome file is opened and no encryption is broken, so Chrome can stay open. Loopback `http://` endpoints only.
- `token_source = "auto"` now reads the env var, the OS keyring item, the resident Chrome, then Firefox. `token_source = "chrome"` reads Chrome only. `--profile` still forces Firefox.
- `spliceclaw auth open` opens splice.com in the resident Chrome for sign-in. `spliceclaw auth login --from-chrome` copies the token into the OS keyring.
- `doctor` reports whether the resident Chrome answers (`chromeCdp`) without requesting cookies.
- `[chrome] user_data_dir` reads your everyday Chrome instead (`"default"` is the OS's standard Chrome directory). Allow remote debugging at chrome://inspect/#remote-debugging (Chrome 144+); spliceclaw reads `DevToolsActivePort`, attaches to one tab over the browser socket, asks it for the splice.com cookies, and detaches. Chrome asks for permission on every connection, so `auth login --from-chrome` once and read the keyring after that. A denied dialog returns `cdp_refused`.
- Auth now follows crawlkit apps such as discrawl and slacrawl. A config file (`--config`, `SPLICECLAW_CONFIG`, or `~/.config/spliceclaw/config.toml`) sets `token_source`, `token_env`, and the OS keyring item. It never holds the token.
- `token_source = "auto"` (default) reads `SPLICECLAW_TOKEN`, then the OS keyring item `spliceclaw/splice_token`, then the Firefox cookie. `env`, `keyring`, `firefox`, and `none` select one path.
- `spliceclaw auth login --from-firefox` or `--with-token` (stdin pipe only) stores the token in the macOS Keychain, Windows Credential Manager, or Secret Service. `spliceclaw auth logout` removes it.
- `spliceclaw init` writes the default config.
- `doctor` reports the config path and whether the env var and keyring item hold a token, never the value. `auth status` and `search` report `token.source` and `token.path`.
- Accept optional `SPLICECLAW_TOKEN` as a durable session fallback when Firefox cookies are unavailable (bird-style env transport). Token values are still never printed. `--profile` keeps the Firefox-only path.

## 0.1.0

- Search your own Splice Sounds samples from the Firefox session on Windows and macOS.
- `spliceclaw search` returns one-shot samples and preview links without spending credits.
- `spliceclaw link` prints one URL and does not save a file.
- `spliceclaw download` saves one audio file.
- An unlicensed source file spends one credit only when `--confirm` is set.
- Cookie values and signed URLs are not written to the repository.
- crates.io publication is off.
