# Extension 实施准备与验收计划

当前已实现 [Alpha API 1](README.md) 声明式包。下文区分现有入口与后续验收条件，
Wasm 仅开放受限变换，浏览器引擎和分发方式仍待验证。

范围与约束以 [Extension 架构](../architecture/extension-system.md) 和
[ADR 0011](../adr/0011-use-managed-extension-platform.md) 为准。内部签名不构成对外协议。

## 1. 当前可以复用什么

| 当前入口 | 已有能力 | 未来需要补充的边界 |
| --- | --- | --- |
| [Authoring Session](../../crates/mondrian-editor-state/src/session.rs) | 项目快照、作者代、事务、Undo/Redo | 选择变换已按会话和作者代复核。后续扩展查询对象，保持可变对象和内部闭包在宿主内 |
| [Product Action](../../crates/mondrian-app/src/app/product_action.rs) | 类型化产品操作与外部消息解码 | 对外版本、参数校验、调用者授权和请求终态；未知消息不能自动获得任意操作权限 |
| [命令描述符](../../crates/mondrian-app/src/app_ui/commands.rs) | 内置命令的稳定 ID、标题、绑定和 Action 工厂 | 扩展可组合白名单动作并按上下文启停，公开的可执行命令协议待验证 |
| [面板身份](../../crates/mondrian-editor-state/src/state.rs)与[工作台组装](../../crates/mondrian-app/src/app_ui/panels.rs) | 稳定贡献 ID、原生行列布局、选择值与按钮、布局恢复 | Web 内容、隔离表面生命周期、输入法与无障碍验收 |
| [Fluent 本地化](../../crates/mondrian-app/src/app_ui/localization.rs) | 内置与外置语言、不可变 formatter、回退 | 宿主语言包变更需要重启，扩展标题支持重载 |
| [用户偏好](../../crates/mondrian-app/src/app_ui/preferences_store.rs) | 本机语言、工作区与原生插件选择等状态 | 安装与授权使用独立本机清单，扩展私有数据仍待设计 |
| [PlatformService](../../crates/mondrian-platform-core/src/desktop.rs) | 平台对话框、剪贴板等内部接口 | 受授权的窄服务适配；不把整个内部服务或 OS handle 暴露给扩展 |
| [效果 SDK](effects/README.md)与[原生格式宿主](../architecture/native-plugin-hosts.md) | 已注册效果与专业处理执行路径 | 贡献到领域准入的适配；不另建音视频解释器，也不把现有 Worker 当作已完成安全沙箱 |

## 2. 工作顺序与退出条件

以下是可审查的工作包，不是已创建的 issue，也不承诺同时推进。

### E0：音视频宿主前置范围收口

已有[原生插件验收范围](../dev/plugin-host-sprint.md)，涵盖产品接入、参数/状态、实际厂商行为、
原生编辑器、性能、失败恢复与 Preview/Export 一致性。使用现有领域验证与证据，
明确哪些组合已支持、哪些明确拒绝，不要求在开始 Extension 前兼容所有厂商和功能。

**退出条件：** 前置范围有可核验的结果与剩余限制；其项目身份、模型和处理边界已经
足以作为通用平台的输入。Extension 不通过提前抽象规避未解决的领域问题。

### E1：包、身份与无代码资源

[工作台宿主](../../crates/mondrian-app/src/app_ui/extensions/mod.rs) 已实现单文件包、依赖检查、
版本递增、显式授权、语言与命令贡献。包不含归档或外部资源路径。安装和启停由
[产品 CLI 回归](../../crates/mondrian-app/tests/extension_cli.rs) 验证，菜单、撤销、冲突与失效请求见
[工作台测试](../../crates/mondrian-app/src/app_ui/extensions/tests.rs)。管理器支持搜索、安装复核、启停、移除与冲突提示。损坏清单可在管理器复核、备份并重置。重载保留初始语言资源，同时撤销失效命令和旧请求。

Windows、Ubuntu、macOS 已跑过工作区回归及修复后的扩展定向回归。
Windows 另实测空项目、管理器与停靠入口。其他平台的桌面操作及图形化安装授权流程待实测。

### E2：执行容器与权限技术验证

[独立 Worker](../../crates/mondrian-extension-runtime) 每次启动处理一份二进制 Wasm。
内部 `MXW2` 帧在魔数后用四字节表示模式、行数和两个模式参数，随后是小端 f32 数组和模块。
标量模式 0 传行宽和保留零，最多 64 个标量。批量模式 1 传读、写掩码，最多 32 行，
每行按[共享布局](../../crates/mondrian-extension-runtime/src/batch.rs)传 8 个分量，未用位填正零。
`buffer_v1()` 给出模块内存偏移，`propose_v1(行数, 读掩码, 写掩码)` 原地写回，参数及返回均为 i32，
非零状态拒绝整批。宿主保留目标和权限，模块无导入、启动函数或 WASI。
可有一张声明上限不超过 256 项的引用表，以接纳 Rust 链接器生成的函数表。
模块上限 16 KiB、1 页线性内存、100000 燃料，宿主监督取消与 3 秒等待期限。
这不限制编译器的全部资源消耗，也不提供 OS 沙箱。客户端是阻塞接口，只可在后台运行。
[计算命令](examples/wasm-scale.json)须独立授予计算、输入来源与编辑权限。窗口持有后台任务，关闭时取消，
回到 UI 线程后复核请求身份并强制显示差异。只从编辑器同目录启动 Worker。

Windows、Ubuntu、macOS 各通过 777 项定向回归（含面板，11 项默认忽略）。
另通过其中七个默认忽略的用例，覆盖[镜头文件](examples/shot-data-input.json)输入、Rust 源码构建、工作台调度、取消、重载、单次确认、Rust Worker 双片段事务、跨片段缩放匹配和
[Wasmtime 对照](../../scripts/probe_extension_wasm.py) 单片段往返。后者需要 `wasmtime==51.0.0`，
可用 `MONDRIAN_TEST_PYTHON` 指定解释器。Mac 对照使用 Pulley。用以下命令构建后，
将 `MONDRIAN_EXTENSION_WORKER` 设为所生成 Worker 的绝对路径。Rust 用例还需 Python 3.9+ 及 `wasm32v1-none`。

```sh
cargo build --locked -p mondrian-app -p mondrian-extension-runtime
cargo test --locked -p mondrian-extension-runtime --test worker
cargo test --locked -p mondrian-app --test plugin_worker_contract
cargo test --locked -p mondrian-app --lib app_ui::extensions::tests::authoring:: -- --ignored
```

三端本机 validation 构建通过 Worker 缺失、错位、协议识别与 `--verify-runtime` 校验。
下述部署检查早于 MXW2。
Windows、Ubuntu 使用临时部署目录，macOS 用项目 FFmpeg 8.1.2 打包并检查本机签名。
未验证发布归档、安装器或公证。用 `python scripts/probe_extension_wasm.py --worker <绝对路径>`
测量固定示例的新进程往返，每档 21 次并逐次校验输出。2 / 32 行中位数分别为
Windows 18.27 / 18.48、Ubuntu 0.83 / 0.80、macOS 1.50 / 1.54 ms。
同法用 [Rust 批量示例](examples/rust-match/match.rs)匹配第 1 行缩放（输入从 1 递增，每行两轴相同），
中位数分别为 Windows 19.73 / 22.91、Ubuntu 0.92 / 0.96、macOS 1.63 / 1.59 ms。
Windows 使用未优化 validation 构建，不作平台间速度比较。
包含进程启动和管道，不含工作台调度。该模式用于交互批处理，不能据此推断实时处理性能。

[镜头数据命令](examples/shot-data.json)和 Wasm 文件输入使用独立授权，宿主选择文件、后台读取并在交付前重验。
三端覆盖错误行、取消、重载、预览和撤销。测试替代系统选择器，未实测原生选文件操作。
系统读操作可能延迟返回，取消只撤销结果交付。通用文件与在线服务授权仍待实现。

在承诺 SDK 兼容面之前，对真实 Web 环境和 Rust 候选容器做最小验证。使用同一组文件、
网络、子进程/伴随应用和跨扩展访问场景，分别证明已有授权可执行、拒绝/越界无法绕过。
Rust 原生 Worker 与 WASM 的适配范围分别记录；不把任意 Rust crate 原样可用作为前提。

**退出条件：** 容器实际限制与宿主代理形成完整路径，有直接 I/O 绕过的反向验证；
结果足以选择首个支持的运行目标。某目标无法落实限制时保持不支持，不退回无约束执行。

### E3：公共创作接口、命令与 SDK

[Rust 变换 SDK](README.md#从-rust-源码构建)可构建命令包。声明式命令支持单片段或显式多选的绝对和相对批写。选择授权与编辑授权分开验证，
[回归](../../crates/mondrian-app/src/app_ui/extensions/authoring_tests.rs) 覆盖部分授权、过期结果、
越界字段、面板命令、批量差异预览、单次确认与撤销。[批量接口](README.md#比较多个片段)支持独立声明读取与写入字段。
三端各通过 4 项 SDK 测试，真实构建模块验证 32 行逆序读取缩放、写入不透明度，工作台验证两段匹配及撤销。
批量适配器使用 `opt-level=s`，满行回归覆盖极限体积优化导致的执行预算问题。
后续补齐通用查询，宿主负责认证调用者、协议转换、授权、
取消与终态。命令菜单、快捷键、扩展和 AI 继续复用领域操作。异步操作捕获并检查
Authoring Session 与作者版本；批量编辑形成一个事务，不让外部请求直接提交内部状态。

**退出条件：** 一个工具能读取有界选择快照、预览操作并以一次 Undo 步骤提交；
项目切换、旧结果、重复响应、无效参数、取消和权限拒绝均不能产生错误的项目修改。
用户已拒绝的权限不会因工具重试而反复弹窗。公共错误与消息有版本和诊断身份。

### E4：真实 Web 面板与工作台贡献

[独立验证页](../../scripts/extension_web/panel.html) 使用真实 HTML、CSS 和 DOM。
运行 `python scripts/extension_web/verify.py`，Windows 以 `MONDRIAN_TEST_CHROMIUM`
指定独立 Chromium Headless Shell，Ubuntu 使用 Firefox，macOS 使用 Xcode 命令行工具与
非持久 WKWebView。三端通过宽窄布局、父文档与存储隔离、CSP 拒绝 data URL fetch、
未知命令拒绝、一次有效点击和重复消息拒绝。固定样例通过本机回环服务返回断言，
不加载外部包，不调用编辑器。尚未验证任意页面导航、外网隔离或真实键鼠输入。

接入工作台后，宿主提供停靠、焦点、主题令牌、语言上下文、资源及事件桥接。
面板和命令分别拥有明确身份与生命周期；菜单/工具栏只呈现命令。Rust 若提供 UI 或
Overlay，需使用另行定义的表面协议，不把 Rust Widget trait 对象作为跨二进制 ABI。

**退出条件：** 面板可停靠/浮动、缩放、键盘访问和使用输入法；隐藏、关闭、扩展禁用、
崩溃和重启后的布局恢复行为明确。浏览器网络资源与导航也受策略控制，不只检查 SDK fetch。
零/一/多个面板的体积、启动、内存/GPU 和播放影响经过实测。

E2、E3、E4 可以在实施阶段交替验证，但它们共同构成首个可执行 Extension 版本的门槛。
不能把某一个无权限控制的 UI 演示当作可对外安装的扩展平台。

### E5：更新、依赖与指定实现替换

本机命令与面板支持逐项撤销、递归停用依赖方和显式重新授权，同版本重授权也不会恢复旧请求。
管理器和 CLI 支持上一版回退，切换版本重新授权，拒绝影响依赖方的降级。三端覆盖跨进程恢复、
旧确认失效、停用状态和无效候选。后续补齐运行实例替换和注销，任务和领域处理结果按其所有者的
生命周期退役。保留项目作者数据及必要 schema/状态，缺失依赖可诊断、可恢复。
检查器快捷操作为单选入口。三端验证两个包切换、恢复内置、停用和撤权失效。
三端通过真实 Wasm 陷阱后的隔离、内置回退、撤销和重新加载。三端用受控子进程注入异常退出、空回复、超时与运行中取消，每次均能再调用真实 Worker。未实测外部强杀和 Web 面板恢复。

**退出条件：** 两个扩展竞争同一入口时结果可预测；禁用后不残留可调用命令或失效面板。
旧运行实例的迟到消息不能影响新实例；新请求的权限不自动继承无关旧授权。已有作品
不会因卸载、拒绝授权或升级失败而被静默删改或替换输出。

### E6：逐步扩大公开能力

[内置旋转和重置](../../crates/mondrian-app/src/app_ui/extensions/clip_actions.json)使用与安装包相同的
命令编译、选择和提交路径。内置动作的权限随程序确定。后续扩展 Inspector、Viewer 工具、Timeline 工具、
素材与交付提供者。完整工作台/编辑器替换、第三方新创作类型和扩展间贡献协议后续分别
设计。新增 Clip Content 前必须明确修改 ADR 0007 及其领域契约，不能先塞入任意对象包。

**退出条件：** 每次增加的能力都有实际使用者和领域验收；公共接口的能力足以服务内置
实现，不靠私有 AppState 通道实现演示。按成熟度逐个稳定 API，Alpha 不提前承诺全面兼容。

## 3. 需要带测量结果回来选择的事项

| 待选择项 | 验证内容 | 形成决定时需要给出的证据 |
| --- | --- | --- |
| 系统 Webview 或随包引擎 | winit/wgpu 嵌入、浏览器能力、平台差异、离线部署与更新 | 下载/安装总成本、冷启动、整个进程树内存/GPU、多面板与播放影响；不只报告主进程或引导安装器体积 |
| Rust WASM 与原生容器覆盖 | 实际库兼容、OS 限制、文件/网络/FFI 与宿主调用 | 每种支持目标的通过/拒绝场景、限制、复制与调用成本；不以加载成功替代隔离证据 |
| 无面板 JS 执行方式 | Worker/独立运行时、生命周期、浏览器库与 Node 依赖差异 | 后台任务成本、可用 API、权限与取消行为；不把 JS/TS 支持等同于全量 Node/npm 兼容 |
| 协议与大数据传递 | 控制消息、有界快照、文件/资源句柄及领域处理通路 | 请求/资源所有权、认证、取消、大小上限与故障恢复；避免逐帧走通用脚本 RPC |
| 授权体验与存储 | 范围、期限、项目/用户策略、升级和撤销 | 已授权无感、拒绝不重复询问、后台不弹窗循环、设置可查可改，以及外部程序的清晰信任边界 |

这些问题目前不阻塞文档，也不通过推测设定固定预算或引擎。若验证发现必须牺牲重要的
平台覆盖、Web 兼容、体积或原生能力，再给出成本收益让产品选择。

## 4. 最小端到端样例

- **语言包：** 只含资源，验证安装、发现、回退、禁用与升级，不启动代码。
- **批量镜头整理工具：** 真实 Web 面板读取选择快照，可从已授权文件/服务获取元数据，
  展示修改预览，再用一个作者事务修改现有对象。拒绝访问发生在提交之前，用户可处理失败；
  已完成的外部读取不会被描述成可由项目 Undo 撤销。
- **指定入口的替代实现：** 让用户选择一个替代面板或提供者，验证多扩展竞争、禁用、
  崩溃及恢复内置实现；它不作为完整 Timeline 编辑器替换已交付的证据。

无可执行代码的第一阶段可以独立验收；可执行样例只有在对应容器、权限、宿主接口和
生命周期均满足约定后才对外称为 Extension 支持。
