# CLI 命令设计

面向用户的命令按管理对象分组：app/binary 生命周期在顶层，后台 daemon
生命周期在 `service` namespace 下。`clap` derive 实现。

> 配套文档：[architecture.md](./architecture.md) | [schema.md](./schema.md) | [CHANGELOG.md](../CHANGELOG.md)

## 1. 命令列表

```
shuo                  # 主入口：智能 fallback
                      #   - UDS 存在 → 当 TUI 客户端连进去
                      #   - UDS 不存在 → fork daemon + 起 TUI
shuo --daemon         # 纯 daemon，不开 TUI（launchd plist 用这个）

shuo doctor           # 环境检查：
                      #   - 权限：Accessibility / Microphone 是否授权
                      #   - 录音输入：默认麦克风设备是否存在、格式是否可用
                      #   - 配置校验：解析主 config.toml、profile/*.toml、
                      #               asr/*.toml 和 post/**/*.toml（本地，不跑 daemon）
                      #   - 打印 effective config：merge 后实际生效的配置
                      #     （voice.record_audio = off | lossless | compact）
                      #   - ASR / LLM Provider：`--runtime` 显式触发；走实际可运行性检查
                      #   - Apple capture helper：`--apple-capture-smoke` 显式触发；
                      #     真实采集约 800ms 音频，可能触发 Microphone 权限弹窗
                      #   - launchd 状态：plist 是否装、daemon 是否在跑

shuo report           # 生成可外发支持包：summary + doctor + 日志 + launchd 兜底日志
                      #   - 默认写当前目录，成功后打印绝对路径
                      #   - 不打包 config、history、retained audio
                      #   - --recording <ULID> 只用于把日志窗口对准该录音前后日期
                      #   - --out <path> 指定输出目录或最终 .tar.gz 路径

shuo config-template  # 一次性导出全部内置模板 registry + theme presets 到指定目录
                      # （默认 $XDG_CONFIG_HOME/shuohua/templates）；写入前预检全部目标路径，
                      # 任一文件已存在则拒绝覆盖且不写任何文件
                      #   --lang <auto|en-US|zh-CN> 控制生成注释语言
                      # 写出的 asr/ 模板包含 apple/aliyun/doubao/tencent 四份 .toml，
                      # 均带显式 type 字段（type = "apple" / "aliyun" / "doubao" / "tencent"）

shuo completions zsh  # 生成 shell completion 脚本到 stdout
shuo completions bash # 支持 zsh / bash / fish；安装路径由用户或包管理器决定
shuo completions fish

shuo update           # 从 GitHub Release 检查并更新当前 shuo binary
                      #   --check       只查最新版本、报告是否有更新，不下载不安装
                      #   --allow-major 允许跨 major version 更新（默认拒绝）

shuo service install  # 装 launchd plist（~/Library/LaunchAgents/）+ launchctl bootstrap
                      # daemon 缺权限时显示当前需要处理的系统界面并正常退出
                      # 授权后重新运行 service start，直到服务正常启动
                      # plist ProgramArguments = [当前 shuo 绝对路径, "--daemon"]
shuo service uninstall # launchctl bootout + 删 plist，不删 binary 或用户数据

shuo service start    # launchctl kickstart（daemon 已装但停了）
shuo service stop     # 通过 UDS 请求 daemon 正常退出；未运行时打印未运行并返回 0
shuo service restart  # stop 成功且旧 PID 已退出后再 start
shuo service status   # 走 UDS daemon_status op：PID、起来多久、当前是否在录音

shuo version          # 同 --version；shuo help / --help / -h 同。clap 默认 alias，保留
```

## 2. Shell completions

`shuo completions <shell>` 支持 `zsh`、`bash` 和 `fish`，生成结果写到 stdout。
推荐写入当前 shell 已经会扫描的 completion 目录。Homebrew 环境常见路径如下：

```bash
# zsh
shuo completions zsh > "$(brew --prefix)/share/zsh/site-functions/_shuo"

# bash
shuo completions bash > "$(brew --prefix)/share/bash-completion/completions/shuo"

# fish
shuo completions fish > "$(brew --prefix)/share/fish/vendor_completions.d/shuo.fish"
```

如果不用 Homebrew，也可以写入自建目录，但 zsh 必须先把该目录加入 `fpath`。
例如 `~/.zsh/completions` 不是 macOS 或 zsh 默认路径；只有在 `.zshrc` 里配置
`fpath=(~/.zsh/completions $fpath)` 后，放在那里的 `_shuo` 才会被 zsh 发现。

## 3. 设计要点

- **CLI runtime 由 dispatcher 单点持有**：`cli::run_command` 为显式子命令创建一个
  current-thread Tokio runtime，再进入 async dispatch。子命令模块不创建或嵌套
  runtime；需要 Tokio I/O 的 handler 写成 `async fn`，纯文件/进程操作保持同步。
  daemon 和 smart fallback/TUI 各自持有独立 runtime，不归 CLI dispatcher 管理。
- **app 与 service 生命周期分开**：`shuo update` 只更新 binary；
  `shuo service ...` 只管理后台 daemon，不删除 binary 或用户数据。
- **运行权限必须由 daemon 自身确认**：daemon 绑定控制 UDS 后、创建 CGEventTap 前依次检查
  Microphone 和 Accessibility。缺少权限时由实际 daemon 触发对应系统界面，并记录权限及
  executable path 供启动入口立即诊断；CLI 子进程不代请求，避免检查身份与实际运行上下文
  不一致。未决定的 Microphone 只等待 Apple completion callback 以维持原生弹窗，无论用户
  选择 Allow 或 Deny，本次 daemon 随后都正常退出；已拒绝的 Microphone 和缺失的
  Accessibility 都在触发对应系统引导后正常退出。Accessibility 只调用
  `AXIsProcessTrustedWithOptions(prompt=true)`；是否打开设置页由用户在原生提示中选择，程序
  不再并行请求第二次跳转。用户授权后重新运行 `service start`，下一次启动才可能进入 ready。
  该路径不轮询 System Settings，也不以用户操作超时判断成败；launchd
  `KeepAlive` 不会循环拉起正常退出的授权进程。权限弹窗期间 UDS 保持可用，`service stop`
  仍可关闭进程，`service start` 和裸 `shuo` 不会把“可连接”误报为可用。
- **`update` 的安装路径边界**：唯一受支持的安装路径是 `~/.local/bin/shuo`
  （per-user，单一来源在 `src/install.rs` 的 `InstallLayout`；`HOME` 缺失即报错，
  不退化成 `/.local/bin`）。update 始终把新 binary 原子写入这个 preferred path
  （必要时自动建 `~/.local/bin`），**不** sudo 写 `/usr/local/bin` 等系统目录、也不
  自动删旧 binary。当前运行的 binary 不是 preferred 时不拒绝，而是写入 preferred 后
  提示迁移（PATH、`shuo service install` repoint、自行删旧）。`shuo doctor` /
  `shuo service status` 以 preferred 为基准诊断 current exe / plist binary /
  PATH-first `shuo` 的漂移，结论与从哪运行无关。
- **`update` 的发布物边界**：从 GitHub latest release 选择匹配当前平台的
  `shuo-vX.Y.Z-<target>.tar.gz` 和 `.sha256`，先校验 SHA-256，再提取归档里的
  `shuo` 并写入 preferred install path。GitHub repo URL 留在 app release 模块，
  artifact target 和替换细节留在平台模块。
- **`update --check` 只查不装**：走与 `update` 相同的 fetch latest + 版本比较路径，
  但在决定安装前返回——只打印「已是最新」或「有可用更新 current -> latest」，不下载、
  不校验 SHA、不写 binary。跨 major 仍按版本边界当错误报出（`--allow-major` 才放行）。
  它和 `doctor` 正交：`doctor` 查本地环境健康（权限 / 麦克风 / 配置解析），不联网查
  版本；`update --check` 只联网比对 release 版本，不碰本地环境。
- **`update` 的版本边界**：默认拒绝跨 major version，提示用户查看 release notes
  后用 `--allow-major`；`0.x` 内 minor / patch 更新不需要额外 flag。
- **`update` 不重启 daemon**：更新 binary 后只提示运行 `shuo service restart`；
  不自动停止、启动或 signal daemon。
- **`completions` 只输出到 stdout**。CLI 不猜测用户 shell，也不写入
  `/usr/local/share`、`~/.zsh` 或 fish 配置目录；手动安装和 Homebrew formula 负责选择目标路径。
- **`--daemon` 是 flag 而非子命令**：避免污染顶层命令列表，仅 launchd plist 实际调用。
- **删除原 `shuo config` 子命令族**：用户用编辑器（lazyvim 等）直接编辑 `~/.config/shuohua/config.toml`、`~/.config/shuohua/profile/*.toml` 和 `~/.config/shuohua/post/**/*.toml`。校验/打印归 `doctor`。
- **删除原 `shuo history` 子命令族**：TUI 看历史。脚本要 grep 直接读 `~/.local/state/shuohua/history/YYYY-MM.jsonl`，schema 见 [schema.md](./schema.md)。
- **VAD shadow trace 不是 CLI 命令**。开发观测走 dev sidecar：
  `cargo run --features dev`，并在 `~/.config/shuohua/config.toml` 的 `[dev]` 里设置 `vad_trace = true`。
  Trace 写入 state dir 的 `traces/<recording_id>.jsonl`，便于评估 pause/resume
  切分质量。完整事件清单以 [schema.md §4](schema.md#4-vad-trace开发期-sidecar) 为准。
- **`doctor` 有退出码语义**：所有本地检查都会尽量跑完；只要存在会阻断正常使用的
  ERROR，命令最终返回非 0。warning / skipped 不影响退出码。`--runtime` 未开启时
  runtime skipped 不算失败；开启后 ASR / LLM runtime 失败算失败。daemon status
  查询超时为 1s。ASR runtime 按实例的 `open_timeout_ms` 和 `finalize_timeout_ms`
  分别限制建连和等待收尾的时间。LLM runtime 单项超时为 15s。
- **`report` 是安全支持包，不是配置/历史导出**：report 只收普通 `doctor` 输出、
  时间窗内 daemon 日志、launchd plist 和 launchd stdout/stderr tail；不收 config
  文件、history JSONL、retained audio，也不透传 `doctor --runtime`。不带
  `--recording` 时收最近 3 个本地日期日志；带 `--recording <ULID>` 时只用 ULID
  内嵌时间定位本地日期，并收前一日、当日、后一日日志，不读取 history。
- **`service status` 不无限等待 daemon**：UDS daemon_status 查询超时为 1s；超时返回非 0。
- **`service stop` 等待真实退出**：Shutdown 回包必须是带有效 PID 的 `daemon_status`；
  CLI 随后最多等待 20s，确认该 PID 消失后才打印 stopped。20s 上限覆盖 daemon
  最多 15s 的 active session graceful shutdown。daemon UDS 不存在或连接被拒绝时视为
  已经停止，打印未运行并返回 0；其他 IPC 错误、PID 等待超时返回非 0。
  失败路径不发送 signal，不强杀进程。
- **`service restart` 不跨过失败的 stop**：只有 stop 成功并确认旧 PID 已退出后才执行
  launchctl start；Shutdown IPC、PID 等待或超时错误都会原样阻止 start。
- **默认快捷键兼顾普通键盘**：内置 config template 使用
  `right_option:double` toggle 录音、`escape` 取消。用户可在 `config.toml`
  改成任意支持的纯按键、修饰键组合或 double 形式，完整语法见
  [hotkey](modules/hotkey.md)。
- **macOS 兼容边界**：发布构建使用 macOS 26 SDK、deployment target macOS 15。
  应用在 macOS 15+ 可运行；Apple ASR provider 依赖 SpeechAnalyzer，仅 macOS 26+
  可用。云 ASR provider（例如 Doubao）在 macOS 15+ 均可使用；macOS 15–25 如果
  profile 引用的 ASR 实例 `type = "apple"`，resolver 会在录音开始前 fail-fast，
  不会静默切到云端。

## 4. 用户旅程

```
1. install -m 755 ./shuo ~/.local/bin/shuo  # 唯一受支持安装路径，详见 README
2. shuo doctor                    # 看权限缺哪个，按指示授权
3. shuo service install           # 装 launchd plist + 启动
4. 双击右 Option 录音             # 默认快捷键，可在 config.toml 修改
5. shuo                           # 想看实时状态：弹 TUI
6. 想改配置：TUI Configure 打开/创建配置，或直接编辑 toml 文件
7. shuo update && shuo service restart  # 升级 binary 后重启 daemon
8. shuo service restart          # 出问题就重启
9. shuo service uninstall && rm ~/.local/bin/shuo  # 不用了（config/state 自行清理）
```

> 暂未提供 Homebrew formula；brew 与「用户自装」如何共存留待后续设计。

## 5. launchd plist 模板

`shuo service install` 生成下面这份 plist 到 `~/Library/LaunchAgents/com.hza2002.shuohua.plist`，然后 `launchctl bootstrap gui/$UID` 它。

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.hza2002.shuohua</string>

  <key>ProgramArguments</key>
  <array>
    <string>/Users/<USER>/.local/bin/shuo</string>     <!-- 安装时替换为当前 shuo 可执行文件绝对路径 -->
    <string>--daemon</string>
  </array>

  <key>RunAtLoad</key>
  <true/>

  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>                                            <!-- 崩了重启，主动 stop 不重启 -->
  </dict>

  <key>ThrottleInterval</key>
  <integer>10</integer>                                 <!-- 崩溃重启间隔下限 10s，防抖 -->

  <key>ProcessType</key>
  <string>Interactive</string>                          <!-- AppKit overlay 必须 -->

  <key>StandardOutPath</key>
  <string>/Users/<USER>/.local/state/shuohua/launchd.stdout.log</string>

  <key>StandardErrorPath</key>
  <string>/Users/<USER>/.local/state/shuohua/launchd.stderr.log</string>
</dict>
</plist>
```

**关键决策**：

- **Label**：`com.hza2002.shuohua`（reverse-DNS，参考 yabai `com.koekeishiya.yabai` 约定）
- **KeepAlive { SuccessfulExit: false }**：daemon 崩了自动重启；权限引导和 `shuo service stop` 都正常退出 0，不触发重启。stop 走 UDS graceful shutdown，daemon runtime 收到 `shutdown` 后先停止当前录音并等待 bounded 收尾；daemon 已经未运行时 stop 返回 0，其他 stop 失败不 signal kill，避免触发 KeepAlive 重启。
- **ThrottleInterval=10s**：防止崩溃循环把系统打爆
- **ProcessType=Interactive**：AppKit GUI 必须，否则 `NSPanel` 显不出来
- **XDG_STATE_HOME**：安装命令设置了该变量时，plist 原样传给 daemon，确保 launchd 与
  CLI 使用同一 state root；未设置时不写 `EnvironmentVariables`，沿用默认路径。
- **StandardOutPath / StandardErrorPath**：保留为兜底。正式 daemon 日志写入 `~/.local/state/shuohua/logs/shuo-YYYY-MM-DD.log`；launchd stdout/stderr 只用于 panic、极早期失败、logger 初始化失败等正式 logger 尚未接管的情况。
- **不写 WorkingDirectory**：daemon 用绝对路径访问 `~/.config/shuohua/`、`~/.local/state/shuohua/`，cwd 无关
