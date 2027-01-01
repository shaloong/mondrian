# Mondrian Extension

Extension API 1 支持声明式包、显式授权的 Wasm 与 JavaScript、签名原生 Worker、可选共享 Runtime Provider 以及原生和 Web 工具面板。UTF-8 JSON 清单可注册工作台命令、菜单、模态窗口、停靠工具、扩展翻译和宿主语言。安装检查包内容，不调用变换，也不改变项目文件。已支持的接口按商业软件的正确性、安全性、性能和恢复要求验收。公开 API 稳定性按版本和贡献类型声明。

## 图形化管理

打开「编辑 → 偏好设置 → 扩展」。首次安装直接选择「从文件安装」，已有扩展时从「更多 → 从文件安装」继续添加。
检查包 ID、版本、命令和所需权限后确认。安装和升级使用同一个入口。只在用户明确确认后
提交已审阅的内容。若同时有其他进程改动安装清单，请先刷新再重试。

输入包 ID、面板名或命令名即可筛选，也可以勾选「仅已启用」。名称左侧的勾选框控制启停。点击名称查看版本、权限和移除操作。在「更多」中选择「Web 运行时」管理运行环境。

启用、禁用、撤销权限或移除都需要复核。禁用保留持久授权，移除删除授权。
在「权限」中可持久授权，也可为运行中的扩展临时开放可选权限（语言资源除外）。
「仅在当前项目打开期间允许」在关闭或切换项目时失效，重开同一文件也需重新授权。
「仅本次加载允许」在切换项目后仍有效。两者都不写盘、不跨实例共享，关闭管理器不撤销。
可逐项或按扩展结束临时授权。故障挂起会清除此扩展及受影响依赖方的临时授权。
重新加载、保存清单、接受外部清单更新或退出会结束全部临时授权。
撤回必需权限会停用该包和
正在使用它的各级依赖方，确认前可查看受影响列表。重新启用需补授权，其他包保留持久授权且仍停用。
管理器确认后立即生效。另一编辑器或 CLI 改动清单后，工作台会自动刷新。后台每半秒查看文件状态，
每五秒核对内容，文件系统或界面忙时可能更久。撤权在工作台接受更新时生效，已送出的文件写入不撤回。
刷新会关闭旧的扩展复核和工具窗口，取消在途计算，停用旧面板会话。需要立即读取时用「偏好设置 → 扩展 → 更多 → 重新加载扩展」。修改包源文件后需提高版本并重新安装。
宿主语言资源变更需要重启。外部语言包不能改写授权和变换复核界面，这些界面回退到内置英文。

「权限」中的「最近使用」按扩展和权限显示最近获准发起的文件读取、另存、复制、粘贴或计算。
可查看命令 ID、当时的授权范围和处理结果。操作完成不代表已提交项目，取消交付也不保证系统操作已停止。
记录仅在当前实例内存中保留，安装清单发生变化或退出即清空，不含路径、剪贴板内容和项目数据。

清单无法解析或校验失败时，管理器停用扩展，复核后可选择「备份并重置」。
同目录的唯一 `.bak` 文件保存原始字节。文件已变化、不可读、超限或备份失败时不会清空清单。
重置后需从可信包重新安装和授权。

## 验证签名

本地开发可以直接安装未签名清单。分发时可用 [签名工具](../../scripts/sign_extension.py)
和自己的 Ed25519 PEM 私钥（作者端 Python 需 `cryptography >= 40`，加密私钥加 `--encrypted`）。

```sh
python scripts/sign_extension.py docs/extensions/examples/review-tools.json review.signed.json --key private.pem
mondrian --extension check review.signed.json
mondrian --extension install review.signed.json --publisher="<已独立核实的公钥>"
```

签名工具只输出公钥，写入新文件。安装者应通过独立可信渠道核对完整公钥。
管理器在复核时显示公钥或未签名标记。CLI 安装签名包必须提供匹配的公钥，
未签名包不得带此参数。`check` 与 `access` 的 `publisher` 为公钥或 `null`。
签名验证内容和密钥的一致性，不能自行证明作者真实身份，也不授予权限。

签名包是仅含三个字符串的 JSON 对象，整体仍限 1 MiB。
`manifest` 是原始 UTF-8 清单文本，保留换行与空白。
对 ASCII `mondrian.extension.v1`、一个零字节、清单原文的 UTF-8 字节依次拼接后签名。
`publisher` 和 `ed25519` 分别为 32 字节公钥和 64 字节签名的标准 Base64（含填充）。
同 ID 升级、回退须保持相同公钥或始终未签名。换钥、转为签名或取消签名须先卸载。
依赖项可用 `requires[].publisher` 指定目标公钥。卸载和重置会清除本机绑定。
管理器和 CLI 按复核中的清单显示直接依赖。
`check` 与 `access` 的 `dependencies` 逐项给出 `id`、最低版本 `minimum`、实际版本 `revision`、
启停状态 `enabled`、实际公钥 `publisher` 及是否明确指定该公钥 `pinned`。
依赖本身有签名不代表调用方指定了公钥。

## 运行时提供者登记

目前支持签名登记、映像导入、受限启动、原生 Web UI 与批量计算服务。签名包可在清单顶层声明 `runtime_provider`，
由包 ID、公钥与签名原文确定身份。服务名 `service` 使用单个 ID 段，例如 `web-ui`。
`protocols` 列出不重复的正整数版本（最多 16 个，Web UI 使用版本 2、批量计算使用版本 1）。`workers` 每个目标一项，最多 32 项，
给出宿主平台的 `os`、`arch`（例如 `windows` 和 `x86_64`）与 64 个小写十六进制字符表示的 `blake3` 摘要。
不要填写启动路径或自称官方。清单无法设置宿主信任。

需要多个运行时文件时，目标的 `bundle` 为 `{"files": N, "expanded_bytes": B}`，摘要覆盖完整 ZIP32。只接受普通文件、目录、stored 或 deflate、无链接的可移植相对路径。必须含根目录 `worker.exe`（Windows）或 `worker`，文件总数和实际展开大小须精确匹配签名声明。ZIP 上限 512 MiB，展开上限 1 GiB、4096 个文件；每实例预留独立容量，展开后只读交付给该来宾。使用同一导入、核验与退役命令。

`check` 与 `access` 的 `runtime_provider` 报告匹配的协议、当前平台声明及 `launch` 阻断原因。
`unsupported_protocol`、`unsupported_target`、`isolation_unavailable` 分别表示协议、目标或平台适配器不匹配。
`ready_to_launch` 表示声明匹配；实际映像、隔离条件和握手在启动时验证。
登记不会下载或校验 Worker 文件。CLI 安装时除公钥绑定外还需 `--allow-provide-runtime`。
该高危权限不能列为可选权限。依赖方不会继承授权。用 `revoke <包 ID> provide-runtime`
撤销，硬依赖方随之停用。恢复提供者后须分别重新启用依赖方。

`mondrian --extension verify-worker <已安装提供者 ID> <文件>` 按本机 OS 和架构流式核对当前签名版本的
BLAKE3 摘要。指定非空普通文件（上限 512 MiB），末级不能是符号链接或 Windows 重解析点。
成功时输出发布者、版本、`runtime_provider` 与匹配字节数 `matched_bytes`。停用或撤权后仍可核对。
它不安装或执行文件、不保存路径，也不验证可执行格式、系统签名或隔离条件。换版或换文件须重新核对。

`mondrian --extension stage-worker <已安装提供者 ID> <文件>` 将明确选择的文件导入本机共享制品目录，
复制后核对签名摘要再发布。每个映像上限 512 MiB，已发布映像合计上限 2 GiB。
`access` 的 `stored_worker_bytes` 为当前目标本机已存的字节数或 `null`，启动前仍须验真。
相同摘要只保留一份。当前与上一版本的清单共同保留引用，撤权不删除制品，
回退或卸载最后一个引用后自动回收。中断后的未发布文件可由
`mondrian --extension prune-workers` 或下次清单更新回收。编辑器启动与显式回收也检查遗留私有实例，
保留仍持锁的实例及未知文件。JSON 的 `removed_instances` 表示回收的实例数。
管理器也可对已安装提供者选择「导入签名工作进程映像」，并在后台核验、显示本机容量，以及取消待发布文件。
导入不增加授权，也不改变 `launch` 的隔离结果。

`mondrian --extension verify-provider <已安装提供者 ID>` 显式启动一次已授权、当前启用的签名映像。
宿主重新核验独立的映像副本，通过操作系统隔离后启动，收到协议 1 的启动握手即回收实例。
握手由版本化的四字节魔数（Web UI 为 `MXP2`、批量计算为 `MXP1`）、一个字节的服务名长度（1–64）和对应的 ASCII 服务名组成。
成功输出 ID、版本、发布者、服务、协议及 `ready: true`，全程不发送项目数据。

[三端真实原生验收](../../scripts/test_native_provider.py) 使用独立 C 夹具检查文件、网络、子进程、环境和握手，
并通过强制结束编辑器、观察实际 Worker 退出和回收遗留实例。Windows 还对照 LPAC 的普通应用包与受限应用包 ACL。
需使用可用的 Ubuntu bubblewrap、macOS sandbox-exec
或 Windows LPAC。Windows 已验无控制台 CRT 入口、私有 Profile 和实例目录只读、宿主租约不可访问。原生 Worker 也提供 `batch-transform` 服务，供签名运行时与独立授权的原生扩展使用。

未声明 `provider` 的 Web 窗口使用宿主保留的 `mondrian.web-ui`。管理器显示官方来源及依赖窗口，
CLI 可查询和启停该运行时：

```sh
mondrian --extension access mondrian.web-ui
mondrian --extension disable mondrian.web-ui
mondrian --extension enable mondrian.web-ui
```

启停随清单发布。旧来宾进程退役，已排队操作及未确认的编辑预览需要重新复核。独立的原生窗口和命令保持可用。
对于第三方 Web 窗口，可在 `web` 同级声明 `provider`，必填 `id`、正整数 `minimum`、`publisher`（签名公钥）。
此窗口只接受指定发布者的 `web-ui` 服务。`check` 和 `access` 在 `window_providers` 按窗口 ID
报告绑定要求、实际版本和阻断原因。提供者侧的 `runtime_consumers` 以 `调用包 ID#窗口 ID`
列出同一组绑定，`guest_enabled` 只表示调用包启用。两侧的 `selection_fields` 都只列出窗口声明的
选择字段，不含项目数据，也不会授予读取权限。打开目标窗口前须安装并授权匹配提供者、导入其签名映像。
每个来宾窗口启动私有进程，只接收该窗口已授权的投影。缺失绑定的窗口停用，映像或启动失败时显示失败和重试。
其他窗口与命令独立可用。不要再用包级 `requires` 声明同一依赖，除非整包都需要它。

### Web UI 提供者协议 2

[独立 C 提供者夹具](../../crates/mondrian-extension-runtime/tests/native_web_probe.c)通过正式工作台路径演示握手与双向消息。
每条消息单独处理，宿主最多保留一个在途请求。官方三端浏览器适配器与外部提供者均在 `MXP2\x06web-ui` 握手成功后接收窗口数据；官方浏览器先安装安全策略再握手。
请求为 UTF-8 JSON，每条以换行结束。

| 请求字段 | 处理 |
|---|---|
| `size: [w,h]`、`document`、`bridge` | 建立一次宿主生成的文档，加载后在独立的受信 JavaScript 世界执行宿主桥接；尺寸为物理像素，各边最多 4096 |
| `size`、`update` | 将字符串参数传给文档的 `window.refresh(update)`，滚动更新也使用此入口 |
| `click: [[x1,y1],[x2,y2]]` | 将实际按下及释放的归一化坐标传给 `window.activate(click)` |
| 首次动态渲染额外的 `guest` | 来宾 UTF-8 JavaScript 只执行一次，宿主桥仍在独立世界 |
| `probe: false/true` | 检查动态更新，true 要求完整位图与布局 |
| `guest_input: {kind,id,...}` | 本地来宾输入，确认必须返回空数据、空布局 |

更新、点击、绘制准备及布局查询均在上述独立世界执行，页面自己的全局函数不能覆盖宿主桥接。渲染前等待 `window.afterPaint()`，通过 `window.panelButtons()` 获得布局。
回复为 ASCII `MWP3`、两个小端 u32（数据长度、布局长度），接着为布局 JSON 和数据。
渲染数据为紧密排列、左上起始的 sRGB 四通道 8 位像素，Ubuntu 使用 RGBA8，Windows/macOS 使用 BGRA8，长度须等于 `w*h*4`。提供者使用目标平台对应的通道顺序，宿主直接上传匹配格式的纹理。
布局为 `{"buttons":[[index,[left,top,right,bottom],is_field]],"top":0,"limit":0}`，
坐标归一化至 [0,1]，滚动位置非负且不大于上限。布局最多 131072 字节，宿主按钮最多 256 个，动态来宾控件最多 24 个。
动态布局可含 `guest` 数组，每项为 `{id,bounds,label,enabled,control}`。非零 u32 ID 在当前文档内稳定且唯一，
bounds 为完整可见控件的归一化矩形，label 最多 256 UTF-8 字节。control 使用
`{kind:"button"}`、`{kind:"checkbox",checked:bool}`、`{kind:"text",value:string}` 或
`{kind:"multiline",value:string}` 或只读 `{kind:"output",value:string}`，文本最多 4096 UTF-8 字节。结果控件不发送输入事件，优先为交互控件保留布局容量。来宾输入分别为
`{kind:"activate",id}`、`{kind:"checkbox",id,checked}` 或 `{kind:"text",id,value}`。单选控件使用 `{kind:"select",selected:u32|null,options:[{id,label,enabled}]}`，最多 32 项，每项非零稳定 ID、标签最多 128 UTF-8 字节。对应输入为 `{kind:"select",id,option}`；宿主和来宾分别校验当前启用选项身份。
提供者收到来宾输入后只更新页面，不能返回宿主命令；下一次强制 probe 必须重新公布当前状态，即使值被拒绝或没有像素变化。
普通 probe 无更新时可发送两个零长度。点击回复的布局长度为零，数据为命令 ID 的 UTF-8 字节（最多 128），无命令时数据长度为零。
宿主检查像素长度、控件索引、实际命中范围和权限，所有编辑仍经过相同预览与事务机制。
提供者不可主动调用项目接口。来宾切换、撤权、换版及异常响应会退役对应实例；重新授权也不会恢复已退役的请求。

### 批量计算提供者协议 1

命令可使用 `runtime` 步骤，包含 `api: 1`、`reads`、`fields`、UTF-8 `source` 及与 Web 相同的 `provider` 公钥、ID、最低修订号绑定。目标须提供 `batch-transform`，调用包分别授权 selection、edit、compute。提供者的授权及发布身份独立复核；缺失或不匹配只停用相关命令。管理器和 CLI 的 `command_providers`、`runtime_consumers` 显示绑定及读入范围。

每次计算使用独立实例。握手为 `MXP1\x0fbatch-transform`。随后宿主发送一次请求并关闭 stdin：

| 布局 | 内容 |
|---|---|
| 4 字节 | `MXB1` |
| 4 个 u8 | 选区行数（1–32）、批量读取掩码、写入掩码、程序种类（0 原生入口，1 脚本源码） |
| u32 LE | 程序长度 |
| 每行 8 个 f32 LE | 位置、缩放、锚点、旋转和不透明度，顺序与 [Wasm ABI v1](#wasm-模块-abi-v1) 一致，未声明分量为正零 |
| 可选每行 6 个 i64 LE | 声明任一时间读字段时附加起点、终点、时长的精确分数，未声明用 (0,0) |
| 程序 | 原生入口名（最多 64 字节字母数字、下划线或连字符）或 UTF-8 源码（最多 64 KiB） |

回复至 stdout 为单个 JSON 对象、随后退出。成功为 `{"status":"completed","values":[...],"output":""}`，
包含同形状的写入分量，未声明的分量为正零。拒绝为 `{"status":"rejected","diagnostic":"...","output":""}`，
诊断及输出分别最多 4 KiB UTF-8。宿主校验完整形状、数值和授权，在工作台复核后提交一次可撤销事务。
取消、撤权、宿主发布变化以及超时使该实例退役，禁止旧响应修改项目。

### 签名原生扩展

如扩展自身包含原生代码，在签名清单顶层使用 `native_worker`（与提供者的目标声明结构相同，服务为
`batch-transform`）。原生来宾与可供其他扩展调用的运行时分别拥有包身份和权限。
安装及升降版需要明确的 `--allow-execute-native`，以及实际命令所需的 edit、selection、compute。
例如：

~~~json
{
  "api": 1, "id": "studio.native-tool", "revision": 1,
  "native_worker": {
    "service": "batch-transform", "protocols": [1],
    "workers": [{"os":"windows","arch":"x86_64","blake3":"<实际映像的 64 个十六进制字符的 BLAKE3 摘要>"}]
  },
  "commands": [{
    "id":"match","title":"Match scale","multiple":true,"preview":true,
    "steps":[{"native":{"api":1,"entry":"match-scale","reads":["scale"],"fields":["scale"]}}]
  }]
}
~~~

使用 [C11 / C++17](../../sdk/extensions/native.h) 或 [Rust](../../sdk/extensions/native.rs) 适配器编入单个原生可执行文件。
[三个独立样例](examples/native-match) 实现同一个选择变换。原生 C/C++ 将 `sdk/extensions/native.c` 与回调源文件共同编译，
包含 SDK 目录。Windows 使用无控制台入口（MSVC `/SUBSYSTEM:WINDOWS`），Rust SDK 已声明相应入口。
Rust 以 `MONDRIAN_NATIVE_SOURCE` 指定实际回调源码绝对路径并编译 `native.rs`。
签名安装后仍须 `stage-worker <包 ID> <文件>`。可用 `verify-native <包 ID>` 执行无项目数据握手验收。
运行时权限不会替代来宾的原生执行权限。三端已通过 C、C++、Rust 真实编辑、预览、撤销、原生失败恢复及来宾本身的文件、网络、子进程和中途取消反向验证。

## 检查与撤销

`mondrian --extension check <包.json>` 按本机清单预检一次安装或升级，成功时输出 API 版本、
包 ID、修订号、全部请求权限（`permissions`）、可选子集（`optional_permissions`）、命令、检查器快捷操作与窗口 ID。不会安装、授权或执行变换。
已安装同 ID 时仍要求更高版本。预检、安装、升级、回退与重新启用都检查候选包的 Wasm。
与编辑器同目录的 Worker 会检查模块、资源声明、导入与导出签名。纯声明式包无需启动 Worker。
管理器可在读取或检查期间取消。检查失败保留原版本和授权。通过检查仍可能在运行时触发陷阱或超时。

```sh
mondrian --extension revoke studio.scale compute
mondrian --extension enable studio.scale --allow-compute
```

撤销时可指定任一已授予权限（包括 `provide-runtime`、`execute-native`），省略时撤销全部。命令输出受影响的包。
启用只需补齐缺少的必需权限。升级或回退都重新复核，可选权限不会从其他版本继承。
权限由实际操作推导。包可以把其中一部分列在 `optional_permissions`，禁止重复或声明未使用的权限。
可选项默认关闭。管理器可单独复核授权，CLI 可用 `grant`，也可在安装、启用或回退时显式传入对应的 `--allow-*`。
未获授权的命令及调用它的组合命令不可执行。没有选择权限时，原生读数显示破折号，Web 读数为空。
跨包翻译与宿主语言需要语言权限，包内命令翻译无需该权限。

在管理器的权限页按命令 ID 查看缺少的权限，包含组合命令间接调用的步骤，计入当前临时授权。
`mondrian --extension access <包 ID>` 只读已保存的决定，返回 JSON。`granted` 是持久授权，
`blocked_commands` 把缺少权限的命令 ID 映射到所缺权限。先检查 `enabled`，停用包的映射为空。
它不读取运行中的项目，不能据此判断当前选区、工作台挂起状态或命令能否立即执行。

管理器可回退到上一版。命令行用 `mondrian --extension list` 查看 `previous`，再运行
`mondrian --extension rollback <包 ID> [授权参数]`。只保留上一版包内容，计入清单容量，
回退后或移除时清除。回退保留当前启停状态，按当前依赖和翻译重新校验。失败时两版都不变。

### 自动化错误报告

在子命令前加 `--json-errors`，例如 `mondrian --extension --json-errors check tools.json`。
成功输出保持不变。操作失败时退出码非零，标准输出为空，标准错误给出一条 JSON 记录。
`api` 为诊断格式版本，`request` 为本次失败的 UUID。记录不含本机路径、清单正文或密钥。

```json
{"api":1,"request":"5c14ca9b-af01-42d7-8d78-b16dbc09f8c5","error":{"code":"permission_required","permission":"language"}}
```

- `usage`、`not_installed` 表示参数错误或查询目标不存在。
- `inventory`、`package`、`publisher_pin` 分别表示本机清单读取或校验失败、候选文件读取或验签失败、安装公钥参数不匹配。
- `candidate_rejected` 表示拟议变更未通过检查，包括依赖冲突、版本或签名身份不连续。
- `permission_required` 给出首个未经明确批准的必需权限。应向用户展示完整权限清单，不能自动加授权参数重试。
- `worker_runtime` 表示受限启动、握手、退役或授权时效检查失败。
- `worker_target` 表示无适用的签名目标，`worker_file` 表示文件不可读、不合规或摘要不匹配。
  `worker_storage` 表示本机制品导入、查询或回收失败。
- `module_check`、`publication`、`web_runtime` 对应模块检查、清单发布和浏览器自检失败。
  `internal` 或未知代码均按失败处理。人工排查可去掉该选项查看原因。

## 试用审片工具

在仓库根目录运行以下命令，把 `mondrian` 换成实际可执行文件的路径。

```sh
mondrian --extension install docs/extensions/examples/review-tools.json
mondrian --extension install docs/extensions/examples/review-fr.json --allow-language
mondrian --extension install docs/extensions/examples/language-fr.json --allow-language
mondrian --extension list
```

启动编辑器并打开序列。在「窗口 → studio.review-tools → 审片工具」中前后跳帧，或在素材面板空白处右键打开同一个工具。打开常规设置，选择 Français · démo，可看到法语菜单和工具标题。示例只翻译少量宿主文案。

- [审片工具](examples/review-tools.json) 声明英文默认标题和中文翻译。
- [工具法语包](examples/review-fr.json) 通过 `requires` 指定审片工具和最低版本，只翻译其命令和窗口。
- [宿主法语包](examples/language-fr.json) 注册 `fr-FR`，使它出现在语言列表中。单独翻译扩展不会新增系统语言选项。

```sh
mondrian --extension disable studio.review-fr
mondrian --extension enable studio.review-fr
mondrian --extension remove studio.review-fr
mondrian --extension remove studio.review-tools
mondrian --extension remove studio.language-fr
```

## 为扩展分配快捷键

在「偏好设置 → 快捷键 → 扩展」搜索包 ID 或标题，例如 studio.review-tools。为审片工具窗口
分配按键后，可从工作台直接打开，已有冲突按普通快捷键流程处理。菜单会显示当前绑定。

只有「编辑」「视图」「窗口」菜单的已授权命令和工具可绑定。扩展不能自行占用按键。
绑定使用包 ID 和本地命令或窗口 ID。停用时保留设置，重新启用后按当前授权生效。
按键与菜单使用相同的选区检查、复核和撤销路径。

## 编写命令

```json
{
  "api": 1, "id": "studio.copy", "revision": 1,
  "commands": [
    {
      "id": "focus", "title": "聚焦时间线",
      "steps": ["workspace.editing", "panel.timeline"]
    },
    {
      "id": "copy-shot", "title": "创建所选片段的副本",
      "when": "selection", "menus": ["edit"],
      "steps": [{"command": "focus"}, "edit.duplicate"]
    }
  ]
}
```

此例需要确认编辑权限，使用 CLI 安装时传入 `--allow-edit`。调用走宿主现有动作队列、选择与撤销机制。工作区和焦点属于界面状态，不随项目撤销。素材菜单不会改变时间线选择。

用 `"menus": ["timeline-clip"]` 将命令或窗口放进片段右键菜单，见[镜头设置导入](examples/shot-data.json)。
右键已选片段会保留多选和顺序，右键其他片段会先选择它及其链接组。右键不会移动播放头。
菜单根据更新后的选区判断命令是否可用。选区或顺序改变后，请重新打开菜单。

| 字段 | 规则 |
| --- | --- |
| `id` | 包名至少两段，以点分隔，最长 128 字节，保留 `mondrian.` 前缀。每段及本地 ID 用小写 ASCII 字母开头，可含数字和连字符，末尾不能是连字符，最长 48 字节。命令与窗口共用 `包名#本地ID` 空间 |
| `when` | 默认 `workspace`，也可要求活动序列 `sequence` 或时间线选择 `selection`。调用者继承所引用命令的条件，宿主仍会复核动作可用性 |
| `menus` | `edit`、`view`、`window`、`assets` 或 `timeline-clip`。菜单按包 ID 分组。仅内部复用或用于按钮的命令可省略 |
| `windows` | 每个窗口声明 `id`、`title` 和非空 `menus`。`buttons` 引用 1 至 8 个本包命令。默认模态，`"dock": true` 时可用 `layout` 替代 `buttons`，或给 `buttons` 配置 `web` |
| `steps` | 字符串调用内置命令，`{"command":"focus"}` 调用本包命令，`{"offset_frames":-12}` 按当前序列帧率相对定位，最早到第零帧。`set` 写入绝对值，`adjust` 按当前值调整。引用和展开内容合计最多 8 步，禁止循环 |

普通命令可以先切换工作区或聚焦面板，末尾可接一个其他动作或一组片段属性写入。
剪贴板操作、另存和 Web 输入表单各自独立执行，不能附带工作区操作。

- 工作区 `workspace.` 后接 `editing`、`color`、`audio`、`compositing`、`export`。
- 聚焦 `panel.` 后接 `assets`、`viewer`、`timeline`、`inspector`、`effects`、`node_graph`、`export`。
- 导航 `transport.` 后接 `shuttle_stop`、`shuttle_reverse`、`shuttle_forward`、`go_to_start`、`go_to_end`、`step_back`、`step_forward`。也可使用非零帧偏移或 `edit.select_all`、`edit.deselect_all`、`viewer.cycle_zoom`。
- 授权编辑后可使用 `timeline.split_at_playhead`、`timeline.mark_in`、`timeline.mark_out`、`edit.duplicate`、`edit.delete_selection`、`edit.ripple_delete_selection`、`timeline.create_basic_title`。
- [媒体导入](examples/media-ingest.json)使用 `file.import_media`，需编辑授权，作为最终操作打开宿主原生文件选择器。选择由用户作出，路径不进入扩展，文件按现有素材导入任务处理。
- 同一编辑授权还支持 `timeline.link_selection` / `timeline.unlink_selection`、`timeline.enable_selection` / `timeline.disable_selection`、`timeline.trim_in_to_playhead` / `timeline.trim_out_to_playhead`、`timeline.roll_cut_to_playhead`、`timeline.clear_in_out`、`timeline.lift_range`、`timeline.extract_range`。入口使用和原生命令相同的可用性、锁轨约束及历史记录。

带类型参数的终止步骤使用 `{"action":{"type":"…"}}`，需要编辑权限。可先附加工作区或面板聚焦，
受控动作及帧偏移之后不得再接其他步骤。

| `type` | 参数和产品语义 |
| --- | --- |
| `create_solid_color_asset`、`create_adjustment_layer_asset`、`create_asset_folder` | 无附加字段。在当前项目的素材库根目录创建对象，走素材库原生操作。 |
| `set_viewer_preview_resolution` | `scale` 为 0.125 至 1 的有限数值，修改活动序列的预览分辨率，支持项目 Undo/Redo。 |
| `set_export_preset` | `preset` 为内置交付预设 ID，例如 `proxy720p`。更新当前应用会话的交付草稿，不排队或写出文件。 |

素材库创建和交付草稿沿用各领域自身的持久化和会话语义，不进入序列 Undo；撤权只控制未来操作。

## Web 镜头面板

安装[示例](examples/web-shots.json)，授予读取选择和编辑权限即可预览缩放。导入需要另行授予镜头数据权限。

```sh
mondrian --extension install docs/extensions/examples/web-shots.json --allow-selection --allow-edit
mondrian --extension grant studio.web-shots metadata
```

在「窗口 → studio.web-shots」打开面板，选中两个可编辑的视频片段。可预览缩小一半，或导入
[两行数据](examples/shot-data-input.json)。宿主负责选文件、校验和显示差异，确认后一次撤销可恢复两段。

面板运行时由宿主部署，扩展不能指定路径。缺少运行时只影响对应面板。

- macOS 使用系统 WebKit。[应用打包脚本](../../scripts/package-macos-app.sh)会编译并签名独立的 `mondrian-web-worker`。
  本地 Cargo 构建会按目标架构和 Swift 源码更新同目录辅助程序。

- Windows 使用用户级、各扩展共享的官方 Electron 组件。管理器显示认可的发行源和容量，可显式联网下载并验证、导入离线 ZIP、修复、选择、回退或卸载。下载后台执行，可取消并显示进度。
  `mondrian --extension web-runtime-info` 查询此构建认可的版本、首选版本、下载及安装容量；
  `mondrian --extension access mondrian.web-ui` 查询用户选择、保留版本、启停及调用方。
  `mondrian --extension download-web [版本]` 从固定官方发行目录下载并导入，`install-web <ZIP> [版本]` 导入离线制品，`select-web <版本>` 发布选择，
  `rollback-web` 切换到保留版本，`remove-web <版本>` 卸载。卸载当前版本会停用该运行时，安装后可重新启用。
  便携包附[安装脚本](../../scripts/install-windows-web.ps1)，用户可显式联网下载或以 `-ArchivePath <路径>` 导入离线包，
  用 `-Version <版本>` 选择认可的发行版，源码开发可传 `-EditorDirectory <含 mondrian.exe 的目录>`。
  每个版本存放于用户应用数据的 `mondrian/runtime-web/` 独立目录。安装核验整个 ZIP，启动核验完整文件树并持有租约。
  切换发布使旧实例、队列操作和预览退役；宿主等待已发现的子进程结束再释放运行时租约。卸载先持久标记版本退役，再回收文件；暂时被外部句柄占用的版本仍不可启动，可在后续回收。保留发行包附带的许可证与 Chromium 声明。
  45.8.2、44.13.3 的 x64 安装、运行、切换、回退与卸载已验。ARM64 官方制品完整性已验，实机执行仍待验。
- Ubuntu 使用系统 `/usr/bin/python3`、PyGObject、GTK 3、WebKit2 4.1 和 Cairo 桥接组件。
  安装 `python3-gi python3-gi-cairo gir1.2-gtk-3.0 gir1.2-webkit2-4.1`，需要图形会话、可用的 WebKit 沙箱及支持 seccomp 和 `close_range(CLOSE_RANGE_CLOEXEC)` 的内核。Linux 宿主浏览器进程树禁止 IP、数据包套接字和 io_uring，保留桌面 Unix IPC 与 WebKit 沙箱配置所需的路由 netlink。macOS 使用 Seatbelt 与 macOS 13+ 的 WebKit 安全模式叠加防护，静态与动态文档复用资源拒绝策略。Windows 使用 Web renderer 沙箱及浏览器树 Job，Ubuntu 使用 WebKit 公共内存软上限，macOS 动态会话另响应系统内存压力。真实压力恢复已在三端验证；Windows 与 Ubuntu 在压力试验中阻止增长或退役渲染器。macOS WebContent 由系统管理，未提供固定每面板内存上限。

在图形会话里执行 `mondrian --extension verify-web`（Windows 用 `.\mondrian.exe --extension verify-web`），
检查引擎启动、像素、按钮位置、启停和点击返回。它不加载用户扩展清单，不修改项目。
Windows 默认诊断首选发行版，也可传入已认可的版本（例如 `verify-web 44.13.3`）；系统引擎平台没有独立归档版本参数。

**面板声明**

- 仅限 `dock: true`。只读或纯页面工具可省略 `buttons`。`buttons` 中每个命令只列一次，必须有 `preview: true`，唯一例外是直接调用系统另存对话框的单步 `save_settings` 或 `save_shot_list`。不与 `layout` 共用。
- `web.html` 为 XML 片段，最多 16 KiB、256 个节点（含空白文本），顶层深度为 0，最大深度为 16。
  标签小写且闭合，属性值加引号。文本中的 `&` 和 `<` 写作 `&amp;` 和 `&lt;`。禁用命名空间、DTD、注释和处理指令。
  支持文本和 `main section div span p h1 h2 h3 strong small em ul ol li button input output br hr`，
  可带 `class`。按钮、输出、`br`、`hr` 留空。`<button data-command="本地命令名"/>` 绑定本窗口 `buttons` 中的命令，由宿主提供标题和可用状态。
  `<output data-selection=""/>` 显示 `web.reads` 声明的字段，最多 32 段。面板不接收项目句柄或路径。
- `web.css` 最多 8 KiB，可用 `--background`、`--foreground`、`--control`。样式在安装和重载时校验。
  仅支持静态规则，省略注释、引号、反斜线、@ 规则及 NUL。可用主题变量、色彩、渐变、布局计算和
  [限定选择器函数](../../crates/mondrian-app/src/app_ui/extensions/web/source.rs)，如 `color:var(--foreground)`。
  函数名紧跟左括号，不支持单独的分组括号。
  滚轮和触控板可纵向滚动整个文档。滚动期间旧画面仅供显示，停止后只有可见控件参与键盘导航。
  每个面板只加载一次宿主文档，后续原位刷新。禁止外部资源、页面跳转与弹窗。
  `web.script` 可选，非空 UTF-8 JavaScript、最多 64 KiB，需单独授予 `compute`。脚本在来宾页面执行，能创建控件、读取已授权的页面快照和修改自己的 DOM；没有 Node、项目对象或直接文件/网络接口。
  [动态仪表板](examples/web-dashboard.json)演示来宾按钮、复选框、单行及多行文本，以及可被辅助技术读取的动态结果。完整可见的控件复用原生焦点、键盘、文本撤销、IME 与无障碍语义；文本提交触发浏览器 `input`、`change`，组字留在原生编辑器内。来宾控件只修改自己的 DOM，宿主操作继续使用声明按钮和编辑复核。脚本还可创建普通单选 `<select>`（无 `multiple`，`size` 不大于 1），宿主复用原生下拉菜单，按选项身份处理禁用、重排和重复值，并发送 DOM `input`、`change`。
  活跃面板按宿主节奏发送 `mondrian-panel-frame` 事件，动画可结合 `performance.now()` 更新；不要依赖离屏引擎的后台 timer 频率。Canvas 等非 DOM 变化可发送 `mondrian-invalidate`。静止位图复用。
  外部签名 Web Provider 必须声明 `"web_script": true` 并实现[动态协议](#web-ui-提供者协议-2)。未声明时该窗口不可用。
  原生辅助功能桥支持 Windows UIA、Ubuntu AT-SPI 和 macOS AX；Ubuntu 的实际桌面与 IBus 中文输入已验，Windows/macOS 扩展面板的系统输入与读屏仍需桌面验收。其他表单代理和嵌套滚动后续扩展。每窗口最多两个活跃浏览器，
  每个面板的宽高受设备上限和 4096 像素限制，面积最多 4,194,304 像素。

- 可在示例的 `web` 对象中加入 `"command_search": true`，在文档上方显示工作台搜索框。
  输入「导入」可筛选中文命令标题。搜索时将输入和当前语言的标题转为小写后匹配子串，清空恢复。IME 组字期间不筛选，
  撤销只改搜索框，Tab 转到匹配的可用按钮。重新挂载后查询清空，不修改选择或命令作用范围。
  筛选只向浏览器传递各按钮是否匹配，不传递搜索原文或剪贴板内容。

浏览器退出或初始请求超过 10 秒（动态会话后续请求超过 3 秒）后，点「重新加载面板」可原位重试。宿主撤下旧画面和按钮，
重新生成当前选择的视图。重试不会重放先前的命令。若缺少运行时，请先安装再重试。

按钮可左键点击，也可用 Tab / Shift+Tab 按 DOM 顺序移动焦点，按 Enter 或空格执行。
按钮的本地化名称和可用状态来自宿主。为保证键盘可达，请保持按钮可见、可点击且不重叠。
隐藏、完全透明或裁剪后中心被遮挡的按钮不会进入键盘导航，禁用项自动跳过。

### 数值滑杆

安装[批量不透明度](examples/web-opacity.json)，仅需编辑权限。在「窗口 → studio.web-opacity」打开面板。
拖动或用方向键调整，Home / End 跳到两端。按钮显示目标值，点击后先复核差异，确认才写入。重新挂载时回到初始值。

- 在同一面板中用一个 `<input type="range" data-command="fade"/>` 和独立的 `<button data-command="fade"/>`
  绑定同一命令。保持水平轨道完整可见、无变换和遮挡。控件不可嵌套，禁止自设 `value`。
- 命令须声明 `preview: true`，用 `range` 声明数值输入，例如 `{"range":{"field":"opacity","min":0,"max":1,"steps":100,"initial":75}}`。
  可选字段为 `opacity`（0 到 1）、`rotation_degrees` 或 `scale`（两轴相同）。上下界有限且严格递增。
  `steps` 是等分数（1 到 65535），`initial` 为从 0 到 `steps` 的整数刻度，含两端。例中初值为 0.75。
  此命令只从 Web 面板提交，不可放进菜单、原生按钮或其他命令。

### 同时调整多个属性

安装[批量变换](examples/web-transform.json)时授予 `--allow-edit`。示例在一个命令里声明缩放和不透明度，
面板先显示不透明度。每个属性只能声明一次，且须有一个同名输入。多个属性共用一个提交按钮。
以不透明度为例，下面的输出显示本地化属性名和待提交值。

```html
<output data-command="apply" data-field="opacity"/>
<input type="range" data-command="apply" data-field="opacity"/>
```

命令仅含一个滑杆且没有文字框时，可省略输入上的 `data-field`。输出可省略，若使用必须同时指定命令和字段。
复核时显示每段的变更。每次提交最多 32 个属性值，因此每段改两个属性时最多选 16 段。
确认后一次撤销可恢复所有片段的全部修改。

### 批量标题

安装[批量标题](examples/web-titles.json)，只授予编辑权限。选中未锁定的基础标题，在「窗口 → studio.web-titles」
输入新文字并预览。确认前核对新文字和每个将被替换的原文。相同内容跳过，混选其他素材整批拒绝。
文本框内撤销只修改草稿，应用后项目撤销一次恢复整批。工作台刷新时，若仍是同一次加载、同一项目和序列、相同编辑版本、相同的有序片段选择及相同表单内容，会保留已输入的文字与滑杆值。关闭面板或重载扩展会丢弃草稿。

- 用一个 `<input type="text" data-command="replace"/>` 和独立的 `<button data-command="replace"/>`
  绑定同一命令。输入框必须完整可见。宿主绘制编辑框和提交按钮，网页只提供位置，不能预填或读取文字。
- 声明 `preview: true`，用一个 `{"title_text":"replace"}` 声明文字输入。仅允许从此类 Web 控件触发。
  单独替换文字时，`multiple: true` 支持一次最多 32 个标题。提交单行、非纯空白、无控制字符的文字，最多 1024 个 UTF-8 字节，保留首尾空格。
- [标题与不透明度](examples/web-title-style.json)把文字和滑杆绑定到同一命令。文字框不写 `data-field`，每个滑杆都要指定字段。
  只允许文字替换和不同属性的 `range` 步骤。按每段声明的字段数计算上限，示例最多 16 段。原文相同的标题仍会应用数值变换。

## 停靠面板与批量写入

安装[镜头工具](examples/shot-panel.json)，授予编辑权限。在「窗口 → studio.shots」打开面板。
选择一个未锁定视频轨道上的片段，点击缩放按钮，再撤销一次。缩放和不透明度应一起恢复。
面板可与内置标签重排、拆分和保存。自定义工作区按包名和窗口 ID 恢复位置和选中的标签。
停用后原位置显示不可用，重新启用即可复用。关闭面板会移除该位置。Web 画面和待执行命令不跨进程恢复。

同一菜单中的「浮动 · 面板名」将工具加入最前面的浮动标签组，「独立浮动 · 面板名」可新建一组或拆出已有标签。
各组可独立移动、缩放、点击置前，点「停靠」放回主布局，也可将标签拖到主布局的目标栏。
工作区切换时保留浮动组，本机保存每组位置、尺寸、活动标签和前后顺序。浮动范围为当前编辑器窗口。

命令末尾可连续写入多项属性。例如下列两步会提交同一个编辑事务。

~~~json
[{"set":{"scale":[0.5,0.5]}},{"set":{"opacity":0.8}}]
~~~

支持 `position` 和 `anchor`（像素坐标对）、`scale`（比例对）、`rotation_degrees`（度）和 `opacity`（0 到 1）。
同一属性不能重复写入。宿主在调用时按选中片段的参数身份寻址，沿用现有动画写入规则。
选择目标、项目版本或写入时间失效会拒绝请求。批写不能混入跳帧、删除或复制。

默认只写一个视频片段。在包含属性写入的命令上声明 `"multiple": true`，可对当前序列
选中的多个视频片段一次提交。范围由直接触发的命令决定，引用另一个命令只展开其步骤。
属性写入总数（片段数 × 每片段字段数）上限为 32。每个片段使用自己的本地创作时间和初始值。
锁定轨道、混选音频、重复片段、选择顺序变化或任一写入非法都会拒绝整批。撤销一次恢复整组。

命令设置 `"preview": true` 后，宿主逐片段显示属性原值与建议值。引用带预览的命令也必须确认。
取消不执行任何步骤。确认仅可使用一次，目标或扩展版本失效后需重新运行。
[变换工具](examples/transform-panel.json) 中的「预览缩小并淡化」可用于验证多选和一次撤销。

## 检查器快捷操作

选中一个可编辑且具有缩放参数的视频片段，检查器在变换下方提供快捷操作。
[内置工具](../../crates/mondrian-app/src/app_ui/extensions/clip_actions.json)提供旋转和重置预览。
包可用 `"clip_actions": ["inset","restore"]` 提供另一组操作。最多 8 个不重复的本包命令，
展开后须只写片段属性，不能切工作区、移动播放头或调用删除等动作。

安装[镜头工具](examples/shot-panel.json)和[数据导入](examples/shot-data.json)后，可在管理器中
选择其中一个，或恢复内置实现。命令行设置后等待工作台自动刷新。

```sh
mondrian --extension clip-actions studio.shots
mondrian --extension clip-actions studio.shot-data
mondrian --extension clip-actions default
```

安装顺序不改变选择。停用、移除、升级或回退当前提供者时恢复内置实现。若撤权后没有可用操作，也会恢复内置实现，重新授权后需重新选择。
重新启用不会自动接管入口。切换不改动项目、面板布局或原有参数控件。

## 导出镜头清单

```sh
mondrian --extension install docs/extensions/examples/shot-list.json --allow-selection --allow-save
```

按需要的顺序选中音视频片段，从「编辑」导出，或打开[镜头清单面板](examples/shot-list.json)核对后导出。
即使轨道锁定也能读取。每次保存都由用户选择新文件，沿用下方的保存限制，不需要编辑权限。

`{"save_shot_list":["track_kind","duration","scale"]}` 必须是展开后的唯一操作。
列名与面板读数相同，不能为空或重复。默认单选，`multiple: true` 最多 32 段，文件上限 16 KiB。
每一行与 `columns` 逐项对应，以下示例表示一段时长 3/2 秒的音频。

```json
{"api":1,"kind":"shot_list","columns":["track_kind","duration","scale"],"rows":[["audio",{"numerator":"3","denominator":"2"},null]]}
```

`track_kind` 为 `audio` 或 `video`，`track_locked` 为布尔值。时间用分子、分母十进制字符串精确表示秒数，
不含显示时间码偏移。变换沿用设置的数值单位，音频行的变换为 `null`。文件不含对象 ID 和路径，不能作为镜头设置导入。

## 镜头设置交换

```sh
mondrian --extension install docs/extensions/examples/copy-shots.json --allow-selection --allow-copy
mondrian --extension install docs/extensions/examples/paste-shots.json --allow-edit --allow-paste
mondrian --extension install docs/extensions/examples/save-shots.json --allow-selection --allow-save
```

在编辑菜单运行[复制示例](examples/copy-shots.json)，将选中视频片段的缩放和不透明度复制为 JSON。
后台写入完成后再粘贴。复制会覆盖系统剪贴板，已发出的写入无法通过撤权或项目撤销收回。
读写冲突时会立即报错。正常退出须等待操作结束。
`{"copy_settings":["scale","opacity"]}` 展开后必须是唯一操作。按声明顺序采样，字段不能重复；
多选需声明 `multiple: true`，最多共 32 个属性值。可以读取锁定轨道。此权限不允许读取剪贴板或写入任意文本。

在「编辑 → studio.save-shots」运行[保存示例](examples/save-shots.json)，选择一个新的 JSON 文件。
`{"save_settings":["scale","opacity"]}` 与复制共用字段、数量和顺序约束，展开后必须是唯一操作。
`save` 只允许调起系统保存对话框，每次由用户指定目标，不授予目录、覆盖、导入或剪贴板权限。
重名时保留原文件。用户确认后宿主在后台写入当前快照，撤销和停用扩展都不会删除文件。
正常退出前请等状态栏报告结果。可在另一项目用下方的导入命令预览和应用。

切到目标项目，按对应顺序选中同样数量的可编辑视频片段，运行「编辑 → studio.paste-shots → 预览粘贴的镜头设置…」。
[粘贴示例](examples/paste-shots.json)使用 `{"paste_settings":["scale","opacity"]}`，展开后也必须是唯一操作。
宿主只接受下述镜头数据格式，不把剪贴板文本交给扩展，也不支持用作 Wasm 输入。
粘贴在后台读取。取消后结果作废，系统读取返回前，不能再次发起扩展复制、粘贴或正常退出。
粘贴始终先预览，即使命令省略 `preview`。预览后更换剪贴板不会改变待确认的值。确认后可一次撤销。
粘贴使用独立的 `paste` 和 `edit` 授权，文件导入使用 `metadata` 和 `edit`。

```sh
mondrian --extension install docs/extensions/examples/shot-data.json --allow-edit --allow-metadata
```

选中两个未锁定的视频片段，打开「窗口 → studio.shot-data → 镜头设置」，点击「导入镜头设置」，
选择[示例数据](examples/shot-data-input.json)。复核片段位置、缩放和不透明度后确认。一次撤销恢复两段。

[命令](examples/shot-data.json)以 `{"import":["scale","opacity"]}` 结尾。每次由用户选一个
不超过 16 KiB 的 API 1 JSON 文件。按当前选择顺序一段一行，每行按声明顺序给出各属性，
不能指定路径或目标。任何一行不匹配都会拒绝整批。宿主读完文件后不再需要原文件，
不向扩展交出路径、文件句柄、原始字节或项目原值。复核必需，撤销只影响项目修改。
取消会丢弃结果并让出窗口。断开的存储设备可能延迟返回，包读取、镜头导入和保存共享 4 个文件操作名额，
用尽时请等已有操作返回后重试。

## 受限 JavaScript 变换

[示例](examples/javascript-match.json)使用内置轻量运行时按精确时间找到最早镜头，并统一选中镜头的缩放。
安装后在「编辑」菜单运行，查看差异及脚本输出，再确认。一次撤销恢复整批修改。

```sh
mondrian --extension install docs/extensions/examples/javascript-match.json --allow-selection --allow-edit --allow-compute
```

命令步骤的 `javascript` 对象声明 `api: 1`、`reads`、`fields` 和 UTF-8 `source`。
`function transform(clips)` 接收按选择顺序排列的对象，只含已声明字段。
变换字段使用 `position`、`scale`、`anchor`、`rotation_degrees` 和 `opacity`；
`timeline_start`、`timeline_end`、`duration` 为只读的精确时间（`numerator`、`denominator` 十进制字符串，可用 `BigInt` 比较）。
返回每段一行且只包含 `fields` 中的完整写入对象，例如：

```js
function transform(clips) {
    console.log("Matching", clips.length, "shots");
    return clips.map(() => ({ scale: clips[0].scale }));
}
```

脚本上限 64 KiB，计算堆 16 MiB、栈 256 KiB、解释器执行 1 秒，使用三端独立受限进程。
支持同步 ECMAScript、`console.log(...)`、`print(string)` 与带源码行号的错误诊断。
无文件、网络、项目句柄及通用宿主调用；输出文本限 4 KiB。
### 受控网络镜头数据

可在包内声明固定 HTTP(S) GET 目标，复用与文件导入相同的镜头数据格式和编辑预览。
例如将 [镜头数据](examples/shot-data-input.json)放在本地 HTTP 服务目录，命令可声明：

```json
{
  "fetch": {
    "endpoint": {
      "url": "http://127.0.0.1:8765/shot-data-input.json",
      "scope": "local"
    },
    "fields": ["scale"]
  }
}
```

在声明 `optional_permissions: ["network"]` 时单独启用联网权限（CLI 为
`mondrian --extension grant <id> network`），编辑权限仍独立。复核显示完整目标与地址范围；
`public`（默认）仅连接公有地址，局域网与回环等本地目标须明确选择 `local`。
请求阶段解析并固定已校验地址，HTTPS 使用系统信任根；禁止重定向、代理、URL 凭证、
环境凭证或 Cookie。响应在既有文件格式及大小限制内。最多四项网络任务并发，每项限时十秒，
取消、撤权及切换项目后迟到的结果不能产生项目修改。项目 Undo 只撤销已确认的编辑。

Wasm、JavaScript、签名原生计算及可选运行时也可将输入声明为
`"input":{"network":{"url":"https://example.com/shots.json","scope":"public"}}`。
宿主仅将已授权、声明字段的数据交给该实例，无通用套接字或项目数据访问权限。
同一 Provider 的不同来宾独立复核、读取与撤权。

### 可选 TypeScript 运行时

[独立 SDK](../../sdk/extensions/typescript/Cargo.toml) 构建签名运行时所需的单一原生可执行文件；普通应用构建不包含 TypeScript 编译器。

```sh
cargo build --release --locked --manifest-path sdk/extensions/typescript/Cargo.toml
```

按批量计算协议登记生成的 `mondrian-typescript-provider`（Windows 为 `.exe`），声明
`"script_language":{"name":"TypeScript","extension":"ts","comment":"slash"}`，再签名安装和导入映像。原生编辑器可直接选择该运行时，保存、复核运行和转正式命令。支持单文件类型转译、精确时间值、与内置 JS 相同的选择变换和源码位置诊断。无外部模块加载、完整类型检查器或浏览器/Node API。SDK 使用锁定的 Oxc 0.153.0 及共享 QuickJS 执行逻辑。

### 可选 Python 运行时

[CPython SDK](../../sdk/extensions/python/build.py) 通过 `batch-transform` 公共协议构建多文件制品。开发者使用可信的 CPython 3.12 或更新版本的共享库与头文件发行版及本机 C 编译器。运行时可携带自己的纯 Python 和原生依赖。明确指定已下载且核验 SHA256 的架构匹配 wheel，仅在临时制品目录离线安装，不运行源码构建流程：

```sh
python sdk/extensions/python/build.py --python /absolute/path/to/python --output python-runtime.zip
# 有额外 wheel 时附加 --wheel <SHA256>=/absolute/path/to/file.whl
```

使用输出的 `bundle` 大小声明，并计算该 ZIP 的 BLAKE3 摘要，将对应平台目标放入签名提供者清单。安装、导入和握手复用上面的管理器或 CLI。使用 `runtime` 命令的 `source` 定义 `transform(clips)`，字段和时间值与 [批量计算协议](#批量计算提供者协议-1) 一致。Python 依赖属于对应制品的私有环境，更新须重新签名及复核。Windows 构建工具仅对制品中的私有 DLL 副本处理已确认可省略的桌面激活清单，不接受其他 Side-by-side 依赖；不修改源发行版或 wheel。本机系统 API、窗口、任意文件和网络不属于该服务契约。

### 原生脚本编辑器

从「编辑」菜单打开脚本编辑器。内置 JavaScript 始终可选；已批准的签名批量计算提供者可在声明中加入
`"script_language":{"name":"Python","extension":"py","comment":"hash"}`（亦可使用 `"comment":"slash"`）。编辑器按提供者 ID 区分同语言环境，选择不改变现有源码。在编辑器输入所选语言的 `transform(clips)` 源码。选择该脚本需要读取和写入的字段，复核运行范围后确认本次运行。源码、授权字段、项目或选区变化会使复核失效。运行可取消；成功结果展示可复制的输出和批量变更预览，确认后可一次撤销。

可打开或保存与当前语言匹配的单文件（例如 `.js`、`.py`）。编辑器保存的第一行以对应的行注释引出 `mondrian-script ` 及 API 版本、读取和写入字段、可选运行时公钥/ID/最低修订号和语言声明。打开带头部的文件恢复其运行时要求；缺失或已撤权的运行时不执行。打开未带声明的普通源码时沿用当前语言与字段选择，运行仍须重新复核。

编辑器也可将当前脚本生成正式扩展包，通过常规安装和权限复核后，在编辑菜单或配置的[快捷键](#为扩展分配快捷键)中运行。临时授权不会随文件或包持久化。可选语言生成相同 Provider 绑定的正式 runtime 命令。当前公开脚本接口覆盖选择变换，其他创作操作继续按公共接口扩展。

编辑菜单的 **Record Transform Macro** 可录制当前选区的公共绝对/相对变换及完成的原生参数手势，停止后打开可编辑的 JavaScript。选择、时间或项目变化终止当前录制；取消手势不生成步骤，不支持的编辑会提示。录制的脚本以当前选区为输入，仍由同一编辑器复核、预览及一次撤销。Windows、Ubuntu、macOS 均已通过真实回放。

## 受限 Wasm 变换

仅为可信包授权。开发时将编辑器和 Worker 构建到同一目录。

```sh
cargo build --locked -p mondrian-extension-runtime --bin mondrian-extension-worker
cargo build --locked -p mondrian-app --bin mondrian
mondrian --extension install docs/extensions/examples/wasm-scale.json --allow-selection --allow-edit --allow-compute
```

扩展出现后选中视频片段，在编辑菜单运行「预览缩小一半」。取消不写项目，确认后一次撤销整批。
[示例](examples/wasm-scale.json)默认采用标量接口，`wasm.fields` 给出有序读写字段，`wasm.module` 为二进制字节数组。
默认从选中片段取值。改用 `"input":"metadata"` 时，按上述文件规则提供 `fields` 中的值，
用 `--allow-metadata` 取代此步骤的 `--allow-selection`。其他读取选择的命令或布局仍需单独授权。
一次命令只能有一个变换，不能混合其他属性写入。标量接口按片段逐行调用导出的
`transform(i32, f32) -> f32`，下标从每行第一个标量的 0 起算。模块不得导入服务。
Linux 须允许 `close_range(CLOSE_RANGE_CLOEXEC)`（[Linux 5.11 起提供](https://man7.org/linux/man-pages/man2/close_range.2.html)）。无法限制句柄继承时，预检和执行都拒绝启动。
缺少 Worker、超时、内存超限或结果无效时整批失败。[运行限制](implementation-plan.md#e2执行容器与权限技术验证)不构成操作系统沙箱。

模块执行被拒绝、返回非法帧、超时或进程异常退出时，工作台会暂停当前包和依赖它的扩展，
并回退到内置检查器操作。安装清单和授权不变。可在扩展管理器复制诊断，修复后重载扩展
或安装替代版本，再手动重试。重载不会重放命令。取消、输入文件错误和 Worker 就绪超时不会暂停包。

### Wasm 模块 ABI v1

模块是无导入、无启动函数的 Wasm 二进制，最多 16 KiB、1 页线性内存、1 张有界表（上限 256）。
一次请求共用 100000 燃料、最大递归深度 64。安装预检实例化并核对导出类型，不调用导出。
每次执行使用独立实例。只分发模块字节和清单，宿主与 Worker 的通信格式不属于 ABI。

- 标量模式省略 `abi`。导出上文的 `transform`，按 `fields` 顺序展开，二维向量依次为 x、y。
  每批最多 64 个标量。输入输出均须为有限的 `f32`。
- 批量模式声明 `abi.batch_v1.reads`。导出线性内存 `memory`、`buffer_v1() -> i32` 和
  `propose_v1(count: i32, reads: i32, writes: i32) -> i32`。读取任何时间字段时改用
  `timed_buffer_v1() -> i32` 获取起始字节偏移。整块缓冲区须在内存内，数据采用小端序。
  一批 1–32 行。后两个参数是读取和写入位掩码，分别来自 `reads` 与 `fields`，均非零。
  每行视觉数据固定 32 字节，未声明通道须逐位为零。输出在原位置覆盖，未写字段也要清零。

| 字段 | 掩码 | 行内字节偏移 | 类型 |
| --- | ---: | ---: | --- |
| `position` | 1 | 0 | 两个 f32 |
| `scale` | 2 | 8 | 两个 f32 |
| `anchor` | 4 | 16 | 两个 f32 |
| `rotation_degrees` | 8 | 24 | f32 |
| `opacity` | 16 | 28 | f32，0 到 1 |

读取时间时，从缓冲区偏移 `count × 32` 处追加同序的时间行，每行 48 字节。
`timeline_start`、`timeline_end`、`duration` 掩码依次为 32、64、128，
行内偏移为 0、16、32。每项是一对有符号 i64，表示秒数的分子和正分母。
未声明项为 `(0, 0)`。时间只读，宿主只读回视觉行。
`propose_v1` 返回 0 表示提交候选结果。非零、陷阱、越界、超限、非有限值或非法输出会整批拒绝。
[独立模块用例](../../crates/mondrian-extension-runtime/tests/batch_abi.rs)覆盖导出、边界与精确时间，
[Worker 用例](../../crates/mondrian-extension-runtime/tests/worker.rs)覆盖标量、导入、限额和恢复。

### 从 C 或 C++ 源码构建

使用与 Rust 相同的模板和 [build.py](../../sdk/extensions/build.py)。将 `wasm.source` 换为模板目录树内的
`.c` 或 `.cpp` 文件。作者端需要 Clang 和 wasm-ld。可将 `MONDRIAN_CLANG` 设为
Clang 可执行文件路径。若驱动默认查找的版本化链接器不存在，可将 `MONDRIAN_WASM_LD`
设为实际的 `wasm-ld` 文件路径。只构建可信源码，编译过程具有本机权限。用户安装生成的 JSON 即可。
使用独立环境的 C11 或 C++17 子集，不链接标准库，禁用 C++ 异常和 RTTI，勿依赖全局构造函数。

默认由 Clang 生成 wasm32 目标代码。若编译器仅能生成 LLVM 位码，可显式设置
`MONDRIAN_WASM_LTO=1`，由能读取该位码的 wasm-ld 生成目标代码。以下配置已在 Apple Silicon
的 Apple Clang 21 与 Rust 1.97.1 工具链上验证。版本不匹配将导致构建失败。

```sh
export MONDRIAN_CLANG=/usr/bin/clang MONDRIAN_WASM_LTO=1
export MONDRIAN_WASM_LD="$(rustc --print target-libdir)/../bin/gcc-ld/wasm-ld"
```

引入 [mondrian.h](../../sdk/extensions/mondrian.h)，标量模式实现
`float md_transform(uint32_t component, float value)`。批量模式下，`input` 是只读变换数组，
没读时间时 `timing` 为空指针。输出数组已清零，逐行设置 `fields`，必须与声明的写掩码一致。
例如使用下方匹配首个片段的模板，可将以下代码保存为同目录的 `match.cpp` 并修改模板中的源文件名。

```cpp
#include "mondrian.h"

int md_propose(const MdBatch *batch, MdProposal *out) {
    if (batch->reads != MD_SCALE || batch->writes != MD_SCALE) return 1;
    for (uint32_t i = 0; i < batch->count; ++i) {
        out[i].values.scale[0] = batch->input[0].scale[0];
        out[i].values.scale[1] = batch->input[0].scale[1];
        out[i].fields = MD_SCALE;
    }
    return 0;
}
```

### 从 Rust 源码构建

[构建工具](../../sdk/extensions/build.py)需要 Python 3.9+、Rust 和同一构建目录的编辑器与 Worker。
仅编译可信的开发源码。编译器使用开发者本机权限，安装包不会触发编译。
以下命令在仓库根目录运行，Windows 将编辑器路径换成 `target/debug/mondrian.exe`。

```sh
rustup target add wasm32v1-none
python sdk/extensions/build.py docs/extensions/examples/rust-inset/template.json inset.json --editor target/debug/mondrian
target/debug/mondrian --extension install inset.json --allow-selection --allow-edit --allow-compute
```

[模板](examples/rust-inset/template.json)用 `wasm.source` 引用同一目录树中的
[Rust 文件](examples/rust-inset/inset.rs)。实现 `pub fn transform(component: u32, value: f32) -> f32`。
按字段顺序展开标量，示例的第 0、1 项是横纵缩放，第 2 项是不透明度。当前只支持单文件入口和
`no_std` 环境。工具编译后调用编辑器的 `--extension check` 预检整个候选包并输出 JSON 报告。
仅在校验成功后创建新的单文件包，输出目录需支持硬链接。重复构建请选择新输出名，升级时提高修订号。
安装后在编辑菜单预览缩小与淡化。模块检查不会调用变换，陷阱、超时和非法结果仍由运行时处理。

### 比较多个片段

[匹配缩放](examples/rust-match/match.rs)读取首个选中片段的缩放，用它对齐其余片段。
按上节准备编译目标，运行以下命令。选择两个缩放不同的视频片段，在编辑菜单预览匹配。
确认前项目不变，确认后撤销一次应恢复两段，其他属性保持不变。

```sh
python sdk/extensions/build.py docs/extensions/examples/rust-match/template.json match.json --editor target/debug/mondrian
target/debug/mondrian --extension install match.json --allow-selection --allow-edit --allow-compute
```

[模板](examples/rust-match/template.json)在 `wasm` 中声明 `"abi":{"batch_v1":{"reads":["scale"]}}`。
`reads` 列出输入，`fields` 只列输出，两者可不同，均须非空且不重复。使用 `"input":"metadata"`
时按 `reads` 顺序提供文件字段，模块不会收到选择原值。声明 `multiple: true` 才能多选。
实现 `pub fn propose(input: &[Clip], output: &mut [Clip])`，通过 `use super::Clip;` 导入类型。
一次调用覆盖整组，按选择顺序一段一行。未读取的属性为 `None`。输出初始为空，每行都要
恰好填上声明的字段，包括值未变的片段。仍受每事务 32 个属性写入的总上限约束。

### 按时间线位置整理镜头

[最早镜头](examples/rust-earliest/earliest.rs)用 `"reads":["timeline_start","scale"]` 选择时间线上最早的片段。
起点相同则按选择顺序取第一个。编译安装后，先选较晚片段再选较早片段，比较两个匹配命令的预览。

```sh
python sdk/extensions/build.py docs/extensions/examples/rust-earliest/template.json earliest.json --editor target/debug/mondrian
target/debug/mondrian --extension install earliest.json --allow-selection --allow-edit --allow-compute
```

选中片段的 `batch_v1` 可单独或组合读取 `timeline_start`、`timeline_end`（排他）和 `duration`。
用 `input[i].timing.timeline_start` 等访问，未声明项为 `None`。`Time` 的 `numerator() / denominator()`
表示精确分数秒，不含显示时间码起点。用 `is_before` 比较，避免先舍入到帧或浮点秒。
时间不能放入 `fields` 或 `output`，文件输入也不能读取片段时间。需要用当前 SDK 编译带时间输入的模块。

## 组合布局与相对调整

在「偏好设置 → 扩展」中从文件安装[变换工具](examples/transform-panel.json)，或运行

```sh
mondrian --extension install docs/extensions/examples/transform-panel.json --allow-selection --allow-edit
```

在「窗口 → studio.transform」打开面板，选择一个未锁定的视频片段。先放大一倍，再执行
「缩小并淡化」。一次撤销应回到放大后的状态，并恢复先前的不透明度。
多选时可用「缩小一半」和「放大一倍」。单片段读数显示破折号，不把首个片段当作整组值。

- `layout` 的容器是 `row` 和 `column`，叶子为 `{"button":"命令ID"}` 或 `{"value":"字段名"}`。
  根节点计入深度，每组 1 至 8 项，最多 5 层、32 个节点。按钮沿用本包命令的标题和翻译。
- `value` 和 `adjust` 需要读取授权 `--allow-selection`。写入还需要编辑授权 `--allow-edit`。
  原生 `value` 读取单段，Web 的 `reads` 按选择顺序读取。选择超限、重复或错轨时整组无效，
  原生显示破折号，Web 清空读数。锁定轨道仍可读，变换批写仍要求全部是未锁定视频片段。
- 两种面板均可读 `track_kind`、`track_locked`、`timeline_start`、`timeline_end`（不含该点）和 `duration`。
  按序列帧率就近取整并显示帧数或时间码，时长不加序列起始偏移。这些字段只读，
  不接受 `set`、`adjust` 或 Wasm 写入。音频片段也能读时间，变换显示破折号。
  视频变换按播放头对应的片段本地创作时间读取，超出片段时限制到边界。
- `adjust` 字段与 `set` 相同。位置、锚点和角度用加法，缩放按轴相乘，不透明度乘非负系数。
  所有输入读取同一份修改前状态。结果非有限或不透明度越界会拒绝整批，禁止重复写同一属性。

## 语言与安装边界

`translations` 的 `target` 必须是自身或直接依赖，`labels` 按目标本地 ID 匹配，缺失时显示原始标题。宿主 `languages` 使用规范化语言标记和 Fluent 消息 ID，仅接受单行文本及简单命名参数（如 `{ $name }`）。内置 `zh-CN`、`en-US` 不可覆盖。缺失的宿主消息回退到中文。已保存的语言包缺失时保留偏好并临时使用中文。

只给可信来源授权。注册宿主语言或翻译其他包都需要语言授权（CLI 使用 `--allow-language`），因为它们能改变用户看到的操作名称。包名解决寻址和冲突，不能证明发布者身份。同 ID 更新需要更高的正整数 `revision`，保留启停状态，权限随每次安装重新指定。先禁用依赖方再禁用被依赖包，卸载时要先移除所有依赖方。

每包上限 1 MiB，本机应用数据目录的 `workbench-extensions.json` 上限 8 MiB、128 包、512 个启用的命令和窗口。写入互斥，完整校验后原子替换。缺失或循环依赖、重复 ID、冲突的启用语言或翻译都会阻止变更。

自定义控件、扩展自带脚本、原生代码、在线分发和跨包命令调用仍待验证。参见[架构](../architecture/extension-system.md)、[实施计划](implementation-plan.md)、[术语](../domain/extensions.md)和 [ADR 0011](../adr/0011-use-managed-extension-platform.md)。[源码级效果 SDK](effects/README.md) 与 [OpenFX/VST3/CLAP](../architecture/native-plugin-hosts.md) 有独立的执行与资源契约。
