# Speaky

Speaky 是用 Rust 和 GPUI 开发的 macOS 和 Windows 语音输入工具。按快捷键开始听写，再按一次停止，将最终文字填入停止时聚焦的输入框。也可以在 Speaky 首页录音，边录边看转写预览。原始音频、ASR 原文和可选的大模型整理稿分别保存在本地历史中。

## 从源码运行

先安装 Rust stable。macOS 需要 Command Line Tools。Windows 推荐使用 MSVC 工具链，并在 Visual Studio Build Tools 中勾选「使用 C++ 的桌面开发」和 Windows SDK。在仓库根目录运行下面的命令。

```sh
cargo run --locked -p speaky-gpui
```

Windows 构建后也可双击 `start-windows.cmd`。在「听写」首页点击「模型」，可以选择本机已安装的 Qwen3-ASR、SenseVoiceSmall 或 Whisper。首次录音前，请在 Windows 的麦克风隐私设置中允许桌面应用访问麦克风。macOS 首次录音时会请求麦克风权限。

## macOS 免手听写（试用）

首次使用运行 `scripts/install-wake-model.sh`，或在断网机器传入已下载的 sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20 关键词模型压缩包路径。安装脚本校验 SHA-256，将模型放入配置目录的 `wake/zh-en-3M/`，未升级时仍可读取旧版 `wake/`。也可复制该目录到另一台 Mac。Rust 构建依赖 sherpa-onnx 2.0.4 静态库，离线构建可通过 `SHERPA_ONNX_ARCHIVE_DIR` 指定已缓存的原生依赖包目录。

选择可用识别引擎，允许麦克风和辅助功能，在听写工作台点击「开启监听」。默认关闭，锁屏后需要重新开启。待机时仅在本机检测。唤醒后保留最近 160 毫秒以补偿检测延迟，所选云端引擎会收到这段缓冲和后续语音。唤醒后约 5 秒未检测到后续语音自动取消。录音中停顿不会直接提交。

| 说法 | 效果 |
|---|---|
| 卡巴斯基，先看看最近的提交，完毕卡巴斯基 | 写入停止时聚焦的输入框，保留为草稿 |
| 卡巴斯基，明天再聊，说完了卡巴斯基 | 另一种结束词 |
| 取消卡巴斯基 | 录音中取消转写，原声保存在本地历史 |
| 卡巴斯基，控制复制，完毕卡巴斯基 | 可换成控制粘贴、控制全选、控制撤销 |
| 卡巴斯基，控制提交，完毕卡巴斯基 | 发起提交请求。20 秒内再说「卡巴斯基，确认提交，完毕卡巴斯基」才模拟回车 |

提交仅适用于辅助功能能读取内容的同一非空编辑框。切换目标、修改内容、超时或取消都会使确认失效。终端等仅能识别窗口的应用需要手动确认。无法自动写入时请看剪贴板提示。在共享环境可随时关闭监听。未检测到结束词时可点悬浮条 ✓ 完成，或点 ✕ 取消。

豆包流式识别 2.0 小时版可在本机配置文件的 `engine` 下选择 `current: volc_bigmodel` 并设置 `volc_bigmodel.resource_id: volc.seedasr.sauc.duration`。可用 `SPEAKY_VOLC_API_KEY` 提供新版密钥，旧版使用本机配置的 app_key 和 access_key。不要将凭据写入仓库。

待机只识别唤醒词，录音期间只匹配结束和取消词。本地关键词检测单独对弱信号做最高 8 倍的动态增益，保存与转写使用原始音量。

可选的本地声纹过滤使用 CAM++。退出 Speaky 后，在仓库根目录运行 `scripts/speaker-profile.sh enroll /path/to/单人录音.m4a` 登记，首次会下载模型，需要 Cargo 和 ffmpeg。声纹保存在 `~/Library/Application Support/speaky/speaker/campplus-v1.json`。重新启动后默认启用，工作台可临时关闭。要删除声纹，退出后运行 `scripts/speaker-profile.sh forget`。

声纹只核对唤醒和语音结束。唤醒不匹配时不开始听写，结束不匹配时取消操作并保留本地录音。取消词不限制说话人。多人同时说话可能导致误拒或混入转写。此功能无法分离人声或防范录音回放。

如需处理两人重叠说话的录音，登记后运行 `scripts/install-separation.sh`（需要 uv）。安装完成后，录音历史中的「提取我的声音」会用 [MossFormer2](https://huggingface.co/mhavo/mossformer2-ss-16k-onnx) 在本机分离两路人声，按声纹选择每个 4 秒窗口的音轨。无法确定的窗口可能静音。原录音保留，生成的声纹副本请先试听，再按需点击转写。提取过程不调用云端，手动转写使用当前选择的引擎。此功能不影响实时监听和听写。

测试使用 macOS 的 Tingting 语音及 ffmpeg。运行 `scripts/test-hands-free.sh` 做本地唤醒、结束、取消和静音回放。显式添加 `--cloud` 还会用已配置的火山服务转写合成样本并消耗额度。测试在临时历史目录运行，不会向桌面发送按键。

## Windows 7 独立版

在 Windows 7 SP1 x64 上，下载 `Speaky-Windows7-x64.zip`，解压后运行 `speaky-win7.exe`。独立版连接外部语音识别服务，支持全局快捷键和原生悬浮听写。参见 [Win7 部署说明](docs/Win7部署说明.md)。

## 使用

- 首次引导依次帮助开通权限、设置快捷键、选择推荐识别语言、检测麦克风并练习真实输入；可随时跳过，也可从左下角「进入引导」重新开始。macOS 需允许麦克风和辅助功能权限。
- Windows 按 `Ctrl+Shift+空格`，macOS 按 `⌥⇧Space` 开始录音，再按一次「停止并保存」。录音期间可以切换应用；最终转写写入停止时聚焦的可写输入框，保留已有文字和手动编辑，由用户决定发送。
- 悬浮条左侧 `✕` 或 `Esc` 取消本次转写并安全清除中间预览，已录原声仍保存在历史；右侧 `✓` 保存后正常转写和写入。
- 应用内录音始终边录边转写，无需另开预览。停止时先保存原始音频，再生成最终 ASR 文字；识别失败后可从历史「重新转写」，未转写的录音也可继续录制。
- 若无法自动写入，结果会保存在剪贴板，并显示「语音识别内容已保存到剪贴板，请手动粘贴」悬浮提醒；成功写入时恢复用户原有剪贴板内容。
- 在「设置 → 识别 → 接入方式」输入服务地址，按需填写模型 ID 和 API 密钥。Speaky 会自动检测 OpenAI 兼容转写、whisper.cpp 原生 HTTP 或 FunASR WebSocket，用内置语音试转写，成功后启用服务。
- 在「设置 → 语音整理」配置并启用 OpenAI 兼容大模型（建议开启）。最终转写自动整理，优先使用整理稿；调用失败自动使用 ASR 原文。录音、ASR 原文和整理稿互不覆盖。
- 首页与设置中可查看当前麦克风、音量和 ASR/LLM 模型；「测试麦克风」「检测可用性」「测试大模型」分别检查录音、识别和整理。开启「Debug 模式」后，可在历史条目「查看改写请求」中查看脱敏后的模型名、系统提示词和实际输入。

## 接入语音识别

- **下载并启动 Whisper Base。** 在「工作台 → 识别模型」点击「下载并启动 Whisper Base」。首次下载约 148 MB，完成后应用会启动模型并切换到本地识别。macOS 和 Windows 桌面发布包附带推理程序。从源码运行时，应用也可以使用本机已安装的 `whisper-server`。

- **本地离线模型包。** 将适用于当前系统的包解压到可执行文件同级的 `packs/`，在「工作台 → 识别模型」选择。每个包自带推理运行时和权重，可在断网环境中启动。
- **外部服务。** 在「设置 → 识别 → 配置服务」输入已部署的地址，按需填写模型 ID 和 API 密钥。应用会试转写一段录音，检测 OpenAI 兼容 HTTP、whisper.cpp 原生 HTTP 或 FunASR WebSocket。火山引擎通过 `config.yaml` 配置。

本机模型的配置见 [Windows 本地运行](docs/Windows本地运行.md)。常用词、语音整理和历史记录的用法见 [桌面版使用指南](speaky-gpui/README.md)。

早期 Python 版本的历史文件仍保存在 `~/.speaky/history.json`（默认路径），GPUI 暂不导入该格式。

## 开发验证

```sh
cargo test --workspace --locked
cargo build --locked -p speaky-gpui
```

GPUI 界面位于 `speaky-gpui/src/`，录音、历史和识别引擎位于 `speaky-core/src/`。
