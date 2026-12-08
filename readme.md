# spliceclaw

[![CI](https://github.com/eiei114/spliceclaw/actions/workflows/ci.yml/badge.svg)](https://github.com/eiei114/spliceclaw/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

自分の Splice セッション（Chrome、Firefox、OS のキーリング、環境変数のどれか）で、Sounds のサンプルを探す CLI。Splice 非公式。Splice とは無関係。

cookie の `_splice_token_prod` だけを使う。値は表示しない。ブラウザの暗号（Chrome の App-Bound Encryption、Keychain、`key4.db`）は解かない。

## 認証

認証は [crawlkit](https://github.com/openclaw/crawlkit) 系のアプリ（discrawl、slacrawl など）と同じ形にしている。設定ファイルにはトークンの置き場所だけを書き、トークン本体は書かない。

設定ファイルは `--config`、`SPLICECLAW_CONFIG`、`~/.config/spliceclaw/config.toml` の順で探す。無ければ既定値で動く。`spliceclaw init` で既定の設定を書き出す。

```toml
version = 1

[splice]
token_source = "auto"            # auto | env | keyring | chrome | firefox | none
token_env = "SPLICECLAW_TOKEN"
token_keyring_service = "spliceclaw"
token_keyring_account = "splice_token"

[chrome]
endpoint = "http://127.0.0.1:9223" # 常駐 Chrome の DevTools ポート。SPLICECLAW_CDP で上書き
user_data_dir = ""               # "default" で普段の Chrome を読む（下の「普段の Chrome」）

[firefox]
profile = ""                     # 空なら既定のプロファイル
```

| `token_source` | 読む順番 |
| --- | --- |
| `auto`（既定） | 環境変数 → OS のキーリング → Chrome → Firefox |
| `env` | 環境変数 → OS のキーリング |
| `keyring` | OS のキーリングだけ |
| `chrome` | Chrome だけ |
| `firefox` | Firefox の cookie だけ |
| `none` | Splice に接続しない |

`--profile` を付けると、設定に関係なく Firefox を使う。`auto` では、キーリングのトークンが期限切れでもブラウザに新しいセッションがあればそちらを使う。

### Chrome

DevTools プロトコル（CDP）で Chrome の開いているタブにつなぎ、`Network.getCookies` で `https://splice.com/` の cookie だけを Chrome に出してもらう。Chrome の cookie ファイルは開かないので、Chrome を開いたままでよく、暗号も解かない。つなぐ先は2通りある。

| 方式 | 設定 | つなぎ方 |
| --- | --- | --- |
| 常駐 Chrome（既定） | `[chrome] endpoint` | `--remote-debugging-port` で開いた Chrome の `/json` からタブを選ぶ |
| 普段の Chrome | `[chrome] user_data_dir = "default"` | `User Data` の `DevToolsActivePort` からブラウザのソケットを読み、タブに接続して聞き、切り離す |

`SPLICECLAW_CDP` があればそれ（常駐 Chrome）、なければ `user_data_dir`、どちらもなければ `endpoint` を使う。

#### 常駐 Chrome

[fabcli](https://github.com/eiei114/fabcli)・sfabcli・mixamocli と同じ、`--remote-debugging-port` 付きで開いておく Chrome。

```powershell
# Chrome 136 以降は既定のプロファイルでデバッグポートを開けないので、専用の --user-data-dir を使う
& "$env:ProgramFiles\Google\Chrome\Application\chrome.exe" --remote-debugging-port=9223 --user-data-dir="$HOME\.chrome-cdp"
spliceclaw auth open          # その Chrome に splice.com を開く。ここでサインインする
spliceclaw auth status --live
```

接続先は `127.0.0.1`・`localhost`・`::1` の `http://` だけ受け付ける。デバッグポートが開いている間は、同じ PC のプログラムならその Chrome を操作できる。使わないときは閉じる。

#### 普段の Chrome

いつも使っている Chrome のログインをそのまま使う。Chrome 144 以降で、`chrome://inspect/#remote-debugging` から「リモートデバッグを許可」にしておく。`DevToolsActivePort` 以外の Chrome のファイルは開かない。

```toml
[chrome]
user_data_dir = "default"   # Windows は %LOCALAPPDATA%\Google\Chrome\User Data。別の場所は絶対パスで書く
```

Chrome は接続のたびに許可のダイアログを出す（60 秒待つ）。許可している間は「自動テスト ソフトウェアによって制御されています」の帯が出る。毎回出ないように、一度 `spliceclaw auth login --from-chrome` でキーリングへ写し、以後はキーリングから読む。期限が切れたらもう一度写す。

プロファイルを複数開いているときは、Chrome が決めた1つにつながる。読みたいプロファイルだけを開いておく。

#### 読めなかったとき

`auto` で Chrome も Firefox も読めなかったときは、Chrome の理由を返す。Firefox 側の理由を見たいときは `token_source = "firefox"` か `--profile` を使う。Chrome が動いていないと、`auto` は接続を待つぶん最大 1 秒ほど遅くなる。

OS のキーリングは macOS の Keychain、Windows の資格情報マネージャー、Linux の Secret Service。トークンを入れるのは `auth login` だけで、CLI 引数では渡さない。

```powershell
spliceclaw auth login --from-chrome             # Chrome の cookie をキーリングへ写す
spliceclaw auth login --from-firefox            # Firefox の cookie をキーリングへ写す
some-local-helper | spliceclaw auth login --with-token   # パイプから読む。端末からの入力は拒否する
spliceclaw auth logout                          # キーリングから消す。ブラウザには触らない
```

Windows の資格情報マネージャーでは `splice_token.spliceclaw` という名前で見える。

`doctor` は、設定ファイルの場所と、環境変数とキーリングにトークンがあるかどうか、Chrome が応答するかどうかだけを出す。値は出さず、DevTools の接続も開かないので、普段の Chrome でもダイアログは出ない。`auth status` はどこから読んだか（`env`、`keyring`、`chrome`、`firefox`）を `token.source` に出す。

## コマンド

```powershell
spliceclaw init
spliceclaw doctor
spliceclaw auth status
spliceclaw auth status --live
spliceclaw auth open
spliceclaw auth login --from-chrome
spliceclaw auth login --from-firefox
spliceclaw auth logout
spliceclaw search footstep --live
spliceclaw link <catalog-uuid> --live --preview
spliceclaw link <catalog-uuid> --live --confirm
spliceclaw download <catalog-uuid> --live --confirm
```

`search` は購入しない。結果の `previewUrl` は試聴用で、クレジットは減らない。

`link` はファイルを保存せず URL だけ出す。`download` はその URL を `splice-downloads` に保存する。未購入の本ファイルは `--confirm` があるときだけ 1 クレジットで購入する。`--preview` は試聴 MP3 だけで、購入しない。

既定の種類は one-shot。ループも含めるときは `--category any`。

## まだやらないこと

パック一括、いいね、スタック、プレセット、他人のアカウント。

## リポジトリ

https://github.com/eiei114/spliceclaw

crates.io へは出していない。

## License

MIT OR Apache-2.0. `license-mit` と `license-apache`。
