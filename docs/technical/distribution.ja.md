# 配布

[← ドキュメント](../README.ja.md) ・ [← SmartCut](../../README.ja.md) ・ [English](distribution.md)

## AppImage

```bash
gui/jammy/setup.sh /path/to/root          # 初回のみ（22.04 の root と FFmpeg）
JAMMY=/path/to/root gui/jammy/build.sh    # AppImage と tar.gz
# -> <root>/build/smartcut/gui/src-tauri/target/release/bundle/appimage/
```

成果物は 179.9 MB で、共有ライブラリ 633 個を同梱している。WebKitGTK 4.1 も、
`libavcodec` / `libavformat` / `libavutil` / `libavfilter` / `libswscale` /
`libswresample` も入っているので、**動かす側に ffmpeg を入れる必要はない**。
ライブラリは linuxdeploy が `ldd` を辿って集める。

| 条件 | 値 |
|---|---|
| 必要な glibc | 2.35 以上（Ubuntu 22.04 / Debian 12 / Fedora 36 以降） |
| FUSE | 必要（または `--appimage-extract-and-run`） |
| ALSA | `libasound.so.2`（同梱しない。後述） |
| ビルド環境 | Ubuntu 22.04、glibc 2.35。FFmpeg 7.1.5 はソースからビルド |

AppImage の仕組み上 glibc だけは同梱できない。そのため、ビルドしたシステムの glibc
がそのまま動作条件の下限になる。0.8.11 までは Debian 13 の開発用 VM でビルドして
いたので、下限は 2.39 だった。

### Ubuntu 22.04 でビルドする

[AppImage のカタログ](https://appimage.github.io)は、サポート期間内でいちばん古い
Ubuntu LTS で動くことを掲載の条件にしており、テストも 22.04 で行う。そこで 0.8.12
からは、AppImage と tar.gz を Ubuntu 22.04 の root の中でビルドしている。
`gui/jammy/setup.sh` はこの root を管理者権限なしで作る。ユーザー名前空間
（`unshare --map-auto`）の中なら apt も dpkg もそのまま動くので、ホストには何も
インストールしない。

22.04 には FFmpeg 7.1 が無く、エンコーダも古い（SVT-AV1 は 0.9、x265 は 3.5）。
そこで FFmpeg 7.1.5 と、SmartCut が FFmpeg 経由で使う外部ライブラリをすべて
ソースからビルドする。版は **Debian 13 に入っているものに揃えた**。

| ライブラリ | 版 | 用途 |
|---|---|---|
| x264 | 0.164（31e19f9） | H.264 の再エンコードとプロキシ |
| x265 | 4.1 | HEVC の再エンコード |
| SVT-AV1 / rav1e / libaom | 2.3.0 / 0.7.1 / 3.12.1 | AV1 の再エンコード。この順に試す |
| libvpx | 1.15.0 | VP9 の再エンコード |
| dav1d | 1.5.1 | AV1 のデコード。FFmpeg 内蔵の AV1 デコーダはハードウェア支援が前提 |
| libvpl、nv-codec-headers | 2.14.0、12.2.72.0 | QSV と NVENC のプロキシ |
| libopus、libmp3lame、libvorbis | 22.04 のもの | 音声を同じコーデックのまま再エンコードするとき |

FFmpeg 内蔵のコーデック・コンテナ・プロトコルは 1 つも削っていない。SmartCut は
デコーダを入力から、マルチプレクサを出力の拡張子から選ぶので、一覧を絞ると開けない
ファイルが出てくる。VAAPI・VDPAU・OpenCL・Vulkan は外した。どれも使っておらず、
それぞれ別のライブラリを引き込むからである。

0.8.14 からは `.deb` も同じ root でビルドし、ここで作った FFmpeg を同梱する（後述）。
`build-linux.sh` を引数なしで実行すると、AppImage・tar.gz・deb の 3 つができる。

**出力は Debian 13 版と一致する。** 8 本の録画（MPEG-2、TS と MP4 の H.264、HEVC、
AV1、VP9、BDAV 2 本）から 10 通りのカットを作り（うち 2 つはコンテナを変える）、
同じ VM の上で 0.8.11 の Debian 版と 0.8.12 の tar.gz を比べた。6 本はバイト単位で
一致し、1 本はパケット単位で一致した（MKV はセグメント UID を毎回乱数で書く）。
HEVC・AV1・VP9 の 3 本は約 1,000 パケットのうち 4〜5 個が違うが、デコードした
映像は完全に一致する（両者の PSNR が無限大）。違うのは、エンコーダがストリームに
書き込むコンパイラ名である。なお、マシンが違えば再エンコード部分は一致しない。
x264 や x265 の出力はスレッド数で変わるためである。

### AppRun.wrapped が 0770 だった

0.8.11 までの AppImage では、中の `AppRun.wrapped` が 0770 になっていた。Tauri は
ダウンロードしたツールをこの権限で保存し、linuxdeploy は渡された AppRun を権限ごと
複製する。squashfs の中ではファイルの所有者が root なので、AppImage のランタイムを
使わずにイメージをマウントすると（カタログのテストが使う `firejail --appimage` が
これにあたる）、一般ユーザーはアプリを起動できない。ランタイム自身の FUSE マウント
では全ファイルが起動した人の所有に見えるので、気付かなかった。

いまは `build-linux.sh` がキャッシュの権限を直し、所有者しか実行できないファイルが
AppDir に残っていればそこで止まる。0.8.11 の AppImage と tar.gz は、2026-09-28 に
この修正を入れて作り直したものに差し替えた。違いは権限だけである。

### なぜ `NO_STRIP=1` を付けるのか

付けないと、以前は linuxdeploy が同梱するライブラリごとに `Strip call failed` で
落ちていた（`failed to run linuxdeploy`）。2026-08-28 の時点では再現しなくなって
おり、素のビルドでも通る。

成果物のサイズはどちらでも同じである。v0.1.1 を両方の条件でビルドしたところ、
どちらも 184,515,064 バイトだった（md5 が違うのは squashfs のタイムスタンプによる
もので、strip が削れるバイトは無い）。Debian の共有ライブラリはもとから strip 済み
である。**付けておいて損は無い**ので、`NO_STRIP=1` は残してある。

### ALSA は同梱しない

音声再生（cpal）を入れたことで、バイナリが `libasound.so.2` と `libjack.so.0` を
dlopen ではなく DT_NEEDED で直接参照するようになった。どちらも linuxdeploy が
参照する AppImage の除外リストに載っているので、`ldd` を辿る同梱の対象から外れ、
**動作中のシステム側のものが使われる**。

libasound2 はデスクトップ Linux ならまず入っているし、ALSA を抱え込むと環境を
またいだときにかえって壊れやすいので、除外のままにしてある。何が同梱されているかは
展開して確認できる。

```bash
./SmartCut_0.9.22_amd64.AppImage --appimage-extract >/dev/null
ldd squashfs-root/usr/bin/smartcut | grep -E 'asound|jack|pulse'
# libasound.so.2 / libjack.so.0 -> /lib/x86_64-linux-gnu/...   (システム側)
# libpulse.so.0                 -> squashfs-root/usr/bin/../lib/...  (同梱)
```

### 確認したこと

AppImage 自体で動作を確認している。素材を開く、走査する（サムネイル 266 枚、シーン
55 点）、`Ctrl+D` で CM 検出、カット、無劣化バッジの切り替わり、いずれも動く。

ライブラリの解決は別のマシンでも確認できる。`DISPLAY` を外して起動すると
「GTK を初期化できない」まで到達して落ちる。ライブラリが足りなければもっと手前で
止まるので、そこまで進めば依存関係は満たされている。

音声再生を入れたあとのビルドでは、AppImage 自体で `mpeg2.ts` を開き（無劣化点
41 個、720x480、29.97 fps、音声あり）、サムネイル 41 枚を走査し、`Space` で
再生した。再生は 4 秒で 117 フレーム進み、ALSA 関係のエラーも panic も出なかった。

0.8.12 の AppImage は、何も入っていない Ubuntu 22.04 の root に、カタログのテストが
入れるパッケージだけを足して起動した（Xvfb、icewm、libasound2、libjack0、Mesa、
CJK フォント。bubblewrap も GTK も無い）。BDAV のクリップを編集画面で開き、
サムネイル・シーン点・レベルメーターまで表示された。カタログの `check-libc.sh` の
結果は `GLIBC_2.35` と静的ランタイムで、`appdir-lint.sh` にも致命的な指摘は無い。

## tar.gz と deb

```bash
JAMMY=/path/to/root gui/jammy/build.sh   # AppImage・tar.gz・deb（Ubuntu 22.04 の root）
# -> gui/src-tauri/target/release/bundle/linux/SmartCut-0.9.22-linux-x86_64.tar.gz
# -> gui/src-tauri/target/release/bundle/linux/smartcut_0.9.22_amd64.deb
```

同じビルドを 2 通りに詰めている。どちらも GUI を `smartcut`、コマンド
ライン版を `smartcut-cli` という名前でインストールする。プログラム名は SmartCut
で、コマンドとして打つのは `smartcut` である。

cargo のクレート名は `gui` なので、放っておくと Tauri はそのまま `/usr/bin/gui` に
インストールしてしまう。1 つのアプリが占有してよい名前ではない。`tauri.conf.json` の
`mainBinaryName` で `smartcut` に固定してある（0.2.0 以降。それ以前は Windows 用
だけに設定されていた）。一方 Tauri が書き出すバンドル*ファイル*の名前は
`productName` に従うので、`SmartCut_0.9.22_amd64.deb` になる。deb のパッケージ名
`smartcut` と食い違うのはこのためである。`build-linux.sh` は両方を
`tauri.conf.json` から読む。

| 成果物 | サイズ | FFmpeg | 必要条件 |
|---|---|---|---|
| `SmartCut-0.9.22-linux-x86_64.tar.gz` | 196.4 MB | 同梱 | glibc 2.35 以上。FUSE 不要 |
| `smartcut_0.9.22_amd64.deb` | 32.2 MB | 同梱（`/usr/lib/smartcut`） | Ubuntu 22.04 以降、Debian 13 以降 |

tar.gz の中身は、AppImage と同じ AppDir を展開したものである。linuxdeploy が
`ldd` を辿って集めた 633 個のライブラリがそのまま `app/` にある。`./smartcut` は
AppRun を呼ぶ数行のスクリプトで、`./smartcut-cli` は `LD_LIBRARY_PATH` を
`app/usr/lib` に向けて CLI を呼ぶ。AppImage が動く環境ならどこでも動き、FUSE は
不要である。gzip なので、squashfs+zstd の AppImage より 16 MB 大きい。

### 同じライブラリが 3 つ入っていた

linuxdeploy は `ldd` が挙げた名前をそのまま複製する。`libfoo.so` と
`libfoo.so.0` は -dev パッケージが持つ `libfoo.so.0.1.2` へのシンボリックリンク
なので、実体をたどって 3 つとも実ファイルとして入っていた。librsvg なら 6.2 MB が
3 回である。合計 19.4 MB、524 MB のうちの 3.7% になる。

ローダーが開くのは SONAME の 1 つだけで、残り 2 つは名前でしかない。そこで
`build-linux.sh` は tar に詰める前にシンボリックリンクへ戻す。**gzip 自身では
気付けない。**遡れるのは 32 KB 前までで、複製どうしは数 MB 離れているためである
（AppImage 側に同じ問題が無いのは、squashfs が同一ブロックを共有するからである）。

対象は `usr/lib` の 64 KB 超に限っている。`usr/share/doc` の copyright も重複して
いるが、あるパッケージのライセンスを別のパッケージのものへのリンクに置き換える
のは避けた。

圧縮そのものは `gzip -9` にした。既定の 6 との差は 0.9 MB で、かかる時間は 1 分
である。zstd や xz にすればさらに 40〜55 MB 小さくなるが（実測で `zstd -19` が
163 MB、`xz -9` が 146 MB）、展開に必要なものが増えるので gzip のままにしてある。

deb は FFmpeg とエンコーダーだけを同梱し、ほかはシステムのものを使う。0.8.13 までの
deb はシステムの FFmpeg 7.1 にリンクしていたので、Debian 13 と Ubuntu 25.04 以降にしか
入らなかった。Ubuntu 22.04 と 24.04 には FFmpeg 7.1 が無い。

同梱するのは、2 つのバイナリが `/opt/ff` から実際に読み込むライブラリ 16 本
（libav* 8 本と x264・x265・SVT-AV1・rav1e・aom・libvpx・dav1d・libvpl）である。
`ldd` でたどって SONAME の名前で `/usr/lib/smartcut` に置き、バイナリには
RUNPATH `/usr/lib/smartcut` を、ライブラリには `$ORIGIN` を付ける。ほかのパッケージと
ぶつからない場所なので、システムに別の FFmpeg が入っていても影響しない。

依存関係は、2 つのバイナリと同梱のライブラリを 22.04 の `dpkg-shlibdeps` にかけて
生成する。版の下限が 22.04 のものになるので、それより新しいシステムならどこでも満たせる。
Ubuntu 24.04 と Debian 13 で名前が変わったもの（`libasound2t64` など）も、新しい
パッケージが古い名前を `Provides` しているので解決できる。

```
Depends: libaom3 (>= 3.2.0), libasound2 (>= 1.0.29), libbz2-1.0, libc6 (>= 2.35),
 libcairo2 (>= 1.10.0), libdbus-1-3 (>= 1.9.14), libgcc-s1 (>= 4.2),
 libgdk-pixbuf-2.0-0 (>= 2.36.9), libglib2.0-0 (>= 2.65.1), libgtk-3-0 (>= 3.21.5),
 libjavascriptcoregtk-4.1-0, liblzma5 (>= 5.1.1alpha+20120614), libmp3lame0 (>= 3.100),
 libopus0 (>= 1.1), libsoup-3.0-0 (>= 3.0.3), libstdc++6 (>= 11), libvorbis0a (>= 1.1.2),
 libvorbisenc2 (>= 1.1.2), libwebkit2gtk-4.1-0 (>= 2.41.90), zlib1g (>= 1:1.2.0.2)
```

`libaom3` は、同梱の `libaom.so.3` と同じ名前のライブラリを 22.04 が持っているために
入る。実行時に読むのは同梱のほうで、どのシステムにもあるパッケージなので残した。
同梱のライブラリにはパッケージが無いので、`dpkg-shlibdeps` には
`--ignore-missing-info` を付ける。そのままでは抜けに気付けないので、`build-linux.sh` は
2 つのバイナリと同梱のライブラリが直接読み込むライブラリ（`NEEDED`）を 1 つずつ調べ、
同梱も依存関係の指定もされていないものがあればビルドを止める。

Tauri が生成する deb の依存関係は `libwebkit2gtk-4.1-0, libgtk-3-0` の 2 つだけで、
FFmpeg も音声コーデックも現れない。それだけでも自前で作り直す理由になる。ほかに
追加しているのは、`.desktop` ファイル（`Exec=smartcut %f`、
`StartupWMClass=smartcut`、MPEG-2 TS と MP4 の MimeType）、32/128/256 の hicolor
アイコン、`copyright`、`changelog.Debian.gz` である。

Tauri は詰める直前にバンドル種別をバイナリへ刻印する（`UNKNOWN` → `DEB` /
`APPIMAGE`）ので、`target/release/smartcut` には最後にビルドしたバンドルの刻印しか
残らない。そのためバイナリはバンドルごとに別の場所から取っている。deb 用は Tauri の
deb から、tar.gz 用は AppDir からである。

### 確認したこと

- 何も入っていない Ubuntu 22.04（ubuntu-base 22.04.5）に
  `apt install ./smartcut_0.9.22_amd64.deb` で入る。依存関係はすべて解決し、
  2 つのバイナリとも読めないライブラリは無い。
  `smartcut-cli` は `/usr/lib/smartcut/libavcodec.so.61` を使う。
- そこで切り出した結果（放送録画の 30 秒）が、tar.gz 版の `smartcut-cli` と md5 まで
  一致する。
- Debian 13 の開発 VM でも `apt-get -s install` が依存関係を解決する。
- VM の sudo にパスワードが必要なので、Debian 13 への実際のインストールは試していない。
  Ubuntu 24.04 では試していない。

### APT リポジトリ

deb は Releases に置くほか、署名した APT リポジトリとして
[DeepRegular/smartcut-apt](https://github.com/DeepRegular/smartcut-apt) の
GitHub Pages（`https://deepregular.github.io/smartcut-apt/`）にも置いている。
一度登録すれば、新しい版は `apt upgrade` で入る。

```bash
sudo curl -fsSLo /usr/share/keyrings/smartcut.gpg https://deepregular.github.io/smartcut-apt/smartcut.gpg
sudo curl -fsSLo /etc/apt/sources.list.d/smartcut.sources https://deepregular.github.io/smartcut-apt/smartcut.sources
sudo apt update && sudo apt install smartcut
```

公開は `gui/publish-apt.sh` で、開発 VM で `gui/jammy/build.sh` が作った deb を
渡す（`FLATPAK_GPG_HOME=... ./gui/publish-apt.sh smartcut_0.9.22_amd64.deb`）。
`apt-ftparchive` で `Packages` と `Release` を作り、`InRelease` と `Release.gpg` に
署名して、Pages のリポジトリの main をコミット 1 つで置き換える。
スイートは `stable`、コンポーネントは `main`、アーキテクチャは amd64 だけで、
置くのは最新の版だけである。古い版は Releases から入れる。署名の鍵は Flatpak の
リポジトリと同じものを使う。`smartcut.sources` は deb822 形式で、
`Signed-By` でこの鍵だけを信用させる。

何も入っていない Ubuntu 22.04 の root で、上の手順のとおりに鍵とソースを入れ、
`apt update` と `apt install smartcut` が通ることを確かめた（署名の確認つき）。
新しい版への `apt upgrade` は、次の版を出すときに確かめる。

## Flatpak

```bash
./gui/build-flatpak.sh     # 開発 VM（Debian 13）で。署名したリポジトリとバンドル
# -> gui/src-tauri/target/flatpak/SmartCut-0.9.22-x86_64.flatpak
./gui/publish-flatpak.sh   # リポジトリを GitHub Pages へ
```

Flathub には出さない。署名した OSTree リポジトリを GitHub Pages に置き、Releases
にはバンドル（`.flatpak`）を置く。マニフェストは
`gui/flatpak/dev.smartcut.app.yml` で、アプリ ID は `tauri.conf.json` の
`identifier` と同じ `dev.smartcut.app` である。

| 項目 | 値 |
|---|---|
| ランタイム | `org.gnome.Platform//50`（freedesktop 25.08） |
| SDK 拡張 | `rust-stable//25.08`、`llvm20//25.08` |
| FFmpeg | 7.1.5。エンコーダとともにマニフェストの中でソースからビルドする |
| 大きさ | 32.4 MB（ランタイムは含まない） |
| 設定・キューの置き場所 | `~/.var/app/dev.smartcut.app/`（AppImage・deb とは別） |

FFmpeg とエンコーダ（x264・x265・SVT-AV1・dav1d・libvpx・aom・rav1e・NVENC・
libvpl）は、`gui/jammy/` と同じソース・同じ版・同じ configure でビルドする。
Linux のどの配布物でも、同じデコーダで読み、同じエンコーダで書くためである。
WebKitGTK・GTK と、lame・opus・vorbis はランタイムのものを使う。Rust のクレートは
ビルドの途中でネットワークから取る（`--share=network`）。Flathub ではこれが
許されないが、バンドルで配るぶんには問題ない。

コマンドライン版も同じバンドルに入っている。

```bash
flatpak install --user https://deepregular.github.io/smartcut-flatpak/smartcut.flatpakref
flatpak run dev.smartcut.app                              # GUI
flatpak run --command=smartcut-cli dev.smartcut.app --help  # コマンドライン版
```

### 更新の配布（GitHub Pages）

`flatpak update` で新しい版を届けるために、リポジトリを
[DeepRegular/smartcut-flatpak](https://github.com/DeepRegular/smartcut-flatpak) の
GitHub Pages（`https://deepregular.github.io/smartcut-flatpak/`）に置いている。
SmartCut 本体のリポジトリに置かないのは、clone する人全員に 120 MB の
OSTree のオブジェクトを配らないためである。

| ファイル | 中身 |
|---|---|
| `repo/` | OSTree リポジトリ（archive-z2）。最新のコミットだけを持つ |
| `smartcut.flatpakref` | `flatpak install` に渡す。リポジトリの URL・公開鍵・Flathub の場所 |
| `smartcut.flatpakrepo` | `flatpak remote-add` に渡す |

`publish-flatpak.sh` は、Pages のリポジトリの main をコミット 1 つで毎回
置き換えて force push する。git の履歴が積もらないので、サイトは 1 版分の
大きさのままである。クライアントの更新に必要なのは最新のコミットだけで、
それは OSTree のリポジトリが持っている。`build-flatpak.sh` も
`--prune-depth=0` で古いコミットを消す。

バンドルには `--repo-url` でこのリポジトリを書いてあるので、Releases の
`.flatpak` から入れた場合も、`app-origin` という名前で同じ場所から更新が届く。
`.flatpakref` から入れた場合のリモート名は `smartcut` である。

署名には、この用途だけの鍵（RSA 4096、パスフレーズ無し、指紋
`E8A2ACD236581DDDF68AE7FFA0DCC65533C608DA`）を使う。鍵のフォルダーは環境変数
`FLATPAK_GPG_HOME` で 2 本のスクリプトに渡す。秘密鍵・公開鍵・失効証明書の複製は
別の場所にも置いている。鍵を失うと、利用者に公開鍵を入れ直してもらうことになる。


| 権限 | 理由 |
|---|---|
| `--socket=x11`、`--env=GDK_BACKEND=x11` | Wayland のデスクトップでも XWayland で動かす。AppImage と tar.gz の GTK フックと同じ指定で、Tauri は Wayland で正しく動かない（tauri-apps/tauri#8541）。KDE の Wayland で、Wayland のまま動かすとボタンが押せず、タイトルバーも GTK が描いていた |
| `--filesystem=host` | 録画はほかのドライブや NAS にもある。マーク・`.keyframe`・出力は録画と同じフォルダーに書く。ポータルは 1 ファイルずつしか渡さないので、フォルダーには書けない |
| `--filesystem=xdg-config/gtk-3.0:ro` | KDE が GTK 向けに書き出す配色（`colors.css`）とタイトルバーのボタン（`window_decorations.css`）を読むため。サンドボックスの中では設定フォルダーがアプリ専用になるので、これが無いと Breeze が既定の色になる |
| `--device=all` | WebKit の GPU と、NVENC の `/dev/nvidia*` |
| `--socket=pulseaudio` | プレビューの音声 |
| `--talk-name=org.freedesktop.Notifications` | 長い処理が裏で終わったときの通知 |

### GNOME 51 ではなく 50 にした理由

ffmpeg-sys-next 7.1 は bindgen 0.70 でバインディングを作る。これを LLVM 22 の
libclang で動かすと、構造体のフィールドがすべて抜け落ちる（`_address: u8` だけの
型になり、大きさの検査でコンパイルが止まる）。GNOME 51 の SDK 拡張には LLVM 22
より古いものが無い。GNOME 50 の LLVM 20 では、C のヘッダーどおりの構造体が出る
（`AVFormatContext` が 472 バイト）。ほかの配布物は clang 14（22.04）と
clang 19（Debian 13）で作っている。ffmpeg-sys-next を上げれば GNOME 51 にできるが、
依存関係を動かすことになるので 1.0 のあとに回す。

### SDK が新しいために直したところ

マニフェストの中で次の 3 か所を直している。どれもエンコーダの中身には触れない。

| 対象 | 症状 | 直し方 |
|---|---|---|
| x265 4.1 | CMake 4 がポリシー CMP0025・CMP0054 を OLD にする行を受け付けない | 2 行を NEW にする。x265 の `if()` には引用符付きの文字列が変数名に当たる書き方が無いので、設定は変わらない |
| x265 4.1、SVT-AV1 2.3.0 の cpuinfo | CMake 4 が `cmake_minimum_required` の 3.5 未満を受け付けない | 環境変数 `CMAKE_POLICY_VERSION_MINIMUM=3.5` |
| aom 3.12.1 | `nasm -hf` に `-Ox` が無いので、NASM 3 を古いと判定する | その検査だけを外す。NASM 3 は既定で複数パスの最適化をする |

bindgen は clang の組み込みヘッダー（`limits.h` など）を clang の場所から探す。
LLVM 拡張は PATH に入らないので、SmartCut のモジュールにだけ PATH と
`-resource-dir` を渡している。

### 確認したこと

- 開発 VM（Debian 13、Xfce）にバンドルを入れて、GUI が起動する。録画を渡すと
  編集画面が開き、索引・サムネイル・音声メーターが出る。再生は音声の時計で進む。
- 同じ VM で、0.8.49 と比べたものと同じ 6 種類のカットを、バンドルの
  `smartcut-cli` と VM で直接ビルドした CLI に切らせた。.ts・.mp4・.m2ts は
  バイト単位で、.mkv はフレーム単位で一致した。
- Pages の `.flatpakref` から入れると、リモート `smartcut` が署名の確認つきで
  登録され、`flatpak update` が通る。バンドルから入れると `app-origin` が
  Pages の URL を指す。どちらも、新しい版が出たときの更新はまだ試していない。
- 何も入っていない環境へのインストールと、GNOME・KDE のデスクトップでは
  試していない。

## Windows

Linux の開発 VM から `x86_64-pc-windows-msvc` へクロスビルドしている。

```bash
./gui/build-windows.sh
# -> gui/src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis/SmartCut_0.9.22_x64-setup.exe
# -> gui/src-tauri/target/x86_64-pc-windows-msvc/release/bundle/portable/smartcut-portable-x64.zip
```

| 成果物 | サイズ | 内容 |
|---|---|---|
| NSIS インストーラ | 58.3 MB | インストール後 187.8 MB（GUI の exe、CLI の exe、FFmpeg の DLL 8 個） |
| ポータブル zip | 73.0 MB | 同じ一式。GUI は `smartcut.exe`、コマンドライン版は `smartcut-cli.exe` を実行する |

**コマンドライン版は、Linux のパッケージと同じ `smartcut-cli` という名前で
入れている。** cargo が作る CLI のバイナリ名は `smartcut` で、Windows では GUI と
同じ名前になってしまう。そこでビルドスクリプトは先に `cargo xwin` で CLI を
ビルドし、`windows-deps/smartcut-cli.exe` として置く。`tauri.windows.conf.json` は
これを DLL と同じくリソースとして指定しているので、インストール先では GUI と
同じフォルダーに入る。ポータブル zip にも同じものを入れる。0.8.0 までは、
どちらにも入っていなかった。

移植のために書き直したコードは、**音声出力の 1 か所だけ**である。ほかはすべて libav
を通るので、`Command::new` も POSIX パスも出てこない。必要だったのはリンク先の
FFmpeg と、`tauri.windows.conf.json` とビルドスクリプトの追加だけだった。ただし
サウンドカードだけは libav の外にあり、そこは Windows の流儀に合わせることになった
（「詰まった点」を参照）。

### FFmpeg をどこから持ってくるか

`ffmpeg-sys-next` は `FFMPEG_DIR` 以下の `include/` と `lib/*.lib` を見る。gyan の
shared ビルドは MSVC 形式のインポートライブラリと DLL の両方を含んでいるので、
展開してそこを指せばよい。

**7.1 系でなければならない。** VM のシステム FFmpeg は 7.1.5 で、`ffmpeg-sys-next
7.1.3` はバージョンに応じてバインディングを選ぶので、系列が違うと API が食い違う。
ところが上流は 8.1 が出た時点で 7.1 の Windows ビルドの配布をやめており、BtbN にも
gyan のサイトにも 8.1 と 9.0 しか無い。gyan の GitHub リリース
（`GyanD/codexffmpeg`）にはまだ 7.1.1 があるので、そこから取っている。

DLL は 8 個必要である。`avfilter` が `postproc` を開くので、exe のインポート
テーブルに名前が現れなくても `postproc-58.dll` が必要である。

### 動かす側に必要なもの

| 項目 | 状況 |
|---|---|
| FFmpeg | 不要（DLL を exe と一緒に配布している） |
| VC++ 再頒布可能パッケージ | 不要。exe が引く C ランタイムは UCRT（`api-ms-win-crt-*`）だけで、Windows 10 以降に標準で入っている |
| WebView2 ランタイム | 必要。Windows 11 には標準、Windows 10 でも Edge 経由でほぼ入っている。無い場合、NSIS インストーラは既定でブートストラッパを取得する（ポータブル zip は利用者任せ） |
| アーキテクチャ | x64 のみ |

### 検証

VM 上の wine 10.0 で確認している。

- **CLI の出力は Linux 版と 1 バイトも違わない。** 同じ `mpeg2.ts` に対する
  `--cut 5-10` が md5 まで一致する。索引（アクセスポイント 41 個、オープン GOP
  39 個）も同一で、境界の部分 GOP に対する再エンコード 0.3% も同じである。
  確認に使うのは、ポータブル zip を展開したフォルダーの `smartcut-cli.exe` である。
  現状、FFmpeg の DLL が解決できることを確認する方法は事実上これだけである
  （次の項目を参照）。

- GUI は wine で起動しなくなった（2026-08-27 時点）。`tao` の
  `event_loop.rs:709` で `assertion failed: subclass_result.as_bool()` に当たる。
  `SetWindowSubclass` が失敗している。これは WebView2 の初期化より前なので、
  以前ここに書いていた「1180x800 のウィンドウが出て『WebView2 ランタイムが見つかり
  ません』で止まる」という状態には、もう到達しない。

  これはビルドの退行ではない。公開済みの v0.1.0 の exe（Releases のポータブル
  zip）も、同じ wine の同じ行で panic する。原因は wine 側、comctl32 の
  サブクラス化にある。そのため「GUI を WebView2 まで到達させて DLL の解決を
  確認する」という方法は当面使えない。`DISPLAY` 無しで AppImage を起動し、GTK の
  初期化まで到達させるのと同じ発想の方法である。代わりに CLI で確認する。CLI は
  同じ DLL 一式を読み込み、Linux 版と md5 まで一致する。

wine で確認できるのはここまでである。実機の Windows で最初に見つかった不具合は、
プレビューの音が出ないことだった（後述）。wine の WASAPI はどんな形式も
受け付けるので、上の検証では捕まらない。

Tauri がバンドル種別を exe に刻印するので、インストーラのペイロードと単体の exe は
ちょうど 3 バイト違う。インストーラ側は `NSIS`、ポータブル zip 側は `UNKNOWN`
である。

### 詰まった点

- Windows でだけプレビューの音が出なかった。素材のサンプリングレートと
  チャンネル数を、そのままサウンドカードに要求していたためである。Linux でこれが
  動くのは、cpal の既定出力である ALSA の `default` が実体としては `plug` の連鎖で、
  カードにできない変換を `plug` が肩代わりするからである。**WASAPI の共有モードは
  そうした変換をしない。** 共有モードは全アプリケーションを 1 つの形式に混ぜるので、
  `IAudioClient` はその形式でしか初期化できない。違う形式を渡すと、
  `IsFormatSupported` は `S_FALSE` と「いちばん近い形式」を返す。cpal はこれを
  非対応として扱い（`is_format_supported` が `S_FALSE` を `Ok(false)` に潰す）、
  開かないまま `StreamConfigNotSupported` で終わる。

  ミキシング形式はサウンド設定で決まるので、出力を 44.1 kHz にしている PC では
  48 kHz の放送が完全に無音になっていた。5.1ch の放送をステレオ出力へ送った場合も
  同様である。デバイスにミキシング形式を問い合わせてそれに合わせ、swresample による
  レート変換とチャンネルレイアウト変換を追加して修正した
  （`playback_audio::candidates`）。素材自身のレートとサンプル形式は最初の候補として
  残してあるので、Linux ではそのまま再生される。変わるのはチャンネルの並びだけで、
  ALSA の順に並べ替える（[音声](audio.ja.md)を参照）。ALSA の
  `snd_pcm_hw_params_set_buffer_size` は割り切れないサイズを拒否し、44.1 kHz の
  882 フレームが一部のカードで失敗するので、固定期間を外した候補も末尾に追加した。

- `resampling::Context::run` の出力フレームは、サンプル数が入力と同じにしか
  ならない。レートを上げる場合（48 kHz → 96 kHz など）これでは足りず、swresample は
  溢れた分を内部に貯める。クラッシュも破綻もしないが、貯まったものは二度と
  出てこないので、再生を続けるかぎり遅延とメモリが増え続ける。現在は出力フレームを
  `入力サンプル数 × 出力レート ÷ 入力レート` で確保している。

- CRT の静的リンク（`+crt-static`）は動かなかった。`cargo xwin build` を直接
  呼べば動く。ところが `cargo tauri build --runner cargo-xwin` を経由すると、
  cargo-xwin がフラグを取り違え、静的と動的の CRT ライブラリが混ざったリンク行を
  生成する（`libucrt.lib` が落ちて `strlen` が未定義になる）。環境変数でも
  `.cargo/config.toml` でも解決しない。動的リンクでも VC++ 再頒布可能パッケージへの
  依存は生じないので、これ以上追っていない。

- cargo のバイナリ名はクレート名 `gui` になるので、既定では `gui.exe` になる。
  `mainBinaryName` で `smartcut.exe` にしている。0.2.0 で
  `tauri.windows.conf.json` から `tauri.conf.json` へ移し、そこで Linux の
  バイナリ名も兼ねるようにした。

## 自動更新

0.9 から、ほかに更新する仕組みがない 4 つの形式（Windows のインストーラー、
Windows のポータブル版 zip、Linux の tar.gz、AppImage）は SmartCut 自身が更新する
（`gui/src-tauri/src/update.rs`）。deb と Flatpak は APT と `flatpak update` に
任せ、確認もしない。ソースツリーから動かしたビルドも対象外である。

起動して数秒後に `releases/latest/download/update.json` を読む（環境設定の「更新」で
止められる）。そこにある版のほうが新しければ、SmartCut ボタンに点が付き、メニューに
項目が出る。その項目を選ぶまでは何もダウンロードしない。選んだあとの流れは次のとおり。

| 形式 | ダウンロード先 | 入れ替える時期 |
|---|---|---|
| AppImage | イメージと同じ場所の `.smartcut-update/` | すぐに。イメージの上に rename する。動いているほうは古いファイルをマウントしているので影響を受けない |
| tar.gz | フォルダーと同じ場所の `.smartcut-update/` | 終了時。フォルダーを脇へ rename し、新しいフォルダーを同じ名前にする。そのフォルダーから別の SmartCut が動いていれば展開したまま残し、次の起動で準備済みとして知らせ、その後の終了時に入れ替える |
| zip | フォルダーの中の `.update\` | 終了時。ファイルを 1 つずつ脇へ rename してから置く（Windows は動いている `.exe` を rename できるが、上書きはできない） |
| インストーラー | アプリのキャッシュフォルダー | 「再起動して更新」を押したときだけ。`/P /R /UPDATE` で動かす（進行バーだけを出し、終わるとアプリを起動する） |

展開した直後のファイルは、最大 30 秒ほどメモリーの上にしか無い。一方、rename は
数秒でディスクに届く。そこで、展開したものをディスクに書き終えてから（`on_disk`。
`syncfs` を 1 回呼び、失敗したらファイルごとに同期する）、準備ができたと知らせる。
こうしておけば、入れ替えの前後で電源が切れても、中身の無いファイルだけのフォルダーが
残ることはない。ディスクが混んでいると、ダウンロードの最後で少し待つことがある。

脇へ移したものは次の起動で消す。ウィンドウを出すスレッドとは別のスレッドで、新しい
フォルダーをディスクに書き終えてから消す。0.9.17 までの版は、書き終わるのを待たずに
入れ替えていたからである。passive モードのインストーラーは同じユーザーの
SmartCut を確認なしにすべて終了させるので、バッチ出力ツールや別のウィンドウが
開いているあいだは起動しない。

### 署名

マニフェストには署名しない。署名するのは各ファイルである。
`gui/sign-update.sh <フォルダー>` が 4 つのファイルに minisign 形式で署名し
（`rsign` を使う。`cargo install rsign2` で入る）、`update.json` を書く。
リリースにはこの 9 ファイルをすべて上げる。署名で保護される trusted comment は
`SmartCut <版> <ファイル名>` で、更新側はこれ以外を受け付けない。マニフェストが
古い版の署名済みファイルや別の形式のファイルを指していても、何も入らない。
ダウンロード先の URL は版とファイル名から組み立て、マニフェストからは読まない。

公開鍵は `gui/src-tauri/update-key.pub` で、プログラムに埋め込んである。秘密鍵は
開発 VM の `~/.smartcut-update-key/smartcut.key` にあり、リポジトリの外に置いて
いる。パスワードは付けていない。これを失うと、入っている SmartCut はすべて、
新しい公開鍵を持つ版へ一度手で上げてもらうことになる。

`SMARTCUT_UPDATE_BASE` を設定すると、別のサーバーから読む
（`$SMARTCUT_UPDATE_BASE/update.json` と `/<ファイル名>`）。試験用である。署名は
同じ鍵で確かめる。

### 確認したこと

開発 VM でローカルのサーバーを相手に確かめた。リリースの tar.gz そのもの
（WebKit の補助プロセスがフォルダーの中にある）は、ダウンロード、署名の確認、
終了時の入れ替え、再起動まで通り、古いフォルダーは新しいほうの起動時に消えた。
同じフォルダーから 2 つ目の SmartCut を動かしておくと、「再起動して更新」は
受け付けられず、終了しても入れ替えは見送られた。次の起動で準備済みとして知らされ、
2 つ目を閉じたあとの終了で入れ替わった。AppImage は置き換わり、モードも 755 のままだった。
trusted comment の版が違う署名と、署名のあとで書き換えたファイルは、どちらも
拒否され、動いているほうはそのまま残った。Windows 向けのコードは
`x86_64-pc-windows-msvc` でコンパイルと clippy を通しただけで、どちらの経路も
まだ動かしていない。
