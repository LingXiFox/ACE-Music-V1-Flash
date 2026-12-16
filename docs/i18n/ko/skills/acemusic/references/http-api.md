# ACE Music HTTP API

[English](../../../../../../skills/acemusic/references/http-api.md) · [简体中文](../../../../zh/skills/acemusic/references/http-api.md) · [日本語](../../../../ja/skills/acemusic/references/http-api.md) · 한국어

서비스(`acemusic serve`, 기본 주소 `http://127.0.0.1:23765`)는 웹 페이지와 `acemusic` 명령이 공통으로 사용합니다. 이 페이지는 모든 요청을 간략한 표로 정리한 문서입니다. [docs/API.md](../../../docs/API.md)에는 같은 API를 예시와 함께 설명합니다. 별도 설명이 없으면 요청과 응답은 JSON 형식입니다. 오류 응답은 `{"error": "message"}` 형식이며, 상태 코드는 400(잘못된 요청 또는 POST에서 알 수 없는 곡), 404(GET에서 알 수 없는 곡), 409(SheetSage2 미설치), 502(SheetSage2 실행 실패), 503(모델 로드 중) 중 하나입니다.

<a id="contents"></a>

## 목차

- [서비스](#service)
- [곡](#songs)
- [곡 진행 상황 확인](#following-a-song)
- [라이브러리](#library)
- [커버](#covers)

<a id="service"></a>

## 서비스

| 요청 | 응답 |
| --- | --- |
| `GET /api/info` | `readiness` (`warming`, `ready`, `failed`), `busy`, `current`(생성 중인 첫 번째 곡의 ID), `running`(생성 중인 모든 곡의 ID), `queued`(ID), `lm_backend`, `flash_precision`, `audio_backend`, `audio_device`, `sampling_defaults` |
| `GET /api/startup` | `models`(이름/경로/백엔드별 최신 로더 상태), `models_root`, `warmup`(구성 요소별 워커 누적 실행 시간(초)과 상태), `hardware`(장치/플랫폼, GPU별 메모리 종류와 전체/사용 가능한 바이트 수. null 필드는 정보를 얻을 수 없다는 뜻이며, Apple의 사용 가능한 메모리는 시작 시 측정한 추정치입니다), `readiness`, `seconds`(보고된 로드 및 예열 소요 시간으로, 준비가 완료되면 최종 값이 됩니다). 모델 상태에는 `name`, `path`, `backend`, `status` (`loading`, `loaded`, `failed`)가 포함되며, 완료 시 측정한 `seconds`, 실패 시 `error`가 포함됩니다. 목록이 비어 있으면 아직 로더 측정값이 도착하지 않은 상태입니다. |
| `GET /api/service/config` | 읽기 전용 실행 옵션(문자열 값), 최종 확정된 모델/오디오 디렉터리, 사용 가능한 런타임 백엔드/장치/정밀도입니다. 기존 서비스를 재사용할 때 명시적으로 지정한 `service start` 옵션을 확인하는 데 사용합니다. 응답에서 생략된 값은 확인할 수 없습니다. |
| `POST /api/shutdown` `{}` | 서비스의 정상 종료를 요청합니다(202, `{"shutting_down":true}`). 새 생성 요청의 접수를 중지하고 Ctrl-C와 같은 실행기/워커 정리 작업을 수행합니다. 요청이 수락되어도 종료가 완료된 것은 아닙니다. 이후 설정 저장 요청은 거부하여 종료 과정이 재시작으로 바뀌지 않도록 합니다. |
| `GET /api/models/installed` | 현재 모델 폴더를 로컬에서 확인합니다. `flash`, `step10`, `yue2`는 사용 가능 여부를 나타냅니다. `step15`는 설치된 `[LM, DiT, VAE]` 조합을 반환합니다. |
| `GET /api/settings` | `models`, `audio`: 사용 중인 폴더 |
| `POST /api/settings` `{"models": DIR, "audio": DIR, "launch": {...}}` | 폴더를 저장하고 해당 폴더를 사용하도록 서비스를 재시작합니다(202). `launch`는 선택 사항이며, 생략하면 저장된 실행 설정을 유지합니다. GPU에 맞춰 선택한 구성을 사용하려면 `{"mode": "auto"}`를, 직접 설정하려면 `{"mode": "manual", ...}`에 `precision`, `staged`, `low_vram`, `split_vocab`, `decoder_half` 중 필요한 필드를 지정합니다. 알 수 없는 필드나 잘못된 자료형은 거부합니다. `GET /api/launch`는 권장 구성과 실제 적용된 구성을 반환합니다. |
| `GET /api/desktop` | `close_to_tray`: 데스크톱 창을 닫을 때의 동작 |
| `POST /api/desktop` `{"close_to_tray": BOOL}` | 설정 파일에 저장합니다. 서비스는 재시작하지 않습니다. |
| `POST /api/model/initialize` `{"weight_bits": 4 \| 8 \| 16}` | 다른 정밀도로 언어 모델을 다시 로드합니다(MLX 백엔드만 지원, 202). |

<a id="performance-profile"></a>

## 성능 프로필

로컬 서비스는 한 번에 하나의 벤치마크를 관리합니다. 새 벤치마크를 실행하려면 곡 대기열에서 처리 중이거나 대기 중인 작업이 없어야 합니다. 프로파일링 전용으로 시작한 서비스는 다음에 생성 클라이언트가 요청할 때까지 일반 모델 로드를 미룹니다.

| 요청 | 결과 |
| --- | --- |
| GET /api/profile/options | 로컬에서 사용 가능한 장치와 백엔드, 설치된 정밀도, 지원하는 동시 실행 수, 선택 가능한 샘플 열 개입니다. `defaults`는 미리 선택된 샘플 ID 네 개를 나열합니다. `unavailable`은 시작할 수 없는 각 백엔드에 대해 해당 백엔드가 보고한 사유(가중치 파일 누락, 패키지 미설치)를 담습니다. 따라서 제공할 장치가 없는 클라이언트도 무엇을 설치해야 하는지 안내할 수 있습니다. `python`과 `packages`는 이 API 경로들을 확인할 때 사용한 인터프리터와 여기에 설치된 MLX, PyTorch, vLLM 버전을 나타냅니다. |
| POST /api/profile에 {"selection": {...}} 전달 | 목록에 있는 장치 ID 하나를 대상으로 선택한 `samples`, `bits`, `modes`, `concurrency` 배열을 사용해 실행합니다. 확인된 조합만 측정합니다. |
| POST /api/profile에 {}를 전달하면 네 곡, {"full":true}를 전달하면 구성 조합 전체 실행 | 보고서 ID와 이 요청이 새 실행을 만들었는지 나타내는 불리언 값을 담은 HTTP 202 |
| GET /api/profile | 최신 보고서입니다. 첫 실행 전에는 JSON null을 반환합니다. |
| GET /api/profile?id=ID | 곡별 소요 시간이 포함된 특정 보고서입니다. 진행 상황을 폴링하려면 compact=1을 추가합니다. 저장된 보고서와 비교하여 실시간 계수, 단계별 tok/s, 최대 메모리 사용량의 변화를 보려면 compare=ID를 추가합니다. |
| GET /api/profile/history | ID, 날짜, 버전, 종료 상태를 최신순으로 반환합니다. |
| GET /api/profile?id=reference | 기본 제공되는 M5 Max 측정값으로, 구성 일곱 가지와 구성별 기준 곡 열 곡의 결과입니다. |
| GET /api/profile/report.md?id=ID | 구성별 및 곡별 결과가 담긴 Markdown 보고서를 다운로드합니다. `reference`와 로컬 보고서 ID를 사용할 수 있습니다. |
| POST /api/profile/stop에 보고서 ID를 id 필드로 전달 | ID가 일치하는 실행을 안전한 지점에서 중지하고 측정값을 보존합니다. |
| POST /api/model/wake에 빈 JSON 객체 전달 | 준비 상태가 cold이면 일반 모델 예열을 시작합니다. |

샘플 수는 실제 시도 횟수와 처리가 끝난 작업 수를 구분합니다. 처리가 끝난 작업에는 지원되지 않거나 건너뛴 조합도 포함됩니다. 각 기본 구성은 선택한 백엔드에서 고정된 네 곡을 사용합니다. 보관된 기준 측정에는 열 곡을 사용합니다. 보고서에는 단계별 토큰 수, 측정 시간 구간, 합산하여 계산한 속도, 오디오 및 메모리 수치, 건너뛰거나 실패한 사유가 포함됩니다. 누락된 측정값은 null입니다. 성공적으로 완료된 행만 권장 구성 선정이나 과거 결과와의 속도 비교에 사용합니다.

<a id="songs"></a>

## 곡

`POST /api/sessions`는 곡 생성을 시작하고 `{"id", "status", "options", "song", "batch"}`를 반환합니다. 다른 곡이 생성 중이면 대기합니다. 필드는 다음과 같습니다(`caption`만 필수).

| 필드 | 의미 |
| --- | --- |
| `caption` | 설명: 스타일, 악기, 분위기, 보컬, 템포 |
| `lyrics` | 구간 태그가 있는 가사입니다. 연주곡은 비워 둡니다. |
| `duration`, `max_duration` | 초 단위이며, 최솟값은 0.08입니다. 600을 초과하면 600을 사용합니다. `max_duration`이 더 짧으면 `duration`도 그 값으로 제한합니다. |
| `seed` | 정수입니다. 생략하거나 음수이면 무작위로 시드를 정합니다. |
| `abc` | `true`: 음악을 생성하기 전에 악보를 작성합니다. |
| `music` | `false`: 악보만 생성합니다. |
| `score` | Flash와 YuE2에서 사용할 ABC 악보입니다. Flash는 템포, 조성, 박자를 계획에 반영합니다 |
| `reference_id` | ACE-Step 1.5 전용입니다. 오디오가 있는 완성된 곡의 전체 ID입니다 |
| `bpm`, `keyscale`, `timesignature` | 계획의 해당 값을 덮어씁니다(`keyscale`은 `B♭ major` 같은 값이며, `timesignature`는 마디당 박 수입니다). |
| `streaming` | `false`: 마지막에 오디오를 한 번에 렌더링합니다. |
| `batch` | 생성할 곡 수입니다. 시드는 `seed`, `seed+1`, … 순으로 사용합니다. |
| `concurrency` | 1–4: 대기열의 새 곡을 동시에 생성할 수 있는 수입니다(언어 모델이 함께 디코딩합니다). 기본값은 1이며, 한 곡씩 순서대로 생성합니다. |
| `workspace` | 라이브러리 워크스페이스 ID |
| `sampler`, `steps`, `cfg_scale`, `redo`, `score_batch` | DiT 및 표시 설정입니다. 기본값은 평가에 사용한 레시피입니다. |
| `sampling` | 단계별 언어 모델 샘플링 설정입니다. 예: `{"music": {"temperature": 1.0, "top_k": 100}}`(단계: `plan`, `abc`, `music`). 기본값은 `/api/info`에 있습니다. |

| 요청 | 응답 |
| --- | --- |
| `GET /api/sessions/{id}` | `{"id", "status", "options", "song": {"title", "rating", "workspace", "cover"}}` |
| `GET /api/sessions/{id}/flac`, `/mp3`, `/wav` | 라우드니스를 −16 LUFS로 맞춘 48 kHz 스테레오 오디오 파일 `?acr=1`을 추가하면 음량 조정 전에 적응형 자음 재구성을 적용합니다. 원본 녹음과 재생은 그대로 유지됩니다. |
| `GET /api/sessions/{id}/pcm?start=S&end=E` | S부터 E까지의 원시 샘플(최대 32초)입니다. float32 리틀 엔디언 형식이며, 스테레오 샘플이 인터리브되어 있습니다. |
| `POST /api/sessions/{id}/pause`, `/stop`, `/resume` `{}` | 곡의 새 상태 |
| `POST /api/sessions/{id}/retake` `{"seconds": S, "seed": N}` | 처음 S초를 유지한 새 곡 |
| `POST /api/sessions/{id}/retake` `{"abc_prefix": TEXT, "seed": N}` | 지정한 악보의 시작 마디들을 유지한 새 곡 |
| `POST /api/sessions/{id}/song` `{"title", "rating", "workspace"}` | 라이브러리 항목을 변경합니다. 업로드한 곡은 `caption`과 `lyrics`도 변경할 수 있습니다. |
| `GET`/`POST /api/sessions/{id}/cover` | 아트워크 이미지입니다. 교체하려면 이미지 바이트를 POST로 전송합니다. |

곡의 `status`는 `created`, `queued`, `running`, `pausing`, `paused`, `stopped`, `complete`, `failed` 중 하나입니다.

<a id="following-a-song"></a>

## 곡 진행 상황 확인

`GET /api/sessions/{id}/events?since=N`은 번호 N부터 최대 256개의 이벤트를 담은 `{"events": [...], "status"}`를 반환합니다. 지금까지 받은 이벤트 수를 사용해 폴링합니다. 각 이벤트에는 `event`, `seq`, `elapsed`(곡 생성 시작 후 경과한 초)와 다음 필드가 포함됩니다.

| `event` | 필드 |
| --- | --- |
| `status` | `status` |
| `metadata` | `metadata`: 계획(`bpm`, `keyscale`, `timesignature`, `duration`, `caption`, `language`) |
| `abc`, `abc_final` | `text`: 지금까지 작성한 악보 또는 완성된 악보 |
| `lm_progress` | `stage` (`plan`, `abc`, `music`), `tokens`, `seconds`: 현재 샘플링 실행에서 새로 생성한 출력 ID의 누적 수와 실제 경과 시간입니다. 실행 시작 시, 토큰이 들어오는 동안 초당 최대 두 번, 일시 중지 시에 전송합니다. |
| `stage_end` | `stage` (`plan`, `abc`, `music`), `reason`, `seconds`, `tokens`: 샘플링 실행이 완료되었음을 나타냅니다. 외부에서 제공한 악보나 이전 기록에는 `tokens`가 없을 수 있습니다. |
| `audio` | `start`, `end`: 새로 사용 가능해진 48 kHz 샘플 구간 |
| `dit`, `decoder` | 완료된 DiT 또는 오디오 디코더 윈도우입니다. `start`, `end`는 프레임 단위(초당 25프레임)이며, `seconds`는 해당 윈도우의 처리 시간입니다. 디코더 시간에는 첫 조각을 처리하는 실행 시간도 포함됩니다. |
| `first_pcm` | `elapsed`: 새 오디오를 처음 사용할 수 있게 된 시점 |
| `warning`, `error` | `message` |

이벤트에는 웹과 CLI 타임라인에서 사용하는 엔진 시간인 `elapsed`가 포함됩니다. 시간과 토큰 필드는 관측값이며, 샘플링이나 작업 상태에 영향을 주지 않습니다. 진행 중인 실행의 토큰 수는 해당 실행의 이전 값을 대체하므로, 연속된 `lm_progress` 패킷의 값을 합산하면 안 됩니다. 한 단계의 전체 속도를 구하려면 완료된 실행들의 토큰 수와 시간을 합산하고, 아직 진행 중인 실행은 최신 스냅샷만 더합니다. 재개할 때 유지한 앞부분은 새 토큰 수에 포함하지 않습니다.

<a id="library"></a>

## 라이브러리

| 요청 | 응답 |
| --- | --- |
| `GET /api/sessions?q=&offset=&workspace=&playlist=&sort=newest` | `{"sessions": [20 rows], "more"}`. 각 행에는 `id`, `title`, `caption`, `status`, `seconds`, `updated`, `seed`, `rating`, `workspace`가 있습니다. `source=1`을 추가하면 각 행에 `source`가 포함됩니다. 업로드한 오디오는 파일 이름 없이 `{"upload": true}`를 반환합니다. 생성한 곡은 `model`과 저장된 `step_lm`, `step_dit`, `step_vae` 값을 반환합니다. |
| `POST /api/library/upload`(본문: 오디오 파일, 헤더: `X-Filename`, `X-Workspace`, URL 인코딩) | 오디오만 있는 새 곡입니다. 제목, 설명, 가사는 파일 태그에서 가져옵니다. |
| `GET /api/library` | 워크스페이스와 플레이리스트 |
| `POST /api/library` `{"action": …}` | `create_workspace` / `create_playlist` `{name}`, `rename_…` `{id, name}`, `delete_…` `{id}`, `add_song` / `remove_song` `{id, song}` |
| `POST /api/library` `{"action":"delete_song","id":…}` | 곡과 라이브러리 내의 관련 파일을 영구 삭제하고 모든 플레이리스트에서 제거합니다. 생성이 끝나거나 일시 중지된 후에 실행하세요. |
| `GET /examples.json` | 예시 프롬프트 200개: `id`, `language`, `family`, `style`, `caption`, `lyrics` |
| `GET /api/prompts` | `{"prompts": [...]}`: 저장된 프롬프트를 최신순으로 반환합니다. 각 항목에는 `id` (`m…`), `name`, `caption`, `lyrics`, `language`, `style`, `created`가 있습니다. |
| `POST /api/prompts` `{"action": …}` | `save` `{caption, lyrics, name, language, style}`(설명과 가사가 같으면 이미 저장된 프롬프트를 반환합니다), `update` `{id, …fields}`, `delete` `{id}` |

<a id="covers"></a>

## 커버

| 요청 | 응답 |
| --- | --- |
| `POST /api/sessions/{id}/score` `{}` | `{"abc", "source", "seconds"}`: 곡 자체의 악보(`source: "song"`) 또는 SheetSage2가 작성한 악보(`"sheetsage2"`, 곡과 함께 보관)입니다. SheetSage2가 설치되지 않았으면 409 `{"install": true}`를 반환합니다. |
| `GET /api/cover` | SheetSage2: `ready`, `folder`, `device`, `error` |
| `POST /api/cover/setup` `{"folder": DIR}` | SheetSage2 폴더(`SheetSage2/`, `MERT-v2-FullSong/`, `.venv/`)를 확인하고 정상 작동하면 저장합니다. |

먼저 `GET /api/info`를 확인하세요. ACE-Step 1.5는 `POST /api/sessions`에 `reference_id`를 전달하고 `score`와 `abc`를 생략합니다. 길이는 녹음에서 가져옵니다. Flash와 YuE2는 `score`와 `duration`을 전달합니다. YuE2는 최대 360초의 정수를 사용합니다. ACE-Step 1.0은 커버를 지원하지 않습니다.
