# ACE Music HTTP API

[English](../../../../../../skills/acemusic/references/http-api.md) · [简体中文](../../../../zh/skills/acemusic/references/http-api.md) · 日本語 · [한국어](../../../../ko/skills/acemusic/references/http-api.md)

Web ページと `acemusic` コマンドは、このサービス（`acemusic serve`、デフォルトは `http://127.0.0.1:23765`）を使用します。このページでは、すべてのリクエストを簡潔な表にまとめています。[docs/API.md](../../../docs/API.md) では、同じ API を使用例とともに説明しています。特に記載がない限り、リクエストとレスポンスは JSON です。エラーレスポンスは `{"error": "message"}` という形式で、ステータスは 400（不正なリクエスト、または POST で指定した曲が不明）、404（GET で指定した曲が不明）、409（SheetSage2 が未インストール）、502（SheetSage2 の処理に失敗）、503（モデルを読み込み中）のいずれかです。

<a id="contents"></a>

## 目次

- [サービス](#service)
- [曲](#songs)
- [曲の進捗を取得する](#following-a-song)
- [ライブラリ](#library)
- [カバー](#covers)

<a id="service"></a>

## サービス

| リクエスト | レスポンス |
| --- | --- |
| `GET /api/info` | `readiness`（`warming`、`ready`、`failed`）、`busy`、`current`（生成中の最初の曲の ID）、`running`（生成中のすべての曲の ID）、`queued`（ID）、`lm_backend`、`flash_precision`、`audio_backend`、`audio_device`、`sampling_defaults` |
| `GET /api/startup` | `models`（名前・パス・バックエンドごとの最新のローダー状態）、`models_root`、`warmup`（コンポーネントごとのワーカーの累積処理秒数と状態）、`hardware`（デバイス・プラットフォーム、各 GPU のメモリの種類と総容量・利用可能容量のバイト数。null のフィールドは情報を取得できなかった項目です。Apple の利用可能メモリは、起動時に取得した推定値です）、`readiness`、`seconds`（報告された読み込みとウォームアップの所要時間。準備完了時に確定します）。モデルの状態には `name`、`path`、`backend`、`status`（`loading`、`loaded`、`failed`）、完了時に測定した `seconds`、失敗時の `error` が含まれます。空のリストは、ローダーの測定値がまだ届いていないことを示します。 |
| `GET /api/service/config` | 読み取り専用の起動オプション（文字列値）、解決済みのモデル・オーディオディレクトリ、実行環境で利用可能なバックエンド・デバイス・精度です。サービスを再利用する際に、明示的に指定した `service start` オプションを確認するために使用します。省略されている値は確認できません。 |
| `POST /api/shutdown` `{}` | サービスの正常終了を要求します（202、`{"shutting_down":true}`）。新しい生成リクエストの受け付けを停止し、Ctrl-C と同じく、実行プロセスとワーカーのクリーンアップを行います。リクエストの受理は、終了の完了を意味しません。その後の設定の書き込みは拒否されるため、設定の書き込みによって終了処理が再起動に変わることはありません。 |
| `GET /api/models/installed` | 使用中のモデルフォルダーをローカルで確認します。`flash`、`step10`、`yue2` は利用の可否を示し、`step15` はインストール済みの `[LM, DiT, VAE]` の組み合わせを返します。 |
| `GET /api/settings` | `models`、`audio`：使用中のフォルダーです。 |
| `POST /api/settings` `{"models": DIR, "audio": DIR, "launch": {...}}` | フォルダーを保存し、そのフォルダーを使ってサービスを再起動します（202）。`launch` は省略可能で、省略すると保存済みの起動設定を維持します。GPU に合わせて選ばれた構成を使う場合は `{"mode": "auto"}`、手動で指定する場合は `{"mode": "manual", ...}` に `precision`、`staged`、`low_vram`、`split_vocab`、`decoder_half` の任意の項目を追加します。不明なフィールドや型が正しくない値は拒否されます。`GET /api/launch` で推奨構成と実際に適用された構成を確認できます。 |
| `GET /api/desktop` | `close_to_tray`：デスクトップウィンドウを閉じたときの動作です。 |
| `POST /api/desktop` `{"close_to_tray": BOOL}` | 設定ファイルに保存します。サービスは再起動しません。 |
| `POST /api/model/initialize` `{"weight_bits": 4 \| 8 \| 16}` | 言語モデルを別の精度で再読み込みします（MLX バックエンドのみ、202）。 |

<a id="performance-profile"></a>

## パフォーマンスプロファイル

ローカルサービスが同時に実行できるベンチマークは 1 つです。新しく実行するには、曲の生成キューが空である必要があります。プロファイリング専用に起動したサービスは、次にクライアントから生成の要求が来るまで、通常のモデル読み込みを保留します。

| リクエスト | 結果 |
| --- | --- |
| GET /api/profile/options | ローカルで利用可能なデバイス、バックエンド、インストール済みの精度、サポートする同時実行数、選択可能な 10 個のサンプルです。`defaults` は、あらかじめ選択されている 4 個のサンプル ID を示します。`unavailable` は、起動できない各バックエンドと、そのバックエンドが返した理由（重みファイルやパッケージの不足）を対応付けます。これにより、利用可能なデバイスがない場合でも、クライアントは何をインストールすればよいかを案内できます。`python` と `packages` は、ルートの動作確認に使用したインタープリターと、その環境の MLX、PyTorch、vLLM のバージョンを示します。 |
| POST /api/profile に {"selection": {...}} を指定 | カタログ内のデバイス ID を 1 つ指定し、選択した `samples`、`bits`、`modes`、`concurrency` の配列を使って実行します。チェックを入れた組み合わせだけを測定します。 |
| POST /api/profile に {} を指定すると 4 曲、{"full":true} を指定すると構成の組み合わせ全体を測定 | HTTP 202 とともに、レポート ID と、このリクエストによって新たに実行が作成されたかどうかを示す真偽値を返します。 |
| GET /api/profile | 最新のレポートです。初回実行前は JSON の null を返します。 |
| GET /api/profile?id=ID | 曲ごとの所要時間を含む、指定したレポートです。compact=1 を追加すると進捗をポーリングできます。compare=ID を追加すると、保存済みレポートに対する RTF、ステージごとの tok/s、メモリ使用量のピークの変化を確認できます。 |
| GET /api/profile/history | ID、日付、バージョン、最終状態を、新しい順に返します。 |
| GET /api/profile?id=reference | 同梱されている M5 Max の測定結果です。7 構成について、それぞれ 10 曲のリファレンス曲を測定しています。 |
| GET /api/profile/report.md?id=ID | 構成ごと・曲ごとの結果をまとめた Markdown レポートをダウンロードします。`reference` とローカルのレポート ID を指定できます。 |
| POST /api/profile/stop の id フィールドにレポート ID を指定 | 該当する実行を安全な時点で停止し、測定値を保持します。 |
| POST /api/model/wake に空の JSON オブジェクトを指定 | readiness が cold の場合に、通常のモデルのウォームアップを開始します。 |

サンプル数では、実際に試行した件数と、未対応やスキップしたセルも含めて処理が済んだ件数を区別します。各デフォルト構成では、選択したバックエンドで固定の 4 曲を使用します。保存済みのリファレンスでは 10 曲を使用します。レポートには、ステージごとのトークン数、測定した時間区間、集計した処理速度、オーディオとメモリの数値、スキップや失敗の理由が含まれます。測定値がない項目は null です。推奨構成の選定や過去の速度との比較に使用できるのは、すべての処理が正常に完了した行だけです。

<a id="songs"></a>

## 曲

`POST /api/sessions` は曲の生成を開始し、`{"id", "status", "options", "song", "batch"}` を返します。別の曲を生成中の場合は待機します。フィールドは次のとおりです（必須は `caption` のみ）。

| フィールド | 意味 |
| --- | --- |
| `caption` | 説明です。スタイル、楽器、雰囲気、歌声、テンポを指定します。 |
| `lyrics` | セクションタグ付きの歌詞です。インストゥルメンタルの場合は空にします。 |
| `duration`, `max_duration` | 秒単位で、最小値は 0.08 です。600 を超える値は 600 として扱います。`max_duration` が短い場合は、`duration` もその値に制限されます。 |
| `seed` | 整数です。省略した場合や負の値を指定した場合は、ランダムに選びます。 |
| `abc` | `true`：音楽を生成する前に楽譜を作成します。 |
| `music` | `false`：楽譜のみを生成します。 |
| `score` | Flash と YuE2 用の ABC 楽譜。Flash はテンポ、調、拍子を計画に反映します |
| `reference_id` | ACE-Step 1.5 専用。音声のある完成済みの曲の完全な ID |
| `bpm`, `keyscale`, `timesignature` | 計画内の値を置き換えます（`keyscale` は `B♭ major` など、`timesignature` は 1 小節あたりの拍数です）。 |
| `streaming` | `false`：最後に一度だけオーディオをレンダリングします。 |
| `batch` | 生成する曲数です。シードは `seed`、`seed+1`、… となります。 |
| `concurrency` | 1–4：キュー内の新しい曲を同時に生成できる数です（言語モデルがまとめてデコードします）。デフォルトは 1 で、1 曲ずつ順番に生成します。 |
| `workspace` | ライブラリのワークスペース ID です。 |
| `sampler`, `steps`, `cfg_scale`, `redo`, `score_batch` | DiT と表示の設定です。デフォルトは評価済みの設定の組み合わせです。 |
| `sampling` | ステージごとの言語モデルのサンプリング設定です。例：`{"music": {"temperature": 1.0, "top_k": 100}}`（ステージは `plan`、`abc`、`music`）。デフォルト値は `/api/info` にあります。 |

| リクエスト | レスポンス |
| --- | --- |
| `GET /api/sessions/{id}` | `{"id", "status", "options", "song": {"title", "rating", "workspace", "cover"}}` |
| `GET /api/sessions/{id}/flac`, `/mp3`, `/wav` | ラウドネスを −16 LUFS にそろえた、48 kHz ステレオのオーディオファイルです。 `?acr=1` を付けると音量調整前に適応型子音再構成を試せます。元の録音や再生音は変わりません。 |
| `GET /api/sessions/{id}/pcm?start=S&end=E` | S から E までの生サンプルです（最大 32 s）。float32 のリトルエンディアンで、ステレオのインターリーブ形式です。 |
| `POST /api/sessions/{id}/pause`, `/stop`, `/resume` `{}` | 曲の新しい状態です。 |
| `POST /api/sessions/{id}/retake` `{"seconds": S, "seed": N}` | 冒頭 S 秒を保持した新しい曲です。 |
| `POST /api/sessions/{id}/retake` `{"abc_prefix": TEXT, "seed": N}` | 指定した楽譜の冒頭の小節を保持した新しい曲です。 |
| `POST /api/sessions/{id}/song` `{"title", "rating", "workspace"}` | ライブラリの登録情報を変更します。アップロードした曲では `caption` と `lyrics` も変更できます。 |
| `GET`/`POST /api/sessions/{id}/cover` | ジャケット画像です。画像のバイト列を POST すると置き換えられます。 |

曲の `status` は、`created`、`queued`、`running`、`pausing`、`paused`、`stopped`、`complete`、`failed` のいずれかです。

<a id="following-a-song"></a>

## 曲の進捗を取得する

`GET /api/sessions/{id}/events?since=N` は `{"events": [...], "status"}` を返します。イベント番号 N から最大 256 件を取得します。取得済みの件数を使ってポーリングしてください。各イベントには `event`、`seq`、`elapsed`（曲の生成開始からの経過秒数）に加えて、次のフィールドが含まれます。

| `event` | フィールド |
| --- | --- |
| `status` | `status` |
| `metadata` | `metadata`：計画（`bpm`、`keyscale`、`timesignature`、`duration`、`caption`、`language`）です。 |
| `abc`, `abc_final` | `text`：それまでに生成した楽譜、または完成した楽譜です。 |
| `lm_progress` | `stage`（`plan`、`abc`、`music`）、`tokens`、`seconds`：現在のサンプリング処理で新たに生成した出力 ID の累積数と、実際の経過時間です。処理の開始時、トークンの生成中は最大で毎秒 2 回、一時停止時に送信されます。 |
| `stage_end` | `stage`（`plan`、`abc`、`music`）、`reason`、`seconds`、`tokens`：完了したサンプリング処理の情報です。指定された楽譜や古い記録では、`tokens` が省略される場合があります。 |
| `audio` | `start`、`end`：新しく利用可能になった 48 kHz のサンプル範囲です。 |
| `dit`, `decoder` | 処理が完了した DiT またはオーディオデコーダーのウィンドウです。`start` と `end` はフレーム単位（毎秒 25 フレーム）、`seconds` はそのウィンドウの処理時間です。デコーダーの時間には、最初の断片に対する処理も含まれます。 |
| `first_pcm` | `elapsed`：最初の新しいオーディオが利用可能になった時点です。 |
| `warning`, `error` | `message` |

イベントには `elapsed` が含まれます。これは Web と CLI のタイムラインが使用する、エンジンでの経過時間です。時間とトークン数のフィールドは観測値であり、サンプリングやタスクの状態には影響しません。進捗のトークン数は、そのサンプリング処理の前回の値を置き換えます。連続して届く `lm_progress` パケットの値を合計しないでください。ステージ全体の速度を求めるには、完了した各サンプリング処理のトークン数と秒数を合計し、実行中の処理がある場合は、その最新のスナップショットだけを加えます。再開時に保持された冒頭部分は、新しく生成した数には含まれません。

<a id="library"></a>

## ライブラリ

| リクエスト | レスポンス |
| --- | --- |
| `GET /api/sessions?q=&offset=&workspace=&playlist=&sort=newest` | `{"sessions": [20 rows], "more"}`。各行には `id`、`title`、`caption`、`status`、`seconds`、`updated`、`seed`、`rating`、`workspace` が含まれます。 `source=1` を付けると各行に `source` が追加されます。アップロードした音声ではファイル名を含まない `{"upload": true}`、生成曲では `model` と記録済みの `step_lm`、`step_dit`、`step_vae` が返ります。 |
| `POST /api/library/upload`（本文：オーディオファイル、ヘッダー：`X-Filename`、`X-Workspace`、URL エンコード） | オーディオのみの新しい曲です。タイトル、説明、歌詞はファイルのタグから取得します。 |
| `GET /api/library` | ワークスペースとプレイリストです。 |
| `POST /api/library` `{"action": …}` | `create_workspace` / `create_playlist` `{name}`、`rename_…` `{id, name}`、`delete_…` `{id}`、`add_song` / `remove_song` `{id, song}` |
| `POST /api/library` `{"action":"delete_song","id":…}` | 曲とライブラリ内のファイルを完全に削除し、すべてのプレイリストからも削除します。生成の終了または一時停止を待ってから実行してください。 |
| `GET /examples.json` | 200 件のプロンプト例です。`id`、`language`、`family`、`style`、`caption`、`lyrics` が含まれます。 |
| `GET /api/prompts` | `{"prompts": [...]}`：保存済みのプロンプトを新しい順に返します。各プロンプトには `id`（`m…`）、`name`、`caption`、`lyrics`、`language`、`style`、`created` が含まれます。 |
| `POST /api/prompts` `{"action": …}` | `save` `{caption, lyrics, name, language, style}`（同じ説明と歌詞が保存済みの場合は、そのプロンプトを返します）、`update` `{id, …fields}`、`delete` `{id}` |

<a id="covers"></a>

## カバー

| リクエスト | レスポンス |
| --- | --- |
| `POST /api/sessions/{id}/score` `{}` | `{"abc", "source", "seconds"}`：曲自体の楽譜（`source: "song"`）、または SheetSage2 が作成した楽譜（`"sheetsage2"`、曲とともに保存）です。SheetSage2 が未インストールの場合は 409 `{"install": true}` を返します。 |
| `GET /api/cover` | SheetSage2 の情報です。`ready`、`folder`、`device`、`error` を返します。 |
| `POST /api/cover/setup` `{"folder": DIR}` | SheetSage2 のフォルダー（`SheetSage2/`、`MERT-v2-FullSong/`、`.venv/`）を確認し、正常に動作する場合に保存します。 |

まず `GET /api/info` を確認します。`POST /api/sessions` で ACE-Step 1.5 は `reference_id` を使い、`score` と `abc` を省略します。長さは録音から取得します。Flash と YuE2 は `score` と `duration` を使います。YuE2 は最大 360 秒の整数です。ACE-Step 1.0 はカバーに対応していません。
