// What the two windows say, in the language the machine is set to.
//
// The program was written in Japanese throughout -- the wording follows
// TMPGEnc MPEG Smart Renderer 6, which is where the shape of these screens
// comes from -- and the strings stayed where they were used. That is fine
// until the same sentence has to exist twice, at which point the place it is
// written down has to stop being the place it is printed.
//
// So: every line either window shows lives in the catalogue below, under a
// name, and is fetched with `t`. Nothing else about the code changes -- the
// callers still build their sentences where they built them, they merely ask
// for the words rather than holding them.
//
// The language is settled once, synchronously, before anything is drawn:
// what the user chose in 環境設定 if they chose anything, and otherwise what
// the machine is set to. That matters more than it sounds -- an answer that
// arrived a tick later would mean every window painting in Japanese first
// and correcting itself, which is exactly the flicker a preference is
// supposed to spare you. The one asynchronous part is a second opinion on
// what the machine is set to (`os_locale`), because the webview's own idea
// of it is not to be trusted on every platform; it only ever confirms.

/// The languages there are. Japanese first: it is what the program was
/// written in, and what a line missing from the other catalogue falls back
/// to (see `t`). A machine set to neither comes up in English: `FALLBACK`.
export const LANGS = ["ja", "en"];

const CATALOG = {
  ja: {
    // --- shared ---------------------------------------------------------
    "sep": "　／　",
    "dur.h": "{h}時間 ",
    "dur.m": "{m}分 ",
    "dur.s": "{s}秒",
    "cm.how.captions": "字幕リセット {n} 箇所",
    "cm.how.logo": "ロゴ＋無音",
    "cm.how.silence": "無音のみ（ロゴなし）",
    "cm.found": "{how}: {n} ブロック / 合計 {total}",
    "cm.none": "{how}: CM らしい区間は見つかりませんでした",

    // --- the window furniture -------------------------------------------
    "tab.input": "入力設定",
    "tab.outset": "出力設定",
    "tab.out": "出力",
    "tab.batch": "バッチ出力",
    "ui.menu.title": "メニュー",
    "menu.new": "新規作成",
    "menu.open": "プロジェクトを開く",
    "menu.save": "プロジェクトを保存",
    "menu.saveAs": "名前を付けて保存",
    "menu.batch": "バッチ出力ツール",
    "menu.prefs": "環境設定",
    "menu.about": "SmartCut について",
    "menu.quit": "終了",

    // --- プロジェクト -----------------------------------------------------
    "project.untitled": "無題",
    "project.windowTitle": "{mark}{name} — SmartCut",
    "project.saved": "プロジェクトを保存しました: {name}",
    "project.opened": "プロジェクトを開きました: {name}（クリップ {n} 本）",
    "project.refused":
      "プロジェクトを開きました: {name}（クリップ {n} 本、{bad} 本はファイル名ではないので外しました）",
    "project.nothingToSave": "一覧が空です。保存するものがありません",
    "project.walkOwed":
      "編集画面で「{name}」をまだ読み込んでいます。読み込みが終わるまで保存できません。編集画面の OK を押すと、読み込みが終わってから一覧に反映されます（待たずに渡すときは「このまま渡す」を押してください）",
    "project.cannotOpen": "プロジェクトを開けません: {name}（{e}）",
    "project.wrongFormat":
      "{name} は SmartCut のプロジェクトではないか、より新しいバージョンで作られています",
    "project.replaceTitle": "プロジェクトを開く",
    "project.replaceBody":
      "現在の一覧と編集内容は置き換えられます。保存していない作業は失われます。続けますか？",
    "project.newTitle": "新規作成",
    "project.newBody":
      "現在の一覧と編集内容は破棄されます。保存していない作業は失われます。続けますか？",
    "project.newDone": "新しいプロジェクトを始めました",
    "project.savingFirst": "プロジェクト「{name}」の保存が終わるのを待っています。いつまでも終わらないときは、「名前を付けて保存」で別の場所に保存してください",
    "project.sharesTitle": "ネットワーク上の録画",
    "project.sharesBody": "このプロジェクトは、次のコンピューターの共有フォルダーにある録画を使っています。\n\n{hosts}\n\nWindows では、開いた時点で録画を読みに行くので、そのコンピューターにサインインの情報が送られます。自分で作ったプロジェクトか、信頼できる相手から受け取ったものだけを開いてください。\n\n開きますか？",
    "project.busyWriting": "出力中は、プロジェクトを開いたり新規作成したりできません。出力が終わるのを待つか、中止してください",
    "project.quitTitle": "SmartCut を終了",
    "project.quitBody":
      "保存していない作業があります。保存せずに終了しますか？",
    "project.quitOverBody":
      "カット編集か継ぎ目の設定のウィンドウが開いています。そこで OK を押していない変更は、終了すると失われます。終了しますか？",
    "project.quitRunBody":
      "ファイルを書き出している途中か、その準備や確認の途中です。終了すると、書きかけのファイルはそのまま残り、まだ書き出していないものは書き出されません。",
    "project.quitAsk": "終了しますか？",
    "project.quitOk": "終了する",
    "project.quitCancel": "キャンセル",

    // --- 環境設定 --------------------------------------------------------
    "prefs.title": "環境設定",
    "prefs.language": "表示言語:",
    "prefs.lang.auto": "自動（OS の設定に従う）",
    "prefs.lang.ja": "日本語",
    "prefs.lang.en": "English（英語）",
    "prefs.langNote":
      "「自動」は OS の言語設定に従います。変更はすぐに反映され、次回起動時も引き継がれます。",
    "prefs.close": "閉じる",
    "prefs.groupView": "表示",
    "prefs.counter": "カット編集で、フレーム番号と時刻を画面に重ねる",
    "prefs.pictureMarks": "カット編集で、選択範囲・キーフレーム・黒白無音のインジケータを映像の上に表示する",
    "prefs.meter": "カット編集で、音声レベルメーターを表示する",
    "prefs.wave": "カット編集で、タイムラインの下に音声波形を表示する",
    "prefs.waveNote":
      "オンのあいだは、サムネイルを作るときに音声も読んで波形を作ります。" +
      "カット編集の「表示」メニューの「音声波形」と同じ設定です。",
    "prefs.subs": "カット編集で、最初から字幕を表示する",
    "prefs.subsNote":
      "字幕のある録画でのみ有効です。編集中に切り替えられます。",
    "prefs.groupEdit": "カット編集",
    "prefs.pageStep": "PageUp / PageDown:",
    "prefs.pageStepShift": "Shift を押しながら:",
    "prefs.pageStepCtrl": "Ctrl を押しながら:",
    "prefs.pageStepShiftCtrl": "Shift+Ctrl を押しながら:",
    "prefs.seconds": "秒",
    "prefs.step.frame": "フレーム移動",
    "prefs.step.sec": "秒移動",
    "prefs.step.pct": "% でスクロール",
    // The same two words as the steps above, and not the same answer: those
    // are a distance to move, these are how long a stretch has to last.
    "prefs.len.frame": "フレーム",
    "prefs.len.sec": "秒",
    "prefs.pageStepNote":
      "カット編集で PageUp / PageDown を押したときの動きです。0 にすると、そのキーは効きません。" +
      "フレームと秒は 1 回押すごとの移動量です。% は移動速度で、いちばん速いスクロール（60 倍速）" +
      "に対する割合です。25 なら 15 倍速で、1 秒押しっぱなしにすると録画の 15 秒ぶん進みます。" +
      "録画の長さには左右されません。" +
      "左右キーはこの設定の対象外です（1 フレーム、Shift で 1 秒）。",
    "prefs.sidecarPriority": "複数あるときに読み込むのは:",
    "prefs.sidecar.keyframe": "キーフレーム情報（.keyframe）",
    "prefs.sidecar.trim": "AviSynth Trim（.trim.avs）",
    "prefs.sidecar.cm": "CM 検出結果（.cm.json）",
    "prefs.sidecarNote":
      "カット編集を開くとき、録画と同じ名前で同じ場所にあるファイルを読み込みます。" +
      "キーフレーム情報は位置の一覧なので、印が並ぶだけです。" +
      "Trim は残す区間そのものなので、カット済みの状態で開きます。" +
      "CM 検出結果は、検出した直後と同じ帯と印に戻ります。" +
      "見つかったのが 1 つだけなら、この設定に関わらずそれを読み込みます。" +
      "どれかを読み込んだときは、CM 検出の結果に印は置きません。帯だけ出ます。",
    "prefs.cmKeyframes": "CM を検出したら、自動でキーフレームを置く",
    "prefs.cmInserts": "番組中の短い挿入（局の ID など）も検出する",
    "prefs.cmInsertsNote":
      "CS の一部の局は、地上波で CM が入っていたところに自局の動画 ID を 2〜9 秒だけ" +
      "差し込みます。ふつうの CM ブロックより短いので既定では拾いません。" +
      "見分けているのは音で、挿入は音がいったん切れます。" +
      "ただし番組の全画面テロップも同じように隅のロゴを隠すので、" +
      "テロップの間だけ音を落とす番組では、それも拾います。" +
      "ある番組で 20 話ぶん測ったところ、出たものの 4 分の 1 ほどがテロップでした。" +
      "カット編集の「CM を検出」だけが対象で、入力一覧からの検出では拾いません。",
    "prefs.blankRun": "黒・白の区間とみなす長さ:",
    "prefs.blankRunNote":
      "これ以上続いた区間だけを扱います。既定は 3 秒です。" +
      "放送の CM の切れ目に入る黒は 2〜4 フレームなので、" +
      "既定のままでは拾いません。録画と録画のあいだのような長い黒だけが出ます。" +
      "切れ目の黒を拾いたいときは、単位をフレームにして 2 くらいにしてください。",
    "prefs.blankShades": "黒白検出で探すもの:",
    "prefs.blankShadesNote":
      "既定は「黒だけ」です。CM の切れ目に入るのは黒だからです。" +
      "白はタイトルの頭やニュースのフラッシュなど、番組の中身であることも多く、" +
      "数十箇所になることがあるので、必要なときに選んでください。" +
      "探さなかったほうは記録にも残らないので、あとから変えると録画を読み直します。",
    "prefs.shades.both": "黒と白",
    "prefs.shades.black": "黒だけ",
    "prefs.shades.white": "白だけ",
    "prefs.blankLevelUnit": "明るさの単位:",
    "prefs.levelUnit.percent": "%（黒 0〜白 100）",
    "prefs.levelUnit.value": "輝度値（8 ビットで 16〜235）",
    "prefs.blankBlackLevel": "黒とみなす明るさ:",
    "prefs.blankWhiteLevel": "白とみなす明るさ:",
    "prefs.blankCoverage": "その明るさが占める割合:",
    "prefs.blankLevelNote":
      "明るさは、放送の黒を 0%、白を 100% とした目盛りです。0% なら黒そのものの画素だけを黒と数えます。" +
      "割合は、そうした画素が画面の何割を占めればそのフレームを黒（白）と判定するかです。" +
      "既定は黒 4%、白 99%、割合 98% です。" +
      "単位を輝度値にすると、8 ビットの値（黒 16、白 235）で入力できます。既定の 4% は 24、99% は 232 にあたります。黒はその値以下、白はその値以上の画素を数えます。" +
      "10 ビットの録画でも同じ値で指定します（中では 4 倍して比べます）。" +
      "フェードの終わりが真っ黒まで落ちない放送では、黒を 9〜11% に上げると拾えます。" +
      "局のロゴや焼き込みの字幕が出たままの録画では、割合を 95% ほどまで下げてください。" +
      "割合を上げても区間の数は減るとはかぎりません。" +
      "黒地にクレジットが出る場面では、文字が出ているあいだだけ割合が下がります。" +
      "そこで長い区間が割れて、数が増えることがあります。" +
      "画面のいちばん外側 2% は、どの値でも判定に使いません。" +
      "変えると、それまでの検出結果は使えなくなるので、録画を読み直します。",
    "prefs.flatMarkAt": "黒白区間の終わりの印:",
    "prefs.flatMarkAtNote":
      "既定は「黒でなくなったフレーム」です。区間の始まりと終わりの 2 つで切ると、" +
      "黒がちょうど無くなります。他のツールは「最後の黒いフレーム」を区間の終わりと" +
      "呼ぶので、数字を突き合わせると 1 フレームずれて見えます。" +
      "そちらに合わせたいときは下を選んでください。" +
      "無音の区間はこの設定の影響を受けません。音の切れ目はサンプル単位で決まるので、" +
      "どちらのフレームを選ぶかという違いが生じないからです。" +
      "すでに置いた印は動きません。次に置く印から変わります。",
    "prefs.markAt.after": "黒でなくなったフレーム",
    "prefs.markAt.last": "最後の黒いフレーム",
    "prefs.blankKeyframes": "黒白を検出したら、自動でキーフレームを置く",
    "prefs.quietRun": "無音の区間とみなす長さ:",
    "prefs.quietRunNote":
      "これ以上続いた区間だけを扱います。既定は 3 秒です。" +
      "会話の間は 0.1〜0.4 秒、CM の切れ目は 1 秒前後なので、" +
      "短くすると息継ぎまで拾って数十箇所になります。" +
      "意図して空けた無音だけを見たいときは、このくらいが目安です。",
    "prefs.quietLevel": "無音とみなす音量:",
    "prefs.quietLevelNote":
      "1 サンプルごとに判定します。0 dB が最大で、既定は -50 dB です。" +
      "小さくすると本当に何も鳴っていないところだけを拾います。" +
      "区間の始まりと終わりは、音が止まった／戻ったサンプルそのものです。",
    "prefs.cmKeyframesNote":
      "CM ブロックの先頭と終わりに印を置きます。" +
      "外すと印は置かず、タイムラインに帯が出るだけになります。" +
      "見てから決めたいときは、≡ の「CM 検出結果をキーフレームにする」で置けます。" +
      "録画と同じ名前のファイルを読み込んだときは、入れてあっても CM 検出の結果に印は置きません。" +
      "CM 検出結果のファイルを読み込んだときは、外してあってもそのファイルの印を置きます。",
    "prefs.quietKeyframes": "無音を検出したら、自動でキーフレームを置く",
    "prefs.flatKeyframesNote":
      "区間の始まりと終わりの両方に印を置きます。" +
      "外すと印は置かず、タイムラインの下に帯が出るだけになります。" +
      "キーフレーム一覧では、黒白から置いた印と無音から置いた印が分かるようになっています。" +
      "録画と同じ名前のファイルを読み込んだときは、カット編集を開いた時点の検出結果に印は置きません。" +
      "≡ のメニューから検出し直せば置きます。",
    "prefs.quietOverwrite": "ショートカットでの保存は、確認せずに上書きする",
    "prefs.quietOverwriteNote":
      "Ctrl+H（キーフレーム情報）、Ctrl+Shift+H（Trim）、Ctrl+Alt+H（CM 検出結果）は、" +
      "録画と同じ名前で、画面を出さずに保存します。" +
      "すでに同じ名前のファイルがあるとき、確認するかどうかをここで決めます。" +
      "メニューからの保存は保存先を選ぶ画面が出るので、この設定とは関係ありません。",
    "prefs.groupOut": "出力設定",
    "prefs.prefix": "ファイル名の接頭辞:",
    "prefs.prefixNote":
      "新しいプロジェクトの初期値です。ここで変更すると、いま開いている出力設定にも反映されます。" +
      "プロジェクトを開いたときは、そのプロジェクトの設定が優先されます。",
    "prefs.number": "接頭辞のうしろに一覧の連番を付ける",
    "prefs.numberNote":
      "出力するファイル名に一覧の行番号を付けます。例: cut_03_録画.ts",
    "prefs.digits": "連番の桁数:",
    "prefs.dataBroadcast": "データ放送も残す（.ts のみ）",
    "prefs.dataBroadcastNote":
      "リモコンの d ボタンで見られるページを、カットした出力にも残します。" +
      "残せるのは .ts で出力するときだけです。ディスクにも MP4 にも入れる場所がありません。" +
      "データ放送は録画の 1〜20% を占めるので、外せばその分だけ小さくなります。",
    "prefs.chapters": "MP4・MKV にチャプターを書く",
    "prefs.chaptersNote":
      "残した区間の始まりごとにチャプターを打ちます。キーフレームのうち、" +
      "カットのあとに残ったものもチャプターになります。対象は .mp4・.m4v・.mov・.mkv・.webm です。" +
      "BDAV に書き出すときは、この設定に関係なくプレイリストにチャプターが入ります。",
    "prefs.verify": "出力後にベリファイする",
    "prefs.verifyNote":
      "書き出したファイルを読み直し、元の録画とフレームごとに突き合わせます。" +
      "ベリファイには書き出しとほぼ同じだけ時間がかかります。結果は一覧の行に表示されます。",
    "prefs.notifyDone": "出力が終わったらデスクトップに通知する",
    "prefs.notifyDoneNote":
      "一覧の出力と、バッチ出力ツールのキュー全体が終わったときに通知します。" +
      "SmartCut のウィンドウが前面にあるあいだは通知しません。",
    "prefs.keepOutput": "出力設定を次回の起動に引き継ぐ",
    "prefs.keepOutputNote":
      "保存先・ファイル名・コンテナ・音声の扱いを保存し、次回の起動と新規作成時に復元します。" +
      "プロジェクトを開いたときは、そのプロジェクトの設定が優先されます。",
    "prefs.forgetOutput": "既定に戻す",
    "prefs.keepWhat": "保存された出力先: {what}",
    "prefs.keepBeside": "録画と同じ場所",
    "prefs.keepNone": "まだ保存されていません",
    "prefs.groupRun": "カットの精度と速度",
    "prefs.cleanJoins": "範囲の先頭を整え直す（継ぎ目の乱れを防ぐ）",
    "prefs.cleanJoinsNote":
      "開いた GOP から始まる範囲で、先頭の最大 2 秒を再エンコードします。" +
      "継ぎ目の乱れは減りますが、その分、無劣化でコピーされる区間が短くなります。",
    "prefs.audioFade": "継ぎ目の音のフェード:",
    "prefs.audioFadeNote":
      "カットの継ぎ目で、音をいったん下げてから戻します。秒数で指定し、0 でフェードなし（既定）。" +
      "継ぎ目で音がいきなり変わるのを防げますが、そのぶん継ぎ目の前後では、本編の音も指定した秒数だけ小さくなります。" +
      "掛かるのは音を書き直すときだけです。音声の設定がコピーのときは掛からず、その旨を実行ログに書きます。" +
      "出力の先頭と末尾は継ぎ目ではないので、掛かりません。",
    "prefs.proxy": "プロキシを作ってから編集する",
    "prefs.proxyNote":
      "録画全体を再エンコードし、軽い映像で編集します。録画 1 時間につき、数分の処理時間と数 GB の容量が必要です。" +
      "1 フレームの表示に時間がかかる素材で効果があります。",
    "prefs.proxyWidth": "プロキシの幅:",
    "prefs.proxyWidth.auto": "自動（1280）",
    "prefs.groupData": "作業データ",
    "prefs.cacheDir": "置き場:",
    "prefs.cacheDirDefault": "既定の場所",
    "prefs.cacheDirPick": "参照",
    "prefs.cacheDirReset": "既定",
    "prefs.cacheDirNote":
      "シーク用インデックス・プロキシ・検出結果を保存する場所です。" +
      "変更後に作成したものだけが新しい場所に保存され、これまでのものは元の場所に残ります。",
    "prefs.cacheDirFailed": "その場所には書き込めません: {e}",
    "prefs.cacheKind.index": "シーク用インデックス",
    "prefs.cacheKind.proxy": "プロキシ",
    "prefs.cacheKind.cm": "CM 検出",
    "prefs.cacheKind.flat": "黒白・無音の検出",
    "prefs.cacheFiles": "{n} 件",
    "prefs.cacheTotal": "合計 {size}",
    "prefs.cacheEmpty": "作業データはありません",
    "prefs.cacheClear": "すべて削除",
    "prefs.cacheClearTitle": "作業データの削除",
    "prefs.cacheClearBody":
      "{size} を削除します。削除されるのは再解析で復元できるデータだけで、" +
      "カット内容やプロジェクトには影響しません。",
    "prefs.cacheClearOk": "削除",
    "prefs.cacheClearCancel": "キャンセル",
    "prefs.cacheClearFailed": "削除できませんでした: {e}",
    "prefs.groupLog": "ログ",
    "prefs.ffmpegLog": "FFmpeg のログ:",
    "prefs.ffmpegLog.off": "出力しない（既定）",
    "prefs.ffmpegLog.warn": "警告のみ",
    "prefs.ffmpegLog.all": "すべて",
    "prefs.ffmpegLogNote":
      "FFmpeg 自身のメッセージを標準エラーと実行ログに出力します。そのほとんどは不具合ではありません。" +
      "不具合を報告するときにだけ使ってください。",
    "prefs.logsOpen": "実行ログのフォルダーを開く",
    "prefs.logsNote":
      "出力するたびに、その回の設定、クリップごとの結果、エンジンのメッセージを" +
      "テキストファイルに記録します。新しいものから 100 回分を残します。" +
      "出力がうまくいかなかったときや、不具合を報告するときに使ってください。",

    // --- バージョン情報 ----------------------------------------------------
    "about.title": "バージョン情報",
    "about.version": "バージョン {v}",
    "about.tagline":
      "スマートレンダリング対応の動画カットツール。カット点にかかる部分だけを再エンコードし、"
      + "残りはビット単位でそのままコピーします。",
    "about.engineLbl": "エンジン:",
    "about.libavLbl": "FFmpeg ライブラリ:",
    "about.libavLicenseLbl": "FFmpeg ライセンス:",
    "about.platformLbl": "実行環境:",
    "about.licenseLbl": "ライセンス:",
    "about.repoLbl": "リポジトリ:",
    "about.libav": "libavformat {f}　／　libavcodec {c}　／　libavutil {u}",
    "about.unknown": "不明",
    "about.close": "閉じる",
    "prefs.groupUpdate": "更新",
    "prefs.updateCheck": "起動時に新しいバージョンを確認する",
    "prefs.updateCheckNote":
      "起動して数秒後に GitHub の最新リリースを確認します。新しいバージョンがあると、" +
      "右上の SmartCut ボタンに青い点が付き、メニューから更新できます。" +
      "ダウンロードは更新を選んだときだけ行います。",
    "prefs.updateNow": "今すぐ確認",
    "update.title": "ソフトウェアの更新",
    "update.notes": "リリースノートを開く",
    "update.skip": "このバージョンを飛ばす",
    "update.later": "あとで",
    "update.close": "閉じる",
    "update.download": "ダウンロード",
    "update.stop": "中止",
    "update.retry": "やり直す",
    "update.restart": "再起動して更新",
    "update.foundNote": "SmartCut {v} が公開されています。右上の SmartCut メニューから更新できます。",
    "update.menuFound": "SmartCut {v} に更新…",
    "update.menuReady": "再起動して {v} に更新…",
    "update.foundHead": "SmartCut {v} が公開されています（使用中のバージョンは {cur}）",
    "update.foundShort": "SmartCut {v} が公開されています。",
    "update.latest": "最新のバージョンです（{v}）。",
    "update.what": "{size} をダウンロードし、署名を確認してから入れ替えます。{how}",
    "update.how.windows-setup": "「再起動して更新」を押すとインストーラーが動き、終わると SmartCut が起動します。",
    "update.how.windows-portable": "このフォルダーのファイルを、SmartCut の終了時に入れ替えます。",
    "update.how.linux-tar": "このフォルダーの中身を、SmartCut の終了時に入れ替えます。",
    "update.how.appimage": "この AppImage ファイルを新しいものに置き換えます。",
    "update.fetching": "ダウンロード中: {done} / {total}（{pct}%）",
    "update.failed": "更新できませんでした: {e}",
    "update.readyHead": "SmartCut {v} の準備ができました",
    "update.ready.windows-setup":
      "再起動すると SmartCut が終了し、インストーラーが進行状況を表示しながら更新します。" +
      "終わると SmartCut {v} が起動します。",
    "update.ready.windows-portable":
      "SmartCut を終了するとファイルが入れ替わり、次の起動から {v} になります。" +
      "ほかの SmartCut が動いているときは、それを閉じたあとの終了で入れ替わります。" +
      "再起動すると、すぐに {v} で起動し直します。",
    "update.ready.linux-tar":
      "SmartCut を終了するとフォルダーの中身が入れ替わり、次の起動から {v} になります。" +
      "同じフォルダーのほかの SmartCut かコマンドライン版が動いているときは、それを閉じたあとの終了で入れ替わります。" +
      "再起動すると、すぐに {v} で起動し直します。",
    "update.ready.appimage":
      "AppImage ファイルはすでに {v} に置き換えてあります。再起動すると {v} で起動し直します。",
    "update.busy": "出力中は再起動できません。出力が終わってから更新してください。",
    "update.checking": "確認しています…",
    "update.checkFailed": "確認できませんでした: {e}",
    "update.kind.windows-setup": "インストーラーで入れた SmartCut です。新しいインストーラーで更新します。",
    "update.kind.windows-portable": "ポータブル版（zip）です。展開したフォルダーのファイルを入れ替えます。",
    "update.kind.linux-tar": "ポータブル版（tar.gz）です。展開したフォルダーの中身を入れ替えます。",
    "update.kind.appimage": "AppImage 版です。AppImage ファイルを新しいものに置き換えます。",
    "update.kind.deb": "deb パッケージ版は、APT リポジトリからシステムの更新と一緒に更新されます。",
    "update.kind.flatpak": "Flatpak 版は flatpak update で更新されます。",
    "update.kind.other": "この SmartCut は配布用のパッケージではないため、自動更新の対象外です。",
    "update.kind.tool": "更新はバッチ出力ツールではなく、一覧のウィンドウから行います。",

    // --- 入力設定画面 ----------------------------------------------------
    "input.total": "クリップ合計数: {n}　合計時間: {t}",
    // カットが入っている一覧では、合計時間もカット後の長さです。録画そのものの
    // 長さは括弧に入れて残します。
    "input.totalCut": "クリップ合計数: {n}　合計時間: {t}（カット前 {full}）",
    "input.totalPending": "（未解析 {n} 本を除く）",
    "input.dropHint.title": "クリップ（映像ファイル）を追加してください",
    "input.dropHint.body":
      "「ファイルを追加」で選ぶか、ここへドラッグ＆ドロップしてください。<br />" +
      "一覧の何もないところをダブルクリックしても選べます。<br />" +
      "読み込んだ順にシーク用インデックスを作ります。",
    "input.dropHint.keys":
      "ダブルクリックで編集　／　ドラッグか Ctrl+↑↓ で並べ替え　／　F2 名前を変更　／　Ctrl+A 全選択　／　" +
      "Ctrl+D 選択した動画の CM 検出　／　Delete 削除",
    "side.fileInput": "ファイル入力",
    "side.addFiles": "＋　ファイルを追加",
    "side.batchTool": "バッチ出力ツール",
    "side.clipEdit": "クリップ編集",
    "side.editClip": "✂　カット編集",
    "side.duplicate": "⧉　クリップを複製",
    "side.divide": "÷　クリップを分割…",
    "side.rename": "名前を変更",
    "side.detect": "CM を検出",
    // 探す色を黒だけ・白だけにしてあるときの名前。ボタンや行の右クリック、
    // 編集画面のメニューは、その設定で実際に走る検出を名乗る。
    "side.detectBlank": "黒白を検出",
    "side.detectBlankBlack": "黒を検出",
    "side.detectBlankWhite": "白を検出",
    "side.detectQuiet": "無音を検出",
    "side.stopBatch": "解析を中止",
    "side.resumeBatch": "解析を再開",
    "side.other": "その他",
    "side.moveUp": "上に移動",
    "side.moveDown": "下に移動",
    "side.selectAll": "全選択",
    "side.removeClip": "クリップ削除",
    "side.removeAll": "全削除",
    "side.undoRemove": "削除を元に戻す",
    "side.undoDivide": "分割を元に戻す",
    "list.divided": "{m} 本のクリップを分割して {n} 本にしました。Ctrl+Z か「分割を元に戻す」で戻せます",
    "list.undivided": "分割を元に戻しました",
    "list.undivideEditing": "分割したクリップのどれかをカット編集で開いています。閉じてから戻してください",
    "list.undivideBusy": "出力が終わってから戻してください",
    "list.removed": "クリップを {n} 本削除しました。Ctrl+Z か「削除を元に戻す」で戻せます",
    "list.restoreClash": "{names} は同じファイルがもう一覧にあるので、戻していません",
    "list.copyWalkOwed":
      "編集画面で「{name}」をまだ読み込んでいます。読み込みが終わってから複製してください（待たずに渡すときは、編集画面の「このまま渡す」を押してください。このボタンは OK を押すと表示されます）",
    "list.divideHeld":
      "「{name}」は編集画面で使っているため、分割しませんでした。編集画面を閉じてから、もう一度分割してください",
    "list.removeWalkOwedTitle": "クリップ削除",
    "list.removeWalkOwed":
      "編集画面で「{name}」をまだ読み込んでいます。いま削除すると、読み込み中に加えた編集は「削除を元に戻す」で戻らないことがあります（そのときは編集画面を開く前の状態で戻ります）。読み込みが終わるのを待てば、編集ごと戻せます。削除しますか？",

    // --- 右クリックメニュー ------------------------------------------------
    //
    // The same commands as the buttons down the side, and deliberately not
    // the same strings: two of those carry a mark in front of the words
    // (`✂　カット編集`), which is furniture for a column of buttons. Seven
    // menu items of which two are marked would read as though those two were
    // the special ones.
    "rowmenu.edit": "カット編集",
    "rowmenu.rename": "名前を変更",
    "rowmenu.duplicate": "クリップを複製",
    "rowmenu.divide": "クリップを分割…",
    // クリップを分割。1 本の行を、残す範囲だけが違う複数の行に分けます。
    "divide.title": "クリップを分割",
    "divide.clips": "選択した {n} 本のクリップを、それぞれ同じ方法で分割します",
    "divide.how": "分割の方法:",
    "divide.byParts": "本数を指定して等分",
    "divide.byEvery": "一定の長さごと",
    "divide.bySize": "一定のサイズごと",
    "divide.partsUnit": "本",
    "divide.eachUnit": "ごと",
    "divide.onPoints": "分割位置を無劣化点に合わせる",
    "divide.ok": "分割",
    "divide.badParts": "2〜999 の整数を入力してください",
    "divide.badEvery": "1 秒以上の長さを 00:10:00 や 600 の形で入力してください",
    "divide.badSize": "0 より大きい数を入力してください",
    "divide.failed": "分割位置を求められませんでした: {why}",
    "divide.nothing": "カット後の長さが 1 本分に収まるので、分割できません",
    "divide.into": "{n} 本に分割します。",
    "divide.part": "{n}:　{len}{size}",
    "divide.about": "　約 {size}",
    "divide.intoMany": "{m} 本のクリップを分割して、合計 {n} 本にします。",
    "divide.offPoint":
      "無劣化点から外れた分割位置が {n} か所あります。その前後の GOP は再エンコードします。",
    "rowmenu.detect": "CM を検出",
    "rowmenu.undetect": "CM 検出予約を取り消す",
    "rowmenu.detectBlank": "黒白を検出",
    "rowmenu.detectBlankBlack": "黒を検出",
    "rowmenu.detectBlankWhite": "白を検出",
    "rowmenu.detectQuiet": "無音を検出",
    "rowmenu.undetectBlank": "黒白 検出予約を取り消す",
    "rowmenu.undetectBlankBlack": "黒 検出予約を取り消す",
    "rowmenu.undetectBlankWhite": "白 検出予約を取り消す",
    "rowmenu.undetectQuiet": "無音 検出予約を取り消す",
    "rowmenu.moveUp": "上に移動",
    "rowmenu.moveDown": "下に移動",
    "rowmenu.mediaInfo": "メディア情報",
    "rowmenu.remove": "クリップ削除",
    "props.head": "クイックプロパティ",
    "props.grip": "ドラッグで高さを変えられます。ダブルクリックで元の高さに戻ります",

    // --- メディア情報 ------------------------------------------------------
    //
    // 値はコーデック名やフォーマット名など、FFmpeg の表記のまま出します。
    // 訳すのは項目名と、走査方式・輝度レンジ・フラグの 3 つだけです。
    "mi.titleOf": "メディア情報 — {name}",
    "mi.reading": "読み込み中…",
    "mi.error": "読み込めませんでした: {error}",
    "mi.copy": "テキストをコピー",
    "mi.copied": "コピーしました",
    "mi.selected": "全体を選択しました。Ctrl+C でコピーしてください",
    "mi.general": "全般",
    "mi.stream": "ストリーム #{n}（{kind}）",
    "mi.kind.video": "映像",
    "mi.kind.audio": "音声",
    "mi.kind.subtitle": "字幕",
    "mi.kind.data": "データ",
    "mi.kind.attachment": "添付",
    "mi.path": "ファイル",
    "mi.format": "コンテナ",
    "mi.size": "ファイルサイズ",
    "mi.duration": "長さ",
    "mi.bitrate": "ビットレート",
    "mi.start": "開始時刻",
    "mi.programs": "番組数",
    "mi.chapters": "チャプター数",
    "mi.title": "タイトル",
    "mi.encoder": "エンコーダー",
    "mi.created": "作成日時",
    "mi.service": "サービス名",
    "mi.codec": "コーデック",
    "mi.profile": "プロファイル",
    "mi.level": "レベル",
    "mi.resolution": "解像度",
    "mi.sar": "画素アスペクト比 (SAR)",
    "mi.dar": "画面アスペクト比 (DAR)",
    "mi.pixels": "画素形式",
    "mi.depth": "ビット深度",
    "mi.scan": "走査方式",
    "mi.fps": "フレームレート",
    "mi.fpsBase": "基準フレームレート",
    "mi.colour": "色情報",
    "mi.range": "輝度レンジ",
    "mi.range.tv": "リミテッド (tv)",
    "mi.range.pc": "フル (pc)",
    "mi.frames": "フレーム数",
    "mi.sampleRate": "サンプリング周波数",
    "mi.channels": "チャンネル",
    "mi.sampleFormat": "サンプル形式",
    "mi.language": "言語",
    "mi.name": "名前",
    "mi.id": "ID (PID)",
    "mi.flags": "フラグ",
    "mi.scan.progressive": "プログレッシブ",
    "mi.scan.tt": "インターレース（トップフィールドが先）",
    "mi.scan.bb": "インターレース（ボトムフィールドが先）",
    "mi.scan.tb": "インターレース（トップを先に符号化し、ボトムを先に表示）",
    "mi.scan.bt": "インターレース（ボトムを先に符号化し、トップを先に表示）",
    "mi.flag.default": "既定",
    "mi.flag.forced": "強制",
    "mi.flag.hearing": "聴覚障害者向け",
    "mi.flag.visual": "視覚障害者向け",
    "mi.flag.comment": "解説",
    "mi.flag.cover": "カバー画像",
    // The video stream the cut reads, where the file has more than one
    // (`mediainfo.rs`, the flag word "cut").
    "mi.flag.cut": "カットに使う映像",
    "props.none": "クリップが選択されていません",
    "props.many": "クリップ {n} 本を選択中",
    "props.queued": "{name}\n解析待ちです",
    "props.error": "{name}\n{error}",
    "props.body":
      "クリップ名:　{name}{copy}\n{path}\n映像:　{codec}, {w}x{h}, {fps} fps, {flags}\n" +
      "{audio}\n長さ:　{len} ({frames} フレーム){cut}　無劣化点 {points} 個{unusable}" +
      "\nシーン {scenes} 箇所　インデックス {index}{cm}{flat}{poster}",
    "props.copyOf": "（同じ録画の {n} 本目）",
    // 編集画面でサムネイルを設定した行だけに出ます。
    "props.poster": "\nサムネイル:　{t}（.mp4・.mkv に埋め込みます）",
    // 「長さ」の行に続けて入ります。カットが入っていない行では空です。
    "props.cut": "　カット後 {len}",
    // 音声の行。トラックが 2 本以上あるときは番号付きで 1 本 1 行になります。
    "props.audio": "音声:　{audio}",
    "props.audioTrack": "音声 {n}:　{audio}",
    // 行の音声を何で書くかの選択肢の先頭。出力設定の答えをそのまま名乗ります。
    "props.initial": "{name} (初期値)",
    "props.followOutput": "出力設定に従う",
    "props.noteOpen": "（",
    "props.noteClose": "）",
    "layout.mono": "モノラル",
    "layout.stereo": "ステレオ",
    "layout.dualMono": "デュアルモノラル",
    // 選んだ行で答えが割れているとき。選び直せば全部そろいます。
    "props.audioMixed": "選んだ行で設定が違います",
    "props.audioReencoded": "このトラックは再エンコードされます",
    "props.audioCopying": "出力設定の音声が「そのままコピー」のあいだは選べません",
    "props.unusable": "（うち {n} 個は開始位置には使えません）",
    // Sits inside "無劣化点 {points} 個" and two lines like it, so it has
    // to read as a missing number rather than as a word: 無劣化点 解析待ち
    // 個 is not a sentence anybody wants to read.
    "props.pending": "—",
    "props.cm": "\nCM:　{note}",
    "props.blank": "\n黒白:　{note}",
    "props.blankBlack": "\n黒:　{note}",
    "props.blankWhite": "\n白:　{note}",
    "props.quiet": "\n無音:　{note}",
    "media.interlaced": "インターレース (TFF)",
    "media.progressive": "プログレッシブ",
    "media.pulldown": "2:3 プルダウン",
    "media.variable": "可変フレームレート",
    "media.audioYes": "あり",
    "media.audioNo": "なし",

    // --- the list's rows -------------------------------------------------
    "list.copyLabel": "{name}（{n}）",
    "list.kill": "この行を一覧から外す",
    "list.cannotRead": "{clip} は読み込めませんでした",
    "list.gone": "ファイルが見つかりません: {path}",
    "list.goneNote": "{clip} のファイルが見つかりません。名前が変わったか、移動したようです",
    "list.cannotOpenEditor": "編集画面を開けません: {e}",
    "list.andMore": " ほか {n} 件",
    "list.unsupported": "対応していない形式のため無視しました: {names}",
    "list.stopping": "中止しています…",
    "list.stopped": "解析を止めました。残りは「解析を再開」で続けられます",
    "list.stoppedAll": "解析を止めました",
    "dialog.video": "動画",
    "dialog.disc": "ディスクイメージ (BDMV / BDAV / DVD-Video)",
    "disc.title": "ディスクの読み込み",
    "disc.what": "{label} — {kind}　クリップ {n} 本",
    "disc.protected": "このディスクは AACS で暗号化されています。管理情報は読めるので一覧は出ますが、クリップは開けません。",
    "disc.kind.bdav": "BDAV（録画ディスク）",
    "disc.kind.bdmv": "BDMV（市販ディスク）",
    "disc.kind.dvd": "DVD-Video",
    "disc.all": "全選択",
    "disc.none": "全解除",
    "disc.showAll": "短いクリップも表示",
    "disc.ok": "読み込む",
    "disc.cancel": "キャンセル",
    "disc.count": "クリップ {n} 本を読み込みます",
    "disc.countNone": "クリップが選ばれていません",
    "disc.tracks": "トラック {n} 本",
    "disc.noTracks": "トラック情報なし",
    "disc.video": "映像",
    "disc.audio": "音声",
    "disc.subtitle": "字幕",
    "disc.menu": "メニュー",
    "disc.other": "その他",
    "disc.pid": "PID 0x{pid}",
    "disc.gone": "カットした出力には残せません",
    "disc.needed": "映像は外せません",
    "disc.apply": "同じ構成のクリップすべてに適用",
    "disc.applied": "クリップ {n} 本に同じ選択を適用しました",
    "disc.hidden": "短いクリップ {n} 本は表示していません",
    "dialog.project": "SmartCut プロジェクト",
    "queue.indexing": "シーク用インデックスを作成中: {clip}",
    "queue.picturing": "サムネイルを作成中: {clip}",
    "queue.detecting": "CM を検出中: {clip}",
    "queue.blank": "黒白を検出中: {clip}",
    "queue.quiet": "無音を検出中: {clip}",
    "row.sub":
      "{len} ({frames} フレーム)　00:00:00.00-{end}　{w}x{h}　{fps} fps　{codec}{audio}",
    // カットが入っている行の同じ行。長さはカット後のもので、録画そのものの
    // 長さは「カット前」として残します。
    "row.subCut":
      "{len} ({frames} フレーム)　カット前 {full}　{w}x{h}　{fps} fps　{codec}{audio}",
    "row.noAudio": "　音声なし",
    "row.cmRunning": "CM 検出中 {pct}% — {phase}",
    "row.cmQueued": "CM 検出 待機中",
    "row.cmReserved": "解析後に CM 検出",
    "row.cmNote": "CM: {note}",
    // 黒白の 4 行は、環境設定で探すものを絞ると名前が変わります。探して
    // いないものについて「なし」と言わないためで、ボタンの名前と同じ
    // 決まりです。`blankKey` を通して選びます。
    "row.blankRunning": "黒白 検出中 {pct}%",
    "row.blankRunningBlack": "黒 検出中 {pct}%",
    "row.blankRunningWhite": "白 検出中 {pct}%",
    "row.blankQueued": "黒白の検出 待機中",
    "row.blankQueuedBlack": "黒の検出 待機中",
    "row.blankQueuedWhite": "白の検出 待機中",
    "row.blankReserved": "解析後に黒白を検出",
    "row.blankReservedBlack": "解析後に黒を検出",
    "row.blankReservedWhite": "解析後に白を検出",
    "row.blankNote": "黒白: {note}",
    "row.blankNoteBlack": "黒: {note}",
    "row.blankNoteWhite": "白: {note}",
    "row.quietRunning": "無音 検出中 {pct}%",
    "row.quietQueued": "無音の検出 待機中",
    "row.quietReserved": "解析後に無音を検出",
    "row.quietNote": "無音: {note}",
    "row.cuts": "カット {n} 箇所",
    "row.keyframes": "キーフレーム {n}",
    "badge.smart": "Smart",
    "badge.error": "エラー",
    "badge.indexing": "解析中",
    "badge.editing": "編集中",
    "badge.queued": "解析待ち",
    "badge.edited": "編集済",
    "badge.editedTitle": "カット編集画面で編集された行です。検出しただけの行には付きません",
    "badge.cm": "CM {n}",
    "badge.cmNone": "CM なし",
    "badge.cmQueued": "CM 検出予約",
    "badge.cmRunning": "CM 検出中",
    "badge.blank": "黒白 {n}",
    "badge.blankBlack": "黒 {n}",
    "badge.blankWhite": "白 {n}",
    "badge.blankNone": "黒白なし",
    "badge.blankNoneBlack": "黒なし",
    "badge.blankNoneWhite": "白なし",
    "badge.blankQueued": "黒白 検出予約",
    "badge.blankQueuedBlack": "黒 検出予約",
    "badge.blankQueuedWhite": "白 検出予約",
    "badge.blankRunning": "黒白 検出中",
    "badge.blankRunningBlack": "黒 検出中",
    "badge.blankRunningWhite": "白 検出中",
    "badge.quiet": "無音 {n}",
    "badge.quietNone": "無音なし",
    "badge.quietQueued": "無音 検出予約",
    "badge.quietRunning": "無音 検出中",
    "ptext.running": "{phase} {pct}%",
    "ptext.cm": "CM 検出",
    "ptext.blank": "黒白",
    "ptext.quiet": "無音",
    "phase.queued": "待機中",
    "phase.reading": "読み込み中",
    "phase.pictures": "サムネイル",
    "phase.noPictures": "サムネイルを作成できませんでした（切り出しには影響しません）",
    "phase.detecting": "検出中",
    "phase.stopped": "中止しました",
    "phase.indexReused": "前回のインデックスを再利用",
    "phase.indexBuilt": "インデックス {s} 秒",
    "flat.previous": "{note}（前回の検出）",
    "blank.rowNote": "{n} 箇所",
    "quiet.rowNote": "{n} 箇所",
    "flat.detecting": "検出中…",
    // 何を探したのかを言わないと、2 つのうちどちらの答えか分かりません。
    "flat.what.blank": "黒白の区間",
    "flat.what.blankBlack": "黒の区間",
    "flat.what.blankWhite": "白の区間",
    "flat.what.quiet": "無音の区間",
    "flat.detectingPct": "{what}を検出中 {pct}%",
    "cm.detectingPct": "CM を検出中 {pct}%",
    "flat.found": "{what}が {n} 箇所見つかりました。両端にキーフレームを置いています",
    "flat.foundUnmarked": "{what}が {n} 箇所見つかりました。キーフレームは置いていません",
    "flat.none": "{what}は見つかりませんでした",
    "flat.cached": "検出済みの {n} 箇所を表示しています",
    "flat.cachedBeside":
      "検出済みの {n} 箇所を表示しています" +
      "（録画と同じ名前のファイルを読み込んだので、印は置いていません）",
    "flat.marked": "{what} {n} 箇所の両端をキーフレームにしました",
    "flat.failed": "検出できません: {e}",
    "cm.previous": "{note}（前回の検出）",
    "cm.failed": "検出できません: {e}",
    "cm.besideMarks": "{note}（録画と同じ名前のファイルを読み込んだので、印は置いていません）",

    // --- 出力設定画面 ----------------------------------------------------
    "outset.barNote": "ここでの設定は一覧のすべてのクリップに使われます",
    "outset.formatHead": "出力フォーマット",
    "outset.clipPick": "クリップ選択:",
    "outset.noClips": "クリップがありません",
    "outset.noReady": "解析の済んだクリップがありません",
    "outset.fileHead": "ファイル設定",
    "outset.outDir": "出力先フォルダー(F):",
    "outset.sameAsInput": "（入力ファイルと同じ場所）",
    "outset.sameAsInputSub": "（入力ファイルと同じ場所の「{name}」）",
    "outset.browse": "参照",
    "outset.prefix": "ファイル名の接頭辞:",
    "outset.number": "連番",
    "outset.digits": "桁数:",
    "outset.joinedInto": "{path}（クリップ {n} 本をまとめて 1 ファイル）",
    "outset.joinAll": "クリップを結合して出力",
    "outset.master": "基準クリップ:",
    "outset.masterLooking": "調べています…",
    "outset.masterFits": "ほかの {n} 本は同じ形式なので、そのままコピーされます",
    "outset.masterSound":
      "映像はどれも同じ形式です。{of} 本中 {n} 本は音声の形式や設定が基準クリップと違うので、結合後のファイルではその音声を最初から最後まで再エンコードします",
    "outset.masterDiffer":
      "{of} 本中 {n} 本は基準クリップと形式が違うので、その映像をすべて再エンコードします",
    "outset.masterWhy": "{n}: {clip} — {why}",
    // 差が音声だけのときに、映像側の理由として出す言葉。音声の違いは
    // 下の「音声」の行が別に説明します。
    "fit.unstated": "音声だけが違います",
    "outset.crossHead": "継ぎ目の効果",
    "outset.crossRow": "継ぎ目の効果:",
    "outset.crossClip": "対象クリップ:",
    "outset.crossAfter": "{n}: {name} の後ろ",
    "outset.crossKind": "効果:",
    "outset.crossSecs": "適用時間:",
    "outset.seconds": "秒",
    "outset.crossEase": "イージング:",
    "outset.crossImage": "重ねる画像:",
    "outset.crossImageNone": "なし",
    "outset.crossImageKind": "画像",
    "outset.crossAll": "すべての継ぎ目に適用",
    "outset.crossNone": "すべて解除",
    "outset.crossNoJoins": "クリップが 1 本だけなので継ぎ目がありません",
    "outset.crossNoneSet": "継ぎ目 {of} か所、効果は設定されていません",
    "outset.crossSet": "継ぎ目 {of} か所のうち {n} か所に設定",
    "outset.crossSetShort": "継ぎ目 {of} か所のうち {n} か所に設定（出力は {secs} 秒短くなります）",
    "outset.crossKeeps": "フェードは前後のクリップから半分ずつ使うので、出力の長さは変わりません。効果のかかる範囲は再エンコードされます",
    "outset.crossShortens": "クリップ 2 本が重なって映るので、出力は {secs} 秒短くなります。重なる範囲は再エンコードされます",
    "cross.none": "なし",
    "cross.fadeBlack": "フェード（黒）",
    "cross.fadeWhite": "フェード（白）",
    "cross.dissolve": "ディゾルブ",
    "cross.wipeLeft": "ワイプ（左から）",
    "cross.wipeRight": "ワイプ（右から）",
    "cross.wipeTop": "ワイプ（上から）",
    "cross.wipeBottom": "ワイプ（下から）",
    "cross.slideLeft": "スライド（左から）",
    "cross.slideRight": "スライド（右から）",
    "cross.slideTop": "スライド（上から）",
    "cross.slideBottom": "スライド（下から）",
    "ease.none": "なし",
    "ease.back": "Back",
    "ease.bounce": "Bounce",
    "ease.circle": "Circle",
    "ease.elastic": "Elastic",
    "ease.exponential": "Exponential",
    "ease.power": "Power",
    "ease.sine": "Sine",
    "ease.quadratic": "Quadratic",
    "ease.cubic": "Cubic",
    "ease.quartic": "Quartic",
    "ease.quintic": "Quintic",
    "ease.in": "イン",
    "ease.out": "アウト",
    "ease.inOut": "イン-アウト",
    "ease.outIn": "アウト-イン",
    "container.sound": "音声のみ（映像なし）",
    "outset.container": "コンテナタイプ(Y):",
    "outset.audio": "音声(A):",
    "outset.audioCodec": "音声コーデック:",
    "outset.audioChannels": "音声チャンネル(C):",
    "outset.audioRate": "サンプリング周波数:",
    "outset.audioBits": "量子化ビット数:",
    "outset.audioBitrate": "音声ビットレート:",
    "outset.keyframeSidecar": "キーフレーム情報を別ファイル (.keyframe) で出力する",
    "outset.preset": "プリセット:",
    "outset.presetName": "名前:",
    "outset.presetWhat": "出力先フォルダー・サブフォルダー・ディスクタイトル・基準クリップ以外の、この画面の設定を保存します。",
    "outset.presetOk": "保存",
    "outset.presetSave": "保存…",
    "outset.presetDelete": "削除",
    "outset.presetPick": "（プリセットを選択）",
    "outset.presetNone": "（なし）",
    "outset.presetTitle": "プリセット",
    "outset.presetApplied": "プリセット「{name}」を適用しました",
    "outset.presetReplace": "プリセット「{name}」はすでにあります。いまの設定で上書きしますか？",
    "outset.presetSaved": "プリセット「{name}」を保存しました（出力先フォルダーは含みません）",
    "outset.presetDropAsk": "プリセット「{name}」を削除しますか？",
    "outset.presetDropped": "プリセット「{name}」を削除しました",
    "container.same": "入力と同じ",
    "container.ts": "MPEG-2 トランスポート (.ts)",
    "audio.smart": "スマートレンダリング（既定）",
    "audio.copy": "そのままコピー",
    "audio.reencode": "すべて再エンコード",
    "audio.smart.short": "スマートレンダリング",
    "audio.copy.short": "そのままコピー",
    "audio.reencode.short": "再エンコード",
    "codec.same": "入力と同じ",
    "codec.aac": "AAC",
    "codec.ac3": "AC-3（ドルビーデジタル）",
    "codec.dts": "DTS",
    "codec.lpcm": "リニア PCM（非圧縮）",
    "codec.lpcm.short": "リニア PCM",
    "channels.same": "入力と同じ",
    "channels.mono": "1ch（モノラル）",
    "channels.stereo": "2ch（ステレオ）",
    "channels.surround51": "5.1ch（6ch）",
    "channels.surround71": "7.1ch（8ch）",
    "rate.same": "入力と同じ",
    "rate.96": "96 kHz",
    "rate.48": "48 kHz",
    "rate.441": "44.1 kHz",
    "rate.32": "32 kHz",
    "bits.same": "入力と同じ",
    "bits.16": "16 bit",
    "bits.24": "24 bit",
    "bitrate.auto": "おまかせ",
    "bitrate.none": "—",
    "bitrate.fixed": "{rate} kbps（固定）",
    "bitrate.fixedRange": "{from}〜{to} kbps（固定）",
    "outset.audioLine": "{mode}（{detail}）",
    "outset.format":
      "映像:　{codec}, {w}x{h}, {fps} fps, {scan}\n{audio}\n" +
      "区間:　{keeps} 区間 / 出力 {kept}（元 {dur}、カット {cuts} 箇所）\n出力先:　{out}{side}",
    // 同じ 3 行に、ディスクの索引へ書かれるものを足したものです。ファイル名の
    // 代わりに、この録画がディスクのどこに入るかを示します。
    "outset.formatBdav":
      "映像:　{codec}, {w}x{h}, {fps} fps, {scan}\n{audio}\n" +
      "区間:　{keeps} 区間 / 出力 {kept}（元 {dur}、カット {cuts} 箇所）\n" +
      "チャプター:　{marks} 個\nディスク:　{out}",
    // 索引の欄が空のまま書かれるときに、その欄に表示するものです。録画に
    // 情報が無かったときも、消したときも同じで、どちらもディスクには何も
    // 入りません。番号だけ短いのは、欄が 3 桁分しかないからです。
    "outset.fieldBlank": "（記入なし）",
    "outset.tabFile": "ファイル出力",
    "outset.tabBdav": "BDAV 出力",
    "outset.discHead": "ディスク設定",
    "outset.subfolder": "サブフォルダー:",
    "outset.subfolderNone": "（作らずに、上のフォルダーへ直接出力）",
    "outset.discTitle": "ディスクタイトル:",
    "out.discSize": "出力サイズは {used} です（{disc} のディスクに収まります）",
    // 「これ以上小さくできませんでした」と表示するのは、実際に小さく
    // しようとしたときだけです。トランスコードを指示されていない実行で
    // 同じことを表示すると、指示すれば収まったかもしれないことが伝わりません。
    "out.discTooBig": "出力サイズは {used} で、{disc} のディスクの容量を {over} 超えています。映像をこれ以上小さくできませんでした",
    "out.discOver": "出力サイズは {used} で、{disc} のディスクの容量を {over} 超えています。「トランスコードする」を有効にすると、映像を書き直して収まることがあります",
    "out.discPriced": "出力サイズは {used} で、{disc} のディスクの容量を {over} 超えています。出力前の見積もりでは収まる見込みだったため、映像はトランスコードせずにそのまま書き込みました",
    "out.discNotMpeg2": "出力サイズは {used} で、{disc} のディスクの容量を {over} 超えています。トランスコードで小さくできるのは MPEG-2 の映像だけですが、今回出力した録画には MPEG-2 の映像がありません",
    "out.imageOver": "イメージのサイズは {used} で、{disc} のディスクの容量を {over} 超えています。中のファイルだけなら合わせて {files} で容量に収まりますが、イメージ自身のファイルシステムの領域が加わって超えています",
    "out.shrinking": "ディスクに収めるため、映像を元の {share}% のサイズに書き直します",
    "outset.disc": "ディスク:",
    "disc.bd25": "BD-R / BD-RE 25GB（1層）",
    "disc.bd50": "BD-R / BD-RE DL 50GB（2層）",
    "disc.bd100": "BD-R XL 100GB（3層）",
    "disc.bd128": "BD-R XL 128GB（4層）",
    "outset.fit": "トランスコードする",
    "outset.gauge": "ディスクの使用量:",
    "gauge.total": "合計",
    "gauge.asIs": "変換前",
    "gauge.fitted": "変換後",
    "gauge.fits": "{used} / {disc}（{pct}%）・{n} 本、{dur}",
    "gauge.over": "{used} / {disc}（{pct}%）・{n} 本、{dur}。{over} 超過しています",
    "gauge.willFit": "{used} / {disc}（{pct}%）・{n} 本、{dur}。映像を {share}% のサイズにトランスコードして収めます",
    "gauge.unreachable": "{used} / {disc}（{pct}%）・{n} 本、{dur}。トランスコードしても収まりません（映像を {share}% まで小さくする必要がありますが、下限は {floor}% です）",
    "gauge.notMpeg2": "　※ MPEG-2 以外の録画はトランスコードできないため、元のサイズのまま見積もっています",
    "gauge.empty": "一覧が空です",
    "gauge.onDisc": "　※ 出力先のフォルダーにあるディスク（{had}）に追記するため、その分を含めて計算しています",
    "gauge.onDiscSeg": "出力先のフォルダーにあるディスク — {size}",
    "outset.image": "イメージ:",
    "image.none": "作らない（フォルダーのまま）",
    "image.udf250": "ISO イメージ（UDF 2.50）",
    "image.udf260": "ISO イメージ（UDF 2.60）",
    "outset.imageAccess": "ディスクの種別:",
    "access.readOnly": "追記しない（BD-R / 再生専用）",
    "access.overwritable": "レコーダーで編集する（BD-RE）",
    "outset.imageOnly": "イメージを作成後、フォルダーを削除",
    "outset.imageLine": "\nイメージ:　{path}（UDF {udf}）",
    "outset.imageOnlyLine": "\nイメージ:　{path}（UDF {udf}・フォルダーは残しません）",
    "outset.discFolder": "ディスクの場所(F):",
    "outset.discHere": "（フォルダーを選んでください）",
    "outset.programme": "番組名:",
    "outset.channel": "チャンネル:",
    "outset.channelNumber": "番号:",
    "outset.numberNone": "（なし）",
    "outset.made": "記録日時:",
    "outset.about": "番組内容:",
    // 欄の残り。プレイリストが数えるのは ARIB のバイト数なので、UTF-8 の
    // バイト数でも文字数でもありません。
    "outset.bytes": "{n}/{room}",
    "outset.madeBad": "YYYY-MM-DD HH:MM:SS",
    "outset.discPath": "{dir}/BDAV",
    "outset.interlaced": "インターレース (トップフィールド優先)",
    "outset.sidecar": "\n　　　　{path}",

    // --- 出力画面 --------------------------------------------------------
    "out.idle": "出力するクリップを一覧に追加してください",
    "out.walkOwed":
      "編集画面で「{name}」をまだ読み込んでいます。読み込みが終わってから出力を始めてください。編集画面の OK を押すと、読み込みが終わってから一覧に反映されます（待たずに渡すときは「このまま渡す」を押してください）",
    "out.cutOwed":
      "編集画面での「{name}」のカットがまだ終わっていないので、終わるのを待っています。出力をやめるときは「出力中止」を押してください",
    "out.readOwed":
      "編集画面で「{name}」をまだ読み込んでいるので、終わるのを待っています。出力をやめるときは「出力中止」を押してください",
    "out.weighing": "録画のファイルが変わっていないか確認しています…",
    "out.rowNotReadAgain":
      "書き出していません。録画が変わっていたので読み直していましたが、途中で止まりました",
    "out.notReadAgain":
      "「{name}」の録画が変わっていたので読み直していましたが、途中で止まりました。まだ何も書いていません。もう一度「出力開始」を押してください",
    "out.needDiscFolder":
      "BDAV 出力にはディスクを作成する場所が必要です。出力先フォルダーを選んでください",
    "out.madeUnreadable":
      "「{name}」の記録日時が読み取れません。YYYY-MM-DD HH:MM:SS の形式で入力してください",
    "out.discNoVideo":
      "「{name}」の映像（{codec}）は BDAV のディスクに記録できません。ファイル出力を使ってください",
    "out.discNoAudio":
      "「{name}」の音声（{codec}）は BDAV のディスクに記録できません。" +
      "出力設定で音声の形式を変えるか、編集画面でそのトラックを外してください",
    // 出力一覧に並ぶ、カットのあとに続く 2 行。
    "out.stepIndex": "ディスクの管理情報",
    "out.stepImage": "ディスクイメージ（UDF {udf}）",
    "out.stepFailed": "失敗",
    "out.bdavIndexing": "ディスクの管理情報を作成中: 録画 {clip}",
    "out.imaging": "イメージを作成中（UDF {udf}）: {pct}%",
    "out.imageDone": "イメージを作成しました: {path}",
    "out.imageFailed": "イメージを作成できませんでした: {e}",
    "out.folderGone": "フォルダーを削除しました: {path}",
    "out.folderStays": "フォルダーを削除できませんでした: {e}",
    "out.bdavDone": "ディスクを作成しました: {path}（録画 {n} 本）",
    "out.discarded": "中止したため取り消しました",
    "out.bdavDiscarded": "管理情報を作れなかった録画 {n} 本をディスクから取り除きました",
    "out.bdavLeftover": "書きかけの録画を削除できませんでした: {e}",
    "out.bdavFailed": "ディスクの管理情報を作成できませんでした: {e}",
    "out.notIndexed": "ディスクの管理情報を作成できなかったため、ディスクから取り除きました",
    "out.imageInTheWay": "{image} がすでにあるため、出力を始めませんでした。{dir} には追記できるディスクがなく、このまま進めると新しいディスクのイメージでそのファイルが置き換わります。残しておく場合はイメージを別の場所へ移すか、サブフォルダー名を変えてください。不要になったものであれば、削除してから出力し直してください。",
    "out.imageIsRead": "{image} は一覧の録画の読み込み元なので、出力を始めませんでした。ここに新しいイメージを作ると、読み込み元のイメージが置き換わります。別のフォルダーを選ぶか、サブフォルダー名を変えてください。",
    "out.run": "出力開始",
    "out.abort": "出力中止",
    "out.enlist": "バッチに登録",
    "out.overwrite": "バッチを上書き",
    "out.stateLbl": "状況:",
    "out.reencodeLbl": "再エンコード:",
    "out.progressLbl": "進捗:",
    "out.waiting": "待機中",
    "out.elapsed": "経過 {t}",
    "out.left": "残り {t}",
    "out.leftUnknown": "残り --:--:--",
    "out.looking": "調べています…",
    "out.lookingAt": "{clip} — 調べています…",
    "out.cannotLook": "調べられません: {e}",
    "out.losslessNote": "{clip} — なし。全編を無劣化コピーします",
    "out.losslessStage": "再エンコードなし — 全編を無劣化コピー",
    // The same "nothing to re-encode" as above, on a run that is writing
    // the pictures back smaller to fit a disc: the seams cost nothing and
    // every frame is still rewritten, so "losslessly" would be a lie.
    "out.shrinkNote": "{clip} — 継ぎ目の再エンコードはなし。ディスクに収めるため、全編を元の {share}% のサイズに書き直します",
    "out.shrinkStage": "ディスクに収めるため全編をトランスコード",
    // 結合のとき、基準クリップと形式が違うクリップは継ぎ目だけでなく全編が
    // 書き直されます。継ぎ目の計画からは分からないので、別の文言にしています。
    "out.conformNote":
      "{clip} — 基準クリップ「{master}」と映像の形式が違うので、全編を再エンコードします（{why}）",
    "out.conformStage": "基準クリップの形式に合わせて全編を再エンコード",
    "out.shotsAll": "{clip} — 全 {frames} フレームを再エンコードします（コピーできる区間がありません）",
    // 形式の違いを 1 件ずつ並べるときの書き方。左がそのクリップの値、右が
    // 基準クリップの値で、矢印はこれから行う変換の向きです。
    "fit.line": "{what} {theirs} → {master}",
    "fit.codec": "コーデック",
    "fit.size": "画面サイズ",
    "fit.pixels": "画素形式",
    "fit.rate": "フレームレート",
    "fit.scan": "走査方式",
    "fit.aspect": "画素アスペクト比",
    "fit.colour": "色",
    "fit.turn": "回転",
    "fit.audioCodec": "音声コーデック",
    "fit.audioRate": "サンプリング周波数",
    "fit.audioChannels": "チャンネル数",
    "fit.audioTracks": "音声トラック数",
    // A join reel whose stream record is not the master's (no values).
    "fit.record": "スライス数や Theora の量子化テーブルなどのストリームの設定",
    "out.allCutNote": "{clip} — すべてカットされています。書き出すものがありません",
    "out.allCutStage": "すべてカットされています",
    "out.allCut": "すべてカットされています",
    // 再エンコードするトラックごとに 1 句。{who} は「音声」か「音声 2 」で、
    // 全トラックが同じ扱いのときは番号を付けずに 1 句だけにします。
    "out.audioParen": "（{what}）",
    "out.soundWho": "音声",
    "out.soundWhoN": "音声 {n} ",
    "out.soundSep": "、",
    "out.soundReencoded": "{who}は再エンコードします",
    "out.soundAsCodec": "{who}は {codec} で再エンコードします",
    "out.soundDownmixed": "{who}は {from} → {to} へダウンミックスして再エンコードします",
    "out.soundUpmixed": "{who}は {from} → {to} へ広げて再エンコードします",
    "out.audioConformed": "（音声も基準クリップに合わせて再エンコードします）",
    "out.shots": "{clip} — {n} 箇所 / {frames} フレーム（ほかはバイト単位でコピー）",
    "out.ovlKind": "再エンコード {i} / {n}",
    "out.ovlNote": "{n} フレーム",
    "out.aborting": "中止します（いま書き出しているクリップは最後まで書き終えます）",
    "out.skipped": "中止",
    "outset.branched": "同名のフォルダーあり → {name}",
    "out.sameName": "入力と同じ名前になります",
    "out.overwritesInput": "一覧にある別の録画と同じファイルになるので、書き出していません",
    "out.writtenThisRun": "今回の出力で先に書き出したファイルと同じ名前になるので、書き出していません",
    "out.noFreeFolder": "出力先のフォルダー名を決められないので、書き出しを始めませんでした（{e}）",
    "out.branched": "「{asked}」フォルダーが既にあるので「{name}」に書き出します",
    "out.writing": "\"{name}\" を出力中…",
    "out.writingCopy": "\"{name}\" を出力中: 映像を無劣化でコピーしています…",
    "out.writingMost":
      "\"{name}\" を出力中: {n} 箇所を再エンコードし、ほかは無劣化でコピーしています…",
    "out.writingAll": "\"{name}\" を出力中: 映像を再エンコードしています…",
    "out.writingShrink": "\"{name}\" を出力中: ディスクに収めるため、映像を元の {share}% のサイズに書き直しています…",
    // 結合は 1 ファイルなので、状況の行は「いまどのクリップを書いているか」を
    // 併せて示します。クリップごとに書き方が変わるため、単体出力とは別のキーです。
    "out.joinCopy": "\"{name}\" を出力中: {clip} は映像を無劣化でコピーしています…",
    "out.joinMost":
      "\"{name}\" を出力中: {clip} は {n} 箇所を再エンコードし、ほかは無劣化でコピーしています…",
    "out.joinAll": "\"{name}\" を出力中: {clip} は映像を再エンコードしています…",
    "out.joinShrink":
      "\"{name}\" を出力中: {clip} はディスクに収めるため、映像を元の {share}% のサイズに書き直しています…",
    "out.joinConform":
      "\"{name}\" を出力中: {clip} は基準クリップの形式に合わせて全編を書き直しています…",
    "out.writingTables": "\"{name}\" を仕上げ中: 放送の番組情報を書き戻しています…",
    "out.writingArrivals": "\"{name}\" を仕上げ中: パケットの到着時刻を付け直しています…",
    "out.done": "完了{extra}",
    "out.doneKeyframes": " / キーフレーム {n} 個",
    "out.joined": "{n} 本を \"{name}\" にまとめました",
    "out.av1Whole": "\"{name}\" は再エンコードした部分とコピーした部分で AV1 の設定が食い違い、MP4 には設定を 1 つしか書けないため、映像をすべて再エンコードしました",
    // Every Theora reason the engine has, in one sentence: a master whose
    // setup header (quantisers, Huffman tables) is not the encoder's, or
    // whose picture sits elsewhere in the coded frame than the encoder puts
    // it AND gets a transition or a fitted join clip drawn at the picture's
    // size (without one it is cut losslessly) -- every picture written
    // afresh; or a joined recording whose tables or frame are not the
    // master's (cut.rs record_unlike) -- that recording only.
    "out.theoraWhole":
      "\"{name}\" には、Theora の設定（量子化テーブルやフレーム内の映像の位置）がエンコーダーまたは基準クリップと食い違う映像が含まれています。" +
      "コピーした部分と再エンコードした部分を 1 つのファイルに収められないため、コピーする予定だった映像も再エンコードしました",
    // A joined recording whose stream record is not the master's (Ut Video,
    // FFV1): that recording written afresh.
    "out.joinedWhole":
      "\"{name}\" は、結合したクリップのうち映像の設定が基準クリップと違うものをコピーできなかったため、そのクリップの映像を再エンコードしました",
    "out.writingCrossings": "\"{name}\" を出力中: 継ぎ目 {n} か所（計 {secs} 秒）を再エンコードします…",
    "out.summary": "{done} / {all} 本を出力しました{failed}{aborted}{unread}　経過 {elapsed}",
    "out.summaryUnread": "　読み込みが終わっていない {n} 本（{names}）は出力していません",
    "out.unread":
      "まだ読み込みが終わっていないクリップは、今回の出力に入りません: {names}。入れるには、読み込みが終わってから、もう一度出力してください",
    // Rows whose recording would not open as the list read it.
    "out.unopened":
      "読み込めなかったクリップは、今回の出力に入りません: {names}。ファイルが元の場所にあれば、一覧でダブルクリックすると読み込み直せます",
    "out.summaryUnopened": "　読み込めなかった {n} 本（{names}）は出力していません",
    "out.summaryFailed": "　失敗 {n} 本",
    "out.summaryAborted": "　（中止されました）",
    "notify.outTitle": "SmartCut: 出力が終わりました",
    "notify.batchTitle": "SmartCut: バッチ出力が終わりました",
    "notify.batchBody": "{all} 件のジョブのうち {done} 件が完了しました{failed}",
    "notify.failed": "（失敗 {n} 件）",
    "out.openLog": "実行ログを開く",
    "out.verifying": "\"{name}\" をベリファイ中: 元の録画と 1 フレームずつ比べています…",
    "out.verifyPct": "ベリファイ {pct}%",
    "out.verifyOk": " / ベリファイ OK",
    "out.verifyOkMind": " / ベリファイ OK（音声に注意）",
    "out.verifyOkSame": "ベリファイ OK: {n} フレーム。うち {same} フレームは元の録画とビット単位で同じです",
    "out.verifyOkCount": "ベリファイ OK: {n} フレーム",
    "out.verifyOkSound": "ベリファイ OK: 音声 {secs} 秒",
    "out.verifyMind": "（注意: {what}）",
    "out.logHangs": "実行ログの保存先が応答しないため、ログを残さずに出力します",
    "out.verifySoundShort": "音声 #{i} が {secs} 秒足りない",
    "out.verifySoundLong": "音声 #{i} が映像より {secs} 秒長い",
    "out.verifySoundLate": "音声 #{i} が映像より {secs} 秒遅れている",
    "out.verifySoundEarly": "音声 #{i} が映像より {secs} 秒進んでいる",
    "out.verifyCount": "ベリファイで不一致: フレームが {got} 枚あります（{want} 枚のはずです）",
    "out.verifyUnlike": "ベリファイで不一致: 元の録画と違うフレームが {n} 枚あります（最初は {at}）",
    "out.verifyDoubled": "ベリファイで不一致: 直前のフレームと同じ時刻のフレームが {n} 枚あります（最初は {at}）",
    "out.verifyCopies":
      "ベリファイで不一致: 無劣化でコピーしたはずの {planned} フレームのうち {n} フレームが元の録画と違います",
    "out.verifyNoPictures": "ベリファイで不一致: 映像を 1 フレームも復号できません",
    "out.verifyDamaged": "ベリファイで不一致: 復号エラーのフレームが {n} 枚あります",
    "out.verifyLength": "ベリファイで不一致: 映像の長さが {got} 秒です（元の録画の残した範囲では {want} 秒）",
    "out.verifyLengthRange": "ベリファイで不一致: 映像の長さが {got} 秒です（元の録画の残した範囲では {from}〜{to} 秒）",
    "out.verifyGaps": "ベリファイで不一致: 映像が途切れている時間が {got} 秒あります（元の録画では {want} 秒）",
    "out.verifyRuns": "ベリファイで不一致: 映像の長さが元の録画の残した範囲と合いません",
    "out.verifySkipped": " / {why}",
    "out.verifyStopped": "ベリファイは中止しました",
    "out.verifyFailed": "ベリファイできませんでした: {e}",
    "log.started": "開始",
    "log.project": "プロジェクト",
    "log.settings": "出力設定",
    "log.share": "映像の書き直し",
    "log.clips": "クリップ",
    "log.kept": "残す範囲",
    "log.wrote": "出力",
    "log.failed": "失敗",
    "recover.title": "作業の復元",
    "recover.body":
      "前回、保存していない作業を残したまま SmartCut が終了しました。\n\n" +
      "{name}（クリップ {n} 本、{when} の時点）\n\n" +
      "復元しない場合は、この作業を破棄します。復元しますか？",
    "recover.done": "前回の作業を復元しました（クリップ {n} 本）。保存するまでタイトルに * が付きます",

    // --- バッチ出力 --------------------------------------------------------
    "batch.counts":
      "全ジョブ: {all}　実行中: {run}　待ち: {wait}　完了: {done}　失敗: {bad}　中止: {off}",
    "batch.elapsed": "経過 {t}",
    "batch.left": "残り {t}",
    "batch.andElsewhere": "{dir} ほか {n} か所",
    "batch.andMore": "{name} ほか {n} 本",
    "batch.toDisc": "ディスクを作成",
    "batch.toImage": "ディスク＋イメージ (UDF {udf})",
    "batch.add": "ジョブ追加",
    "batch.drop": "ジョブ削除",
    "jobmenu.toTop": "先頭へ移動",
    "jobmenu.toBottom": "末尾へ移動",
    "jobmenu.requeue": "もう一度出力する",
    "jobmenu.openProject": "プロジェクトを開く",
    "jobmenu.openFolder": "出力先フォルダーを開く",
    "batch.moreTitle": "まとめて削除",
    "batch.clearDone": "出力済みのジョブを削除",
    "batch.clearAll": "すべて削除",
    "batch.clearedDone": "出力済みのジョブを {n} 件削除しました",
    "batch.windowTitle": "バッチ出力 — SmartCut",
    "batch.opened": "バッチ出力ツールを起動しました",
    "batch.alreadyUp": "バッチ出力ツールはすでに起動しています",
    "batch.queueFailed": "キューを保存できませんでした: {e}",
    "batch.queueHangs": "キューの保存が終わりません。設定を保存しているドライブが応答していないようです",
    "batch.run": "バッチ開始",
    "batch.stopAll": "すべて中止",
    "batch.stopJob": "中止",
    "batch.jobStopped": "このジョブは中止されました",
    "batch.afterHead": "完了後",
    "batch.afterNothing": "何もしない",
    "batch.afterSleep": "スリープ",
    "batch.afterShutdown": "シャットダウン",
    "batch.afterCancel": "中止",
    "batch.clips": "クリップ {n} 本",
    "batch.waiting": "待機中",
    "batch.opening": "プロジェクトを開いています…",
    "batch.reading": "一覧を読み込んでいます…",
    "batch.writing": "出力中…",
    "batch.skipped": "中止されました",
    "batch.interrupted": "出力の途中でツールが閉じられました",
    "batch.stoppedHere": "出力の途中で中止されました",
    "batch.cannotOpen": "プロジェクトを開けませんでした",
    "batch.sharesUnknown": "開けませんでした。次のコンピューターの共有フォルダーは、まだ使用が許可されていません: {hosts}。右クリックの「プロジェクトを開く」で一度開き、許可してください",
    "batch.nothingReadable": "読める録画が 1 本もありません",
    "batch.refused": "出力設定が足りず、開始できませんでした",
    "batch.threw": "出力中にエラーが発生しました: {e}",
    "batch.wrote": "{n} 本を出力しました",
    "batch.someFailed": "{all} 本中 {n} 本が失敗しました",
    "batch.already": "すでにキューに入っています: {name}",
    "batch.added": "キューに追加しました: {name}",
    "batch.overwritten": "キューのジョブを上書きしました: {name}",
    "batch.savingFirst": "キューに入れる前に、プロジェクト「{name}」を保存しています。保存が終わらないときは、名前を付けて別の場所に保存してください",
    "batch.stopping": "中止しています…",
    "batch.replaceTitle": "バッチ出力の開始",
    "batch.replaceBody":
      "バッチ出力はキューのプロジェクトを順番に開きます。いまの一覧は破棄され、保存していない変更は失われます。続けますか？",
    "batch.clearTitle": "キューの全消去",
    "batch.clearBody": "キューのジョブ {n} 件をすべて消します。よろしいですか？",
    "batch.sleepIn": "{s} 秒後にスリープします",
    "batch.shutdownIn": "{s} 秒後にシャットダウンします",
    "batch.afterCancelled": "完了後の動作を取り消しました",
    "batch.afterFailed": "完了後の動作を実行できませんでした: {e}",

    // --- the cut editor --------------------------------------------------
    "editor.title": "カット編集",
    "editor.windowTitle": "カット編集 — {clip}",
    "editor.loading": "読み込み中…",
    "editor.playAfterRead": "録画の読み込みが終わるまで再生できません",
    "editor.analysing": "解析中…",
    "editor.counterShow": "カウンタ",
    "editor.counterShow.title": "フレーム番号と時刻をプレビュー映像の上に表示する",
    "editor.marksShow": "インジケータ",
    "editor.marksShow.title": "選択範囲の端・キーフレーム・黒白無音のインジケータをプレビュー映像の左上と右上に表示する",
    "editor.waveShow": "音声波形",
    "editor.waveShow.title":
      "タイムラインの下に音声の波形を表示する。無音の箇所は下端に緑の印が付く（しきい値は無音検出と同じ）",
    "editor.waveReading": "音声波形を読み込み中… {pct}%",
    "editor.waveWaiting": "音声波形はサムネイルと一緒に作ります…",
    "editor.view": "表示",
    "editor.view.title": "画面に表示するもの（カウンタ・インジケータ・音声波形・字幕）を選びます",

    // --- 拡大表示 ---------------------------------------------------------
    // --- 継ぎ目の編集 -----------------------------------------------------
    "xw.title": "継ぎ目の編集",
    "xw.windowTitle": "継ぎ目の編集 — {before} → {after}",
    "xw.loading": "読み込み中…",
    "xw.whichHead": "対象のクリップ",
    "xw.setHead": "継ぎ目の設定",
    "xw.soundHead": "音声のフェード",
    "xw.fadeOut": "前のクリップ（フェードアウト）:",
    "xw.fadeIn": "次のクリップ（フェードイン）:",
    "xw.fadeTitle":
      "0.1 秒単位、10 秒まで。0 でフェードなしです。" +
      "映像の効果とは別で、どちらか片方だけでも設定できます。" +
      "音声をコピーする設定では効きません（出力設定の「音声」を" +
      "スマートレンダリングか再エンコードにしてください）",
    "xw.patternHead": "プレビュー",
    "xw.allHead": "一括適用／削除",
    "xw.clipTime": "実クリップ時間:",
    "xw.crossTime": "実トランジション時間:",
    "xw.beforeClip": "前のクリップ",
    "xw.afterClip": "次のクリップ",
    "xw.crossing": "継ぎ目",
    "xw.reading": "クリップを読み込んでいます…",
    "xw.cannotRead": "クリップを読み込めませんでした: {e}",
    "xw.open": "継ぎ目の設定…",
    "xw.noJoins": "継ぎ目がありません",
    "xw.cannotOpen": "継ぎ目の編集を開けませんでした: {e}",
    "xw.loop.title": "継ぎ目の前後を繰り返し再生する",
    "zoom.title": "拡大表示",
    "zoom.windowTitle": "拡大表示",
    "zoom.open": "拡大表示",
    "zoom.scale": "倍率",
    "zoom.waiting": "カット編集のプレビューをクリックすると、その部分を拡大表示します",
    "zoom.at": "{time}　{scale} 倍　({x}, {y})",
    "zoom.cannotOpen": "拡大表示を開けません: {e}",
    "editor.detectCm": "CM を検出",
    "editor.detectCm.title": "CM らしい区間を探して、その先頭と終わりにキーフレームを置きます (Ctrl+D)",
    "editor.detectBlank": "黒白を検出",
    "editor.detectBlankBlack": "黒を検出",
    "editor.detectBlankWhite": "白を検出",
    "editor.detectBlank.title":
      "映像が黒い区間・白い区間を探します（どちらを探すかは環境設定）(Ctrl+B)" +
      "／既定では両端にキーフレームを置きます（環境設定で変えられます）" +
      "／Alt+↑ Alt+↓ でその端をたどれます",
    "editor.detectSilence": "無音を検出",
    "editor.detectSilence.title":
      "音声が無音の区間を探します (Ctrl+Q)" +
      "／既定では両端にキーフレームを置きます（環境設定で変えられます）" +
      "／Alt+Shift+↑ Alt+Shift+↓ でその端をたどれます",
    "editor.detecting": "検出中…（映像も読み込みます）",
    "editor.detectingPct": "検出中 {pct}%",
    "editor.keyframes": "キーフレーム",
    "editor.keyCount": "{n} 個",
    "editor.keyframes.empty":
      "まだありません。「⚑ キーフレーム」でいまの位置を登録できます。CM を検出すると、本編と CM の先頭が自動で並びます。",
    "editor.keyframes.emptyManual":
      "まだありません。「⚑ キーフレーム」でいまの位置を登録できます。CM を検出したあと、≡ の「CM 検出結果をキーフレームにする」を押すと並びます。",
    "editor.keyframes.kill": "このキーフレームを消す",
    // 印そのものに出どころは書かれていません。いま出ている帯と突き合わせて、
    // その位置が黒・白・無音のどれかの端であれば、そのしるしを付けています。
    "editor.keyframes.from.black": "黒",
    "editor.keyframes.from.white": "白",
    "editor.keyframes.from.quiet": "無音",
    "editor.keyframes.edgeOpen.black": "黒の区間の始まり",
    "editor.keyframes.edgeOpen.white": "白の区間の始まり",
    "editor.keyframes.edgeOpen.quiet": "無音の区間の始まり",
    "editor.keyframes.edgeClose.black": "黒の区間の終わり",
    "editor.keyframes.edgeClose.white": "白の区間の終わり",
    "editor.keyframes.edgeClose.quiet": "無音の区間の終わり",
    "editor.keyframes.edgeBoth.black": "1 フレームだけの黒の区間（始まりと終わりが同じ）",
    "editor.keyframes.edgeBoth.white": "1 フレームだけの白の区間（始まりと終わりが同じ）",
    "editor.keyframes.edgeBoth.quiet": "始まりと終わりが同じフレームにある無音の区間",
    "editor.searching": "サーチ中",
    "editor.searchKind": "サーチ",
    "editor.selection": "選択 {a} - {b} : {len}",
    "editor.selectionTime": "選択 {a} - {b} : {len}",
    "editor.selectionNone": "選択 —",
    "editor.cutAll": "全体はカットできません。残す部分があるように IN と OUT を置いてください",
    "editor.counter": "{at} / {all}   {t}",
    "editor.jump.title": "クリックするか J（Ctrl+J）を押すと、フレーム番号か時刻（00:01:23.45）を入力して移動できます",
    "editor.frameKind": "{kind} フレーム",
    "editor.frameKindPoint": "{kind} フレーム — 無劣化点",
    "editor.frameKindNear": "{kind} フレーム — 近くのフレーム（解析中）",
    "editor.previewFailed": "プレビュー失敗: {e}",
    "editor.stripHint":
      "クリック：そのフレームへ移動\n" +
      "右ドラッグ：前後にサーチ（右へ動かすと送り、左へ動かすと戻し）\n" +
      "中クリック：場面の変わり目へ（右半分で次、左半分で前）\n" +
      "ホイール：1 フレームずつ送る（Shift を押しながらで GOP 単位）\n" +
      "Space：再生",
    "editor.stripShow": "1 画面",
    "plan.fold.open": "▾ 詳細",
    "plan.fold.closed": "▸ 詳細",
    "plan.fold.title": "コピーする部分と再エンコードする部分の一覧を表示する／隠す",
    "strip.auto": "自動",
    "strip.win3": "3 秒",
    "strip.win6": "6 秒",
    "strip.win30": "30 秒",
    "strip.win180": "3 分",
    "strip.frame": "1 フレームずつ",
    "t.addKey": "⚑ キーフレーム",
    "t.addKey.title": "いまのフレームをキーフレームに登録 (K、Insert で登録と解除)",
    "t.prevScene": "⇤ シーン",
    "t.prevScene.title": "前のシーンの変わり目へ (↑ / Shift+S)",
    "t.nextScene": "シーン ⇥",
    "t.nextScene.title": "次のシーンの変わり目へ (↓ / S)",
    "t.play": "▶ 再生",
    "t.stop": "■ 停止",
    "t.play.title": "ここから再生 (Space)",
    "t.stop.title": "停止 (Space)",
    "t.rewind": "巻き戻し。押すたびに 2→4→8→16 倍、もう一度で止まります",
    "t.fastFwd": "早送り。押すたびに 2→4→8→16 倍、もう一度で止まります",
    "t.loop": "⟲ ループ",
    "t.loop.title": "選択した範囲を繰り返し再生する",
    "t.mute": "音を消す / 戻す (M)",
    "t.volume": "プレビューの音量。出力の音は変わりません",
    "t.volume.aria": "プレビューの音量",
    "t.goStart": "先頭へ (Home)",
    "t.prevKf": "前の無劣化点へ (Shift+↑)",
    "t.stepBack": "1 フレーム戻る (←)。押しっぱなしで連続",
    "t.gotoIn": "選択の開始位置へ移動",
    "t.setIn": "ここを選択の開始に (I / [)",
    "t.cut": "✂ カット",
    "t.cutRange": "いまの選択を出力から取り除く (Del、Ctrl+Del で選択の内側だけ)",
    "t.setOut": "ここを選択の終わりに (O / ])",
    "t.gotoOut": "選択の終わり位置へ移動",
    "t.stepFwd": "1 フレーム進む (→)。押しっぱなしで連続",
    "t.nextKf": "次の無劣化点へ (Shift+↓)",
    "t.goEnd": "末尾へ (End)",
    "t.cutOutside": "外側をカット",
    "t.cutOutside.title": "選択の外側をすべて取り除く",
    "t.snap": "無劣化点へ吸着",
    "t.snap.title": "選択の両端をいちばん近い無劣化点へ寄せる",
    "t.undo": "↺ 取消",
    "t.undo.title": "直前の操作を取り消す (Ctrl+Z)",
    "t.redo": "↻ やり直し",
    "t.redo.title": "取り消した操作をやり直す (Ctrl+Y)",
    "t.clearAll": "全消去",
    "t.clearAll.title": "カットとキーフレームをすべて消す",
    "editor.ok": "OK",
    "editor.cancel": "キャンセル",
    "editor.cutWait": "カットを反映しています。終わりしだいウィンドウを閉じます…",
    "editor.cutLost": "録画のフレームを読み込めないため、最後に行ったカットがまだ反映されていません。閉じると、このカットは失われます。よろしいですか？",
    "editor.walkWait": "録画を最後まで読み込むのを待っています…",
    "editor.walkWait.stop": "待つのをやめる",
    "editor.walkWait.give": "このまま渡す",
    "editor.walkWait.warn": "つないだ録画では、このまま渡すとカットがずれることがあります",
    "editor.walkWait.edges": "カットの端をフレームに合わせるのを待っています…",
    "editor.walkWait.edgesWarn": "このまま渡すと、カットの端が 1 フレームずれることがあります",
    "editor.walkWait.giveTitle":
      "読み込みを待たずに、いまの編集内容を一覧に渡します。録画を後ろにつなぎ合わせたファイルでは、つなぎ目より後のカットが別の場所になることがあります",
    "editor.walkWait.stopped": "待つのをやめました。編集した内容はこのウィンドウに残っています。",
    "editor.walkWait.failed":
      "録画を最後まで読み込めませんでした。編集した内容はこのウィンドウに残っています。OK を押すと、読み込みが終わる前の時刻のまま一覧に渡します。",

    // --- プレビューの字幕 -----------------------------------------------
    "subs.label": "字幕",
    "subs.off": "表示しない",
    "subs.kind.caption": "字幕",
    "subs.kind.superimpose": "文字スーパー",
    "subs.kind.ttml": "字幕（4K）",
    "subs.kind.graphics": "PGS",
    "subs.kind.subpicture": "サブピクチャ",
    "subs.failed": "字幕を読めませんでした: {e}",
    "lang.jpn": "日本語",
    "lang.eng": "英語",
    "lang.und": "言語不明",

    // --- トラック -------------------------------------------------------
    "tracks.button": "トラック",
    "tracks.button.title": "この録画のどのストリームを書き出すか選ぶ",
    "tracks.title": "書き出すトラック",
    "tracks.note":
      "チェックを外したトラックは出力に含まれません。放送の字幕を残せるのは、.ts・.m2ts とディスク（BDAV）に書き出すときだけです。文字スーパーは .ts と .m2ts だけに残り、ディスクには書きません。",
    "tracks.audio": "音声",
    "tracks.caption": "字幕",
    "tracks.superimpose": "文字スーパー",
    "tracks.graphics": "字幕（ディスクの図形）",
    "tracks.beside": "字幕 {lang}: 出力先は出力設定で決めます（出力ファイルの中／別ファイル）   id 0x{pid}",
    "outset.subtitles": "ディスクの字幕:",
    "subtitles.beside": "別ファイルに出力 (.idx / .sub)",
    "subtitles.sup": "別ファイルに出力 (.sup／PGS のまま)",
    "subtitles.pgs": "出力ファイルに含める (PGS)",
    // どの行き先が無加工かはディスクによって違うので、それを言う。
    // `paintSubtitleChoices` を参照。
    "outset.subtitles.dvd": "DVD の字幕:",
    "subtitles.pgs.dvd": "変換して出力ファイルに含める (PGS)",
    "subtitles.beside.dvd": "そのまま別ファイルに出力 (.idx / .sub)",
    "subtitles.sup.dvd": "変換して別ファイルに出力 (.sup)",
    "outset.subtitles.bdmv": "Blu-ray の字幕:",
    "subtitles.pgs.bdmv": "そのまま出力ファイルに含める (PGS)",
    "subtitles.beside.bdmv": "変換して別ファイルに出力 (.idx / .sub)",
    "subtitles.sup.bdmv": "そのまま別ファイルに出力 (.sup)",
    "tracks.main": "主音声",
    "tracks.pid": "PID 0x{pid}",
    "tracks.dropped": "出力できません: {what}   PID 0x{pid}",
    "tracks.gone.superimpose": "文字スーパー",
    "tracks.data": "データ放送",
    "tracks.dataStream": "データストリーム（タイムコードなど）",
    "tracks.substream": "同じ PID に畳み込まれた互換用ストリーム",
    "tracks.menu": "メニュー",
    "tracks.textst": "テキスト字幕（書体はディスク側にあります）",
    "tracks.subtitleStream": "字幕ストリーム（SmartCut が扱わない形式）",
    "tracks.videoStream": "別の映像ストリーム（出力する映像は 1 本だけ）",
    // Sound in a codec libav has no name for (an iPhone's spatial sound).
    "tracks.soundStream": "音声ストリーム（SmartCut の知らないコーデック）",
    "tracks.settled": "{what} — 環境設定で決めます   PID 0x{pid}",
    "tracks.settledNote":
      "データ放送を残すかどうかは環境設定で決めます。残せるのは .ts のときだけで、既定では残します。",
    "tracks.droppedNote":
      "これらは選べません。メニューとテキスト字幕はディスクの上でしか機能しません。文字スーパーがここに出るのは、録画の中の記述だけでは文字スーパーだと確かめられなかったときです。",
    "tracks.substreamNote":
      "Blu-ray のロスレス音声には、再生できない機器のための AC-3 が同じ PID に重ねて入っています。1 つの PID に 2 本は書き戻せないので、本体の TrueHD だけを出力し、内側の AC-3 は外します。",
    "tracks.tablesNote":
      "番組情報（EIT）・放送局名・放送時刻は、TS に書き出すときはそのまま引き継ぎます。トラックではないので、この一覧には並びません。",
    "tracks.none": "この録画には選べるトラックがありません。",
    "tracks.failed": "トラックを読めませんでした: {e}",
    "tracks.close": "閉じる",
    "tracks.summary": "{n} 本を除外",
    "editor.playFailed": "再生: {e}",
    "editor.sceneFailed": "シーン検索: {e}",
    "editor.audioFailed": "音声再生エラー: {e}",
    "editor.openFailed": "開けません: {e}",
    "editor.info":
      "無劣化点: {points}   {w}x{h}   {fps} fps   {flags}   {audio}   {codec}{unusable}",
    "editor.infoAudioYes": "音声あり",
    "editor.infoAudioNo": "音声なし",
    "editor.infoUnusable": "   （うち {n} 個は開始位置には使えません）",
    "editor.hoverWarming": "準備中",
    "editor.hoverScene": "シーン",
    "warm.start": "準備中 0%",
    "warm.progress": "{phase}準備中 {pct}%",
    "warm.failed": "準備: {e}",
    "warm.proxy": "プロキシ {w}x{h} {mb}MB（{how}{s}秒）",
    "warm.proxyReused": "前回のものを再利用 ",
    "warm.proxyBuilt": "作成 ",
    "warm.noProxy": "プロキシなし（{note}）",
    "warm.index": "シーク用インデックス {mb}MB{how}",
    "warm.indexReused": "（前回のものを再利用）",
    "warm.indexBuilt": "（作成 {s}秒）",
    "warm.noIndex": "シーク用インデックスを保存できませんでした",
    "warm.thumbs": "サムネイル {n} 枚 {gap}s 間隔",
    "warm.thumbsFew": "サムネイル {n} 枚",
    "warm.scenes": "シーン {n} 箇所",
    "plan.openFile": "ファイルを開いてください",
    "plan.reading": "録画を読み込んでいます。どこを無劣化で残せるかは、読み終えてから分かります",
    "plan.allCut": "すべてカットされています",
    "plan.text":
      "出力 {total}（{ranges} 区間、カット {cuts} 箇所）— 無劣化コピー {copied}s ({pct})" +
      " / 再エンコード {reencoded}s",
    "plan.lossless": "映像 完全無劣化",
    "plan.reencoded": "再エンコード {n} フレーム",
    "plan.help.title": "無劣化コピーの割合について",
    "plan.help.head": "無劣化コピーの割合（映像のみ）",
    "plan.help.body":
      "元の録画からそのままコピーする部分の割合です。この部分の画質は変わりません。\n\n" +
      "再エンコードするのは、無劣化点から外れた継ぎ目のまわりだけです。「無劣化点へ吸着」で端を寄せれば無くせます。\n\n" +
      "100% には切り上げません。正確な数は「再エンコード ○ フレーム」で確かめてください。",
    "plan.help.now": "この計画: {places} 箇所で {n} フレームを再エンコード",
    "plan.help.nowTime": "この計画: {places} 箇所で {t} 秒を再エンコード",
    "plan.help.nowLossless": "この計画: 再エンコードなし",
    "plan.reencodedTime": "再エンコード {t} 秒",
    "plan.segCopy": "コピー　　",
    "plan.segEncode": "再エンコード",
    "plan.failed": "計画できません: {e}",
    "keyframes.readFailed": "キーフレームを読み込めません: {e}",
    "keyframes.read": "キーフレーム {n} 個を {file} から読み込みました",
    "cue.read": "{file} のトラックの開始位置 {n} か所をキーフレームにしました",
    "cue.readFailed": "CUE シートを読み込めません: {e}",
    "keyframes.chapters": "チャプター {n} 個をキーフレームにしました",
    "editor.more.title":
      "印の読み書き、チャプター、キーフレームの全消去。" +
      "キーフレーム情報（.keyframe）は印の位置だけ、AviSynth スクリプト（.trim.avs）は残る区間そのもの、" +
      "CM 検出結果（.cm.json）は検出した直後の帯と印です。" +
      "Ctrl+H・Ctrl+Shift+H・Ctrl+Alt+H なら、録画と同じ名前で、画面を出さずに保存します。",
    "marks.save.keyframe": "キーフレーム情報を保存",
    "marks.save.trim": "AviSynth Trim にカットを保存",
    "marks.save.cm": "CM 検出結果を保存",
    "marks.load.keyframe": "キーフレーム情報を読み込む",
    "marks.load.trim": "AviSynth Trim からカットを読み込む",
    "marks.load.cm": "CM 検出結果を読み込む",
    "marks.load.cue": "CUE シートからキーフレームを読み込む",
    "marks.readNone": "{file} には読み込めるものがありませんでした",
    "editor.chapterKeys": "チャプターをキーフレームにする",
    "editor.cmKeys": "CM 検出結果をキーフレームにする",
    // ≡ メニューの 2 行。{what} には「黒白の区間」「無音の区間」が入ります。
    "editor.flatKeys": "{what}をキーフレームにする",
    "editor.clearKeys": "キーフレームをすべて消す",
    // 出力ファイルのサムネイル（カバー画像）。.mp4 と .mkv に埋め込みます。
    "poster.setItem": "このフレームをサムネイルに設定",
    "poster.goItem": "サムネイルのフレームへ移動",
    "poster.clearItem": "サムネイルの設定を解除",
    "poster.set": "{t} のフレームをサムネイルにしました。.mp4 と .mkv に埋め込みます",
    "poster.cleared": "サムネイルの設定を解除しました",
    // 表示中のフレームを画像ファイルで保存します。録画から読み直し、表示どおりの大きさで書き出します。
    "still.saveItem": "このフレームを画像で保存…",
    "still.saving": "フレームを画像で保存しています…",
    "still.saved": "{file} を保存しました（{w}×{h}）",
    "still.failed": "フレームを保存できませんでした: {why}",
    "marks.kind.keyframe": "キーフレーム情報",
    "marks.kind.trim": "AviSynth スクリプト",
    "marks.kind.cm": "CM 検出結果",
    "marks.kind.cue": "CUE シート",
    "marks.saved": "キーフレーム {n} 個を {file} に保存しました",
    "marks.saveFailed": "保存できません: {e}",
    "marks.notRead": "録画と同じ名前のマークファイルをまだ読み込んでいないので、解析が終わるまで保存できません",
    "marks.walkOwed": "解析が終わるまで保存できません",
    "marks.walkOwedRead": "解析が終わるまで読み込めません",
    "marks.isRecording": "{file} は開いている録画そのものなので、保存しませんでした。別の名前を指定してください",
    "marks.overwriteTitle": "上書きの確認",
    "marks.overwriteBody": "{file} はすでにあります。上書きしますか？",
    "editor.dropTitle": "編集の破棄",
    "editor.dropBody": "この画面で行った編集を破棄して閉じます。よろしいですか？",
    "trim.saved": "残す区間 {n} 個を {file} に保存しました",
    "trim.read": "{file} からカット {n} 箇所を読み込みました",
    "trim.readFailed": "Trim を読み込めません: {e}",
    "cm.saved": "CM ブロック {n} 個を {file} に保存しました",
    "cm.read": "CM ブロック {n} 個を {file} から読み込みました",
    "cm.readFailed": "CM 検出結果を読み込めません: {e}",
    "cm.wrongFormat": "{file} はより新しいバージョンの SmartCut で保存されているため、読み込めません",
    "cm.marked": "CM ブロック {n} 個をキーフレームにしました",
    "cm.nothing": "まだ CM を検出していません",

    // --- エンジンが開けない録画 --------------------------------------------
    "engine.noEntry": "{path} には、カットを始められるピクチャ（時刻の付いたキーフレーム）が見つかりません",
    "engine.clockRestarts":
      "{path}: ファイルの途中（{pos} バイト目）で、映像の時刻が {latest} 秒から {at} 秒へ不連続に変わっています。" +
      "複数の録画を順につないだファイルなので、1 本の録画としてはカットできません。" +
      "cat や copy /b でつないだファイル、複数のタイトルを含む DVD の .VOB、DVD レコーダーの .VRO がこれに当たります。" +
      "録画を 1 本ずつ開いてください（つなぐ前のファイル、DVD なら .VOB ではなく VIDEO_TS フォルダー）。",
    "engine.catTangled":
      "{path}: 複数の録画をつないだファイルで、つなぎ目の前後を見分けられません（{why}）。" +
      "1 本の録画としてはカットできません。つなぐ前のファイルを 1 本ずつ開いてください。",
    // The {why} of the line above and of `engine.restampLeft`.
    "engine.streamNo": "ストリーム ",
    "engine.why.mixed":
      "{at} バイト目で映像の時刻が {secs} 秒戻り、そこでは前後の録画のパケットが混ざっています",
    "engine.why.elsewhere":
      "{at} バイト目から始まる録画は{what}のストリーム（{after}）が前の録画（{before}）と違うので、カットすると片方しか残りません",
    "engine.why.pictures": "映像",
    "engine.why.sound": "音声",
    "engine.why.kind":
      "前の録画と後の録画で、ストリーム {pid} の種類（stream type {types}）が違うので、カットすると片方しか残りません",
    "engine.why.rate":
      "{at} バイト目から始まる録画は、音声ストリーム {pid} のサンプリング周波数が前の録画と違う（{first} Hz から {then} Hz）ので、カットすると片方の再生速度が狂います",
    "engine.why.noStamp": "{at} バイト目で映像の時刻が戻り、その後の録画には位置を決める時刻がありません",
    "engine.why.packetSize": "ファイルの大きさが 192 バイトのパケットの倍数になっていません",
    "engine.why.sync": "{n} 番目のパケットで同期が外れています",
    "engine.why.stepsBack": "{n} 番目のパケットで時刻が {secs} 秒戻っています",
    "engine.why.noClock": "時刻の基準（PCR）が入っていません",
    "engine.catOverlap":
      "注意: {path}: {at} 秒からつないだ録画は、前の録画が終わる {twice} 秒前に始まっています" +
      "（同じチャンネルで、放送の時刻から判断しました）。重なった部分は、つないだあとの録画のものを 1 回だけ残します。",
    "engine.coverOnly":
      "{path} には、カットの対象になる映像がありません。映像はカバー画像 1 枚だけです（オーディオブックや音楽ファイル）。" +
      "SmartCut は映像をもとにカットするので、音声は音声ファイル用のツールでカットしてください",
    // {lead}: empty for a single cut; a join names the recording each line
    // is about (engine.picturesSpanLead).
    "engine.picturesSpan":
      "注意: {lead}カットに使う映像（{size}、この録画の映像のうち大きいほう）は {first} から {last} までしかないので、" +
      "範囲 {from}〜{to} は{kept}",
    "engine.picturesSpanLead": "\"{clip}\" の",
    "engine.picturesSpanKept": " {a}〜{b} だけを書き出します",
    "engine.picturesSpanNone": "何も書き出しません",
    // Wholly past it with no sound kept: only that last picture is written
    // (how long it stays up depends on what follows it, so no length).
    "engine.picturesSpanLast": "映像の最後のフレームだけを書き出します",
    // A range running past the last picture of a track that stops early:
    // the sound goes on to the range's end over the last picture.
    "engine.picturesSpanSound": "映像 {a}〜{b} と音声 {c}〜{d} を書き出します",
    // Past the last picture with no sound kept: those pictures, and no
    // length for the last (a cut of its own ends on it, a join reel holds
    // it to the range's end).
    "engine.picturesSpanPictures": "映像 {a}〜{b} を書き出します",
    // Wholly past it: what is written is that last picture, held over the
    // range's sound -- one picture, so not "sound alone".
    "engine.picturesSpanSoundOnly":
      "映像がないため、最後のフレームを表示したまま音声 {c}〜{d} を書き出します",
    "engine.restampLeft":
      "注意: {path} の到着時刻（.m2ts の各パケットの時刻）は書き直せなかったので、書き出したときのままです（{why}）",
    // Sound-only copied into a file that cannot hold a gap (.ogg / .opus,
    // .aac / .dts): the gaps where packets were lost are closed up, so the
    // sound after each comes early. A .mka or a re-encode keeps them.
    "engine.gapsClosed":
      "注意: {path} には音声の途切れを無音のまま残す仕組みがないため、範囲内の途切れ（合計 {secs} 秒）を詰めて書き出しました。" +
      "途切れより後ろの音声は、その分だけ早く鳴ります。.mka で出力するか、音声を再エンコードすれば、途切れは無音として残ります。",
    // A clip of a sound-only join that carries no sound.
    "engine.noSoundJoined": "注意: {path} には音声がないので、結合した音声ファイルには入っていません",
    // An iPhone's spatial sound, which no libav here has a name for.
    "engine.soundUnknown":
      "注意: {path} の音声（{track}{tag}）は、SmartCut の知らないコーデックなので出力に入りません。ほかの映像と音声には影響ありません",
    "engine.mp3Rate":
      "{ext} には、サンプリング周波数が 16000 Hz に満たない MP3 の音声（この録画は {hz} Hz）を入れられません。" +
      "出力設定の「コンテナタイプ」を .mkv か .mov にするか、「音声」を「すべて再エンコード」にして「音声コーデック」で AAC を選んでください",
    "engine.noLength": "{path}: 長さを読み取れなかったので、結合できません",
    // What a file, a disc or a run stops on. The system's own words, which
    // come in the brackets of other lines, are the first five.
    "engine.sys.noSpace": "ディスクの空き容量がありません",
    "engine.sys.noFile": "ファイルが見つかりません",
    "engine.sys.denied": "アクセスする権限がありません",
    "engine.sys.io": "読み書き中にエラーが起きました",
    "engine.sys.invalid": "壊れているか、対応していない形式です",
    "engine.sys.tooLarge": "このドライブに書き込める 1 ファイルの大きさの上限を超えました。FAT32 の上限は 4 GB です",
    "engine.sys.readOnly": "読み取り専用のドライブです",
    "engine.sys.nameLong": "名前が長すぎます",
    "engine.sys.isDir": "同じ名前のフォルダーがあります",
    "engine.sys.notDir": "フォルダーがあるはずの場所に、ファイルがあります",
    "engine.sys.exists": "同じ名前のファイルかフォルダーがあります",
    "engine.sys.notAllowed": "許可されていない操作です",
    "engine.sys.quota": "使用できるディスク容量の上限に達しました",
    "engine.sys.away": "ドライブかネットワークの共有につながりません",
    "engine.sys.memory": "メモリが足りません",
    "engine.sys.busy": "ほかのプログラムが使用中です",
    "engine.sys.invalidArg": "受け付けられない指定があります。ファイル名の記号が原因のこともあります",
    "engine.sys.short": "ファイルが途中で終わっています",
    "engine.sys.otherDrive": "別のドライブにあるため移動できません",
    "engine.fileFailed": "{path}: {e}",
    // The reason after a sentence that can come without one.
    "engine.cause": "（{e}）",
    "engine.making": "フォルダー {path} を作成できません{because}",
    "engine.writing": "{path} に書き込めません{because}",
    "engine.reading": "{path} を読み込めません{because}",
    "engine.removing": "{path} を削除できません{because}",
    "engine.openingBare": "{path} を開けません",
    "engine.pipe": "{path} は名前付きパイプなので開けません。録画は何度も読み直しますが、パイプは 1 回しか読めません。いったんファイルに保存してから、そのファイルを開いてください",
    "engine.seekFailed": "録画の途中へ移動して読み込むことができません{because}",
    "engine.bracketed": "{head}（{e}）{tail}",
    "engine.stamping": "{path} に時刻を書き込めません{because}",
    "engine.av1Rewrite": "映像全体を再エンコードして .mp4 を書き直しましたが、失敗しました{because}",
    "engine.noVc1": "この録画の VC-1 の映像は再エンコードできません（{e}）",
    "engine.soundUndeclared": "音声の形式を出力ファイルに記録できず、このままでは再生しても音が出ません（{e}）",
    // A division refused.
    "engine.divide.nothing": "カット後に残る部分がほとんどないので、分割できません",
    "engine.divide.least": "2 本以上に分割してください",
    "engine.divide.most": "分割できるのは {n} 本までです",
    "engine.divide.frame": "{n} 本に分割すると、1 本が 1 フレームより短くなります",
    "engine.divide.second": "1 本の長さは 1 秒以上にしてください",
    "engine.divide.lengthMany": "その長さでは {n} 本を超えてしまいます。もっと長くしてください",
    "engine.divide.weight": "録画のビットレートが分からないので、サイズでは分割できません",
    "engine.divide.sizeSmall": "そのサイズでは 1 本が 1 秒より短くなります。もっと大きくしてください",
    "engine.divide.sizeMany": "そのサイズでは {n} 本を超えてしまいます。もっと大きくしてください",
    // The disc of recordings, and the image made of it.
    "engine.bdav.notIndexed":
      "録画 {clip} の管理情報を作成できなかったので、この録画とその後の録画をディスクから取り除きました{because}",
    "engine.bdav.reserving": "ディスクに録画 {clip} の場所を用意できません{because}",
    "engine.bdav.full": "{path} には、録画に付ける番号が残っていません",
    "engine.bdav.fast":
      "ビットレートが高すぎて、Blu-ray の録画（48 Mbit/s まで）として書き込めません",
    "engine.bdav.kept": "{path} は削除せずに残しました。{why}",
    "engine.bdav.keptOpen": "録画 {clip} に管理情報がまだありません。ほかの出力が書き込み中かもしれません",
    "engine.bdav.keptOut": "イメージに入っていないファイルが {n} 個あります（{file} など）",
    "engine.bdav.keptUnread": "イメージを読み込めませんでした{because}",
    "engine.bdav.keptChanged":
      "{file} が、イメージ {image} に今の内容で入っていません。イメージの作成中に、ほかの出力がディスクに書き込んだのかもしれません",
    "engine.image.inside": "{path}: イメージの保存先が、元になるフォルダー {from} の中になっています",
    "engine.image.there":
      "{path} がすでにあり、{why}。上書きすると元のファイルが失われるので、別の場所に移すか、出力先のフォルダーを変えてください",
    "engine.image.unread": "読み込めません（{e}）",
    "engine.image.other": "録画ディスクのイメージではありません",
    "engine.image.holds": "中の {file} が、今のディスク {dir} の内容と一致しません",
    "engine.image.another": "{path}: ほかの出力がこのディスクのイメージを作成しています。終わってからもう一度作成してください",
    "engine.image.nothing": "{path} には、ディスクに入れるものがありません",
    "engine.image.tooBig": "2 層の BD-RE に収まらない大きさなので、書き換えできるディスクのイメージにはできません",
    "engine.cannotOpen": "{path}: 開けません（{e}）",
    "engine.noEncoder": "映像のエンコーダーを使えないので、再エンコードできません（{e}）",
    "engine.noAudioEncoder": "音声のエンコーダーを使えないので、再エンコードできません（{e}）",
    "engine.noAudioOut": "音声を再生するデバイスを開けません（{e}）",
    "engine.noAudioDevice": "音声を再生するデバイスがありません",
    "engine.audioStopped": "音声を再生するデバイスが使えなくなりました（{e}）",
    "engine.stillKind": "フレームは .png・.jpg・.bmp のどれかで保存してください（{path}）",
    "engine.noPictureAt": "{at} 秒にはピクチャがありません",
    "engine.anotherOpened": "その間に別の録画が開かれました",
    "engine.queueBusy": "ほかの SmartCut がバッチの一覧を使用中です。もう一度試してください",
    "engine.queueAway": "バッチの一覧を読み込めません。設定を保存しているドライブが応答していないようです",
    "engine.listEmpty": "一覧が空なので、書き出すものがありません",
    "engine.tsPrivate":
      "{path} には {codec} の音声を入れられません（TS に入れると、どのプレーヤーでも再生できません）。拡張子を音声コーデックに合わせるか、.wav か .mka にしてください",
    "engine.truehdAlone": "{path}: TrueHD の音声だけを書き出すときは、.mka か .thd にしてください",
    "engine.soundUnread":
      "{path}: {codec} の音声を .{kind} に書き出しても、再生できるファイルになりません。拡張子を {name} か .mka にしてください",
    "engine.aiffBig": "{path} は 4 GB を超えるので、AIFF では書き出せません。.wav か .caf にしてください",
    "engine.noEncoderFor": "再エンコードに必要な {codec} のエンコーダーが、この SmartCut に入っていません",
    "engine.writeFailed": "ファイルへの書き込みに失敗しました（{e}）",
    "engine.readFailed": "録画を最後まで読み取れませんでした（{e}）",
    "engine.isTheRecording": "{path} は、いま読み込んでいる録画そのもの（{file}）なので、上書きできません。別の名前かフォルダーを選んでください",
    "engine.isTheImage": "{path} はトランジションに重ねる画像なので、上書きできません。別の名前かフォルダーを選んでください",
    "engine.nothingKept": "書き出す映像がありません。すべてカットされているか、残した範囲が 1 フレームより短いか、録画に映像のない部分です",
    "engine.entryPassed":
      "{at} 秒のキーフレームが見つからず、次にコピーを始められるのは {found} 秒でした。録画の管理情報が、映像と合っていないようです",
    "engine.entryMissing": "{at} 秒のキーフレームが見つかりません",
    "engine.noPictures": "{path}: {a} 秒〜{b} 秒に、デコードできるピクチャがありません",
    "engine.noPicturesDamaged":
      "{path}: {a} 秒〜{b} 秒を結合後の形式に再エンコードできませんでした。壊れたパケットが {n} 個あります",
    "engine.edges": "{because}、範囲の両端を再エンコードできません。範囲の始まりと終わりをキーフレームに合わせれば書き出せます",
    "engine.edges.vc1": "VC-1 のアドバンストプロファイルのヘッダーがこの録画に見つからないので",
    "engine.edges.rate": "壊れたパケットのせいで、この録画のフレームレートを {bad} fps と読み違えており（正しくは {good} fps）",
    "engine.edges.late": "映像が音声よりずっと遅れて始まる録画で、映像の形式を読み取れないので",
    "engine.edges.qtrle": "この映像（256 色かグレースケールの QuickTime アニメーション）は、読み込めても書き出せないので",
    "engine.edges.ffv1": "この録画の FFV1 の設定を、SmartCut のエンコーダーでは再現できないので",
    "engine.noSound": "{path} には、書き出せる音声がありません",
    "engine.noSoundRange": "残した範囲がないので、書き出す音声がありません",
    "engine.cannotCarry":
      "{ext} には、{codec} の{what}を入れられません。出力設定の「コンテナタイプ」を変えてください",
    "engine.cannotCarrySound":
      "{ext} には、{codec} の{what}を入れられません。出力設定の「コンテナタイプ」を変えるか、「音声」を「すべて再エンコード」にして「音声コーデック」を選んでください",
    "engine.soundHold":
      "{path} には、{codec} の音声をそのまま入れられません。出力設定の「音声」を「すべて再エンコード」にして「音声コーデック」を選んでください",
    "engine.blendFormat":
      "この映像のピクセル形式（{format}）では、トランジションを作れません。トランジションなしなら結合できます",
    "engine.blendImage": "トランジションに重ねる画像 {path} を開けません（{e}）",
    "engine.blendNoPicture": "トランジションに重ねる画像として {path} が指定されていますが、画像が入っていません",
    "engine.blendUndecoded": "トランジションに重ねる画像 {path} をデコードできません",
    "engine.paletteMaster":
      "基準クリップがパレット形式（PAL8）なので、ほかの映像をその形式に再エンコードできません。別のクリップを基準にしてください",
    "engine.discRead": "ディスクを読めません: {path}（{e}）",
    "engine.disc.notUdf": "UDF 形式のディスクイメージではないか、壊れています",
    "engine.disc.noVideo": "Blu-ray や DVD の映像が入っていません",
    "engine.disc.noPlaylist": "再生できるプレイリストがありません",
    "engine.disc.noTitle": "再生できるタイトルがありません",
    "engine.disc.notOnePiece":
      "どのタイトルも、マルチアングルや分岐のある作りか、壊れているため、1 本の映像として読めません",
    "engine.hapNoWrite":
      "この映像は、読み込めても書き出せない種類の HAP なので、再エンコードできません。同じ形式の録画だけを、トランジションなしで結合してください",
    // A join refused for its sound: the engine names command-line options,
    // these the controls of the window. {why} is `engine.soundUnlike` lines.
    "engine.soundUnlike": "{what}: 基準クリップ {master}、このクリップ {theirs}",
    "engine.soundRecord": "音声コーデックの設定",
    "engine.joinNoEncoder":
      "音声の形式が基準クリップと違うため、{reel} を {master} に結合できません（{why}）。" +
      "SmartCut は基準クリップの形式（{codec}）の音声を作れないので、再エンコードしてそろえることもできません。" +
      "出力設定の「音声」を「すべて再エンコード」にして「音声コーデック」を選ぶか、基準クリップの「トラック」でこの音声を外してください",
    "engine.joinCarried":
      "音声の形式が基準クリップと違うため、{reel} を {master} に結合できません（{why}）。" +
      "基準クリップの音声（{codec}）はそのままコピーするしかない形式なので、再エンコードしてそろえることもできません。" +
      "{swap}出力設定の「音声」を「すべて再エンコード」にして「音声コーデック」を選んでください",
    "engine.joinCarriedSwap": "基準クリップを {reel} に変えるか、",
    "engine.joinCarriedOnly": "",
    "engine.aacs":
      "{path}: この録画は AACS で暗号化されていて、SmartCut では解除できません。一覧に出るのは、ディスクの管理情報が暗号化されていないためです。" +
      "暗号化を外して作ったイメージなら、ほかのディスクと同じように開けます（{e}）",
    "engine.discMenu": "{path} はディスクのメニューです。メニューの画像だけで映像が入っていないので、カットできません",
    "engine.noVideo": "{path} には映像が入っていません",
    "engine.psLengths":
      "{path}: 映像が .mp4 や .mkv の形のまま MPEG-PS に入っていて、デコードに必要な情報も欠けているので、読み込めません。" +
      ".mp4 の H.264 や HEVC を ffmpeg -c copy -f vob（または -f mpeg）でそのまま移すと、こうなります。" +
      "元の録画を開くか、-bsf:v h264_mp4toannexb（HEVC なら hevc_mp4toannexb）を付けて .mpg を作り直してください",
    "engine.psUnseen":
      "{path}: MPEG-PS に入っている映像のコーデックを判別できないので、読み込めません" +
      "（H.264 や HEVC を .mpg や .vob に入れると、音声と見なされることがあります）。" +
      "元の録画か、同じ映像を .ts や .mkv に入れたファイルなら開けます",
    "engine.soundNotWritten":
      "音声（{track}）を 1 フレームも書き出せなかったので、出力を中止しました（{why}）。" +
      "「トラック」でこの音声を外せば、残りは書き出せます",
    "engine.soundNot.none": "残した範囲に、この音声がありません",
    "engine.soundNot.noLength": "{n} フレームの長さが記録されておらず、時刻の間隔からも割り出せませんでした",
    "engine.soundNot.refused": "{n} フレームすべてが、壊れたフレームとしてコンテナに受け付けられませんでした",
    "engine.nothingDecoded": "{a} 秒〜{b} 秒を再エンコードできませんでした。デコードできるピクチャがありません",
    "engine.nothingDecodedDamaged":
      "{a} 秒〜{b} 秒を再エンコードできませんでした。壊れたパケットが {n} 個あり、残りからデコードできるピクチャがありません",
    // Sound-only where no range kept holds any of the track (its sound
    // begins after them): the file is written with nothing in it.
    "engine.noSoundKept": "注意: 残した範囲には音声がないため、{path} には音声が入っていません",
    // The damaged frames of a copied track, left out of the file: with
    // silence in their place, or with none.
    "engine.damagedFilled": "注意: 音声の壊れたフレーム {n} 個は {path} に書き出さず、その部分を無音にしました",
    "engine.soundLateEarly":
      "注意: この録画の音声は映像より {secs} 秒遅れて始まりますが、{path} の先頭には無音を入れられないので、音声がその分だけ早く始まります。.wav で書き出すと映像とそろいます。",
    "engine.soundLateStamped":
      "注意: この録画の音声は映像より {secs} 秒遅れて始まりますが、{path} の先頭には無音を入れられません。最初のフレームの時刻をその分だけ遅らせてありますが、プレーヤーによっては無視されます。.wav で書き出すと映像とそろいます。",
    "engine.turnFlip": "・反転",
    "engine.turnLost":
      "注意: この録画の映像は回転（{turn}）して表示するものですが、{path} には回転を記録できないので、回転なしの向きで表示されます。.mp4・.mov・.mkv で書き出すと回転が残ります。",
    "engine.soundAhead":
      "注意: {lead}録画は、映像が {first} から始まります。音声もそこから書き出すので、それより前の音声は出力に入りません（映像付きの出力と同じです）",
    // {lead} of `engine.soundAhead` for a single cut.
    "engine.soundAheadLead": "この",
    "engine.damagedLeft": "注意: 音声の壊れたフレーム {n} 個は {path} に書き出していません",
    "engine.vc1Matroska":
      "{path}: Matroska に収められた VC-1 には表示時刻が記録されていないので、カットを始められるピクチャを決められません。" +
      "先に FFmpeg で時刻を付けて .m2ts に入れ直してください（例: ffmpeg -fflags +genpts -i 入力.mkv -c copy 出力.m2ts）。",
    "engine.bareStream":
      "{path}: コンテナに入っていない {kindJa} の生のストリームです。ピクチャに時刻が付いていないので、カットを始められるピクチャを決められません。" +
      "ストリームから時刻を割り出せるツール（mkvmerge など）で、先に .mkv・.mp4・.ts のどれかに入れてください（例: mkvmerge -o 出力.mkv 入力ファイル）。",
    "engine.bareStreamAvi":
      "{path}: コンテナに入っていない {kindJa} の生のストリームです。ピクチャに時刻が付いていないので、カットを始められるピクチャを決められません。" +
      "AVI なら時刻がなくても収められるので、先に FFmpeg で AVI に入れてください（例: ffmpeg -i 入力ファイル -c copy 出力.avi）。",
    "engine.bareStreamPlain":
      "{path}: コンテナに入っていない {kindJa} の生のストリームです。ピクチャに時刻が付いていないので、カットを始められるピクチャを決められません。" +
      "ストリームから時刻を割り出せるツールで、先にコンテナに入れてください。",
    "engine.aviH264":
      "{path}: AVI には表示時刻を記録する仕組みがなく、libavformat も H.264 については時刻を補わないので、この AVI の H.264 からはカットを始められるピクチャを決められません。" +
      "ストリームから時刻を割り出せるツールで .mkv に入れ直してください（例: mkvmerge -o 出力.mkv 入力.avi）。",
    "engine.aviPacked":
      "{path}: この AVI は、MPEG-4 の B ピクチャを直前のピクチャと同じチャンクにまとめて格納しています（DivX や Xvid の packed bitstream）。" +
      "B ピクチャをいつ表示するかがファイルから分からないので、先に分けて格納し直してください。ピクチャの中身は変わりません" +
      "（例: ffmpeg -i 入力.avi -c copy -bsf:v mpeg4_unpack_bframes 出力.avi）。",
  },

  en: {
    // --- shared ---------------------------------------------------------
    "sep": "  /  ",
    "dur.h": "{h}h ",
    "dur.m": "{m}m ",
    "dur.s": "{s}s",
    "cm.how.captions": "{n} caption reset{n?s}",
    "cm.how.logo": "logo + silence",
    "cm.how.silence": "silence only (no logo)",
    "cm.found": "{how}: {n} block{n?s} / {total} in total",
    "cm.none": "{how}: nothing that looks like a commercial",

    // --- the window furniture -------------------------------------------
    "tab.input": "Input",
    "tab.outset": "Output settings",
    "tab.out": "Export",
    "tab.batch": "Batch",
    "ui.menu.title": "Menu",
    "menu.new": "New project",
    "menu.open": "Open project…",
    "menu.save": "Save project",
    "menu.saveAs": "Save project as…",
    "menu.batch": "Batch tool…",
    "menu.prefs": "Preferences…",
    "menu.about": "About SmartCut",
    "menu.quit": "Quit",

    // --- projects ---------------------------------------------------------
    "project.untitled": "Untitled",
    "project.windowTitle": "{mark}{name} — SmartCut",
    "project.saved": "Project saved: {name}",
    "project.opened": "Project opened: {name} ({n} clip{n?s})",
    "project.refused":
      "Project opened: {name} ({n} clip{n?s}; {bad} left out, being names of something other than a file)",
    "project.nothingToSave": "The list is empty — there is nothing to save",
    "project.walkOwed":
      "\"{name}\" is still being read in the editor, so nothing can be saved until it has been read to the end. OK in the editor hands your edits over once it has (or press \"Hand over now\" there not to wait)",
    "project.cannotOpen": "Cannot open the project: {name} ({e})",
    "project.wrongFormat":
      "{name} is not a SmartCut project, or was written by a later version",
    "project.replaceTitle": "Open project",
    "project.replaceBody":
      "The list and everything cut in it will be replaced. Any work you have not saved will be lost. Continue?",
    "project.newTitle": "New project",
    "project.newBody":
      "The list and everything cut in it will be discarded. Any work you have not saved will be lost. Continue?",
    "project.newDone": "Started a new project",
    "project.savingFirst": "Waiting for the project {name} to be saved. If that does not finish, save it somewhere else with Save As",
    "project.sharesTitle": "Recordings on the network",
    "project.sharesBody": "This project uses recordings in shared folders on these computers:\n\n{hosts}\n\nOn Windows, opening it reads the recordings straight away, which sends your sign-in details to those computers. Open it only if you made it yourself or it came from someone you trust.\n\nOpen it?",
    "project.busyWriting": "A project cannot be opened or started while this one is being written. Wait for it to finish, or stop it",
    "project.quitTitle": "Quit SmartCut",
    "project.quitBody": "There is work here that has not been saved. Quit without saving it?",
    "project.quitOverBody":
      "The cut editor or the seam window is still open. Changes there that have not been confirmed with OK will be lost. Quit anyway?",
    "project.quitRunBody":
      "An export is still running. If you quit now, a file being written is left unfinished, and what has not been written yet is not written.",
    "project.quitAsk": "Quit anyway?",
    "project.quitOk": "Quit",
    "project.quitCancel": "Cancel",

    // --- preferences -----------------------------------------------------
    "prefs.title": "Preferences",
    "prefs.language": "Language:",
    "prefs.lang.auto": "Automatic (follow the system)",
    "prefs.lang.ja": "日本語 (Japanese)",
    "prefs.lang.en": "English",
    "prefs.langNote":
      "“Automatic” follows the language the machine is set to. A change takes effect at once and is remembered for next time.",
    "prefs.close": "Close",
    "prefs.groupView": "Windows",
    "prefs.counter": "Draw the frame number and clock over the picture in the cut editor",
    "prefs.pictureMarks": "Show the selection, keyframe and blank or quiet stretch indicators over the picture in the cut editor",
    "prefs.meter": "Show the audio level meter in the cut editor",
    "prefs.wave": "Show the waveform under the cut editor's timeline",
    "prefs.waveNote":
      "While this is on, the sound is read along with the thumbnails to make it. " +
      "The same setting as Waveform in the cut editor's View menu.",
    "prefs.subs": "Show the subtitles in the cut editor from the start",
    "prefs.subsNote":
      "Only for recordings that carry any. It can still be turned off while cutting.",
    "prefs.groupEdit": "Cut editor",
    "prefs.pageStep": "PageUp / PageDown:",
    "prefs.pageStepShift": "Held with Shift:",
    "prefs.pageStepCtrl": "Held with Ctrl:",
    "prefs.pageStepShiftCtrl": "Held with Shift and Ctrl:",
    "prefs.seconds": "seconds",
    "prefs.step.frame": "frames",
    "prefs.step.sec": "seconds",
    "prefs.step.pct": "% of top scroll speed",
    "prefs.len.frame": "pictures",
    "prefs.len.sec": "seconds",
    "prefs.pageStepNote":
      "What PageUp and PageDown do to the playhead in the cut editor. A step of 0 is a key that " +
      "does nothing. Frames and seconds are amounts, one per press. A percentage is a speed: a share " +
      "of the fastest scroll here, which is sixty times the recording's own speed. 25 is fifteen " +
      "times, so a second of holding covers fifteen seconds of the recording, whatever is open. The " +
      "left and right keys are separate and unchanged: one picture, and one second with Shift.",
    "prefs.sidecarPriority": "When more than one is there, read:",
    "prefs.sidecar.keyframe": "the keyframe list (.keyframe)",
    "prefs.sidecar.trim": "the AviSynth Trim line (.trim.avs)",
    "prefs.sidecar.cm": "a saved detection (.cm.json)",
    "prefs.sidecarNote":
      "A file left beside the recording is picked up when the cut editor opens it. A keyframe list is " +
      "a list of places, so it arrives as marks and cuts nothing; a Trim line is the cut itself, so " +
      "the recording opens with the material already taken out; a saved detection arrives as the " +
      "detection it was, band and marks and all. Any of them on its own is read whatever this says. " +
      "Where one of them was read, a detection the list is holding is not mixed into the marks.",
    "prefs.cmKeyframes": "Turn a detection into keyframes",
    "prefs.cmInserts": "Also find the short inserts (a channel's own ident)",
    "prefs.cmInsertsNote":
      "Some subscription channels drop two to nine seconds of their own animated ident into a " +
      "programme where the terrestrial broadcast had its commercials. A break that short is not " +
      "looked for out of the box. What finds one is the sound: an insert is cut in, so the " +
      "programme's audio stops for it. A programme's own full-screen caption card takes the " +
      "corner just as thoroughly, though, and some programmes lay one over silence — measured " +
      "over twenty episodes of one such programme, about a quarter of what came out was a caption " +
      "card. Only the cut editor's Detect commercials asks this; the clip list's own pass does " +
      "not.",
    "prefs.blankRun": "Counts as blank after:",
    "prefs.blankRunNote":
      "Shorter stretches are left out. The default of 3 s reports only long gaps -- the black " +
      "between one recording and the next, a break in the feed -- because broadcast black at a " +
      "junction runs two to four pictures. For those, say 2 and pick pictures.",
    "prefs.blankShades": "The blank pass looks for:",
    "prefs.blankShadesNote":
      "Black out of the box, that being where a junction is laid. White belongs as often to what " +
      "was being watched -- a title sequence cuts on a flash, and so does a camera in a news item " +
      "-- so on some material it is dozens of stretches nobody asked about. A shade that is not " +
      "looked for is not written down either, so changing this reads the recording again.",
    "prefs.shades.both": "Black and white",
    "prefs.shades.black": "Black only",
    "prefs.shades.white": "White only",
    "prefs.blankLevelUnit": "Levels are given as:",
    "prefs.levelUnit.percent": "percent (black 0 to white 100)",
    "prefs.levelUnit.value": "luma value (16 to 235 at 8 bits)",
    "prefs.blankBlackLevel": "Counts as black below:",
    "prefs.blankWhiteLevel": "Counts as white above:",
    "prefs.blankCoverage": "...over this much of the picture:",
    "prefs.blankLevelNote":
      "The two levels run from broadcast black at 0% to white at 100%, so 0% counts only a pixel " +
      "that is black itself. The third is how much of the frame has to be one of them before the " +
      "frame is called that. 4%, 99% and 98% out of the box. Set the unit to the luma value to type " +
      "the two levels as eight-bit luma instead, black 16 and white 235: 4% is 24 and 99% is 232, black counting that value and below and white that value and up. A " +
      "ten-bit recording is given the same numbers and compared at four times them. A channel that fades to a very dark " +
      "grey rather than to black is caught by raising the first to 9 or 11; a recording with a " +
      "station logo or burnt-in text standing in a corner wants the third down around 95. " +
      "Raising the third does not always find fewer stretches: credits on black lower it for as " +
      "long as a card is up, a long stretch comes apart there, and the count can go up. The outermost 2% of each edge is left out of the judgement whatever these say. " +
      "Changing any of them leaves every saved detection unable to answer, so the recording is " +
      "read again.",
    "prefs.flatMarkAt": "A blank stretch ends on:",
    "prefs.flatMarkAtNote":
      "The first picture that is no longer flat, out of the box: cut at a stretch's two ends and " +
      "the black is gone exactly. Other tools call the last black picture the end of the stretch, " +
      "so a reading held up against one is a frame out every time -- pick the other answer to " +
      "match. Silences are unaffected: the sound comes back on a sample, and there is no picture " +
      "between the two answers. Marks already down do not move; this is about the next ones.",
    "prefs.markAt.after": "The picture after it",
    "prefs.markAt.last": "Its own last picture",
    "prefs.blankKeyframes": "Turn a blank detection into keyframes",
    "prefs.quietRun": "Counts as silence after:",
    "prefs.quietRunNote":
      "Shorter stretches are left out. A pause in dialogue runs 0.1 to 0.4 s and a junction's " +
      "silence about a second, so anything much under the default of 3 s comes back as dozens of " +
      "stretches, most of them somebody drawing breath.",
    "prefs.quietLevel": "Silence is quieter than:",
    "prefs.quietLevelNote":
      "Measured sample by sample, 0 dB being full scale. Lower than the default of -50 dB finds " +
      "only what is truly silent. A stretch begins and ends on the sample the sound stopped or " +
      "came back on, rather than on the frame that sample is in.",
    "prefs.cmKeyframesNote":
      "A detection marks the start and the end of every block it found. Off, it leaves the band " +
      "under the timeline and the sentence beside it, and ≡ → “Turn the detection into keyframes” " +
      "puts the marks down when you ask for them. Where a mark file beside the recording was read a " +
      "detection is not marked whatever this says, and a detection read from a file is marked " +
      "whatever this says.",
    "prefs.quietKeyframes": "Turn a silence detection into keyframes",
    "prefs.flatKeyframesNote":
      "Both ends of every stretch are marked. Off, the band under the timeline is all that is left, " +
      "and the marks go down by hand. The keyframe list says which detection a mark came from. " +
      "Where a mark file beside the recording was read, what the window opens holding is not marked " +
      "whatever this says; the two lines in the ≡ menu mark it.",
    "prefs.quietOverwrite": "Let the save shortcut write over a file without asking",
    "prefs.quietOverwriteNote":
      "Ctrl+H (the keyframe list), Ctrl+Shift+H (the Trim line) and Ctrl+Alt+H (the detection) write " +
      "straight to the name beside the recording. This is whether they stop to ask when something is " +
      "already there. Saving from the menu puts a picker up, which asks for itself.",
    "prefs.groupOut": "Output settings",
    "prefs.prefix": "Filename prefix:",
    "prefs.prefixNote":
      "What a new project starts with. Changing it here puts it into the settings in force as well. " +
      "A project that is opened brings its own and wins.",
    "prefs.number": "Put the row's number in the list behind the prefix",
    "prefs.numberNote":
      "Carries the order of the list into the names that are written. The number is the one beside " +
      "the row: cut_03_recording.ts",
    "prefs.digits": "Digits in the number:",
    "prefs.dataBroadcast": "Keep the data broadcast (.ts only)",
    "prefs.dataBroadcastNote":
      "Carries the pages behind the d button into the cut. Only a .ts that keeps the broadcast's own " +
      "tables can hold one; a disc's framing and an MP4 have nowhere to put it. A carousel is between a " +
      "hundredth and a fifth of what a multiplex spends, so clearing this is what makes the file smaller.",
    "prefs.chapters": "Write chapters into MP4 and MKV",
    "prefs.chaptersNote":
      "Puts a chapter where each kept range begins, and one on every keyframe " +
      "that survives the cut. For .mp4, .m4v, .mov, .mkv and .webm. A disc of recordings gets its " +
      "chapters in its playlist whatever this says.",
    "prefs.verify": "Check each file against the recording once it is written",
    "prefs.verifyNote":
      "Reads each written file back and compares it with the recording frame by frame. " +
      "The check takes about as long as the writing did. What it finds is shown on the list's row.",
    "prefs.notifyDone": "Notify the desktop when an export finishes",
    "prefs.notifyDoneNote":
      "When the list's export ends, and when the batch tool's whole queue does. " +
      "Nothing is sent while the SmartCut window is the one in front.",
    "prefs.keepOutput": "Carry the output settings over to the next start",
    "prefs.keepOutputNote":
      "Remembers the folder, the file name, the container and what is done to the audio, and puts them " +
      "back at the next start and on a new project. A project that is opened brings its own and wins.",
    "prefs.forgetOutput": "Back to the defaults",
    "prefs.keepWhat": "Remembered folder: {what}",
    "prefs.keepBeside": "beside the recording",
    "prefs.keepNone": "Nothing remembered yet",
    "prefs.groupRun": "How cuts are made",
    "prefs.cleanJoins": "Tidy the start of each range (steadier joins)",
    "prefs.cleanJoinsNote":
      "Re-encodes up to the first two seconds of a range that begins on an open GOP. " +
      "The join is steadier; that much less of the output is copied losslessly.",
    "prefs.audioFade": "Fade the sound at each seam:",
    "prefs.audioFadeNote":
      "Takes the level down into a join and brings it back out over that many seconds; 0 is no " +
      "fade, which is the default. The step in the sound becomes a pause instead — and that much " +
      "of the programme either side of every join is quieter than it was recorded. It needs sound " +
      "this program is writing, so smart rendering or a re-encode; a track set to be copied is " +
      "copied, and the run log says so. The beginning and the end of the output are left alone: a " +
      "fade is for a place where two pieces meet.",
    "prefs.proxy": "Build a proxy before cutting",
    "prefs.proxyNote":
      "Re-encodes the whole recording and cuts against the lighter copy. Costs minutes and " +
      "gigabytes per hour, and only pays where decoding one picture is itself slow.",
    "prefs.proxyWidth": "Proxy width:",
    "prefs.proxyWidth.auto": "Automatic (1280)",
    "prefs.groupData": "Scratch files",
    "prefs.cacheDir": "Kept in:",
    "prefs.cacheDirDefault": "the usual place",
    "prefs.cacheDirPick": "Browse…",
    "prefs.cacheDirReset": "Default",
    "prefs.cacheDirNote":
      "Where the seek indexes, proxies and detections go. Only what is written " +
      "after the change goes to the new folder; what is already cached stays where it is.",
    "prefs.cacheDirFailed": "Nothing can be written there: {e}",
    "prefs.cacheKind.index": "Seek indexes",
    "prefs.cacheKind.proxy": "Proxies",
    "prefs.cacheKind.cm": "Commercial detections",
    "prefs.cacheKind.flat": "Blank and silence detections",
    "prefs.cacheFiles": "{n} file{n?s}",
    "prefs.cacheTotal": "{size} in all",
    "prefs.cacheEmpty": "Nothing here yet",
    "prefs.cacheClear": "Delete all",
    "prefs.cacheClearTitle": "Delete the scratch files",
    "prefs.cacheClearBody":
      "{size} will be deleted. What is lost is what another pass would build again, " +
      "never a cut or a project.",
    "prefs.cacheClearOk": "Delete",
    "prefs.cacheClearCancel": "Cancel",
    "prefs.cacheClearFailed": "Cannot delete: {e}",
    "prefs.groupLog": "Logging",
    "prefs.ffmpegLog": "FFmpeg log:",
    "prefs.ffmpegLog.off": "Silent (default)",
    "prefs.ffmpegLog.warn": "Warnings only",
    "prefs.ffmpegLog.all": "Everything",
    "prefs.ffmpegLogNote":
      "Lets FFmpeg's own messages through to standard error and the run log. Almost none of " +
      "them are faults; turn this on to quote them in a bug report.",
    "prefs.logsOpen": "Open the run log folder",
    "prefs.logsNote":
      "Every run is written down as a text file: its settings, what became of each clip, and " +
      "what the engine said. The newest 100 are kept. Read one when a run went wrong, and " +
      "attach it to a bug report.",

    // --- about -----------------------------------------------------------
    "about.title": "About SmartCut",
    "about.version": "Version {v}",
    "about.tagline":
      "A cutter that re-encodes only the frames a cut lands among, and copies "
      + "everything else through bit for bit.",
    "about.engineLbl": "Engine:",
    "about.libavLbl": "FFmpeg libraries:",
    "about.libavLicenseLbl": "FFmpeg licence:",
    "about.platformLbl": "Platform:",
    "about.licenseLbl": "Licence:",
    "about.repoLbl": "Repository:",
    "about.libav": "libavformat {f} / libavcodec {c} / libavutil {u}",
    "about.unknown": "unknown",
    "about.close": "Close",
    "prefs.groupUpdate": "Updates",
    "prefs.updateCheck": "Check for a new version at startup",
    "prefs.updateCheckNote":
      "A few seconds after the start, the latest release on GitHub is looked up. When there is " +
      "a newer one, the SmartCut button in the corner gets a blue dot and its menu offers the " +
      "update. Nothing is downloaded until you ask for it.",
    "prefs.updateNow": "Check now",
    "update.title": "Software update",
    "update.notes": "Open the release notes",
    "update.skip": "Skip this version",
    "update.later": "Later",
    "update.close": "Close",
    "update.download": "Download",
    "update.stop": "Stop",
    "update.retry": "Try again",
    "update.restart": "Restart and update",
    "update.foundNote": "SmartCut {v} is out. The SmartCut menu in the corner can update to it.",
    "update.menuFound": "Update to SmartCut {v}…",
    "update.menuReady": "Restart into {v}…",
    "update.foundHead": "SmartCut {v} is out (this is {cur})",
    "update.foundShort": "SmartCut {v} is out.",
    "update.latest": "This is the latest version ({v}).",
    "update.what": "{size} to download; its signature is checked before anything is replaced. {how}",
    "update.how.windows-setup": "Pressing \"Restart and update\" runs the installer, which starts SmartCut again when it is done.",
    "update.how.windows-portable": "The files in this folder are replaced when SmartCut quits.",
    "update.how.linux-tar": "What is in this folder is replaced when SmartCut quits.",
    "update.how.appimage": "This AppImage file is replaced with the new one.",
    "update.fetching": "Downloading: {done} of {total} ({pct}%)",
    "update.failed": "Could not update: {e}",
    "update.readyHead": "SmartCut {v} is ready",
    "update.ready.windows-setup":
      "Restarting quits SmartCut and the installer updates it, showing its progress. " +
      "SmartCut {v} starts when it is done.",
    "update.ready.windows-portable":
      "The files are replaced when SmartCut quits, and the next start is {v}. " +
      "While another SmartCut is running, they wait for a quit after it has closed. " +
      "Restart to be in {v} now.",
    "update.ready.linux-tar":
      "The folder is replaced when SmartCut quits, and the next start is {v}. " +
      "While another SmartCut or the command-line tool runs from this folder, it waits for a quit after that has closed. " +
      "Restart to be in {v} now.",
    "update.ready.appimage":
      "The AppImage file has already been replaced with {v}. Restart to be in {v} now.",
    "update.busy": "Not while an export is running. Update once it has finished.",
    "update.checking": "Checking…",
    "update.checkFailed": "Could not check: {e}",
    "update.kind.windows-setup": "Installed with the installer; a new installer updates it.",
    "update.kind.windows-portable": "The portable zip; the files in its folder are replaced.",
    "update.kind.linux-tar": "The portable tar.gz; what is in its folder is replaced.",
    "update.kind.appimage": "The AppImage; the file is replaced with the new one.",
    "update.kind.deb": "The .deb is updated from the APT repository along with the rest of the system.",
    "update.kind.flatpak": "The Flatpak is updated with flatpak update.",
    "update.kind.other": "This SmartCut is not one of the released packages, so it is not updated from here.",
    "update.kind.tool": "Updates are made from the list window, not from the batch tool.",

    // --- input screen ----------------------------------------------------
    "input.total": "Clips: {n}   Total length: {t}",
    // Where anything has been cut, the total is what the cuts leave; what was
    // recorded follows in brackets.
    "input.totalCut": "Clips: {n}   Total length: {t} (before cutting {full})",
    "input.totalPending": " ({n} not yet read)",
    "input.dropHint.title": "Add clips — the recordings you want to cut",
    "input.dropHint.body":
      "Pick them with “Add files”, drag and drop them here, or double-click an empty part of the list." +
      "<br />Seek indexes are built in the order they arrive.",
    "input.dropHint.keys":
      "Double-click to edit  /  drag or Ctrl+↑↓ to reorder  /  F2 rename  /  Ctrl+A select all  /  " +
      "Ctrl+D detect commercials  /  Delete to remove",
    "side.fileInput": "Files",
    "side.addFiles": "＋　Add files",
    "side.batchTool": "Batch tool",
    "side.clipEdit": "Clip",
    "side.editClip": "✂　Cut editor",
    "side.duplicate": "⧉　Duplicate clip",
    "side.divide": "÷　Divide clip…",
    "side.rename": "Rename clip",
    "side.detect": "Detect commercials",
    "side.detectBlank": "Detect blank",
    "side.detectBlankBlack": "Detect black",
    "side.detectBlankWhite": "Detect white",
    "side.detectQuiet": "Detect silence",
    "side.stopBatch": "Stop analysis",
    "side.resumeBatch": "Resume analysis",
    "side.other": "Other",
    "side.moveUp": "Move up",
    "side.moveDown": "Move down",
    "side.selectAll": "Select all",
    "side.removeClip": "Remove clip",
    "side.removeAll": "Remove all",
    "side.undoRemove": "Undo remove",
    "side.undoDivide": "Undo divide",
    "list.divided": "Divided {m} clip{m?s} into {n}. Ctrl+Z or Undo divide puts them back",
    "list.undivided": "The division is undone",
    "list.undivideEditing": "One of the divided clips is open in Cut editing. Close it, then undo",
    "list.undivideBusy": "Undo once the output has finished",
    "list.removed": "Removed {n} clip{n?s}. Ctrl+Z or Undo remove puts them back",
    "list.restoreClash": "Not put back because the same file is in the list again: {names}",
    "list.copyWalkOwed":
      "\"{name}\" is still being read in the editor. Duplicate it once it has been read to the end (or, not to wait, press \"Hand over now\" in the editor, which OK puts up)",
    "list.divideHeld":
      "\"{name}\" was not divided, as the editor is using it. Close the editor and divide it again",
    "list.removeWalkOwedTitle": "Remove clip",
    "list.removeWalkOwed":
      "\"{name}\" is still being read in the editor. Removed now, the edits made while it is read may not come back with Undo remove (it then comes back as it was before the editor opened it); once it has been read to the end, they do. Remove anyway?",

    // --- the menu on the right button --------------------------------------
    "rowmenu.edit": "Cut editor",
    "rowmenu.rename": "Rename",
    "rowmenu.duplicate": "Duplicate clip",
    "rowmenu.divide": "Divide clip…",
    "divide.title": "Divide clip",
    "divide.clips": "Each of the {n} clips chosen is divided the same way",
    "divide.how": "Divide:",
    "divide.byParts": "Into equal parts",
    "divide.byEvery": "Every so long",
    "divide.bySize": "Every so many bytes",
    "divide.partsUnit": "parts",
    "divide.eachUnit": "each",
    "divide.onPoints": "Divide on lossless points",
    "divide.ok": "Divide",
    "divide.badParts": "A whole number from 2 to 999",
    "divide.badEvery": "A second or longer, as 00:10:00 or 600",
    "divide.badSize": "A number above 0",
    "divide.failed": "Could not work out where to divide: {why}",
    "divide.nothing": "What is left after the cuts is no longer than one part, so nothing is divided",
    "divide.into": "Divides into {n} parts.",
    "divide.part": "{n}:  {len}{size}",
    "divide.about": "  about {size}",
    "divide.intoMany": "{m} clips divided into {n} parts in all.",
    "divide.offPoint":
      "{n} division{n?s} could not be put on a lossless point, and the GOP either side of each is re-encoded.",
    "rowmenu.detect": "Detect commercials",
    "rowmenu.undetect": "Cancel commercial detection",
    "rowmenu.detectBlank": "Detect blank",
    "rowmenu.detectBlankBlack": "Detect black",
    "rowmenu.detectBlankWhite": "Detect white",
    "rowmenu.detectQuiet": "Detect silence",
    "rowmenu.undetectBlank": "Cancel blank detection",
    "rowmenu.undetectBlankBlack": "Cancel black detection",
    "rowmenu.undetectBlankWhite": "Cancel white detection",
    "rowmenu.undetectQuiet": "Cancel silence detection",
    "rowmenu.moveUp": "Move up",
    "rowmenu.moveDown": "Move down",
    "rowmenu.mediaInfo": "Media info",
    "rowmenu.remove": "Remove clip",
    "props.head": "Quick properties",
    "props.grip": "Drag to change the height. Double-click for the height it started at",

    // --- media info ---------------------------------------------------------
    "mi.titleOf": "Media info — {name}",
    "mi.reading": "Reading…",
    "mi.error": "Could not read it: {error}",
    "mi.copy": "Copy as text",
    "mi.copied": "Copied",
    "mi.selected": "Everything is selected: press Ctrl+C to copy it",
    "mi.general": "General",
    "mi.stream": "Stream #{n} ({kind})",
    "mi.kind.video": "video",
    "mi.kind.audio": "audio",
    "mi.kind.subtitle": "subtitle",
    "mi.kind.data": "data",
    "mi.kind.attachment": "attachment",
    "mi.path": "File",
    "mi.format": "Container",
    "mi.size": "File size",
    "mi.duration": "Duration",
    "mi.bitrate": "Bit rate",
    "mi.start": "Start time",
    "mi.programs": "Programs",
    "mi.chapters": "Chapters",
    "mi.title": "Title",
    "mi.encoder": "Encoder",
    "mi.created": "Created",
    "mi.service": "Service",
    "mi.codec": "Codec",
    "mi.profile": "Profile",
    "mi.level": "Level",
    "mi.resolution": "Resolution",
    "mi.sar": "Sample aspect (SAR)",
    "mi.dar": "Display aspect (DAR)",
    "mi.pixels": "Pixel format",
    "mi.depth": "Bit depth",
    "mi.scan": "Scan",
    "mi.fps": "Frame rate",
    "mi.fpsBase": "Base frame rate",
    "mi.colour": "Colour",
    "mi.range": "Range",
    "mi.range.tv": "limited (tv)",
    "mi.range.pc": "full (pc)",
    "mi.frames": "Frames",
    "mi.sampleRate": "Sample rate",
    "mi.channels": "Channels",
    "mi.sampleFormat": "Sample format",
    "mi.language": "Language",
    "mi.name": "Name",
    "mi.id": "ID (PID)",
    "mi.flags": "Flags",
    "mi.scan.progressive": "progressive",
    "mi.scan.tt": "interlaced, top field first",
    "mi.scan.bb": "interlaced, bottom field first",
    "mi.scan.tb": "interlaced, top coded first, bottom shown first",
    "mi.scan.bt": "interlaced, bottom coded first, top shown first",
    "mi.flag.default": "default",
    "mi.flag.forced": "forced",
    "mi.flag.hearing": "hearing impaired",
    "mi.flag.visual": "visually impaired",
    "mi.flag.comment": "commentary",
    "mi.flag.cover": "cover art",
    "mi.flag.cut": "the pictures that are cut",
    "props.none": "No clip selected",
    "props.many": "{n} clip{n?s} selected",
    "props.queued": "{name}\nWaiting to be read",
    "props.error": "{name}\n{error}",
    "props.body":
      "Clip:  {name}{copy}\n{path}\nVideo:  {codec}, {w}x{h}, {fps} fps, {flags}\n" +
      "{audio}\nLength:  {len} ({frames} frame{frames?s}){cut}   {points} lossless point{points?s}{unusable}" +
      "\n{scenes} scene{scenes?s}   index {index}{cm}{flat}{poster}",
    "props.copyOf": " (copy {n} of this recording)",
    "props.poster": "\nThumbnail:  {t} (carried as the cover of .mp4 and .mkv)",
    // Follows the length. Empty on a row nothing has been cut out of.
    "props.cut": "   {len} after cutting",
    "props.audio": "Audio:  {audio}",
    "props.audioTrack": "Audio {n}:  {audio}",
    "props.initial": "{name} (default)",
    "props.followOutput": "As the output settings say",
    "props.noteOpen": "(",
    "props.noteClose": ")",
    "layout.mono": "Mono",
    "layout.stereo": "Stereo",
    "layout.dualMono": "Dual mono",
    // The chosen rows do not agree. Picking one gives them all that answer.
    "props.audioMixed": "the chosen rows differ",
    "props.audioReencoded": "this track is written afresh",
    "props.audioCopying": "not while the output settings copy the sound as it is",
    "props.unusable": " ({n} of them cannot start a cut)",
    "props.pending": "—",
    "props.cm": "\nCommercials:  {note}",
    "props.blank": "\nBlank:  {note}",
    "props.blankBlack": "\nBlack:  {note}",
    "props.blankWhite": "\nWhite:  {note}",
    "props.quiet": "\nSilence:  {note}",
    "media.interlaced": "interlaced (TFF)",
    "media.progressive": "progressive",
    "media.pulldown": "2:3 pulldown",
    "media.variable": "variable frame rate",
    "media.audioYes": "yes",
    "media.audioNo": "none",

    // --- the list's rows -------------------------------------------------
    "list.copyLabel": "{name} ({n})",
    "list.kill": "Take this row out of the list",
    "list.cannotRead": "{clip} could not be read",
    "list.gone": "The file is no longer there: {path}",
    "list.goneNote": "{clip} is no longer where it was: the file has been renamed or moved",
    "list.cannotOpenEditor": "Cannot open the cut editor: {e}",
    "list.andMore": " and {n} more",
    "list.unsupported": "Ignored, not a supported format: {names}",
    "list.stopping": "Stopping…",
    "list.stopped": "Analysis stopped. “Resume analysis” picks up the rest",
    "list.stoppedAll": "Analysis stopped",
    "dialog.video": "Video",
    "dialog.disc": "Disc image (BDMV / BDAV / DVD-Video)",
    "disc.title": "Reading a disc",
    "disc.what": "{label} — {kind}, {n} clip(s)",
    "disc.protected": "This disc is encrypted with AACS. Its index reads, which is why the list is here; the clips themselves cannot be opened.",
    "disc.kind.bdav": "BDAV (a disc of recordings)",
    "disc.kind.bdmv": "BDMV (a pressed disc)",
    "disc.kind.dvd": "DVD-Video",
    "disc.all": "All",
    "disc.none": "None",
    "disc.showAll": "Show the short clips too",
    "disc.ok": "Add these",
    "disc.cancel": "Cancel",
    "disc.count": "{n} clip(s) will be added",
    "disc.countNone": "Nothing chosen",
    "disc.tracks": "{n} track(s)",
    "disc.noTracks": "the disc does not say what this carries",
    "disc.video": "Video",
    "disc.audio": "Sound",
    "disc.subtitle": "Subtitles",
    "disc.menu": "Menu",
    "disc.other": "Other",
    "disc.pid": "PID 0x{pid}",
    "disc.gone": "a cut cannot carry this",
    "disc.needed": "the video cannot be left out",
    "disc.apply": "Use these tracks for every clip like this one",
    "disc.applied": "The same tracks are now chosen on {n} clip(s)",
    "disc.hidden": "{n} more clip(s) are hidden for being short",
    "dialog.project": "SmartCut project",
    "queue.indexing": "Building seek index: {clip}",
    "queue.picturing": "Building thumbnails: {clip}",
    "queue.detecting": "Detecting commercials: {clip}",
    "queue.blank": "Detecting blank stretches: {clip}",
    "queue.quiet": "Detecting silent stretches: {clip}",
    "row.sub":
      "{len} ({frames} frame{frames?s})   00:00:00.00-{end}   {w}x{h}   {fps} fps   {codec}{audio}",
    // The same line on a row that has been cut: the length is what the cuts
    // leave, and what was recorded follows it.
    "row.subCut":
      "{len} ({frames} frame{frames?s})   before cutting {full}   {w}x{h}   {fps} fps   {codec}{audio}",
    "row.noAudio": "   no audio",
    "row.cmRunning": "Detecting commercials {pct}% — {phase}",
    "row.cmQueued": "Commercial detection queued",
    "row.cmReserved": "Commercial detection after the read",
    "row.cmNote": "Commercials: {note}",
    "row.blankRunning": "Blank detection {pct}%",
    "row.blankRunningBlack": "Black detection {pct}%",
    "row.blankRunningWhite": "White detection {pct}%",
    "row.blankQueued": "Blank detection queued",
    "row.blankQueuedBlack": "Black detection queued",
    "row.blankQueuedWhite": "White detection queued",
    "row.blankReserved": "Blank detection after the read",
    "row.blankReservedBlack": "Black detection after the read",
    "row.blankReservedWhite": "White detection after the read",
    "row.blankNote": "Blank: {note}",
    "row.blankNoteBlack": "Black: {note}",
    "row.blankNoteWhite": "White: {note}",
    "row.quietRunning": "Silence detection {pct}%",
    "row.quietQueued": "Silence detection queued",
    "row.quietReserved": "Silence detection after the read",
    "row.quietNote": "Silence: {note}",
    "row.cuts": "{n} cut{n?s}",
    "row.keyframes": "{n} keyframe{n?s}",
    "badge.smart": "Smart",
    "badge.error": "Error",
    "badge.indexing": "Reading",
    "badge.editing": "Editing",
    "badge.queued": "Queued",
    "badge.edited": "Edited",
    "badge.editedTitle": "Settled in the cut editor. A row that has only been detected does not carry it",
    "badge.cm": "CM {n}",
    "badge.cmNone": "No CM",
    "badge.cmQueued": "CM booked",
    "badge.cmRunning": "Detecting CM",
    "badge.blank": "Blank {n}",
    "badge.blankBlack": "Black {n}",
    "badge.blankWhite": "White {n}",
    "badge.blankNone": "No blank",
    "badge.blankNoneBlack": "No black",
    "badge.blankNoneWhite": "No white",
    "badge.blankQueued": "Blank booked",
    "badge.blankQueuedBlack": "Black booked",
    "badge.blankQueuedWhite": "White booked",
    "badge.blankRunning": "Detecting blank",
    "badge.blankRunningBlack": "Detecting black",
    "badge.blankRunningWhite": "Detecting white",
    "badge.quiet": "Silence {n}",
    "badge.quietNone": "No silence",
    "badge.quietQueued": "Silence booked",
    "badge.quietRunning": "Detecting silence",
    "ptext.running": "{phase} {pct}%",
    "ptext.cm": "Detecting",
    "ptext.blank": "Blank",
    "ptext.quiet": "Silence",
    "phase.queued": "Queued",
    "phase.reading": "Reading",
    "phase.pictures": "Thumbnails",
    "phase.noPictures": "No thumbnails (cutting is unaffected)",
    "phase.detecting": "Detecting",
    "phase.stopped": "Stopped",
    "phase.indexReused": "Index from an earlier run",
    "phase.indexBuilt": "Indexed in {s}s",
    "flat.previous": "{note} (from an earlier run)",
    "blank.rowNote": "{n} stretch{n?es}",
    "quiet.rowNote": "{n} stretch{n?es}",
    "flat.detecting": "Detecting…",
    // Which of the two answered has to be in the sentence; "found 3" alone
    // does not say what was looked for.
    "flat.what.blank": "blank",
    "flat.what.blankBlack": "black",
    "flat.what.blankWhite": "white",
    "flat.what.quiet": "silent",
    "flat.detectingPct": "Detecting {what} stretches {pct}%",
    "cm.detectingPct": "Detecting commercials {pct}%",
    "flat.found": "Found {n} {what} stretch{n?es}; both ends of each are marked",
    "flat.foundUnmarked": "Found {n} {what} stretch{n?es}; nothing is marked",
    "flat.none": "No {what} stretch that long",
    "flat.cached": "Showing {n} stretch{n?es} already detected",
    "flat.cachedBeside":
      "Showing {n} stretch{n?es} already detected — not marked: a mark file beside the " +
      "recording was read",
    "flat.marked": "Turned the ends of {n} {what} stretch{n?es} into keyframes",
    "flat.failed": "Cannot detect: {e}",
    "cm.previous": "{note} (from an earlier run)",
    "cm.failed": "Cannot detect: {e}",
    "cm.besideMarks": "{note} — not marked: a mark file beside the recording was read",

    // --- output settings screen ------------------------------------------
    "outset.barNote": "These settings are used for every clip in the list",
    "outset.formatHead": "Output format",
    "outset.clipPick": "Clip:",
    "outset.noClips": "No clips",
    "outset.noReady": "No clip has been read yet",
    "outset.fileHead": "File settings",
    "outset.outDir": "Output folder (F):",
    "outset.sameAsInput": "(the same folder as the input)",
    "outset.sameAsInputSub": "(a folder called \"{name}\", beside the input)",
    "outset.browse": "Browse",
    "outset.prefix": "Filename prefix:",
    "outset.number": "Number",
    "outset.digits": "digits:",
    "outset.joinedInto": "{path} ({n} clips, written as one)",
    "outset.joinAll": "Write the list as one file",
    "outset.master": "Master clip:",
    "outset.masterLooking": "Working it out…",
    "outset.masterFits": "Every other clip ({n}) has this shape, so it is copied",
    "outset.masterSound":
      "The pictures are all this shape. {n} of {of} clips have sound in another format or setting, so that sound is re-encoded through the whole joined file",
    "outset.masterDiffer":
      "Clips of another shape: {n} of {of}. Every picture of theirs is written afresh",
    "outset.masterWhy": "{n}: {clip} — {why}",
    // What stands in for the video reason where only the sound differs. The
    // audio note below says what about the sound.
    "fit.unstated": "only the sound differs",
    "outset.crossHead": "Between the clips",
    "outset.crossRow": "Between the clips:",
    "outset.crossClip": "After clip:",
    "outset.crossAfter": "{n}: after {name}",
    "outset.crossKind": "Effect:",
    "outset.crossSecs": "Duration:",
    "outset.seconds": "s",
    "outset.crossEase": "Easing:",
    "outset.crossImage": "Image over it:",
    "outset.crossImageNone": "none",
    "outset.crossImageKind": "Image",
    "outset.crossAll": "Apply to every join",
    "outset.crossNone": "Clear them all",
    "outset.crossNoJoins": "One clip, so there is no join for anything to happen at",
    "outset.crossNoneSet": "{of} join{of?s}, with no effect set",
    "outset.crossSet": "An effect is set on {n} of {of} join{of?s}",
    "outset.crossSetShort": "An effect is set on {n} of {of} join{of?s} (the file comes out {secs}s shorter)",
    "outset.crossKeeps": "A fade takes half its time from each side, so the file keeps its length. What it covers is re-encoded",
    "outset.crossShortens": "Both clips are on screen at once, so the file comes out {secs}s shorter. What they share is re-encoded",
    "cross.none": "None",
    "cross.fadeBlack": "Fade through black",
    "cross.fadeWhite": "Fade through white",
    "cross.dissolve": "Dissolve",
    "cross.wipeLeft": "Wipe (from the left)",
    "cross.wipeRight": "Wipe (from the right)",
    "cross.wipeTop": "Wipe (from the top)",
    "cross.wipeBottom": "Wipe (from the bottom)",
    "cross.slideLeft": "Slide (from the left)",
    "cross.slideRight": "Slide (from the right)",
    "cross.slideTop": "Slide (from the top)",
    "cross.slideBottom": "Slide (from the bottom)",
    "ease.none": "None",
    "ease.back": "Back",
    "ease.bounce": "Bounce",
    "ease.circle": "Circle",
    "ease.elastic": "Elastic",
    "ease.exponential": "Exponential",
    "ease.power": "Power",
    "ease.sine": "Sine",
    "ease.quadratic": "Quadratic",
    "ease.cubic": "Cubic",
    "ease.quartic": "Quartic",
    "ease.quintic": "Quintic",
    "ease.in": "In",
    "ease.out": "Out",
    "ease.inOut": "In-out",
    "ease.outIn": "Out-in",
    "container.sound": "Sound only, no pictures",
    "outset.container": "Container (Y):",
    "outset.audio": "Audio (A):",
    "outset.audioCodec": "Audio codec:",
    "outset.audioChannels": "Audio channels (C):",
    "outset.audioRate": "Sample rate:",
    "outset.audioBits": "Bit depth:",
    "outset.audioBitrate": "Audio bitrate:",
    "outset.keyframeSidecar": "Write the keyframes to a separate .keyframe file",
    "outset.preset": "Preset:",
    "outset.presetName": "Name:",
    "outset.presetWhat": "Saves every setting on this screen except the output folder, the subfolder, the disc title and the master clip.",
    "outset.presetOk": "Save",
    "outset.presetSave": "Save…",
    "outset.presetDelete": "Delete",
    "outset.presetPick": "(choose a preset)",
    "outset.presetNone": "(none)",
    "outset.presetTitle": "Presets",
    "outset.presetApplied": "Preset \"{name}\" applied",
    "outset.presetReplace": "There is already a preset called \"{name}\". Replace it with the settings on screen?",
    "outset.presetSaved": "Preset \"{name}\" saved (the output folder is not part of it)",
    "outset.presetDropAsk": "Delete the preset \"{name}\"?",
    "outset.presetDropped": "Preset \"{name}\" deleted",
    "container.same": "Same as the input",
    "container.ts": "MPEG-2 transport (.ts)",
    "audio.smart": "Smart rendering (default)",
    "audio.copy": "Copy through",
    "audio.reencode": "Re-encode everything",
    "audio.smart.short": "smart rendering",
    "audio.copy.short": "copied through",
    "audio.reencode.short": "re-encoded",
    "codec.same": "Same as the input",
    "codec.aac": "AAC",
    "codec.ac3": "AC-3 (Dolby Digital)",
    "codec.dts": "DTS",
    "codec.lpcm": "Linear PCM (uncompressed)",
    "codec.lpcm.short": "linear PCM",
    "channels.same": "Same as the input",
    "channels.mono": "1ch (mono)",
    "channels.stereo": "2ch (stereo)",
    "channels.surround51": "5.1ch (6 channels)",
    "channels.surround71": "7.1ch (8 channels)",
    "rate.same": "Same as the input",
    "rate.96": "96 kHz",
    "rate.48": "48 kHz",
    "rate.441": "44.1 kHz",
    "rate.32": "32 kHz",
    "bits.same": "Same as the input",
    "bits.16": "16 bit",
    "bits.24": "24 bit",
    "bitrate.auto": "Leave it to the engine",
    "bitrate.none": "—",
    "bitrate.fixed": "{rate} kbps (fixed)",
    "bitrate.fixedRange": "{from}–{to} kbps (fixed)",
    "outset.audioLine": "{mode} ({detail})",
    "outset.format":
      "Video:  {codec}, {w}x{h}, {fps} fps, {scan}\n{audio}\n" +
      "Ranges:  {keeps} kept / {kept} out (of {dur}, {cuts} cut{cuts?s})\nWritten to:  {out}{side}",
    "outset.formatBdav":
      "Video:  {codec}, {w}x{h}, {fps} fps, {scan}\n{audio}\n" +
      "Ranges:  {keeps} kept / {kept} out (of {dur}, {cuts} cut{cuts?s})\n" +
      "Chapters:  {marks}\nDisc:  {out}",
    "outset.fieldBlank": "(left blank)",
    "outset.tabFile": "Files",
    "outset.tabBdav": "BDAV disc",
    "outset.discHead": "Disc settings",
    "outset.subfolder": "Subfolder:",
    "outset.subfolderNone": "(none: straight into the folder above)",
    "outset.discTitle": "Disc title:",
    "out.discSize": "The disc came to {used}, which fits a {disc} disc",
    "out.discTooBig": "The disc came to {used}, which is {over} more than a {disc} disc holds: the pictures would not transcode any smaller",
    "out.discOver": "The disc came to {used}, which is {over} more than a {disc} disc holds. Turning Transcode on can write the pictures back smaller until they fit",
    "out.discPriced": "The disc came to {used}, which is {over} more than a {disc} disc holds. It was priced to fit as it was, so the pictures were written as they were, not transcoded",
    "out.discNotMpeg2": "The disc came to {used}, which is {over} more than a {disc} disc holds. Only MPEG-2 pictures can be transcoded smaller, and none of these are MPEG-2",
    "out.imageOver": "The image came to {used}, which is {over} more than a {disc} disc holds. Its files came to {files}, which fits; the rest is the image's own file system",
    "out.shrinking": "To fit the disc, the pictures are being transcoded to {share}% of their own size",
    "outset.disc": "Disc:",
    "disc.bd25": "BD-R / BD-RE 25GB (single layer)",
    "disc.bd50": "BD-R / BD-RE DL 50GB (dual layer)",
    "disc.bd100": "BD-R XL 100GB (triple layer)",
    "disc.bd128": "BD-R XL 128GB (quadruple layer)",
    "outset.fit": "Transcode",
    "outset.gauge": "Disc used:",
    "gauge.total": "total",
    "gauge.asIs": "before",
    "gauge.fitted": "after",
    "gauge.fits": "{used} of {disc} ({pct}%) -- {n} recording(s), {dur}",
    "gauge.over": "{used} of {disc} ({pct}%) -- {n} recording(s), {dur}. {over} too much",
    "gauge.willFit": "{used} of {disc} ({pct}%) -- {n} recording(s), {dur}. The pictures will be transcoded to {share}% of their own size",
    "gauge.unreachable": "{used} of {disc} ({pct}%) -- {n} recording(s), {dur}. It will not fit even then: the pictures would have to come to {share}%, and {floor}% is as far as this goes",
    "gauge.notMpeg2": "  Recordings that are not MPEG-2 cannot be transcoded, and are counted at their full size",
    "gauge.empty": "nothing in the list",
    "gauge.onDisc": "  This adds to the disc already in this folder ({had}), which is counted in the total",
    "gauge.onDiscSeg": "already on the disc in this folder — {size}",
    "outset.image": "Image:",
    "image.none": "None (leave it a folder)",
    "image.udf250": "ISO image (UDF 2.50)",
    "image.udf260": "ISO image (UDF 2.60)",
    "outset.imageAccess": "Disc kind:",
    "access.readOnly": "Nothing writes to it again (BD-R, playback)",
    "access.overwritable": "The recorder may go on editing it (BD-RE)",
    "outset.imageOnly": "Remove the folder once the image is written",
    "outset.imageLine": "\nImage:  {path} (UDF {udf})",
    "outset.imageOnlyLine": "\nImage:  {path} (UDF {udf}, and the folder goes)",
    "outset.discFolder": "Disc folder (F):",
    "outset.discHere": "(choose a folder)",
    "outset.programme": "Programme name:",
    "outset.channel": "Channel:",
    "outset.channelNumber": "No.:",
    "outset.numberNone": "(none)",
    "outset.made": "Recorded:",
    "outset.about": "About:",
    "outset.bytes": "{n}/{room}",
    "outset.madeBad": "YYYY-MM-DD HH:MM:SS",
    "outset.discPath": "{dir}/BDAV",
    "outset.interlaced": "interlaced (top field first)",
    "outset.sidecar": "\n             {path}",

    // --- export screen ---------------------------------------------------
    "out.idle": "Add clips to the list to export them",
    "out.walkOwed":
      "\"{name}\" is still being read in the editor. Start the output once it has been read to the end; OK in the editor hands your edits over once it has (or press \"Hand over now\" there not to wait)",
    "out.cutOwed":
      "Waiting for a cut made in the editor on \"{name}\" to finish. To give up the run instead, press \"Stop export\"",
    "out.readOwed":
      "Waiting for \"{name}\" to be read to the end in the editor. To give up the run instead, press \"Stop export\"",
    "out.weighing": "Checking whether the recordings have changed…",
    "out.rowNotReadAgain":
      "Not written: the recording had changed and was being read again when that was stopped",
    "out.notReadAgain":
      "\"{name}\" had changed and was being read again when that was stopped. Nothing has been written: press \"Start export\" again",
    "out.needDiscFolder": "A BDAV disc needs somewhere to be built: choose an output folder",
    "out.madeUnreadable":
      "{name}: that is not a moment a playlist can carry. Write it as YYYY-MM-DD HH:MM:SS",
    "out.discNoVideo":
      "{name}: a BDAV disc has no coding type for {codec} pictures. Write it to a file instead",
    "out.discNoAudio":
      "{name}: a BDAV disc has no coding type for {codec} sound. Choose another audio format " +
      "on the output settings screen, or switch the track off in the editor",
    // The two rows that follow the cuts in the output list.
    "out.stepIndex": "The disc index",
    "out.stepImage": "The disc image (UDF {udf})",
    "out.stepFailed": "Failed",
    "out.bdavIndexing": "Writing the disc index: recording {clip}",
    "out.imaging": "Writing the image (UDF {udf}): {pct}%",
    "out.imageDone": "Wrote the image: {path}",
    "out.imageFailed": "The image could not be written: {e}",
    "out.folderGone": "Removed the folder: {path}",
    "out.folderStays": "The folder could not be removed: {e}",
    "out.bdavDone": "Wrote the disc: {path} ({n} recording(s))",
    "out.discarded": "Taken back: the run was stopped",
    "out.bdavDiscarded": "Took {n} unindexed recording(s) back off the disc",
    "out.bdavLeftover": "The unfinished recording could not be cleared away: {e}",
    "out.bdavFailed": "The disc index could not be written: {e}",
    "out.notIndexed": "Taken off the disc: the disc index could not be written for it",
    "out.imageInTheWay": "{image} is already there, so nothing was written: {dir} holds no disc to add to, and this run's image would replace it. To keep it, move the image away or choose another subfolder; if it is no longer wanted, delete it and start again.",
    "out.imageIsRead": "{image} is the image the list was read from, so nothing was written: this run's image would replace it. Choose another folder or subfolder.",
    "out.run": "Start export",
    "out.abort": "Stop export",
    "out.enlist": "Add to batch",
    "out.overwrite": "Overwrite the job",
    "out.stateLbl": "Status:",
    "out.reencodeLbl": "Re-encoded:",
    "out.progressLbl": "Progress:",
    "out.waiting": "Waiting",
    "out.elapsed": "Elapsed {t}",
    "out.left": "Left {t}",
    "out.leftUnknown": "Left --:--:--",
    "out.looking": "Working it out…",
    "out.lookingAt": "{clip} — working it out…",
    "out.cannotLook": "Cannot work it out: {e}",
    "out.losslessNote": "{clip} — none. The whole clip is copied losslessly",
    "out.losslessStage": "Nothing re-encoded — the whole clip is copied losslessly",
    "out.shrinkNote": "{clip} — no seam to re-encode, but the whole clip is transcoded to {share}% to fit the disc",
    "out.shrinkStage": "The whole clip is transcoded to fit the disc",
    "out.conformNote":
      "{clip} — its pictures are not the shape of the master ({master}), so every one of them is written afresh ({why})",
    "out.conformStage": "Written afresh at the master's shape",
    "out.shotsAll": "{clip} — all {frames} frame{frames?s} re-encoded (no stretch of it can be copied)",
    "fit.line": "{what} {theirs} → {master}",
    "fit.codec": "codec",
    "fit.size": "frame size",
    "fit.pixels": "pixel format",
    "fit.rate": "frame rate",
    "fit.scan": "scan",
    "fit.aspect": "pixel aspect",
    "fit.colour": "colour",
    "fit.turn": "rotation",
    "fit.audioCodec": "audio codec",
    "fit.audioRate": "sample rate",
    "fit.audioChannels": "channels",
    "fit.audioTracks": "audio tracks",
    "fit.record": "stream settings such as slices or Theora quantiser tables",
    "out.allCutNote": "{clip} — everything has been cut, so there is nothing to write",
    "out.allCutStage": "Everything has been cut",
    "out.allCut": "Everything has been cut",
    "out.audioParen": "({what})",
    "out.soundWho": "the audio",
    "out.soundWhoN": "audio {n}",
    "out.soundSep": "; ",
    "out.soundReencoded": "{who} is re-encoded",
    "out.soundAsCodec": "{who} is re-encoded as {codec}",
    "out.soundDownmixed": "{who} is downmixed {from} → {to} and re-encoded",
    "out.soundUpmixed": "{who} is spread {from} → {to} and re-encoded",
    "out.audioConformed": "(the sound is re-encoded to match the master as well)",
    "out.shots": "{clip} — {n} place{n?s} / {frames} frame{frames?s} (everything else is copied byte for byte)",
    "out.ovlKind": "Re-encode {i} of {n}",
    "out.ovlNote": "{n} frame{n?s}",
    "out.aborting": "Stopping (the clip being written now is finished first)",
    "out.skipped": "Stopped",
    "outset.branched": "already there → {name}",
    "out.sameName": "This would overwrite the input",
    "out.overwritesInput": "Not written: this would overwrite another recording in the list",
    "out.writtenThisRun": "Not written: an earlier row of this run was written under this name",
    "out.noFreeFolder": "Nothing written: no free name for the output folder ({e})",
    "out.branched": "A folder called \"{asked}\" was already there, so this run writes into \"{name}\"",
    "out.writing": "Writing \"{name}\"…",
    "out.writingCopy": "Writing \"{name}\": copying the video losslessly…",
    "out.writingMost":
      "Writing \"{name}\": re-encoding {n} place{n?s}, copying the rest losslessly…",
    "out.writingAll": "Writing \"{name}\": re-encoding the video…",
    "out.writingShrink": "Writing \"{name}\": transcoding the video to {share}% to fit the disc…",
    "out.joinCopy": "Writing \"{name}\": {clip} — copying the video losslessly…",
    "out.joinMost":
      "Writing \"{name}\": {clip} — re-encoding {n} place{n?s}, copying the rest losslessly…",
    "out.joinAll": "Writing \"{name}\": {clip} — re-encoding the video…",
    "out.joinShrink":
      "Writing \"{name}\": {clip} — transcoding the pictures to {share}% to fit the disc…",
    "out.joinConform": "Writing \"{name}\": {clip} — written afresh at the master's shape…",
    "out.writingTables": "Finishing \"{name}\": putting the broadcast's own tables back…",
    "out.writingArrivals": "Finishing \"{name}\": writing the packets' arrival times again…",
    "out.done": "Done{extra}",
    "out.doneKeyframes": " / {n} keyframe{n?s}",
    "out.joined": "{n} clips written into \"{name}\"",
    "out.av1Whole": "\"{name}\": the re-encoded and the copied parts would carry different AV1 settings and an MP4 holds only one, so all of its video was re-encoded",
    "out.theoraWhole":
      "\"{name}\": a recording's Theora settings (its quantiser tables, or where its picture sits in the coded frame) differ from the encoder's or the master clip's, so its copied and re-encoded pictures could not share one file, and the video that was to be copied was re-encoded too",
    "out.joinedWhole":
      "\"{name}\": a joined clip's video settings differ from the master clip's, so it could not be copied and its video was re-encoded",
    "out.writingCrossings": "Writing \"{name}\": {n} crossing{n?s} written afresh, {secs}s of it…",
    "out.summary": "{done} of {all} written{failed}{aborted}{unread}   elapsed {elapsed}",
    "out.summaryUnread": "   {n} not written, not read to the end yet ({names})",
    "out.unread":
      "Still being read, so not in this run: {names}. To have them in it, export again once they have been read",
    // Rows whose recording would not open as the list read it.
    "out.unopened":
      "Could not be read, so not in this run: {names}. If the file is back in its place, double-click the clip in the list to read it again",
    "out.summaryUnopened": "   {n} not written, could not be read ({names})",
    "out.summaryFailed": "   {n} failed",
    "out.openLog": "Open run log",
    "out.verifying": "Checking \"{name}\" against the recording, frame by frame…",
    "out.verifyPct": "Checking {pct}%",
    "out.verifyOk": " / checked",
    "out.verifyOkMind": " / checked (see the sound)",
    "out.verifyOkSame": "Checked: {n} frame{n?s}, {same} of them bit for bit the recording's own",
    "out.verifyOkCount": "Checked: {n} frame{n?s}",
    "out.verifyOkSound": "Checked: {secs}s of sound",
    "out.verifyMind": " (note: {what})",
    "out.logHangs": "The run log's folder does not answer; writing without a log",
    "out.verifySoundShort": "sound #{i} is {secs}s too short",
    "out.verifySoundLong": "sound #{i} is {secs}s longer than the pictures",
    "out.verifySoundLate": "sound #{i} is {secs}s behind the pictures",
    "out.verifySoundEarly": "sound #{i} is {secs}s ahead of the pictures",
    "out.verifyCount": "Check failed: {got} frame{got?s} written, {want} expected",
    "out.verifyUnlike": "Check failed: {n} frame{n?s} unlike the recording (first at {at})",
    "out.verifyDoubled": "Check failed: {n} frame{n?s} at the same time as the one before (first at {at})",
    "out.verifyCopies": "Check failed: {n} of the {planned} frames meant to be copied differ from the recording",
    "out.verifyNoPictures": "Check failed: not one picture could be decoded",
    "out.verifyDamaged": "Check failed: {n} frame{n?s} decoded with errors",
    "out.verifyLength": "Check failed: the pictures run {got} s, the kept ranges of the recording {want} s",
    "out.verifyLengthRange": "Check failed: the pictures run {got} s, the kept ranges of the recording {from} to {to} s",
    "out.verifyGaps": "Check failed: {got} s with no picture, {want} s in the recording",
    "out.verifyRuns": "Check failed: the pictures do not run as long as the kept ranges of the recording",
    "out.verifySkipped": " / {why}",
    "out.verifyStopped": "check stopped",
    "out.verifyFailed": "could not be checked: {e}",
    "log.started": "Started",
    "log.project": "Project",
    "log.settings": "Output settings",
    "log.share": "Pictures written at",
    "log.clips": "Clips",
    "log.kept": "Kept",
    "log.wrote": "Wrote",
    "log.failed": "Failed",
    "recover.title": "Recover work",
    "recover.body":
      "SmartCut last closed with work that had not been saved.\n\n" +
      "{name} ({n} clip{n?s}, as of {when})\n\n" +
      "Recover it? If not, it is discarded.",
    "recover.done": "Recovered the unsaved work ({n} clip{n?s}). The title keeps its * until it is saved",
    "out.summaryAborted": "   (stopped)",
    "notify.outTitle": "SmartCut: export finished",
    "notify.batchTitle": "SmartCut: batch finished",
    "notify.batchBody": "{done} of {all} job{all?s} done{failed}",
    "notify.failed": ", {n} failed",

    // --- batch export ----------------------------------------------------
    "batch.counts":
      "All: {all}   Running: {run}   Waiting: {wait}   Done: {done}   Failed: {bad}   Stopped: {off}",
    "batch.elapsed": "Elapsed {t}",
    "batch.left": "Left {t}",
    "batch.andElsewhere": "{dir} and {n} other folder{n?s}",
    "batch.andMore": "{name} and {n} more",
    "batch.toDisc": "Writes a disc",
    "batch.toImage": "Disc and image (UDF {udf})",
    "batch.add": "Add jobs",
    "batch.drop": "Remove job",
    "jobmenu.toTop": "Move to the top",
    "jobmenu.toBottom": "Move to the bottom",
    "jobmenu.requeue": "Write it again",
    "jobmenu.openProject": "Open the project",
    "jobmenu.openFolder": "Open the output folder",
    "batch.moreTitle": "Remove in bulk",
    "batch.clearDone": "Remove the jobs already written",
    "batch.clearAll": "Remove all",
    "batch.clearedDone": "{n} written job{n?s} removed",
    "batch.windowTitle": "Batch — SmartCut",
    "batch.opened": "The batch tool has been started",
    "batch.alreadyUp": "The batch tool is already running",
    "batch.queueFailed": "The queue could not be saved: {e}",
    "batch.queueHangs": "The queue is still not saved: the drive your settings are on does not seem to answer",
    "batch.run": "Start batch",
    "batch.stopAll": "Stop everything",
    "batch.stopJob": "Stop",
    "batch.jobStopped": "Called off",
    "batch.afterHead": "When done",
    "batch.afterNothing": "Nothing",
    "batch.afterSleep": "Sleep",
    "batch.afterShutdown": "Shut down",
    "batch.afterCancel": "Cancel",
    "batch.clips": "{n} clip{n?s}",
    "batch.waiting": "Waiting",
    "batch.opening": "Opening the project…",
    "batch.reading": "Reading the list…",
    "batch.writing": "Writing…",
    "batch.skipped": "Stopped",
    "batch.interrupted": "The tool was closed part way through",
    "batch.stoppedHere": "Stopped part way through",
    "batch.cannotOpen": "The project would not open",
    "batch.sharesUnknown": "Not opened: it uses shared folders on computers not allowed here yet: {hosts}. Open the project in a window once to allow them",
    "batch.nothingReadable": "Not one recording could be read",
    "batch.refused": "The output settings were incomplete",
    "batch.threw": "Something went wrong while writing: {e}",
    "batch.wrote": "{n} written",
    "batch.someFailed": "{n} of {all} failed",
    "batch.already": "Already in the queue: {name}",
    "batch.added": "Added to the queue: {name}",
    "batch.overwritten": "The job in the queue has been overwritten: {name}",
    "batch.savingFirst": "Saving the project {name} before it goes into the queue. If that does not finish, save it somewhere else with Save As",
    "batch.stopping": "Stopping…",
    "batch.replaceTitle": "Start the batch",
    "batch.replaceBody":
      "The batch opens each project in the queue in turn, which replaces the list on screen. Unsaved changes to it will be lost. Go ahead?",
    "batch.clearTitle": "Clear the queue",
    "batch.clearBody": "Remove all {n} job{n?s} from the queue?",
    "batch.sleepIn": "Sleeping in {s} second{s?s}",
    "batch.shutdownIn": "Shutting down in {s} second{s?s}",
    "batch.afterCancelled": "The action after the batch was cancelled",
    "batch.afterFailed": "The action after the batch would not run: {e}",

    // --- the cut editor --------------------------------------------------
    "editor.title": "Cut editor",
    "editor.windowTitle": "Cut editor — {clip}",
    "editor.loading": "Loading…",
    "editor.playAfterRead": "Playback is available once the recording has been read",
    "editor.analysing": "Reading…",
    "editor.counterShow": "Counter",
    "editor.counterShow.title": "Draw the frame number and time over the picture",
    "editor.marksShow": "Indicators",
    "editor.marksShow.title": "Show indicators for the selection's ends, keyframes and blank or quiet stretches in the picture's top corners",
    "editor.waveShow": "Waveform",
    "editor.waveShow.title":
      "Show the sound's waveform under the timeline. Quiet stretches get a green mark along its foot, at the silence detection's level",
    "editor.waveReading": "Reading the waveform… {pct}%",
    "editor.waveWaiting": "The waveform is made along with the thumbnails…",
    "editor.view": "View",
    "editor.view.title": "Choose what the window shows: the counter, the indicators, the waveform and the subtitles",

    // --- the magnifier ----------------------------------------------------
    // --- the seam window ------------------------------------------------
    "xw.title": "Between the clips",
    "xw.windowTitle": "Between the clips — {before} → {after}",
    "xw.loading": "Reading…",
    "xw.whichHead": "Which join",
    "xw.setHead": "The transition",
    "xw.soundHead": "The sound",
    "xw.fadeOut": "The clip before, fading out:",
    "xw.fadeIn": "The clip after, fading in:",
    "xw.fadeTitle":
      "Tenths of a second, up to ten; 0 is no fade. Nothing to do with the transition above -- " +
      "either end can be asked for on its own. It needs sound this program is writing, so set " +
      "Audio on the output screen to smart rendering or a whole re-encode",
    "xw.patternHead": "What it does",
    "xw.allHead": "Every join",
    "xw.clipTime": "Previewed length:",
    "xw.crossTime": "Transition length:",
    "xw.beforeClip": "the clip before",
    "xw.afterClip": "the clip after",
    "xw.crossing": "the crossing",
    "xw.reading": "Reading the two clips…",
    "xw.cannotRead": "The clips could not be read: {e}",
    "xw.open": "Transition…",
    "xw.noJoins": "No joins",
    "xw.cannotOpen": "The seam window would not open: {e}",
    "xw.loop.title": "Play the seconds around the join over and over",
    "zoom.title": "Magnifier",
    "zoom.windowTitle": "Magnifier",
    "zoom.open": "Magnifier",
    "zoom.scale": "Zoom",
    "zoom.waiting": "Click the cut editor's picture to magnify that part of it",
    "zoom.at": "{time}   {scale}x   ({x}, {y})",
    "zoom.cannotOpen": "Cannot open the magnifier: {e}",
    "editor.detectCm": "Detect commercials",
    "editor.detectCm.title": "Look for commercials and mark them with keyframes (Ctrl+D)",
    "editor.detectBlank": "Detect blank",
    "editor.detectBlankBlack": "Detect black",
    "editor.detectBlankWhite": "Detect white",
    "editor.detectBlank.title":
      "Find where the picture is flat black or white, whichever Preferences asks for (Ctrl+B); " +
      "both ends of each stretch are " +
      "marked unless Preferences says otherwise, and Alt with the up and down keys walks them",
    "editor.detectSilence": "Detect silence",
    "editor.detectSilence.title":
      "Find where the sound is under the level (Ctrl+Q); both ends of each stretch are marked " +
      "unless Preferences says otherwise, and Alt+Shift with the up and down keys walks them",
    "editor.detecting": "Detecting… (the video is read too)",
    "editor.detectingPct": "Detecting {pct}%",
    "editor.keyframes": "Keyframes",
    "editor.keyCount": "{n}",
    "editor.keyframes.empty":
      "None yet. “⚑ Keyframe” marks wherever you are. Detecting commercials lines up the start of each break and of each part of the programme.",
    "editor.keyframes.emptyManual":
      "None yet. “⚑ Keyframe” marks wherever you are. After a detection, ≡ → “Turn the detection into keyframes” lines up the start of each break and of each part of the programme.",
    "editor.keyframes.kill": "Remove this keyframe",
    "editor.keyframes.from.black": "Black",
    "editor.keyframes.from.white": "White",
    "editor.keyframes.from.quiet": "Quiet",
    "editor.keyframes.edgeOpen.black": "Where a black stretch begins",
    "editor.keyframes.edgeOpen.white": "Where a white stretch begins",
    "editor.keyframes.edgeOpen.quiet": "Where a quiet stretch begins",
    "editor.keyframes.edgeClose.black": "Where a black stretch ends",
    "editor.keyframes.edgeClose.white": "Where a white stretch ends",
    "editor.keyframes.edgeClose.quiet": "Where a quiet stretch ends",
    "editor.keyframes.edgeBoth.black": "A black stretch one frame long, beginning and ending here",
    "editor.keyframes.edgeBoth.white": "A white stretch one frame long, beginning and ending here",
    "editor.keyframes.edgeBoth.quiet": "A quiet stretch that begins and ends on this frame",
    "editor.searching": "Searching",
    "editor.searchKind": "Search",
    "editor.selection": "Selection {a} - {b} : {len}",
    "editor.selectionTime": "Selection {a} - {b} : {len}",
    "editor.selectionNone": "Selection —",
    "editor.cutAll": "Cannot cut everything. Put IN and OUT so that something is left",
    "editor.counter": "{at} / {all}   {t}",
    "editor.jump.title": "Click, or press J (Ctrl+J), to type a frame number or a time (00:01:23.45) to go to",
    "editor.frameKind": "{kind} frame",
    "editor.frameKindPoint": "{kind} frame — lossless point",
    "editor.frameKindNear": "{kind} frame — nearest picture, still reading",
    "editor.previewFailed": "Preview failed: {e}",
    "editor.stripHint":
      "Click: go to that frame\n" +
      "Right-drag: search back and forth (right = forwards, left = back)\n" +
      "Middle-click: a scene change (right half forwards, left half back)\n" +
      "Wheel: a frame at a time (a GOP with Shift)\n" +
      "Space: play",
    "editor.stripShow": "Window",
    "plan.fold.open": "▾ Segments",
    "plan.fold.closed": "▸ Segments",
    "plan.fold.title": "Show or hide the list of copied and re-encoded segments",
    "strip.auto": "Auto",
    "strip.win3": "3 s",
    "strip.win6": "6 s",
    "strip.win30": "30 s",
    "strip.win180": "3 min",
    "strip.frame": "Frame by frame",
    "t.addKey": "⚑ Keyframe",
    "t.addKey.title": "Mark the frame you are on as a keyframe (K, or Insert to put one down and take it away)",
    "t.prevScene": "⇤ Scene",
    "t.prevScene.title": "To the previous scene change (↑ / Shift+S)",
    "t.nextScene": "Scene ⇥",
    "t.nextScene.title": "To the next scene change (↓ / S)",
    "t.play": "▶ Play",
    "t.stop": "■ Stop",
    "t.play.title": "Play from here (Space)",
    "t.stop.title": "Stop (Space)",
    "t.rewind": "Rewind ─ each press doubles it, 2 to 16, and once more stops",
    "t.fastFwd": "Fast forward ─ each press doubles it, 2 to 16, and once more stops",
    "t.loop": "⟲ Loop",
    "t.loop.title": "Play the selection over and over",
    "t.mute": "Silence the sound, or bring it back (M)",
    "t.volume": "How loud the preview plays. The output is unchanged",
    "t.volume.aria": "Preview volume",
    "t.goStart": "To the start (Home)",
    "t.prevKf": "To the previous lossless point (Shift+↑)",
    "t.stepBack": "Back one frame (←) ─ hold to repeat",
    "t.gotoIn": "Go to the start of the selection",
    "t.setIn": "Start the selection here (I or [)",
    "t.cut": "✂ Cut",
    "t.cutRange": "Take the selection out of the output (Del, or Ctrl+Del for the inside of it alone)",
    "t.setOut": "End the selection here (O or ])",
    "t.gotoOut": "Go to the end of the selection",
    "t.stepFwd": "Forward one frame (→) ─ hold to repeat",
    "t.nextKf": "To the next lossless point (Shift+↓)",
    "t.goEnd": "To the end (End)",
    "t.cutOutside": "Cut outside",
    "t.cutOutside.title": "Take out everything outside the selection",
    "t.snap": "Snap to lossless",
    "t.snap.title": "Move both ends of the selection to the nearest lossless point",
    "t.undo": "↺ Undo",
    "t.undo.title": "Step back to before the last edit (Ctrl+Z)",
    "t.redo": "↻ Redo",
    "t.redo.title": "Put back the edit that was undone (Ctrl+Y)",
    "t.clearAll": "Clear all",
    "t.clearAll.title": "Remove every cut and every keyframe",
    "editor.ok": "OK",
    "editor.cancel": "Cancel",
    "editor.cutWait": "Finishing the cut. The window closes when it is done…",
    "editor.cutLost":
      "The last cut has not been applied yet: the frames of the recording cannot be read. If you close the window now, that cut is lost. Close it anyway?",
    "editor.walkWait": "Waiting for the recording to be read to the end…",
    "editor.walkWait.stop": "Stop waiting",
    "editor.walkWait.give": "Hand over now",
    "editor.walkWait.warn": "Handed over now, cuts after a join of recordings may move",
    "editor.walkWait.edges": "Waiting for the ends of the cut to settle on their frames…",
    "editor.walkWait.edgesWarn": "Handed over now, an end of the cut may be one frame off",
    "editor.walkWait.giveTitle":
      "Hand your edits to the list without waiting for the read. On a file of recordings joined end to end, cuts after a join may land elsewhere",
    "editor.walkWait.stopped": "Stopped waiting. Your edits are still in this window.",
    "editor.walkWait.failed":
      "The recording could not be read to the end. Your edits are still in this window; OK hands them to the list on the times they were made on before the read.",

    // --- subtitles over the preview --------------------------------------
    "subs.label": "Subtitles",
    "subs.off": "Off",
    "subs.kind.caption": "subtitles",
    "subs.kind.superimpose": "crawl",
    "subs.kind.ttml": "subtitles (4K)",
    "subs.kind.graphics": "PGS",
    "subs.kind.subpicture": "subpicture",
    "subs.failed": "Could not read the subtitles: {e}",
    "lang.jpn": "Japanese",
    "lang.eng": "English",
    "lang.und": "unnamed",

    // --- tracks ---------------------------------------------------------
    "tracks.button": "Tracks",
    "tracks.button.title": "Choose which of this recording's streams are written",
    "tracks.title": "Tracks to write",
    "tracks.note":
      "A track switched off is left out of the output. A broadcast's captions can only be kept when writing a .ts, a .m2ts or a BDAV disc, and its crawl only in a .ts or a .m2ts.",
    "tracks.audio": "Sound",
    "tracks.caption": "Captions",
    "tracks.superimpose": "Crawl",
    "tracks.graphics": "Subtitles",
    "tracks.beside": "Subtitles {lang}: inside the cut or beside it, as the output settings say   id 0x{pid}",
    "outset.subtitles": "A disc's subtitles:",
    "subtitles.beside": "Beside the cut (.idx / .sub)",
    "subtitles.sup": "Beside the cut (.sup, PGS untouched)",
    "subtitles.pgs": "Inside the cut (PGS)",
    // Which destination leaves them untouched depends on the disc, so the
    // line says which. See `paintSubtitleChoices`.
    "outset.subtitles.dvd": "A DVD's subtitles:",
    "subtitles.pgs.dvd": "Converted, inside the cut (PGS)",
    "subtitles.beside.dvd": "Beside the cut, untouched (.idx / .sub)",
    "subtitles.sup.dvd": "Converted, beside the cut (.sup)",
    "outset.subtitles.bdmv": "A Blu-ray's subtitles:",
    "subtitles.pgs.bdmv": "Inside the cut, untouched (PGS)",
    "subtitles.beside.bdmv": "Converted, beside the cut (.idx / .sub)",
    "subtitles.sup.bdmv": "Beside the cut, untouched (.sup)",
    "tracks.main": "main",
    "tracks.pid": "PID 0x{pid}",
    "tracks.dropped": "not carried: {what}   PID 0x{pid}",
    "tracks.gone.superimpose": "superimposed text",
    "tracks.data": "data broadcast",
    "tracks.dataStream": "a data stream (a timecode or the like)",
    "tracks.substream": "a compatibility stream folded into this PID",
    "tracks.menu": "a menu",
    "tracks.textst": "text subtitles (the fonts are on the disc)",
    "tracks.subtitleStream": "a subtitle stream (a format SmartCut does not carry)",
    "tracks.videoStream": "another video stream (a cut writes one)",
    "tracks.soundStream": "a sound stream (its codec is not one this program knows)",
    "tracks.settled": "{what} — answered in the preferences   PID 0x{pid}",
    "tracks.settledNote":
      "The data broadcast is answered in the preferences rather than per track here. Only a .ts can hold one, and it is kept by default.",
    "tracks.droppedNote":
      "These are not choices here: a menu or a disc's text subtitles live on the disc rather than in the stream, and superimposed text is listed here only where the recording's own map does not say that is what it is.",
    "tracks.substreamNote":
      "A Blu-ray's lossless sound carries an AC-3 core folded into the same PID, for players that cannot decode the rest. Two streams cannot be written back onto one PID, so the track itself (the TrueHD) is written and the core folded inside it is left out.",
    "tracks.tablesNote":
      "The programme information, the station name and the broadcast clock are carried across as they are when writing a .ts. They are not tracks, so they are not listed here.",
    "tracks.none": "This recording has no tracks to choose between.",
    "tracks.failed": "Could not read the tracks: {e}",
    "tracks.close": "Close",
    "tracks.summary": "{n} left out",
    "editor.playFailed": "Playback: {e}",
    "editor.sceneFailed": "Scene search: {e}",
    "editor.audioFailed": "Audio playback error: {e}",
    "editor.openFailed": "Cannot open: {e}",
    "editor.info":
      "Lossless points: {points}   {w}x{h}   {fps} fps   {flags}   {audio}   {codec}{unusable}",
    "editor.infoAudioYes": "with audio",
    "editor.infoAudioNo": "no audio",
    "editor.infoUnusable": "   ({n} of them cannot start a cut)",
    "editor.hoverWarming": "preparing",
    "editor.hoverScene": "scene",
    "warm.start": "Preparing 0%",
    "warm.progress": "Preparing {phase} {pct}%",
    "warm.failed": "Preparing: {e}",
    "warm.proxy": "Proxy {w}x{h} {mb}MB ({how}{s}s)",
    "warm.proxyReused": "reused, ",
    "warm.proxyBuilt": "built in ",
    "warm.noProxy": "No proxy ({note})",
    "warm.index": "Seek index {mb}MB{how}",
    "warm.indexReused": " (reused)",
    "warm.indexBuilt": " (built in {s}s)",
    "warm.noIndex": "Seek index could not be saved",
    "warm.thumbs": "{n} thumbnail{n?s} every {gap}s",
    "warm.thumbsFew": "{n} thumbnail{n?s}",
    "warm.scenes": "{n} scene{n?s}",
    "plan.openFile": "Open a file",
    "plan.reading": "Reading the recording. What copies losslessly is known once it has been read",
    "plan.allCut": "Everything has been cut",
    "plan.text":
      "Output {total} ({ranges} range{ranges?s}, {cuts} cut{cuts?s}) — copied losslessly {copied}s ({pct})" +
      " / re-encoded {reencoded}s",
    "plan.lossless": "Video completely lossless",
    "plan.reencoded": "{n} frame{n?s} re-encoded",
    "plan.help.title": "About the lossless percentage",
    "plan.help.head": "The lossless percentage (video only)",
    "plan.help.body":
      "How much is copied straight out of the recording. Those parts are untouched.\n\n" +
      "Only the frames around a join that misses a lossless point are re-encoded. Snap to lossless removes them.\n\n" +
      "It is never rounded up to 100%; the \"frames re-encoded\" figure gives the exact count.",
    "plan.help.now": "This plan: {n} frame{n?s} re-encoded in {places} place{places?s}",
    "plan.help.nowTime": "This plan: {t}s re-encoded in {places} place{places?s}",
    "plan.help.nowLossless": "This plan: nothing re-encoded",
    "plan.reencodedTime": "{t} s re-encoded",
    "plan.segCopy": "copy      ",
    "plan.segEncode": "re-encode ",
    "plan.failed": "Cannot plan: {e}",
    "keyframes.readFailed": "Cannot read the keyframes: {e}",
    "keyframes.read": "Read {n} keyframe{n?s} from {file}",
    "cue.read": "Marked the start of {n} track{n?s} from {file}",
    "cue.readFailed": "Cannot read the CUE sheet: {e}",
    "keyframes.chapters": "Turned {n} chapter{n?s} into keyframes",
    "editor.more.title":
      "The mark files, the chapters, and clearing the marks. A keyframe list (.keyframe) " +
      "is the marks alone, an AviSynth script (.trim.avs) is the ranges that survive, a saved " +
      "detection (.cm.json) is what a detection made of the recording. Ctrl+H, Ctrl+Shift+H and " +
      "Ctrl+Alt+H write all three beside the recording with nothing to answer.",
    "marks.save.keyframe": "Save the keyframe list…",
    "marks.save.trim": "Save the cuts as an AviSynth Trim…",
    "marks.save.cm": "Save the detection…",
    "marks.load.keyframe": "Read a keyframe list…",
    "marks.load.trim": "Read cuts from an AviSynth Trim…",
    "marks.load.cm": "Read a saved detection…",
    "marks.load.cue": "Read keyframes from a CUE sheet…",
    "marks.readNone": "Nothing to read in {file}",
    "editor.chapterKeys": "Turn the chapters into keyframes",
    "editor.cmKeys": "Turn the detection into keyframes",
    "editor.flatKeys": "Turn the {what} stretches into keyframes",
    "editor.clearKeys": "Remove every keyframe",
    "poster.setItem": "Use this frame as the thumbnail",
    "poster.goItem": "Go to the thumbnail frame",
    "poster.clearItem": "Clear the thumbnail",
    "poster.set": "The frame at {t} is the thumbnail. It is carried into .mp4 and .mkv as their cover",
    "poster.cleared": "The thumbnail is cleared",
    "still.saveItem": "Save this frame as an image…",
    "still.saving": "Saving the frame…",
    "still.saved": "Saved {file} ({w}×{h})",
    "still.failed": "The frame could not be saved: {why}",
    "marks.kind.keyframe": "Keyframe list",
    "marks.kind.trim": "AviSynth script",
    "marks.kind.cm": "Saved detection",
    "marks.kind.cue": "CUE sheet",
    "marks.saved": "Saved {n} keyframe{n?s} to {file}",
    "marks.saveFailed": "Cannot save: {e}",
    "marks.notRead": "Not saved: the mark files named after this recording are only read once the analysis is done",
    "marks.walkOwed": "Not saved: wait for the analysis to finish",
    "marks.walkOwedRead": "Not read: wait for the analysis to finish",
    "marks.isRecording": "Not saved: {file} is the recording itself. Choose another name",
    "marks.overwriteTitle": "Already there",
    "marks.overwriteBody": "{file} is already there. Write over it?",
    "editor.dropTitle": "Discard the edit",
    "editor.dropBody":
      "Everything done to this recording in here will be discarded. Close the window?",
    "trim.saved": "Saved {n} range{n?s} to {file}",
    "trim.read": "Read {n} cut{n?s} from {file}",
    "trim.readFailed": "Cannot read the Trim line: {e}",
    "cm.saved": "Saved {n} block{n?s} to {file}",
    "cm.read": "Read {n} block{n?s} from {file}",
    "cm.readFailed": "Cannot read the detection: {e}",
    "cm.wrongFormat": "{file} was saved by a later version of SmartCut and cannot be read here",
    "cm.marked": "Turned {n} block{n?s} into keyframes",
    "cm.nothing": "Nothing has been detected yet",

    // --- recordings the engine cannot open ---------------------------------
    // The engine's own sentences, word for word: see `engineSays`.
    "engine.noEntry": "no random access points found in {path}",
    "engine.clockRestarts":
      "{path}: the pictures' clock starts again part-way through the file (at byte {pos}, {at}s comes after " +
      "{latest}s), so it holds more than one recording one after another -- files joined end to end (cat, " +
      "copy /b), the .VOB files of a DVD set holding more than one title, or a DVD recorder's .VRO -- and it " +
      "cannot be cut as one. Open each recording on its own: the files as they were before they were joined, " +
      "or a DVD's folder (VIDEO_TS) rather than its .VOB files.",
    "engine.catTangled":
      "{path}: {why}. It holds more than one recording one after another -- files joined end to end " +
      "(cat, copy /b) -- and cannot be cut as one. Open each recording on its own: the files as they were " +
      "before they were joined.",
    "engine.streamNo": "stream ",
    "engine.why.mixed":
      "the clock of the pictures goes back by {secs}s at byte {at}, and packets of the two clocks are mixed there",
    "engine.why.elsewhere":
      "the clock of the pictures {how} at byte {at}, where a recording begins that carries its {what} on other " +
      "streams ({after}) than the one before it ({before}), so a cut would keep only one of them",
    "engine.why.pictures": "pictures",
    "engine.why.sound": "sound",
    "engine.why.kind":
      "the clock of the pictures goes back where a recording begins whose program map names stream {pid} as another " +
      "kind (stream types {types}), so a cut would keep only one of them",
    "engine.why.rate":
      "the clock of the pictures goes back at byte {at}, where a recording begins whose sound on stream {pid} is " +
      "sampled at another rate ({first} Hz, then {then} Hz), so a cut would play one of them at the wrong speed",
    "engine.why.noStamp":
      "the clock of the pictures goes back at byte {at}, and the recording after it holds no stamp to place it by",
    "engine.why.packetSize": "it is not a whole number of 192-byte packets",
    "engine.why.sync": "packet {n} is out of sync",
    "engine.why.stepsBack": "its clock steps back {secs} s at packet {n}",
    "engine.why.noClock": "it carries no clock reference",
    "engine.catOverlap":
      "note: {path}: the recording joined on at {at}s began {twice}s before the one in front of it ended " +
      "(the same channel, by the broadcast's own clock), so what the two both hold is kept once, from the " +
      "recording after the join.",
    "engine.coverOnly":
      "{path} carries no pictures to cut: its only picture is an attached cover (an audiobook or a music " +
      "file), and this program cuts recordings by their pictures. Cut its sound with a tool for sound files",
    "engine.picturesSpan":
      "{lead}note: the pictures cut ({size}, the larger of the recording's video tracks) run only from {first} to {last}, " +
      "so range {from}-{to} {kept}",
    "engine.picturesSpanLead": "\"{clip}\": ",
    "engine.picturesSpanKept": "keeps {a}-{b}",
    "engine.picturesSpanNone": "keeps nothing",
    "engine.picturesSpanLast": "keeps only the last picture",
    "engine.picturesSpanSound": "keeps pictures {a}-{b} and sound {c}-{d}",
    "engine.picturesSpanPictures": "keeps pictures {a}-{b}",
    "engine.picturesSpanSoundOnly": "keeps no pictures of its own, only sound {c}-{d}",
    "engine.restampLeft": "note: the arrival times in {path} were left as written: {why}",
    "engine.gapsClosed":
      "note: {path} cannot keep the gaps in the sound, so {secs}s of gaps inside the " +
      "ranges were closed up and the sound after each runs that much early. Written as .mka, or with the sound " +
      "re-encoded, the file keeps them.",
    "engine.noSoundJoined": "note: {path} has no sound, so its part of the join is left out of the audio file",
    "engine.soundUnknown":
      "note: the sound on {track} of {path}{tag} is in a codec this program does not know. It is left out; the rest " +
      "of the recording is unaffected.",
    "engine.mp3Rate":
      "{ext} cannot carry MP3 sound at {hz} Hz: it holds none under 16000 Hz. Set the container to .mkv or .mov on the " +
      "output settings screen, or \"Audio\" to \"Re-encode everything\" with AAC as the \"Audio codec\"",
    "engine.noLength": "{path}: its length could not be read, so it cannot be joined",
    // What a file, a disc or a run stops on: see the other catalogue.
    "engine.sys.noSpace": "No space left on device",
    "engine.sys.noFile": "No such file or directory",
    "engine.sys.denied": "Permission denied",
    "engine.sys.io": "Input/output error",
    "engine.sys.invalid": "Invalid data found when processing input",
    "engine.sys.tooLarge": "File too large for this drive (FAT32 holds files up to 4 GB)",
    "engine.sys.readOnly": "Read-only file system",
    "engine.sys.nameLong": "File name too long",
    "engine.sys.isDir": "Is a directory",
    "engine.sys.notDir": "Not a directory",
    "engine.sys.exists": "File exists",
    "engine.sys.notAllowed": "Operation not permitted",
    "engine.sys.quota": "Disk quota exceeded",
    "engine.sys.away": "the drive or the network share does not answer",
    "engine.sys.memory": "Cannot allocate memory",
    "engine.sys.busy": "in use by another program",
    "engine.sys.invalidArg": "Invalid argument",
    "engine.sys.short": "the file ends too soon",
    "engine.sys.otherDrive": "on another drive",
    "engine.fileFailed": "{path}: {e}",
    // The reason after a sentence that can come without one.
    "engine.cause": ": {e}",
    "engine.making": "cannot make the folder {path}{because}",
    "engine.writing": "cannot write {path}{because}",
    "engine.reading": "cannot read {path}{because}",
    "engine.removing": "cannot remove {path}{because}",
    "engine.openingBare": "cannot open {path}",
    "engine.pipe": "{path} is a pipe, which can be read only once, and a recording is read several times: write it to a file first, and open that",
    "engine.seekFailed": "seek failed{because}",
    "engine.bracketed": "{head} ({e}){tail}",
    "engine.stamping": "cannot write the arrival times of {path}{because}",
    "engine.av1Rewrite": "writing the .mp4 again with all of its pictures re-encoded failed{because}",
    "engine.noVc1": "cannot write VC-1 for this recording: {e}",
    "engine.soundUndeclared": "the cut's sound could not be declared as what it is, so it would play silent: {e}",
    // A division refused.
    "engine.divide.nothing": "there is nothing left to divide",
    "engine.divide.least": "divide into at least two parts",
    "engine.divide.most": "divide into at most {n} parts",
    "engine.divide.frame": "{n} parts would be less than a frame each",
    "engine.divide.second": "a part must be at least a second long",
    "engine.divide.lengthMany": "parts of that length would be more than {n}",
    "engine.divide.weight": "how much the recording weighs is not known",
    "engine.divide.sizeSmall": "a part of that size would be less than a second long",
    "engine.divide.sizeMany": "parts of that size would be more than {n}",
    // The disc of recordings, and the image made of it.
    "engine.bdav.notIndexed":
      "recording {clip} could not be indexed; it and any after it were taken off the disc{because}",
    "engine.bdav.reserving": "cannot make room on the disc for recording {clip}{because}",
    "engine.bdav.full": "{path} has no recording numbers left",
    "engine.bdav.fast":
      "the bit rate is too high to be written as a Blu-ray recording (48 Mbit/s at most)",
    "engine.bdav.kept": "{path} is kept: {why}",
    "engine.bdav.keptOpen": "recording {clip} in it has no index yet -- another run may still be writing it",
    "engine.bdav.keptOut": "{n} file(s) in it are not in the image, {file} among them",
    "engine.bdav.keptUnread": "its image could not be read{because}",
    "engine.bdav.keptChanged":
      "{file} in it is not in {image} as it is now -- another run may have written to the disc while the image was being made",
    "engine.image.inside": "{path}: the image would be inside {from}, the folder it is made of",
    "engine.image.there":
      "{path} is already there and {why}: written over, it would be lost. Move it away, or write the disc into another folder",
    "engine.image.unread": "cannot be read ({e})",
    "engine.image.other": "is not an image of a disc of recordings",
    "engine.image.holds": "holds {file}, which the disc in {dir} does not have as it is now",
    "engine.image.another":
      "{path}: another run is making an image of this disc there; make the image again once it has finished",
    "engine.image.nothing": "{path}: there is nothing here to put on a disc",
    "engine.image.tooBig":
      "this is more than a dual-layer BD-RE holds, so it cannot be written as an overwritable disc",
    "engine.cannotOpen": "cannot open {path}: {e}",
    "engine.noEncoder": "cannot open encoder: {e}",
    "engine.noAudioEncoder": "cannot open the audio encoder: {e}",
    "engine.noAudioOut": "cannot open an audio device to play through: {e}",
    "engine.noAudioDevice": "there is no audio device to play through",
    "engine.audioStopped": "the audio output stopped: {e}",
    "engine.stillKind": "a frame is saved as .png, .jpg or .bmp, not {path}",
    "engine.noPictureAt": "no picture at {at}s",
    "engine.anotherOpened": "another recording was opened in the meantime",
    "engine.queueBusy": "another SmartCut is using the batch queue; try again",
    "engine.queueAway": "the batch queue cannot be read: the drive your settings are on does not seem to answer",
    "engine.listEmpty": "nothing to write: the list is empty",
    "engine.tsPrivate":
      "{path} cannot carry {codec} sound: no player reads it in a transport stream. Name the file for the codec, or .wav or .mka",
    "engine.truehdAlone": "{path}: TrueHD sound on its own goes into a .mka or a .thd",
    "engine.soundUnread":
      "{path}: {codec} sound written into a .{kind} cannot be read back. Name the file {name} or .mka",
    "engine.aiffBig": "{path} would be over 4 GB, which an AIFF file cannot state. Name it .wav or .caf instead",
    "engine.noEncoderFor": "no encoder for {codec}",
    "engine.writeFailed": "the file could not be written: {e}",
    "engine.readFailed": "the recording could not be read to the end ({e})",
    "engine.isTheRecording":
      "{path} is the recording being read ({file}); writing there would destroy it. Choose another name or folder",
    "engine.isTheImage":
      "{path} is the image laid over a crossing; writing there would destroy it. Choose another name or folder",
    "engine.nothingKept":
      "nothing is kept: the ranges left hold no picture to write -- everything was cut away, or what is left is " +
      "shorter than a picture or lies where the recording has none",
    "engine.entryPassed":
      "the entry point at {at}s was not found, and the first picture a copy could start on is at {found}s. The " +
      "recording's index does not seem to describe its pictures",
    "engine.entryMissing": "could not find the entry point at {at}s",
    "engine.noPictures": "{path}: no pictures decoded between {a} and {b}",
    "engine.noPicturesDamaged":
      "{path}: {a}-{b} has no pictures that can be written into the file's own shape -- {n} packet(s) there are damaged",
    "engine.edges":
      "{because}, so the pictures at the ends of a range cannot be re-encoded. Ranges whose ends fall on the recording's " +
      "own key pictures can still be cut",
    "engine.edges.vc1": "this recording never states a VC-1 advanced-profile sequence header",
    "engine.edges.rate":
      "the recording's picture rate was misread: a damaged packet says {bad} fps, where the recording's own header " +
      "says {good} fps",
    "engine.edges.late": "the pictures' format could not be read: they start long after the sound",
    "engine.edges.qtrle":
      "these pictures are QuickTime Animation in 256 colours or greys, which can be read but not written",
    "engine.edges.ffv1": "this recording's FFV1 settings are ones the encoder here does not reproduce",
    "engine.noSound": "{path} has no sound to write",
    "engine.noSoundRange": "nothing is kept, so there is no sound to write",
    "engine.cannotCarry":
      "{ext} cannot carry {codec} {what}. Choose another \"Container\" on the output settings screen",
    "engine.cannotCarrySound":
      "{ext} cannot carry {codec} {what}. Choose another \"Container\" on the output settings screen, or set " +
      "\"Audio\" to \"Re-encode everything\" and choose an \"Audio codec\"",
    "engine.soundHold":
      "{path} cannot hold {codec} sound as it is. Set \"Audio\" to \"Re-encode everything\" on the output settings " +
      "screen and choose an \"Audio codec\"",
    "engine.blendFormat":
      "a transition cannot be made in {format} pictures. Such a recording can still be joined, with no transition " +
      "between the clips",
    "engine.blendImage": "the image over the transition, {path}: {e}",
    "engine.blendNoPicture": "{path} has no picture in it to lay over the transition",
    "engine.blendUndecoded": "{path} could not be decoded into a picture",
    "engine.paletteMaster":
      "pictures cannot be written afresh into a palette (PAL8) master such as this one: make another clip the master",
    "engine.discRead": "Cannot read the disc: {path} ({e})",
    "engine.disc.notUdf": "not a UDF disc image, or a damaged one",
    "engine.disc.noVideo": "there is no Blu-ray or DVD video on it",
    "engine.disc.noPlaylist": "no playable playlist on this disc",
    "engine.disc.noTitle": "no playable title on this disc",
    "engine.disc.notOnePiece":
      "none of this disc's titles is laid out in one piece (an angle block, a seamless branch, a title in several " +
      "chains, or a damaged chain), which this does not read",
    "engine.hapNoWrite":
      "these pictures are a kind of HAP that can be read but not written, so none can be written afresh: join " +
      "recordings of one shape, with no transition",
    // Worded for the window, where the engine names command-line options.
    "engine.soundUnlike": "{what}: {master} vs {theirs}",
    "engine.soundRecord": "audio codec settings",
    "engine.joinNoEncoder":
      "The sound is unlike the master clip's: {reel} cannot be joined onto {master} as it stands ({why}). " +
      "SmartCut cannot write {codec} sound, so it could not be re-encoded to fit. Set " +
      "\"Audio\" to \"Re-encode everything\" on the output settings screen and choose an \"Audio codec\", or switch this sound off under \"Tracks\" on the master clip",
    "engine.joinCarried":
      "The sound is unlike the master clip's: {reel} cannot be joined onto {master} as it stands ({why}). " +
      "The master's {codec} sound can only be copied as it is, so nothing can be re-encoded to fit it. " +
      "{swap} \"Audio\" to \"Re-encode everything\" on the output settings screen and choose an \"Audio codec\"",
    "engine.joinCarriedSwap": "Make {reel} the master clip instead, or set",
    "engine.joinCarriedOnly": "Set",
    "engine.aacs":
      "{path}: this recording is encrypted with AACS, which this program does not decrypt. The disc's index is not " +
      "encrypted, which is why its recordings could be listed at all; an image made with the encryption taken off " +
      "opens as any other disc does. ({e})",
    "engine.discMenu":
      "{path} is one of the disc's menus: it carries a menu's graphics and no pictures, so there is nothing here to cut",
    "engine.noVideo": "no video stream in {path}",
    "engine.psLengths":
      "no video stream in {path}: it is a program stream whose pictures were written into it as an .mp4 or .mkv holds " +
      "them (NAL units with lengths, not start codes, and the parameter sets left in that file's header), so no decoder " +
      "can read them. This is what `ffmpeg -c copy -f vob` (or -f mpeg) does to an .mp4's H.264 or HEVC without " +
      "`-bsf:v h264_mp4toannexb` (or hevc_mp4toannexb). The recording it was made from can be cut, or the .mpg made " +
      "again with that option",
    "engine.psUnseen":
      "no video stream in {path}: it is a program stream whose pictures are in a codec libav does not recognise there " +
      "(H.264 or HEVC put into a .mpg or .vob reads as sound), so there are no pictures this program can read. The " +
      "recording it was made from, or the same pictures in a .ts or .mkv, can be cut",
    "engine.soundNotWritten":
      "the sound on {track} is declared in the cut and not one frame of it was written ({why}). Switch it off under " +
      "\"Tracks\" to write the rest",
    "engine.soundNot.none": "the kept ranges hold none of it",
    "engine.soundNot.noLength":
      "{n} frame(s) of it carry no length of their own, and the spacing of this track's timestamps could not be " +
      "measured either",
    "engine.soundNot.refused": "the container's muxer turned away all {n} frame(s) of it as damaged",
    "engine.nothingDecoded": "segment {a}-{b}: no pictures decoded",
    "engine.nothingDecodedDamaged":
      "segment {a}-{b}: no pictures decoded -- {n} packet(s) here are damaged and none of what is left is a picture " +
      "this can re-encode",
    "engine.noSoundKept": "note: there is no sound in the ranges kept; {path} holds none",
    "engine.damagedFilled":
      "note: {n} damaged frame(s) of the cut's sound were left out of {path}; silence is in their place.",
    "engine.soundLateEarly":
      "note: the sound starts {secs}s after the pictures, and no silence can be put before it in {path}, so it " +
      "runs that much early. Written as .wav, the file keeps the time.",
    "engine.soundLateStamped":
      "note: the sound starts {secs}s after the pictures, and no silence can be put before it in {path}: its first " +
      "frame is stamped that late, which a player may skip. Written as .wav, the file keeps the time.",
    "engine.turnFlip": " + flip",
    "engine.turnLost":
      "note: the recording's pictures are shown rotated ({turn}), and {path} has no way to say so: it shows them as " +
      "they are stored, without the rotation. Written as .mp4, .mov or .mkv, the file keeps it.",
    "engine.soundAhead":
      "note: {lead}the recording's pictures begin at {first}. Its sound is written from there too, as in an output " +
      "with pictures, and the sound before that is left out",
    "engine.soundAheadLead": "",
    "engine.damagedLeft": "note: {n} damaged frame(s) of the cut's sound were left out of {path}.",
    "engine.vc1Matroska":
      "{path}: VC-1 in a Matroska file carries no presentation times (libavformat reads only decoding times " +
      "for it), so no picture can be found to start a cut from. Remux it to .m2ts first, letting ffmpeg make " +
      "the times up: ffmpeg -fflags +genpts -i in.mkv -c copy out.m2ts",
    "engine.bareStream":
      "{path}: a bare {kind} stream, with no container around it, carries no times of its own, so no picture " +
      "can be found to start a cut from. Put it into a container first (.mkv, .mp4 or .ts) with a tool that " +
      "works the times out of the stream, such as mkvmerge: mkvmerge -o out.mkv <this file>",
    "engine.bareStreamAvi":
      "{path}: a bare {kind} stream, with no container around it, carries no times of its own, so no picture " +
      "can be found to start a cut from. Put it into an AVI first, which needs no times: ffmpeg -i <this file> " +
      "-c copy out.avi",
    "engine.bareStreamPlain":
      "{path}: a bare {kind} stream, with no container around it, carries no times of its own, so no picture " +
      "can be found to start a cut from. Put it into a container first with a tool that works the times out " +
      "of the stream.",
    "engine.aviH264":
      "{path}: H.264 in an AVI comes with no presentation times (an AVI keeps none, and libavformat does not " +
      "work them out for H.264), so no picture can be found to start a cut from. Remux it to .mkv with a tool " +
      "that works the times out of the stream, such as mkvmerge: mkvmerge -o out.mkv in.avi",
    "engine.aviPacked":
      "{path}: this AVI stores its MPEG-4 B pictures packed into the chunk of the picture before them " +
      "(\"packed bitstream\", as DivX and Xvid write it), so the times they are shown at cannot be told from " +
      "the file. Unpack them first, which changes no picture: ffmpeg -i in.avi -c copy -bsf:v " +
      "mpeg4_unpack_bframes out.avi",
  },
};

/// Where the choice is kept. The webview's own store rather than a file
/// through the backend: both windows are the same origin, so the editor
/// reads what the list window wrote without anything having to be passed
/// over the wire, and a preference this small is not worth a round trip on
/// every window that opens.
const PREF_KEY = "smartcut.lang";

/// What was chosen: one of `LANGS`, or `"auto"` for whatever the machine is
/// set to. Read straight out of storage, because a preference nobody has
/// expressed is `"auto"` and that is also what a store that cannot be read
/// should come to.
export function preference() {
  try {
    const v = localStorage.getItem(PREF_KEY);
    return v === "auto" || LANGS.includes(v) ? v : "auto";
  } catch {
    return "auto";
  }
}

/// Turn anything that names a locale -- "ja", "ja-JP", "ja_JP.UTF-8",
/// "en-GB" -- into one of `LANGS`, or nothing when it names neither.
function langOf(tag) {
  if (!tag) return null;
  const base = String(tag).toLowerCase().replace(/[_.].*$/, "").split("-")[0];
  return LANGS.includes(base) ? base : null;
}

/// What the machine is set to, as far as the webview knows.
///
/// `navigator.languages` first, in order, so a machine set to Japanese with
/// English second lands on Japanese. Anything the program has no words for
/// is passed over rather than settled on -- a machine set to German should
/// come out in English, not in whatever the first entry happened to be.
function fromNavigator() {
  const tags = navigator.languages && navigator.languages.length
    ? navigator.languages
    : [navigator.language];
  for (const tag of tags) {
    const l = langOf(tag);
    if (l) return l;
  }
  return null;
}

/// Japanese where the machine is set to it, and English everywhere else --
/// a machine set to German, and one set to no language at all (the "C"
/// locale a test runner or a container starts in), which came up in Japanese
/// and put a Japanese screenshot on the AppImage catalogue.
const FALLBACK = "en";

let lang = preference() === "auto" ? fromNavigator() || FALLBACK : preference();

export const currentLang = () => lang;

/// Fill `{name}` in a catalogue line from `vars`.
///
/// A name with nothing to put in it is left standing rather than blanked,
/// because a line printing `{clip}` is a bug you can see and read, and a line
/// that quietly lost half its sentence is one you cannot.
///
/// `{name?s}` is the other form: not the number but what the number does to
/// the word after it. It writes `s` unless `vars.name` is exactly 1, so
/// `{cuts} cut{cuts?s}` is "1 cut" and "2 cuts". English needs it and
/// Japanese does not, which is why it appears in one catalogue and not the
/// other -- and why the line it belongs to is the English line rather than
/// something `t` works out for both. The suffix is whatever is written
/// there, so `{n} box{n?es}` works the same way.
function fill(text, vars) {
  if (!vars) return text;
  return text.replace(/\{(\w+)(?:\?([^{}]*))?\}/g, (whole, name, plural) => {
    if (!(name in vars)) return whole;
    if (plural === undefined) return String(vars[name]);
    return Number(vars[name]) === 1 ? "" : plural;
  });
}

/// One line, in the language in force.
///
/// Falls through to Japanese for anything the other catalogue is missing --
/// a half-translated line is worth more than a key printed on screen -- and
/// to the key itself if it is in neither, which is what a typo looks like.
export function t(key, vars) {
  const text = CATALOG[lang]?.[key] ?? CATALOG.ja[key] ?? key;
  // An error handed in to be said is said in the language in force where it
  // is one of the engine's refusals: see `engineSays`. As `{e}`, or as the
  // `{why}` of a line that could not be saved.
  for (const name of ["e", "why"]) {
    if (vars?.[name] == null) continue;
    const e = String(vars[name]);
    const said = engineSays(e);
    if (said !== e) vars = { ...vars, [name]: said };
  }
  return fill(text, vars);
}

/// The vars of an `engine.picturesSpan` line: `clip` the recording a
/// join's line names (none for a single cut), `m` the bare line's match.
function spanSaid(clip, m) {
  return {
    lead: clip ? t("engine.picturesSpanLead", { clip }) : "",
    size: m[1],
    first: m[2],
    last: m[3],
    from: m[4],
    to: m[5],
    // Which of the six the engine said: "keeps A-B", "keeps nothing",
    // "keeps only the last picture" (wholly past it, no sound), "keeps
    // pictures A-B" (running past it, no sound), and past the last picture
    // of a track that stops early with its sound kept, "keeps pictures A-B
    // and sound C-D" or "keeps no pictures of its own, only sound C-D".
    kept: m[6]
      ? t("engine.picturesSpanKept", { a: m[6], b: m[7] })
      : m[8]
        ? t("engine.picturesSpanSound", { a: m[8], b: m[9], c: m[10], d: m[11] })
        : m[12]
          ? t("engine.picturesSpanSoundOnly", { c: m[12], d: m[13] })
          : m[14]
            ? t("engine.picturesSpanPictures", { a: m[14], b: m[15] })
            : /only the last picture$/.test(m[0])
              ? t("engine.picturesSpanLast")
              : t("engine.picturesSpanNone"),
  };
}

/// A track as the engine names it ("pid 0x0110", "stream 2").
const trackSaid = (name) => name.replace(/^stream /, t("engine.streamNo")).replace(/^pid /, "PID ");

/// A codec as the engine's sentences name it, which is libav's identifier.
const CODEC_SAID = {
  WMAPRO: "WMA Pro",
  WMAVOICE: "WMA Voice",
  WMALOSSLESS: "WMA Lossless",
  APE: "Monkey's Audio",
  TRUEHD: "TrueHD",
};
const codecSaid = (id) => CODEC_SAID[id] || id;

/// What differs between a clip's sound and the master's, out of the engine's
/// "channels: 2 vs 6; sample rate: 48000 Hz vs 44100 Hz": the master's value
/// first. A piece it words otherwise is left as it came.
const UNLIKE_SAID = {
  "audio codec": "fit.audioCodec",
  "audio codec settings": "engine.soundRecord",
  "sample rate": "fit.audioRate",
  channels: "fit.audioChannels",
};
function unlikeSaid(why) {
  return why
    .split("; ")
    .map((one) => {
      const m = /^([a-z ]+): ([\s\S]*) vs ([\s\S]*)$/.exec(one);
      const what = m && UNLIKE_SAID[m[1]];
      return what ? t("engine.soundUnlike", { what: t(what), master: m[2], theirs: m[3] }) : one;
    })
    .join(t("sep"));
}

/// What the system answers with, and libav, which hands its words on. Windows
/// says these in its own language already.
const SYS_SAID = {
  noSpace: "No space left on device",
  noFile: "No such file or directory",
  denied: "Permission denied",
  io: "Input/output error",
  invalid: "Invalid data found when processing input",
  tooLarge: "File too large",
  readOnly: "Read-only file system",
  nameLong: "File name too long",
  isDir: "Is a directory",
  notDir: "Not a directory",
  exists: "File exists",
  notAllowed: "Operation not permitted",
  quota: "Disk quota exceeded",
  away:
    "Connection timed out|Host is down|No route to host|Network is unreachable|Stale file handle|" +
    "Transport endpoint is not connected|No such device(?: or address)?",
  memory: "Cannot allocate memory",
  busy: "Device or resource busy|Text file busy",
  invalidArg: "Invalid argument",
  short: "failed to fill whole buffer",
  otherDrive: "Invalid cross-device link",
};
const OS_ERROR = "(?: \\(os error \\d+\\))?";
/// A reason at the end of a sentence that names a file: one numbered by the
/// system, or its words as libav hands them on, which numbers nothing.
const REASON = `[^:]*\\(os error \\d+\\)|${Object.values(SYS_SAID).join("|")}`;

/// The reason a sentence of the backend's ends with, where it gave one: some
/// of its calls hand over the outermost line alone.
const cause = (e) => (e ? t("engine.cause", { e }) : "");

/// The engine's refusals to open a recording, which are written in English
/// on that side (`smartcut_core`), as the command line prints them, and
/// reach a window as the text of an error: the row's line, or the `{e}` of a
/// sentence of ours. Each is recognised by its own words and said again from
/// the catalogue, so that a Japanese screen does not stand an English
/// paragraph under a Japanese name. The English lines are the engine's word
/// for word, so nothing changes for an English screen -- but for those that
/// name command-line options, which are said with this window's controls.
///
/// Matched whole, not by a fragment: a sentence the engine words otherwise
/// one day is shown as it comes rather than half-translated.
const ENGINE = [
  [
    /^([\s\S]*): the pictures' clock starts again part-way through the file \(at byte (\d+), (-?[\d.]+)s comes after (-?[\d.]+)s\), so it holds more than one recording one after another -- [\s\S]* rather than its \.VOB files\.$/,
    "engine.clockRestarts",
    (m) => ({ path: m[1], pos: m[2], at: m[3], latest: m[4] }),
  ],
  // The refusal of a file joined end to end whose two sides cannot be told
  // apart, refused when it is opened (`Cat::Tangled` in restamp.rs): a clock
  // that goes back, or one that leaps forward onto a recording carried on
  // other streams.
  [
    /^([\s\S]*): (the clock of the pictures (?:goes back|leaps forward)[\s\S]*)\. It holds more than one recording one after another -- files joined end to end \(cat, copy \/b\) -- and cannot be cut as one\. Open each recording on its own: the files as they were before they were joined\.$/,
    "engine.catTangled",
    (m) => ({ path: m[1], why: engineSays(m[2]) }),
  ],
  // Why, in brackets inside the line above: left in the engine's English,
  // a Japanese sentence held an English clause.
  [
    /^the clock of the pictures goes back by ([\d.]+)s at byte (\d+), and packets of the two clocks are mixed there$/,
    "engine.why.mixed",
    (m) => ({ secs: m[1], at: m[2] }),
  ],
  [
    /^the clock of the pictures (leaps forward|goes back|goes back, or leaps forward, by too little to tell) at byte (\d+), where a recording begins that carries its (pictures|sound) on other streams \(([^()]*)\) than the one before it \(([^()]*)\), so a cut would keep only one of them$/,
    "engine.why.elsewhere",
    (m) => ({ how: m[1], at: m[2], what: t(`engine.why.${m[3]}`), after: m[4], before: m[5] }),
  ],
  // And why an .m2ts was not stamped, inside `engine.restampLeft`.
  [
    /^the clock of the pictures goes back where a recording begins whose program map names stream (0x[0-9a-f]+) as another kind \(stream types ([^()]*)\), so a cut would keep only one of them$/,
    "engine.why.kind",
    (m) => ({ pid: m[1], types: m[2] }),
  ],
  [
    /^the clock of the pictures goes back at byte (\d+), where a recording begins whose sound on stream (0x[0-9a-f]+) is sampled at another rate \((\d+) Hz, then (\d+) Hz\), so a cut would play one of them at the wrong speed$/,
    "engine.why.rate",
    (m) => ({ at: m[1], pid: m[2], first: m[3], then: m[4] }),
  ],
  [
    /^the clock of the pictures goes back at byte (\d+), and the recording after it holds no stamp to place it by$/,
    "engine.why.noStamp",
    (m) => ({ at: m[1] }),
  ],
  [/^it is not a whole number of 192-byte packets$/, "engine.why.packetSize", () => ({})],
  [/^packet (\d+) is out of sync$/, "engine.why.sync", (m) => ({ n: m[1] })],
  [
    /^its clock steps back ([\d.]+) s at packet (\d+)$/,
    "engine.why.stepsBack",
    (m) => ({ secs: m[1], n: m[2] }),
  ],
  [/^it carries no clock reference$/, "engine.why.noClock", () => ({})],
  [
    /^([\s\S]*): VC-1 in a Matroska file carries no presentation times [\s\S]*-c copy out\.m2ts$/,
    "engine.vc1Matroska",
    (m) => ({ path: m[1] }),
  ],
  // Two recordings of the same channel joined with their overlap kept once
  // (`assemble` in lib.rs), and a file whose only picture is its cover.
  [
    /^note: ([\s\S]*): the recording joined on at (-?[\d.]+)s began (-?[\d.]+)s before the one in front of it ended \(the same channel, by the broadcast's own clock\), so what the two both hold is kept once, from the recording after the join\.$/,
    "engine.catOverlap",
    (m) => ({ path: m[1], at: m[2], twice: m[3] }),
  ],
  [
    /^([\s\S]*) carries no pictures to cut: its only picture is an attached cover \(an audiobook or a music file\), and this program cuts recordings by their pictures\. Cut its sound with a tool for sound files$/,
    "engine.coverOnly",
    (m) => ({ path: m[1] }),
  ],
  [/^no random access points found in ([\s\S]+)$/, "engine.noEntry", (m) => ({ path: m[1] })],
  [
    /^([\s\S]*): a bare ([\s\S]+?) stream, with no container around it, carries no times of its own, [\s\S]*mkvmerge -o out\.mkv <this file>$/,
    "engine.bareStream",
    // The engine's kind is English ("MPEG-1/MPEG-2 video"): the Japanese line
    // names the codec alone, as it does for the others.
    (m) => ({ path: m[1], kind: m[2], kindJa: m[2].replace(/ video$/, "") }),
  ],
  // The same refusal with the way out for the kinds mkvmerge does not read:
  // MPEG-4 Part 2 goes into an AVI, the rest are named no tool.
  [
    /^([\s\S]*): a bare ([\s\S]+?) stream, with no container around it, carries no times of its own, [\s\S]*ffmpeg -i <this file> -c copy out\.avi$/,
    "engine.bareStreamAvi",
    (m) => ({ path: m[1], kind: m[2], kindJa: m[2].replace(/ video$/, "") }),
  ],
  [
    /^([\s\S]*): a bare ([\s\S]+?) stream, with no container around it, carries no times of its own, [\s\S]*works the times out of the stream\.$/,
    "engine.bareStreamPlain",
    (m) => ({ path: m[1], kind: m[2], kindJa: m[2].replace(/ video$/, "") }),
  ],
  [
    /^([\s\S]*): H\.264 in an AVI comes with no presentation times [\s\S]*mkvmerge -o out\.mkv in\.avi$/,
    "engine.aviH264",
    (m) => ({ path: m[1] }),
  ],
  [
    /^([\s\S]*): this AVI stores its MPEG-4 B pictures packed [\s\S]*mpeg4_unpack_bframes out\.avi$/,
    "engine.aviPacked",
    (m) => ({ path: m[1] }),
  ],
  [
    /^(?:"([\s\S]+)": )?note: the pictures cut \((\d+x\d+), the larger of the recording's video tracks\) run only from (\S+) to (\S+), so range (\S+)-(\S+) keeps (?:(\S+)-(\S+)|nothing|pictures (\S+)-(\S+) and sound (\S+)-(\S+)|no pictures of its own, only sound (\S+)-(\S+)|only the last picture|pictures (\S+)-(\S+))$/,
    "engine.picturesSpan",
    // A join's line comes named by its recording (gui lib.rs export_joined:
    // `"<file name>": ` ahead of the engine's line); taken off here so that
    // every index below is the bare line's.
    ([whole, clip, ...bare]) => spanSaid(clip, [whole, ...bare]),
  ],
  [
    /^note: the arrival times in ([\s\S]*) were left as written: ([\s\S]*)$/,
    "engine.restampLeft",
    (m) => ({ path: m[1], why: engineSays(m[2]) }),
  ],
  [
    /^note: ([\s\S]*) cannot keep the gaps in the sound, so (\d+\.\d+)s of gaps inside the ranges were closed up and the sound after each runs that much early\. Written as \.mka, or with the sound re-encoded, the file keeps them\.$/,
    "engine.gapsClosed",
    (m) => ({ path: m[1], secs: m[2] }),
  ],
  [
    /^note: there is no sound in the ranges kept; ([\s\S]*) holds none$/,
    "engine.noSoundKept",
    (m) => ({ path: m[1] }),
  ],
  [
    /^note: ([\s\S]*) has no sound, so its part of the join is left out of the audio file$/,
    "engine.noSoundJoined",
    (m) => ({ path: m[1] }),
  ],
  [
    /^note: the sound on (pid 0x[0-9a-f]+|stream \d+) of ([\s\S]*?)( \((?:stream type 0x[0-9a-f]+|0x[0-9a-f]{8}|[ -~]{1,4})\))? is in a codec this program does not know\. It is left out; the rest of the recording is unaffected\.$/,
    "engine.soundUnknown",
    (m) => ({ track: trackSaid(m[1]), path: m[2], tag: m[3] || "" }),
  ],
  [
    /^([\s\S]*): its length could not be read, so it cannot be joined$/,
    "engine.noLength",
    (m) => ({ path: m[1] }),
  ],
  [
    /^(?:[\s\S]*: )?these pictures are a kind of HAP that can be read but not written, so none can be written afresh: join recordings of one shape, with no transition$/,
    "engine.hapNoWrite",
    () => ({}),
  ],
  // A join refused for its sound: a master whose codec nothing here writes,
  // and one whose sound is carried through as it is (`no_encoder_refusal`
  // and `lossless_master_refusal` in cut.rs, for the cut and for sound alone).
  [
    /^([\s\S]*) cannot be joined onto ([\s\S]*) as it stands: its sound is not the shape of the master's \(([\s\S]*)\), and no encoder here writes (\w+), so it could not be written afresh to fit it\. Name a codec for the whole track \(--audio-codec\), or leave the track out \(--drop-stream\)$/,
    "engine.joinNoEncoder",
    (m) => ({ reel: m[1], master: m[2], why: unlikeSaid(m[3]), codec: codecSaid(m[4]) }),
  ],
  [
    /^([\s\S]*) cannot be joined onto ([\s\S]*) as it stands: its sound is not the shape of the master's \(([\s\S]*)\), and the master's (\w+) is lossless sound that is carried through as it is -- no encoder here writes it -- so [\s\S]*'s sound could be neither copied into that track nor written afresh to fit it\. (Take [\s\S]* as the master instead \(--master \d+, or the master clip in the window\), and the \w+ is written afresh to fit it; or name|Name) a codec for the whole track \(--audio-codec\)$/,
    "engine.joinCarried",
    (m) => ({
      reel: m[1],
      master: m[2],
      why: unlikeSaid(m[3]),
      codec: codecSaid(m[4]),
      swap: m[5] === "Name" ? t("engine.joinCarriedOnly") : t("engine.joinCarriedSwap", { reel: m[1] }),
    }),
  ],
  [
    /^([\s\S]*): this recording is encrypted with AACS, which this program does not decrypt\. [\s\S]* opens as any other disc does\. \(([\s\S]*)\)$/,
    "engine.aacs",
    (m) => ({ path: m[1], e: m[2] }),
  ],
  [
    /^([\s\S]*) is one of the disc's menus: it carries a menu's graphics and no pictures, so there is nothing here to cut$/,
    "engine.discMenu",
    (m) => ({ path: m[1] }),
  ],
  // The two that say more first: the bare one would take the rest of the
  // sentence for the file's name.
  [
    /^no video stream in ([\s\S]*): it is a program stream whose pictures were written into it as an \.mp4 or \.mkv holds them [\s\S]* or the \.mpg made again with that option$/,
    "engine.psLengths",
    (m) => ({ path: m[1] }),
  ],
  [
    /^no video stream in ([\s\S]*): it is a program stream whose pictures are in a codec libav does not recognise there [\s\S]* or the same pictures in a \.ts or \.mkv, can be cut$/,
    "engine.psUnseen",
    (m) => ({ path: m[1] }),
  ],
  [/^no video stream in ([\s\S]+)$/, "engine.noVideo", (m) => ({ path: m[1] })],
  [
    /^the sound on (pid 0x[0-9a-f]+|stream \d+) is declared in the cut and not one frame of it was written(?:: (\d+) frame\(s\) of it carry no length of their own, and the spacing of this track's timestamps could not be measured either|: the container's muxer turned away all (\d+) frame\(s\) of it as damaged|, and the kept ranges hold none of it)\. Leaving the track out of the cut is how to write the rest of it$/,
    "engine.soundNotWritten",
    (m) => ({
      track: trackSaid(m[1]),
      why: m[2]
        ? t("engine.soundNot.noLength", { n: m[2] })
        : m[3]
          ? t("engine.soundNot.refused", { n: m[3] })
          : t("engine.soundNot.none"),
    }),
  ],
  [
    /^segment (-?[\d.]+)-(-?[\d.]+): no pictures decoded$/,
    "engine.nothingDecoded",
    (m) => ({ a: m[1], b: m[2] }),
  ],
  [
    /^segment (-?[\d.]+)-(-?[\d.]+): no pictures decoded -- (\d+) packet\(s\) here are damaged and none of what is left is a picture this can re-encode$/,
    "engine.nothingDecodedDamaged",
    (m) => ({ a: m[1], b: m[2], n: m[3] }),
  ],
  // An .mp4 asked to hold MP3 of a rate MPEG-4 has no place for.
  [
    /^a (\.\w+) cannot carry mp3 sound at (\d+) Hz: it holds none under 16000 Hz\. A \.mkv or a \.mov holds it as it is, and --audio-codec aac writes it as AAC, which a \.\w+ holds$/,
    "engine.mp3Rate",
    (m) => ({ ext: m[1], hz: m[2] }),
  ],
  // The filled one first: the other would take "x; silence is in their
  // place" for the file's name.
  [
    /^note: (\d+) damaged frame\(s\) of the cut's sound were left out of ([\s\S]*); silence is in their place\.$/,
    "engine.damagedFilled",
    (m) => ({ n: m[1], path: m[2] }),
  ],
  [
    /^note: (\d+) damaged frame\(s\) of the cut's sound were left out of ([\s\S]*)\.$/,
    "engine.damagedLeft",
    (m) => ({ n: m[1], path: m[2] }),
  ],
  [
    /^note: the recording's pictures are shown rotated \((\d+°(?: \+ flip)?)\), and ([\s\S]*) has no way to say so: it shows them as they are stored, without the rotation\. Written as \.mp4, \.mov or \.mkv, the file keeps it\.$/,
    "engine.turnLost",
    (m) => ({ turn: m[1].replace(" + flip", t("engine.turnFlip")), path: m[2] }),
  ],
  [
    /^note: the sound starts (\d+\.\d+)s after the pictures, and no silence can be put before it in ([\s\S]*), so it runs that much early\. Written as \.wav, the file keeps the time\.$/,
    "engine.soundLateEarly",
    (m) => ({ secs: m[1], path: m[2] }),
  ],
  [
    /^note: the sound starts (\d+\.\d+)s after the pictures, and no silence can be put before it in ([\s\S]*): its first frame is stamped that late, which a player may skip\. Written as \.wav, the file keeps the time\.$/,
    "engine.soundLateStamped",
    (m) => ({ secs: m[1], path: m[2] }),
  ],
  [
    /^(?:"([\s\S]*)": )?note: the recording's pictures begin at ([\d:.]+), so the sound of range ([\d:.]+)-([\d:.]+) is written from there, as a cut with pictures has it; the sound before it is left out$/,
    "engine.soundAhead",
    (m) => ({
      lead: m[1] === undefined ? t("engine.soundAheadLead") : t("engine.picturesSpanLead", { clip: m[1] }),
      first: m[2],
    }),
  ],
  // What the system or libav answers with, bare or inside another line's {e}.
  ...Object.entries(SYS_SAID).map(([key, words]) => [
    new RegExp(`^(?:${words})${OS_ERROR}$`),
    `engine.sys.${key}`,
    () => ({}),
  ]),
  // The encoders and the sound device first: the last would take them for a
  // file's name.
  [/^(?:[\s\S]*: )?cannot open encoder: ([\s\S]*)$/, "engine.noEncoder", (m) => ({ e: m[1] })],
  [/^(?:[\s\S]*: )?no encoder for (\w+)$/, "engine.noEncoderFor", (m) => ({ codec: codecSaid(m[1]) })],
  [/^(?:[\s\S]*: )?cannot open audio encoder: ([\s\S]*)$/, "engine.noAudioEncoder", (m) => ({ e: m[1] })],
  [/^cannot open audio output for [^:]*: ([\s\S]*)$/, "engine.noAudioOut", (m) => ({ e: m[1] })],
  [/^cannot start audio output: ([\s\S]*)$/, "engine.noAudioOut", (m) => ({ e: m[1] })],
  [/^no audio output device$/, "engine.noAudioDevice", () => ({})],
  [/^the audio output stopped: ([\s\S]*)$/, "engine.audioStopped", (m) => ({ e: m[1] })],
  // The file's name once, where the line comes with it in front.
  [
    /^(?:([\s\S]+): (?=\1 is a pipe, ))?([\s\S]*) is a pipe, which can be read only once, [\s\S]*$/,
    "engine.pipe",
    (m) => ({ path: m[2] }),
  ],
  [/^seek failed(?:: ([\s\S]*))?$/, "engine.seekFailed", (m) => ({ because: cause(m[1]) })],
  // A file's whole path with no reason after it, whose name holds a colon.
  [
    /^cannot open ((?:\/|[A-Za-z]:|\\\\)(?![\s\S]*\.\w{2,5}: )[^\n]*: [^\n]*\.\w{2,5})$/,
    "engine.openingBare",
    (m) => ({ path: m[1] }),
  ],
  [/^cannot open ([\s\S]*): ([^:]*)$/, "engine.cannotOpen", (m) => ({ path: m[1], e: m[2] })],
  // Handed over with its causes (`{e:#}`): what was being written, then why.
  [
    /^(?:[\s\S]*: )?writing (?:picture \d|a repeated picture|sound |silence in a hole|the (?:last of the sound|sound before a pause)|what was held back)[\s\S]*: ([^:]*)$/,
    "engine.writeFailed",
    (m) => ({ e: m[1] }),
  ],
  [
    /^(?:[\s\S]*: )?the recording could not be read to the end \(([\s\S]*)\)$/,
    "engine.readFailed",
    (m) => ({ e: m[1] }),
  ],
  [
    /^([\s\S]*) is the recording being read \(([\s\S]*)\); writing there would destroy it\. Choose another name or folder$/,
    "engine.isTheRecording",
    (m) => ({ path: m[1], file: m[2] }),
  ],
  [
    /^([\s\S]*) is the image laid over a crossing; writing there would destroy it$/,
    "engine.isTheImage",
    (m) => ({ path: m[1] }),
  ],
  [/^nothing is kept: the ranges left hold no picture to write -- [\s\S]*$/, "engine.nothingKept", () => ({})],
  [
    /^the entry point at (-?[\d.]+)s was passed without being met, [\s\S]* further on, at (-?[\d.]+)s\. [\s\S]*$/,
    "engine.entryPassed",
    (m) => ({ at: m[1], found: m[2] }),
  ],
  [/^could not find the entry point at (-?[\d.]+)s$/, "engine.entryMissing", (m) => ({ at: m[1] })],
  [
    /^([\s\S]*): no pictures decoded between (-?[\d.]+) and (-?[\d.]+)$/,
    "engine.noPictures",
    (m) => ({ path: m[1], a: m[2], b: m[3] }),
  ],
  [
    /^([\s\S]*): (-?[\d.]+)-(-?[\d.]+) has no pictures that can be written into the file's own shape -- (\d+) packet\(s\) there are damaged$/,
    "engine.noPicturesDamaged",
    (m) => ({ path: m[1], a: m[2], b: m[3], n: m[4] }),
  ],
  // Why the pictures at the ends of a range cannot be written afresh, each
  // with the one way out: ends on key pictures.
  [
    /^this recording never states an advanced-profile sequence header, [\s\S]*$/,
    "engine.edges",
    () => ({ because: t("engine.edges.vc1") }),
  ],
  [
    /^the recording's picture rate was misread: [\s\S]* saying ([\d.]+) fps, where the recording's own header says ([\d.]+) fps, [\s\S]*$/,
    "engine.edges",
    (m) => ({ because: t("engine.edges.rate", { bad: m[1], good: m[2] }) }),
  ],
  [
    /^the pictures' format could not be read: they start long after the sound, [\s\S]*$/,
    "engine.edges",
    () => ({ because: t("engine.edges.late") }),
  ],
  [
    /^these pictures are QuickTime Animation in 256 colours or greys, [\s\S]*$/,
    "engine.edges",
    () => ({ because: t("engine.edges.qtrle") }),
  ],
  [
    /^this FFV1 recording's pictures are written against a configuration [\s\S]*$/,
    "engine.edges",
    () => ({ because: t("engine.edges.ffv1") }),
  ],
  [/^([\s\S]*) has no sound to write$/, "engine.noSound", (m) => ({ path: m[1] })],
  [/^nothing is kept, so there is no sound to write$/, "engine.noSoundRange", () => ({})],
  // The engine's way out of these three is a command-line option or a name
  // typed for the file; the window's is a control.
  [
    /^a (\.?\w+) cannot carry (\w+) (pictures|sound): it [\s\S]* greys out the ones that cannot hold a given recording$/,
    (m) => (m[3] === "sound" ? "engine.cannotCarrySound" : "engine.cannotCarry"),
    (m) => ({ ext: m[1], codec: m[2], what: t(`engine.why.${m[3]}`) }),
  ],
  [
    /^a (\.?\w+) cannot carry these (\w+) (pictures): [\s\S]* holds them as they are$/,
    "engine.cannotCarry",
    (m) => ({ ext: m[1], codec: m[2], what: t(`engine.why.${m[3]}`) }),
  ],
  [
    /^([\s\S]*) cannot hold (?:linear PCM \((\w+)\)|(\w+) sound)\. Name the file [\s\S]*$/,
    "engine.soundHold",
    (m) => ({ path: m[1], codec: codecSaid(m[2] || m[3]) }),
  ],
  [
    /^a transition cannot be made in (\w+) pictures: [\s\S]*$/,
    "engine.blendFormat",
    (m) => ({ format: m[1] }),
  ],
  [
    /^the image over the transition, ([\s\S]*): ([^:]*)$/,
    "engine.blendImage",
    (m) => ({ path: m[1], e: m[2] }),
  ],
  [
    /^([\s\S]*) has no picture in it to lay over the transition$/,
    "engine.blendNoPicture",
    (m) => ({ path: m[1] }),
  ],
  [/^([\s\S]*) could not be decoded into a picture$/, "engine.blendUndecoded", (m) => ({ path: m[1] })],
  [
    /^pictures cannot be written afresh into a palette \(PAL8\) master such as this one: [\s\S]*$/,
    "engine.paletteMaster",
    () => ({}),
  ],
  // A disc that would not open: the backend's line, with the engine's reason
  // in its brackets.
  [
    /^(?:ディスクを読めません|Cannot read the disc): ([\s\S]*?) \(((?:cannot open )?\1(?:: | is )[\s\S]*|(?:none of )?this (?:disc|image)[\s\S]*|[^()]*)\)$/,
    "engine.discRead",
    (m) => ({ path: m[1], e: discWhy(m[1], m[2]) }),
  ],
  [/^[\s\S]* is not a UDF image(?:: [\s\S]*)?$/, "engine.disc.notUdf", () => ({})],
  [/^[\s\S]*: no (?:BDMV or BDAV|VIDEO_TS) directory (?:here|on this image)$/, "engine.disc.noVideo", () => ({})],
  [/^[\s\S]*: no playable playlist on this disc$/, "engine.disc.noPlaylist", () => ({})],
  [/^[\s\S]*: no playable title on this disc$/, "engine.disc.noTitle", () => ({})],
  [/^none of this disc's titles is laid out in one piece [\s\S]*$/, "engine.disc.notOnePiece", () => ({})],
  // A division refused (divide.rs), in the box it was asked for in.
  [/^there is nothing left to divide$/, "engine.divide.nothing", () => ({})],
  [/^divide into at least two parts$/, "engine.divide.least", () => ({})],
  [/^divide into at most (\d+) parts$/, "engine.divide.most", (m) => ({ n: m[1] })],
  [/^(\d+) parts would be less than a frame each$/, "engine.divide.frame", (m) => ({ n: m[1] })],
  [/^a part must be at least a second long$/, "engine.divide.second", () => ({})],
  [/^parts of that length would be more than (\d+)$/, "engine.divide.lengthMany", (m) => ({ n: m[1] })],
  [/^how much the recording weighs is not known$/, "engine.divide.weight", () => ({})],
  [/^a part of that size would be less than a second long$/, "engine.divide.sizeSmall", () => ({})],
  [/^parts of that size would be more than (\d+)$/, "engine.divide.sizeMany", (m) => ({ n: m[1] })],
  // The disc of recordings (bdav.rs) and its image (udfw.rs).
  [
    /^recording (\d+) could not be indexed; it and any after it were taken off the disc(?:: ([\s\S]*))?$/,
    "engine.bdav.notIndexed",
    (m) => ({ clip: m[1], because: cause(m[2]) }),
  ],
  [
    /^reserving recording (\d+)(?:: ([\s\S]*))?$/,
    "engine.bdav.reserving",
    (m) => ({ clip: m[1], because: cause(m[2]) }),
  ],
  [/^([\s\S]*) has no recording numbers left$/, "engine.bdav.full", (m) => ({ path: m[1] })],
  [
    /^(?:[\s\S]*: )?the stream is faster than a Blu-ray recording is written \(48 Mbit\/s\): [\s\S]* to fit$/,
    "engine.bdav.fast",
    () => ({}),
  ],
  [
    /^([\s\S]*) is kept: recording (\d+) in it has no index yet -- another run may still be writing it$/,
    "engine.bdav.kept",
    (m) => ({ path: m[1], why: t("engine.bdav.keptOpen", { clip: m[2] }) }),
  ],
  [
    /^([\s\S]*) is kept: (\d+) file\(s\) in it are not in the image, ([\s\S]*) among them$/,
    "engine.bdav.kept",
    (m) => ({ path: m[1], why: t("engine.bdav.keptOut", { n: m[2], file: m[3] }) }),
  ],
  [
    /^([\s\S]*) is kept: its image could not be read(?:: ([\s\S]*))?$/,
    "engine.bdav.kept",
    (m) => ({ path: m[1], why: t("engine.bdav.keptUnread", { because: cause(m[2]) }) }),
  ],
  [
    /^([\s\S]*) is kept: ([\s\S]*) in it is not in ([\s\S]*) as it is now -- another run may have written to the disc while the image was being made$/,
    "engine.bdav.kept",
    (m) => ({ path: m[1], why: t("engine.bdav.keptChanged", { file: m[2], image: m[3] }) }),
  ],
  [
    /^([\s\S]*): the image would be inside ([\s\S]*), the folder it is made of$/,
    "engine.image.inside",
    (m) => ({ path: m[1], from: m[2] }),
  ],
  [
    /^([\s\S]*) is already there and (?:cannot be read \(([\s\S]*)\)|(is not an image of a disc of recordings)|holds ([\s\S]*), which the disc in ([\s\S]*) does not have as it is now): written over, it would be lost\. Move it away, or write the disc into another folder$/,
    "engine.image.there",
    (m) => ({
      path: m[1],
      why: m[3]
        ? t("engine.image.other")
        : m[4]
          ? t("engine.image.holds", { file: m[4], dir: m[5] })
          : t("engine.image.unread", { e: m[2] }),
    }),
  ],
  [
    /^([\s\S]*): another run (?:made an image of this disc there while|is writing an image of this disc there now;) [\s\S]* once it has finished$/,
    "engine.image.another",
    (m) => ({ path: m[1] }),
  ],
  [
    /^([\s\S]*): there is (?:nothing|no BDAV folder) here to put on a disc$/,
    "engine.image.nothing",
    (m) => ({ path: m[1] }),
  ],
  [
    /^this is more than a dual-layer BD-RE holds, so it cannot be written as an overwritable disc$/,
    "engine.image.tooBig",
    () => ({}),
  ],
  [
    /^a frame is saved as \.png, \.jpg or \.bmp, not ([\s\S]*)$/,
    "engine.stillKind",
    (m) => ({ path: m[1] }),
  ],
  [/^no picture at (-?[\d.]+)s(?: in [\s\S]*)?$/, "engine.noPictureAt", (m) => ({ at: m[1] })],
  [/^another recording was opened in the meantime$/, "engine.anotherOpened", () => ({})],
  [/^the batch queue is busy; try again$/, "engine.queueBusy", () => ({})],
  [/^the batch queue does not answer$/, "engine.queueAway", () => ({})],
  [/^nothing to write: the list is empty$/, "engine.listEmpty", () => ({})],
  // Sound written on its own under a name typed by hand (sound.rs).
  [
    /^([\s\S]*) cannot carry (\w+) sound: a transport stream would declare it as private data, [\s\S]*$/,
    "engine.tsPrivate",
    (m) => ({ path: m[1], codec: codecSaid(m[2]) }),
  ],
  [/^([\s\S]*): TrueHD sound on its own goes into a \.mka [\s\S]*$/, "engine.truehdAlone", (m) => ({ path: m[1] })],
  [
    /^([\s\S]*): (\w+) sound written into a \.([\w,]+) cannot be read back\. Name the file (\.\w+) or \.mka, [\s\S]*$/,
    "engine.soundUnread",
    (m) => ({ path: m[1], codec: codecSaid(m[2]), kind: m[3], name: m[4] }),
  ],
  [
    /^([\s\S]*) would be over 4 GB, which an AIFF file cannot state\. [\s\S]*$/,
    "engine.aiffBig",
    (m) => ({ path: m[1] }),
  ],
  [
    /^writing AV1 MP4 with one configuration after full-video fallback(?:: ([\s\S]*))?$/,
    "engine.av1Rewrite",
    (m) => ({ because: cause(m[1]) }),
  ],
  [/^(?:[\s\S]*: )?cannot write VC-1 for this recording: ([\s\S]*)$/, "engine.noVc1", (m) => ({ e: m[1] })],
  [
    /^the cut's sound could not be declared as what it is, so it would play silent: ([\s\S]*)$/,
    "engine.soundUndeclared",
    (m) => ({ e: m[1] }),
  ],
  [
    /^stamping ([\s\S]+?\.m2ts)(?:: (?:reading the stream back: )?([\s\S]*))?$/,
    "engine.stamping",
    (m) => ({ path: m[1], because: cause(m[2]) }),
  ],
  [
    /^opening ([\s\S]+?) to stamp its arrival times(?:: ([\s\S]*))?$/,
    "engine.stamping",
    (m) => ({ path: m[1], because: cause(m[2]) }),
  ],
  // The check's reading of the file just written.
  [
    /^reading ((?:\/|[A-Za-z]:|\\\\)[\s\S]+?) back(?:: ([\s\S]*))?$/,
    "engine.reading",
    (m) => ({ path: m[1], because: cause(m[2]) }),
  ],
  // What was being done to which file, with the system's reason or without.
  // Last of all, so that a sentence with more to say has said it. A reason is
  // one that ends as the system's do: a name may hold a colon too.
  [/^making ([\s\S]+?)(?:: ([^:]*\(os error \d+\)))?$/, "engine.making", (m) => ({ path: m[1], because: cause(m[2]) })],
  [
    new RegExp(
      `^(?:cannot write|writing(?! (?:picture \\d|a repeated picture|sound |silence in a hole|the (?:last of the sound|sound before a pause)|what was held back))) (?:the (?:index|playlist|arrival times) of )?([\\s\\S]+?)(?:: (${REASON}))?$`,
    ),
    "engine.writing",
    (m) => ({ path: m[1], because: cause(m[2]) }),
  ],
  [
    new RegExp(
      `^(?:cannot read|reading|opening) (\\/[\\s\\S]+?|[A-Za-z]:[\\s\\S]+?|\\\\\\\\[\\s\\S]+?)(?:: (${REASON}))?$`,
    ),
    "engine.reading",
    (m) => ({ path: m[1], because: cause(m[2]) }),
  ],
  [/^removing ([\s\S]+?)(?:: ([^:]*\(os error \d+\)))?$/, "engine.removing", (m) => ({ path: m[1], because: cause(m[2]) })],
  [/^cannot open (\/[\s\S]*|[A-Za-z]:[\s\S]*|\\\\[\s\S]*)$/, "engine.openingBare", (m) => ({ path: m[1] })],
  [
    new RegExp(`^([\\s\\S]+): ((?:${Object.values(SYS_SAID).join("|")})${OS_ERROR})$`),
    "engine.fileFailed",
    (m) => ({ path: m[1], e: m[2] }),
  ],
  // A line the backend said in Japanese already, with the system's own words
  // in its brackets: the last ones on the line, and numbered, as a file may
  // be called 「アニメ (File exists)」.
  [
    new RegExp(
      `^(?=[^\\n]*[ぁ-んァ-ヶ])([^\\n]*?)(?: ?\\(|（)((?:${Object.values(SYS_SAID).join("|")}) \\(os error \\d+\\))(?:\\)|）)(?![^\\n]*\\(os error )([\\s\\S]*)$`,
    ),
    "engine.bracketed",
    (m) => ({ head: m[1], e: m[2], tail: m[3] }),
  ],
];

/// Why the disc at `path` would not open, for the brackets after its name:
/// less that name where the reason begins with it again. A read that failed
/// is said as that, and not as an image of another kind.
function discWhy(path, why) {
  const open = `cannot open ${path}: `;
  if (why.startsWith(open)) return why.slice(open.length);
  const read = `${path} is not a UDF image: `;
  if (why.startsWith(read) && /\(os error \d+\)$/.test(why)) return why.slice(read.length);
  const said = engineSays(why);
  return said === why && why.startsWith(`${path}: `) ? why.slice(path.length + 2) : said;
}

/// `text` in the language in force where it is one of `ENGINE`, and as it
/// came otherwise.
export function engineSays(text) {
  const s = String(text ?? "");
  for (const [re, key, vars] of ENGINE) {
    const m = re.exec(s);
    if (m) return t(typeof key === "function" ? key(m) : key, vars(m));
  }
  return s;
}

/// Everything the two documents say for themselves.
///
/// `data-i18n` is the element's text, `data-i18n-html` its markup (for the
/// two or three lines that carry a `<br>` or a `<b>`), `data-i18n-title` its
/// tooltip, `data-i18n-aria` the name a screen reader gives it and
/// `data-i18n-ph` an input's placeholder. An element may carry more than one
/// of them; a button with a tooltip carries two.
export function applyStatic(root = document) {
  for (const node of root.querySelectorAll("[data-i18n]")) {
    node.textContent = t(node.dataset.i18n);
  }
  for (const node of root.querySelectorAll("[data-i18n-html]")) {
    node.innerHTML = t(node.dataset.i18nHtml);
  }
  for (const node of root.querySelectorAll("[data-i18n-title]")) {
    node.title = t(node.dataset.i18nTitle);
  }
  for (const node of root.querySelectorAll("[data-i18n-aria]")) {
    node.setAttribute("aria-label", t(node.dataset.i18nAria));
  }
  for (const node of root.querySelectorAll("[data-i18n-ph]")) {
    node.placeholder = t(node.dataset.i18nPh);
  }
}

/// Told whenever the language changes, so that whatever a window has drawn
/// out of `t` can be drawn again. The static markup is not their business --
/// `applyStatic` has already run by the time these are called.
const listeners = [];
export const onLangChange = (fn) => listeners.push(fn);

/// Put a language in force. `which` is a language or `"auto"`; `remember`
/// says whether this is the user's choice or merely this window catching up
/// with it.
export function setLang(which, remember = true) {
  const next = which === "auto" ? fromNavigator() || FALLBACK : which;
  if (remember) {
    try {
      localStorage.setItem(PREF_KEY, which);
    } catch {
      // A store that will not take it still leaves this session in the
      // language asked for, which is the half of it that was visible.
    }
  }
  if (next === lang) return false;
  lang = next;
  applyStatic();
  for (const fn of listeners) fn(lang);
  return true;
}

/// Tell the backend, whose own messages -- the ones that come back as errors
/// and as the phases under a progress bar -- are written on that side.
///
/// Awaited by the callers that have something to start afterwards: a pass
/// that began before this landed would report its phases in the language the
/// backend had guessed rather than the one in force.
export async function tellBackend(invoke) {
  if (!invoke) return;
  try {
    await invoke("set_lang", { lang });
  } catch (e) {
    // An older backend without the command. The frontend is still in the
    // right language; only the backend's own sentences are not.
    void e;
  }
}

/// Ask the backend what the machine is set to, and follow it if it disagrees.
///
/// The webview's `navigator.language` is the answer used to paint the first
/// frame because it is there synchronously, but it is not the same answer on
/// every platform -- WebKitGTK's comes from the process locale, WebView2's
/// from the browser's preferred languages, and the two need not agree with
/// what the desktop is actually set to. So the backend, which can read the
/// environment directly, gets the last word -- and only ever while the
/// preference is "auto", because a user who chose a language did not ask the
/// machine's opinion.
export async function confirmWithOs(invoke) {
  if (!invoke || preference() !== "auto") return false;
  let locale;
  try {
    locale = await invoke("os_locale");
  } catch {
    return false;
  }
  const said = langOf(locale);
  if (!said || said === lang) return false;
  return setLang(said, false);
}
