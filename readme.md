# spliceclaw

[![CI](https://github.com/eiei114/spliceclaw/actions/workflows/ci.yml/badge.svg)](https://github.com/eiei114/spliceclaw/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

自分の Splice セッション（Firefox、OS のキーリング、環境変数のどれか）で、Sounds のサンプルを探す CLI。Splice 非公式。Splice とは無関係。

cookie の `_splice_token_prod` だけを読み取り専用で使う。値は表示しない。ブラウザの Keychain と `key4.db` は解かない。

## 認証

認証は [crawlkit](https://github.com/openclaw/crawlkit) 系のアプリ（discrawl、slacrawl など）と同じ形にしている。設定ファイルにはトークンの置き場所だけを書き、トークン本体は書かない。

設定ファイルは `--config`、`SPLICECLAW_CONFIG`、`~/.config/spliceclaw/config.toml` の順で探す。無ければ既定値で動く。`spliceclaw init` で既定の設定を書き出す。

```toml
version = 1

[splice]
token_source = "auto"            # auto | env | keyring | firefox | none
token_env = "SPLICECLAW_TOKEN"
token_keyring_service = "spliceclaw"
token_keyring_account = "splice_token"

[firefox]
profile = ""                     # 空なら既定のプロファイル
```

| `token_source` | 読む順番 |
| --- | --- |
| `auto`（既定） | 環境変数 → OS のキーリング → Firefox |
| `env` | 環境変数 → OS のキーリング |
| `keyring` | OS のキーリングだけ |
| `firefox` | Firefox の cookie だけ |
| `none` | Splice に接続しない |

`--profile` を付けると、設定に関係なく Firefox を使う。`auto` では、キーリングのトークンが期限切れでも Firefox に新しいセッションがあればそちらを使う。

OS のキーリングは macOS の Keychain、Windows の資格情報マネージャー、Linux の Secret Service。トークンを入れるのは `auth login` だけで、CLI 引数では渡さない。

```powershell
spliceclaw auth login --from-firefox            # Firefox の cookie をキーリングへ写す
some-local-helper | spliceclaw auth login --with-token   # パイプから読む。端末からの入力は拒否する
spliceclaw auth logout                          # キーリングから消す。Firefox には触らない
```

Windows の資格情報マネージャーでは `splice_token.spliceclaw` という名前で見える。

`doctor` は、設定ファイルの場所と、環境変数とキーリングにトークンがあるかどうかだけを出す。値は出さない。`auth status` はどこから読んだか（`env`、`keyring`、`firefox`）を `token.source` に出す。

## コマンド

```powershell
spliceclaw init
spliceclaw doctor
spliceclaw auth status
spliceclaw auth status --live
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
