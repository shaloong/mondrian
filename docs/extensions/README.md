# Mondrian Extension

Alpha API 1 支持本机声明式扩展。一个 UTF-8 JSON 文件可以注册工作台命令、菜单、模态工具窗口、扩展翻译或宿主语言。安装只读取数据，不执行脚本，也不改变项目文件。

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

**生效时间**　安装、升级、启停或移除后，在「帮助 → 重新加载扩展」刷新命令、工具窗口及扩展翻译。宿主语言资源有变化时需要重启，整次刷新保留旧版本，以免现有控件混用两份语言资源。旧菜单和对话框发出的过期操作会被拒绝。修改源文件后需要提高版本并重新安装。

## 编写命令

```json
{
  "api": 1, "id": "studio.shots", "revision": 1,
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

此例安装时需要 `--allow-edit`。调用走宿主现有动作队列、选择与撤销机制。工作区和焦点属于界面状态，不随项目撤销。执行时使用当前播放头和选择，素材菜单不隐式把右键位置转成时间线选择。

| 字段 | 规则 |
| --- | --- |
| `id` | 包名至少两段，以点分隔，最长 128 字节，保留 `mondrian.` 前缀。每段及本地 ID 用小写 ASCII 字母开头，可含数字和连字符，末尾不能是连字符，最长 48 字节。命令与窗口共用 `包名#本地ID` 空间 |
| `when` | 默认 `workspace`，也可要求活动序列 `sequence` 或时间线选择 `selection`。调用者继承所引用命令的条件，宿主仍会复核动作可用性 |
| `menus` | `edit`、`view`、`window` 或 `assets`。菜单按包 ID 分组。仅内部复用或用于按钮的命令可省略 |
| `windows` | 每个窗口声明 `id`、`title`、非空 `menus` 和 `buttons`。按钮引用 1 至 8 个本包命令。宿主负责模态、取消和关闭 |
| `steps` | 字符串调用内置命令，`{"command":"focus"}` 调用本包命令，`{"offset_frames":-12}` 按当前序列帧率相对定位，最早到第零帧。引用和展开内容合计最多 8 步，禁止循环 |

可以先执行以下任意工作区或面板动作，末尾最多接一个其他动作。

- 工作区 `workspace.` 后接 `editing`、`color`、`audio`、`compositing`、`export`。
- 聚焦 `panel.` 后接 `assets`、`viewer`、`timeline`、`inspector`、`effects`、`node_graph`、`export`。
- 导航 `transport.` 后接 `shuttle_stop`、`shuttle_reverse`、`shuttle_forward`、`go_to_start`、`go_to_end`、`step_back`、`step_forward`。也可使用非零帧偏移或 `edit.select_all`、`edit.deselect_all`。
- 授权编辑后可使用 `timeline.split_at_playhead`、`timeline.mark_in`、`timeline.mark_out`、`edit.duplicate`、`edit.delete_selection`、`edit.ripple_delete_selection`。

## 语言与安装边界

`translations` 的 `target` 必须是自身或直接依赖，`labels` 按目标本地 ID 匹配，缺失时显示原始标题。宿主 `languages` 使用规范化语言标记和 Fluent 消息 ID，仅接受单行文本及简单命名参数（如 `{ $name }`）。内置 `zh-CN`、`en-US` 不可覆盖。缺失的宿主消息回退到中文。已保存的语言包缺失时保留偏好并临时使用中文。

只给可信来源授权。注册宿主语言或翻译其他包都需要 `--allow-language`，因为它们能改变用户看到的操作名称。包名解决寻址和冲突，不能证明发布者身份。同 ID 更新需要更高的正整数 `revision`，保留启停状态，权限随每次安装重新指定。先禁用依赖方再禁用被依赖包，卸载时要先移除所有依赖方。

每包上限 1 MiB，本机应用数据目录的 `workbench-extensions.json` 上限 8 MiB、128 包、512 个启用的命令和窗口。写入互斥，完整校验后原子替换。缺失或循环依赖、重复 ID、冲突的启用语言或翻译都会阻止变更。

自定义停靠面板、脚本、原生代码、签名分发和跨包命令调用仍待验证。参见[架构](../architecture/extension-system.md)、[实施计划](implementation-plan.md)、[术语](../domain/extensions.md)和 [ADR 0011](../adr/0011-use-managed-extension-platform.md)。[源码级效果 SDK](effects/README.md) 与 [OpenFX/VST3/CLAP](../architecture/native-plugin-hosts.md) 有独立的执行与资源契约。
