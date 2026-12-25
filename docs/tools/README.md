# 小工具插件接入

WindyTranslator 会扫描程序目录下的 `tools` 文件夹。每个直接子目录必须包含一个 `manifest.json` 才会被识别。

## 目录结构

```text
tools/<tool_id>/
  manifest.json
  entry.py
  vendor/              # 可选：工具独有的 Python 依赖
  resources/           # 可选：工具资源或外部程序
```

## 运行方式

`category` 区分 `gui` 和 `cli`：GUI 工具保留自己的窗口，CLI 工具的标准输出会显示在小工具日志框中。工具启动方式由 `runtime` 决定。

- `host_python` 使用源码目录的 `build/tool-python` 或发行目录的 `_internal/tool-python` 启动脚本，缺少运行环境时可使用同名 EXE。
- `builtin` 使用 `WindyTranslator.exe --run-tool <id> <参数...>` 启动已注册的 Rust 工具。
- `exe` 直接启动 `entry` 指定的程序。

工具入口应保持原有 GUI 行为：不带参数时按原流程打开；收到 `--initial-*` 参数时只预填或自动读取初始路径。

## 参数类型

支持 `game_path`、`current_game_file`、`modules` 和 `fixed`。`game_path` 可选 `source`，用于传递游戏目录内的固定子路径；`modules` 必须填写 `source`，用于指向主程序 `modules` 根目录下的文件，宿主会根据开发运行或打包运行解析成实际绝对路径。主程序只按这些声明生成参数，不执行 Manifest 中的 shell 模板。

## 启动预设

`launch_options` 是可选的固定启动预设列表。定义预设时，每一项提供完整的 `arguments`；工具页面默认选中第一项。顶层 `arguments` 必须为空或省略，且不会与预设参数合并。

| 字段 | 规则 |
| --- | --- |
| `id` | ASCII 字母、数字和下划线组成的唯一标识。 |
| `name` | 下拉框显示的非空名称。 |
| `arguments` | 非空的完整参数数组。 |

可选的顶层 `launch_options_label` 决定下拉框左侧的名称，省略时为“启动选项”。它只能与 `launch_options` 一起使用。

## 专业模式快捷入口

工具可在 Manifest 中添加 `"pro_shortcut": {"short_name": "问题审阅"}`，声明支持专业模式快捷入口。`short_name` 必须是非空单行字符串，建议使用 2–6 个汉字。省略该字段的旧工具仍可正常启动，不显示注册项。

用户在“小工具”Tab 选择工具后，通过“启动工具”右侧的“设为快捷工具”单选项注册。所有工具共用一个位置，位于专业模式“5. 翻译JSON文件”行的“配置”按钮左侧；按钮显示简称，点击直接启动工具，无需切换 Tab。浏览或启动其他工具不会改变注册。

注册时同时保存当前启动预设。更改已注册工具的启动预设会同步保存；刷新列表和重启后继续使用保存的预设。快捷启动使用当前游戏路径及工作目录，复用普通启动的检查和进程管理，输出也显示在主窗口日志中。

用户选择保存在 `app_config.json` 的 `tools.pro_shortcut` 中，包含 `tool_id` 和 `launch_option_id`。新版启动会为缺少配置的旧版自动补齐并保存，默认注册 `translation_issue_review`（问题审阅），保留既有工具设置及已有绑定。已注册工具、入口或预设不可用时，快捷按钮禁用；到“小工具”Tab 刷新、修复工具或重新注册即可恢复，不会自动换成其他工具。

## 发布要求

不要在启动时安装依赖。工具独有依赖放入 `vendor/`，外部二进制文件列入 `resources`。必须随工具保留许可证和第三方声明。

完整字段和示例见 `manifest.schema.json` 与 `example-manifest.json`。
