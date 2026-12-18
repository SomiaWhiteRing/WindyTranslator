# 原生桌面程序和外部调用

## 运行边界

`WindyTranslator.exe` 在同一个进程里运行 Slint 和 Rust 任务线程。主程序启动和翻译任务不加载 Python，也不查找 Python 虚拟环境。默认配置从 `native/backend/defaults.json` 编译进程序。配置信息、日志、字典和 Works 仍以主程序目录为基准。源码目录使用 `modules`，发行目录使用 `_internal/modules`。

- `native/desktop` 管理窗口和界面模型。消息通过进程内通道传递。图片在内存中传递 RGBA 像素。
- `native/backend` 管理工程、编辑、图片、翻译 API、字典、引擎工具、配置与更新。外部 EXE 仍负责 EasyRPG Kai 字形、RPGRewriter 的 LCF 转换以及 WOLF 数据转换。
- `native/project_index` 提供 Rust 工程索引，直接链接进主程序。`native/windy_core` 为已有外部 Python 使用者提供可选的扩展接口。编译扩展不影响主程序。
- `windy_client.py` 为独立 Python 工具提供标准库客户端。旧版 Python 源码仍供既有回归、工具及迁移比对使用。它们不参与桌面程序的发布和运行。旧的 Python 桌面管道后端和 PyInstaller 构建入口已移除。

## Python 调用

在 Python 3.10 或更新的环境中，将客户端放在 EXE 同级、发行目录的 tools 下，或显式传入 EXE 的路径。下例只读取工程及其进度。首次打开未登记的 RM 工程可能生成项目设置。

```python
from windy_client import WindyClient

with WindyClient(r"D:\WindyTranslator\WindyTranslator.exe") as client:
    events = client.open_project(r"D:\Games\示例")
    groups = client.search("勇者")
    for group, title, done, issues, total, available, pending in groups:
        print(group, title, done, issues, total)
```

每个客户端独占一个会话。先消费完当前请求的事件，再提交下一项。不要把整个协议流打印到日志，配置交互可能包含私有信息。

| 用途 | Python 调用 |
| --- | --- |
| 查询进度 | `client.search()` |
| 进入一组 | `client.request("pairs", name=groups[0][0])` |
| 关闭分组 | `client.request("pair", action="close")` |
| 打开图片 | `client.request("pictures")` |
| 选择图片 | `client.request("picture", action="choose", name=filename)` |
| 关闭图片 | `client.request("picture", action="close")` |
| 读取外部文件变化 | `client.request("refresh")` |
| 内置字数统计 | `client.run_tool("text_word_counter", "original").wait()` |

## 小工具

桌面读取 `tools/<id>/manifest.json`，解析工程路径、资源和启动选项。工具在独立子进程运行，主窗口接收输出和退出码。可用的运行方式见[接入规范](../tools/小工具文档.md)。

- `builtin` 通过 `WindyTranslator.exe --run-tool <id>` 调用已编译的 Rust 工具。清单中的 `entry` 必须等于已注册的 ID。逻辑位于 `native/backend/src/builtin`，窗口位于 `native/desktop/ui/builtin.slint`。
- `exe` 可启动独立编译的 Rust 等 Windows 程序。
- `host_python` 的两个 JerryHOEI 工具由桌面调用私有解释器运行。其他脚本仍可提供同名 EXE，或者由外部 `WindyClient.run_tool` 使用调用方环境运行。

### 两个 Tk 工具的运行环境

发行包的 `_internal/tool-python` 由 `scripts/prepare_tool_python.py` 在构建时生成，源码环境从 `build/tool-python` 加载。运行时只按清单中的 ID 和入口文件名匹配 `rm2k3_asset_auditor/rm_asset_auditor.py` 与 `rpg_maker_proofreading/workbench_app.py`。文件夹中包含 CPython 3.11、裁剪过的标准库、Tcl/Tk、openpyxl、et_xmlfile 和必要的动态库。主程序不会调用系统 Python、pip 或在线安装器。

启动器在子进程中设置 Tk 的库路径，并只为本次运行加入工具自身和公共客户端目录。与 Rust 工具共用工程参数、专业模式快捷入口、日志和退出状态。素材检查器仍用自带的 `resources/lcf2xml.exe`。第三方工具不能仅靠修改作者字段启用这个运行时。

| 工具 ID | 功能 | 主要参数 |
| --- | --- | --- |
| `database_name_repair` | 数据库名称修正 | `--project`、`--rpgrewriter`、`--easyrpg` |
| `install_mojibake_rtp` | 补齐乱码 RTP | `--project`、`--rtp-collection` |
| `rm2k3_save_refresh` | 存档地图重载 | [存档选择、备份及恢复](../tools/rm2k3_save_refresh/README.md) |
| `text_word_counter` | 原文或译文字数统计 | [统计命令](../tools/text_word_counter/README.md) |
| `translation_issue_review` | 译文问题审阅 | `--translated-dir`、`--game-path`、`--initial-fallback-csv`、`--font-language` |

单独运行 `WindyTranslator.exe --run-tool translation_issue_review` 可选文件并另存为。传入译文路径或目录时进入工程模式，保存或关闭时写回已确认的修改。旧的规则文件仍使用 `.linecheck_rules.json`，使用 Rust 的 fancy-regex 引擎，支持常用捕获组、前后查找和替换引用。复杂 Python 正则可能有语法差异，请先预览再应用。

## 进程协议

其他语言也可启动 `WindyTranslator.exe --stdio`。每条消息占一行 UTF-8 JSON。收到 `ready` 后发送含 `op` 和递增 `request_id` 的对象。切换路径时使用新的 `epoch`，后续请求使用同一代次。响应中的 `event` 表示消息类型。图片事件的 `png` 字段为 Base64 编码的 PNG。遇到 `failed` 时读取 `text`，再消费同一请求的 `done`。结束会话发送 `{"op":"close"}` 并等待进程退出。交互式操作可能要求确认，自动化脚本不应直接操作未备份的工作目录。

## 兼容范围

保留按脚本分组的翻译 JSON、共用图片引用、计数块、字典 CSV 和原有工程锁。Rust 会读写原有工程。当前的位图扫描采用精确字模匹配，复杂底纹、颜色样式、自动扩张和非标准分帧需要用副本检查。导入检查和正式导入使用相同的图片检查路径。

MV/MZ 与 VX Ace 主要覆盖标准事件、选项和数据库文本。插件专用标记、脚本内部词条、共享 Marshal 对象和 WOLF 动态引用仍有兼容差异。对不确定的共享字符串、标识和脚本结构，保留原数据并返回失败。建议首次验证使用完整工程副本，将导出、翻译、释放和写回分步核对。
