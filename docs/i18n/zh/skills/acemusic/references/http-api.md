<a id="ace-music-http-api"></a>

# ACE Music HTTP API

[English](../../../../../../skills/acemusic/references/http-api.md) · 简体中文 · [日本語](../../../../ja/skills/acemusic/references/http-api.md) · [한국어](../../../../ko/skills/acemusic/references/http-api.md)

网页和 `acemusic` 命令都使用同一个服务（`acemusic serve`，默认地址为 `http://127.0.0.1:23765`）。本页用简表列出所有请求；[docs/API.md](../../../docs/API.md) 介绍同一套 API，并附有示例。除非另有说明，请求和响应均为 JSON。错误响应为 `{"error": "message"}`，状态码为 400（请求无效，或 POST 请求中的歌曲不存在）、404（GET 请求中的歌曲不存在）、409（未安装 SheetSage2）、502（SheetSage2 执行失败）或 503（模型仍在加载）。

<a id="contents"></a>

## 目录

- [服务](#service)
- [歌曲](#songs)
- [跟踪歌曲进度](#following-a-song)
- [曲库](#library)
- [翻唱](#covers)

<a id="service"></a>

## 服务

| 请求 | 响应 |
| --- | --- |
| `GET /api/info` | `readiness`（`warming`、`ready`、`failed`）、`busy`、`current`（正在生成的第一首歌曲的 ID）、`running`（所有正在生成的歌曲的 ID）、`queued`（排队歌曲的 ID）、`lm_backend`、`flash_precision`、`audio_backend`、`audio_device`、`sampling_defaults` |
| `GET /api/startup` | `models`（按名称、路径和后端记录的最新加载状态）、`models_root`、`warmup`（各组件工作进程的累计耗时，单位为秒，以及状态）、`hardware`（设备、平台，以及 GPU 的内存类型、总字节数和可用字节数；字段为 null 表示数据不可用；Apple 可用内存为启动时采样得到的估计值）、`readiness`、`seconds`（上报的加载和预热时长；就绪后为最终值）。模型状态包含 `name`、`path`、`backend`、`status`（`loading`、`loaded`、`failed`），完成时包含实测耗时 `seconds`，失败时包含 `error`。空列表表示尚未收到加载测量数据。 |
| `GET /api/service/config` | 只读的启动选项（值为字符串）、解析后的模型和音频目录，以及可用的运行时后端、设备和精度。复用服务时，用于核对显式指定的 `service start` 选项；响应中未提供的值无法确认。 |
| `POST /api/shutdown` `{}` | 请求服务正常关闭（202，`{"shutting_down":true}`）；停止接收新的生成任务，并执行与 Ctrl-C 相同的执行器和工作进程清理。请求已受理仅表示开始关闭，关闭过程尚未完成。此后的设置写入会被拒绝，以免关闭过程变成重启。 |
| `GET /api/models/installed` | 在本机检查当前模型目录。`flash`、`step10` 和 `yue2` 返回是否可用。`step15` 列出已安装的 `[LM, DiT, VAE]` 组合。 |
| `GET /api/settings` | `models`、`audio`：当前使用的文件夹 |
| `POST /api/settings` `{"models": DIR, "audio": DIR, "launch": {...}}` | 保存文件夹设置，并使用这些文件夹重启服务（202）。`launch` 为可选项，省略时保留已保存的启动配置：`{"mode": "auto"}` 使用为 GPU 选择的配置；`{"mode": "manual", ...}` 可包含 `precision`、`staged`、`low_vram`、`split_vocab`、`decoder_half` 中的任意选项。未知字段或错误类型会被拒绝。`GET /api/launch` 返回推荐配置和实际应用的配置。 |
| `GET /api/desktop` | `close_to_tray`：关闭桌面窗口时的行为 |
| `POST /api/desktop` `{"close_to_tray": BOOL}` | 将该选项保存到设置文件；不会重启服务 |
| `POST /api/model/initialize` `{"weight_bits": 4 \| 8 \| 16}` | 以另一种精度重新加载语言模型（仅限 MLX 后端；202） |

<a id="performance-profile"></a>

## 性能评测

本地服务一次只能运行一项测速。开始新一轮测试前，歌曲队列必须空闲。如果服务仅为性能评测而启动，常规生成模型的加载会推迟到下一个生成客户端发出请求时。

| 请求 | 结果 |
| --- | --- |
| GET /api/profile/options | 本地可用的设备、后端、已安装的精度版本、支持的并发数，以及十个可选样本。`defaults` 列出四个预选样本的 ID。`unavailable` 列出各个无法启动的后端及其返回的原因（缺少权重文件、缺少软件包），让客户端在没有可用设备时也能说明需要安装什么；`python` 和 `packages` 给出检查这些路由时所用的解释器，以及该环境中的 MLX、PyTorch 和 vLLM 版本。 |
| POST /api/profile，使用 {"selection": {...}} | 使用设备列表中的一个设备 ID，以及选定的 `samples`、`bits`、`modes` 和 `concurrency` 数组运行测试。只测量勾选的组合。 |
| POST /api/profile，使用 {} 测试四首歌曲，或使用 {"full":true} 测试配置矩阵 | 返回 HTTP 202，包含报告 ID，以及表示本次请求是否创建了测试的布尔值 |
| GET /api/profile | 最新报告；首次测试前返回 JSON null |
| GET /api/profile?id=ID | 指定报告，包含逐首耗时。添加 compact=1 可轮询进度；添加 compare=ID 可与已保存的报告比较实时因子、各阶段 tok/s 和内存峰值的变化 |
| GET /api/profile/history | ID、日期、版本和最终状态，按从新到旧排列 |
| GET /api/profile?id=reference | 随程序提供的 M5 Max 实测数据，包含七种配置，每种配置测试十首参考歌曲 |
| GET /api/profile/report.md?id=ID | 下载 Markdown 报告，包含各配置和各首歌曲的结果。支持 `reference` 和本地报告 ID |
| POST /api/profile/stop，在 id 字段中传入报告 ID | 在安全的停止点结束对应测试，并保留测量数据 |
| POST /api/model/wake，请求体为空 JSON 对象 | 当 readiness 为 cold 时，启动常规生成模型的预热 |

样本计数区分实际尝试次数和已处理项数；已处理项也包括不支持或已跳过的配置组合。每种默认配置都在选定后端上使用四首固定歌曲。归档的参考数据使用十首歌曲。报告包含各阶段的 token 数、实测时间区间、汇总速率、音频和内存数据，以及跳过或失败的原因。缺失的测量值为 null。只有完整且成功的记录才用于推荐配置或与历史速度比较。

<a id="songs"></a>

## 歌曲

`POST /api/sessions` 开始生成一首歌曲，返回 `{"id", "status", "options", "song", "batch"}`。已有歌曲正在生成时，新歌曲会等待。可用字段如下（仅 `caption` 为必填项）：

| 字段 | 含义 |
| --- | --- |
| `caption` | 描述：风格、乐器、情绪、人声、速度 |
| `lyrics` | 带段落标签的歌词；纯音乐留空 |
| `duration`, `max_duration` | 单位为秒，至少为 0.08。超过 600 的值按 600 处理。`max_duration` 较短时，也会限制 `duration`。 |
| `seed` | 整数；省略或为负数时随机选取一个种子 |
| `abc` | `true`：先写乐谱，再生成音乐 |
| `music` | `false`：只生成乐谱 |
| `score` | Flash 和 YuE2 跟随的 ABC 乐谱。Flash 会把速度、调性和拍号写入构思 |
| `reference_id` | 仅 ACE-Step 1.5，曲库里已完成且有音频的歌曲完整 ID |
| `bpm`, `keyscale`, `timesignature` | 替换构思中的对应值（`keyscale` 如 `B♭ major`，`timesignature` 为每小节的拍数） |
| `streaming` | `false`：在最后一次性渲染音频 |
| `batch` | 歌曲数量，各首使用的随机种子为 `seed`、`seed+1`、… |
| `concurrency` | 1–4：允许同时生成的排队新歌曲数量（语言模型会一起解码这些歌曲）；默认值为 1，即逐首生成 |
| `workspace` | 曲库工作区 ID |
| `sampler`, `steps`, `cfg_scale`, `redo`, `score_batch` | DiT 和显示设置；默认值为评测所用的配方 |
| `sampling` | 各阶段的语言模型采样设置，如 `{"music": {"temperature": 1.0, "top_k": 100}}`（阶段为 `plan`、`abc`、`music`）；默认值见 `/api/info` |

| 请求 | 响应 |
| --- | --- |
| `GET /api/sessions/{id}` | `{"id", "status", "options", "song": {"title", "rating", "workspace", "cover"}}` |
| `GET /api/sessions/{id}/flac`, `/mp3`, `/wav` | 音频文件：响度统一为 −16 LUFS，48 kHz 立体声 加上 `?acr=1` 可在响度处理前试用自适应辅音重建，原始录音和播放器保持不变。 |
| `GET /api/sessions/{id}/pcm?start=S&end=E` | 从 S 到 E 的原始采样数据（最多 32 s），float32 小端格式，立体声交错排列 |
| `POST /api/sessions/{id}/pause`, `/stop`, `/resume` `{}` | 歌曲的新状态 |
| `POST /api/sessions/{id}/retake` `{"seconds": S, "seed": N}` | 保留前 S 秒的新歌曲 |
| `POST /api/sessions/{id}/retake` `{"abc_prefix": TEXT, "seed": N}` | 保留给定乐谱开头若干小节的新歌曲 |
| `POST /api/sessions/{id}/song` `{"title", "rating", "workspace"}` | 修改曲库条目；上传的歌曲还可修改 `caption` 和 `lyrics` |
| `GET`/`POST /api/sessions/{id}/cover` | 封面图片；通过 POST 发送图片字节即可替换 |

歌曲的 `status` 为 `created`、`queued`、`running`、`pausing`、`paused`、`stopped`、`complete` 或 `failed`。

<a id="following-a-song"></a>

## 跟踪歌曲进度

`GET /api/sessions/{id}/events?since=N` 返回 `{"events": [...], "status"}`，从编号 N 开始，最多返回 256 个事件。轮询时传入你已收到的事件总数。每个事件都包含 `event`、`seq` 和 `elapsed`（从歌曲开始生成起经过的秒数），以及以下字段：

| `event` | 字段 |
| --- | --- |
| `status` | `status` |
| `metadata` | `metadata`：构思（`bpm`、`keyscale`、`timesignature`、`duration`、`caption`、`language`） |
| `abc`, `abc_final` | `text`：目前已生成的乐谱，或完整乐谱 |
| `lm_progress` | `stage`（`plan`、`abc`、`music`）、`tokens`、`seconds`：本轮采样中新生成的输出 ID 累计数量和实际耗时；在本轮开始时发送，持续生成 token 期间每秒最多发送两次，暂停时也会发送 |
| `stage_end` | `stage`（`plan`、`abc`、`music`）、`reason`、`seconds`、`tokens`：已完成的一轮采样；使用外部提供的乐谱时或在旧记录中，可能没有 `tokens` |
| `audio` | `start`、`end`：新可用的 48 kHz 采样数据范围 |
| `dit`, `decoder` | 已完成的 DiT 或音频解码窗口：`start`、`end` 以帧为单位（每秒 25 帧），`seconds` 为该窗口的耗时；解码耗时包括首段推理 |
| `first_pcm` | `elapsed`：第一段新音频可用时的时间 |
| `warning`, `error` | `message` |

事件中的 `elapsed` 为引擎计时，供网页和 CLI 的时间线使用。时间和 token 字段均为观测数据，不影响采样或任务状态。进度中的 token 数会替换本轮采样的上一次计数；不要累加连续收到的 `lm_progress` 数据包。计算某阶段的总体速率时，将已完成各轮采样的 token 数和耗时分别求和；若有正在进行的采样，只加入其最新一次快照。继续生成时保留的前缀不计入新增数量。

<a id="library"></a>

## 曲库

| 请求 | 响应 |
| --- | --- |
| `GET /api/sessions?q=&offset=&workspace=&playlist=&sort=newest` | `{"sessions": [20 rows], "more"}`；每行包含 `id`、`title`、`caption`、`status`、`seconds`、`updated`、`seed`、`rating`、`workspace` 加上 `source=1` 可为每首歌返回 `source`。上传音频返回 `{"upload": true}`，不包含文件名。生成歌曲返回 `model` 和已保存的 `step_lm`、`step_dit`、`step_vae`。 |
| `POST /api/library/upload`（请求体：音频文件；请求头 `X-Filename`、`X-Workspace` 的值使用 URL 编码） | 只有音频的新歌曲；标题、描述和歌词取自文件标签 |
| `GET /api/library` | 工作区和歌单 |
| `POST /api/library` `{"action": …}` | `create_workspace` / `create_playlist` `{name}`、`rename_…` `{id, name}`、`delete_…` `{id}`、`add_song` / `remove_song` `{id, song}` |
| `POST /api/library` `{"action":"delete_song","id":…}` | 永久删除歌曲、曲库中的相关文件及所有歌单中的对应条目。请等生成完成或暂停后再删除。 |
| `GET /examples.json` | 200 条示例提示词：`id`、`language`、`family`、`style`、`caption`、`lyrics` |
| `GET /api/prompts` | `{"prompts": [...]}`：已保存的提示词，按从新到旧排列；每条包含 `id`（`m…`）、`name`、`caption`、`lyrics`、`language`、`style`、`created` |
| `POST /api/prompts` `{"action": …}` | `save` `{caption, lyrics, name, language, style}`（描述和歌词相同时，返回已保存的提示词）、`update` `{id, …fields}`、`delete` `{id}` |

<a id="covers"></a>

## 翻唱

| 请求 | 响应 |
| --- | --- |
| `POST /api/sessions/{id}/score` `{}` | `{"abc", "source", "seconds"}`：歌曲自身的乐谱（`source: "song"`），或 SheetSage2 转出的乐谱（`"sheetsage2"`，与歌曲一同保存）。未安装 SheetSage2 时返回 409 `{"install": true}` |
| `GET /api/cover` | SheetSage2：`ready`、`folder`、`device`、`error` |
| `POST /api/cover/setup` `{"folder": DIR}` | 检查 SheetSage2 文件夹（`SheetSage2/`、`MERT-v2-FullSong/`、`.venv/`），确认可用后保存该文件夹设置 |

翻唱前先查询 `GET /api/info`。调用 `POST /api/sessions` 时，ACE-Step 1.5 只传 `reference_id` 作为参考，省略 `score` 和 `abc`，服务会读取原曲和时长。Flash 和 YuE2 传 `score` 和 `duration`，YuE2 用不超过 360 秒的整数。ACE-Step 1.0 不支持翻唱。
