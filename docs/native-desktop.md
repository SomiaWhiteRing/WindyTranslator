# 原生桌面程序和外部调用

## 运行边界

`WindyTranslator.exe` 在同一个进程里运行 Slint 和 Rust 任务线程。主程序启动和翻译任务不加载 Python，也不查找 Python 虚拟环境。默认配置从 `native/backend/defaults.json` 编译进程序。配置信息、日志、字典和 Works 仍以主程序目录为基准。源码目录使用 `modules`，发行目录使用 `_internal/modules`。

- `native/desktop` 管理窗口和界面模型。消息通过进程内通道传递。图片在内存中传递 RGBA 像素。
- `native/backend` 管理工程、编辑、图片、翻译 API、字典、引擎工具、配置与更新。外部 EXE 仍负责 EasyRPG Kai 字形、RPGRewriter 的 LCF 转换以及 WOLF 数据转换。
- `native/project_index` 提供 Rust 工程索引，直接链接进主程序。`native/windy_core` 为已有外部 Python 使用者提供可选的扩展接口。编译扩展不影响主程序。
- `windy_client.py` 为独立 Python 工具提供标准库客户端。源码入口 `main.py` 在启动桌面时调用 Rust 程序，`core/tools` 只供 Python 小工具兼容入口和清单检查使用。查阅字典和翻译行为时，从 [字典读写与生成](../native/backend/src/dictionary.rs)、[请求与校验](../native/backend/src/api.rs) 和 [翻译流程说明](translation-reliability.md) 开始。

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
- `host_python` 使用随附的精简解释器启动工具目录中的 Python 脚本。没有这个运行环境时仍可使用脚本同名 EXE。外部 `WindyClient.run_tool` 使用调用方的 Python 环境。

### 小工具运行环境

发行包的 `_internal/tool-python` 由 `scripts/prepare_tool_python.py` 在构建时生成，源码环境从 `build/tool-python` 加载。内含 CPython 3.11、裁剪的标准库、Tcl/Tk、openpyxl、et_xmlfile 和必要的动态库。运行时无需下载依赖。每个工具单独启动，加载对应目录及 `vendor`，不依赖系统 Python 环境。工具可读写当前用户的文件，请只安装可信脚本。

旧版五个 Python 文件名仍可用于命令行调用，会将参数转发至同一发行目录的 Rust 程序。工具的内部 Python 类和函数不作为公共 API 提供。启动项按工具 ID 和预设 ID 保留，专业模式快捷启动同时记录主日志。

### 工程兼容

打开 RM2000/2003 工程时自动按根目录中的 accord.dll、ultimate_rt_eb.dll 选择 2003 Steam、2003，均不存在时选择 2000。可以在初始化前更改选择。只有脚本目录的工程也可向工具提供输入。已有工程在缺少图片扫描记录、图片目录及待建索引标志，且存在原始脚本和工程数据时，会在工程锁内补扫一次。补扫保留原始脚本和当前译文，只插入图片块并合并原文索引。已有图片工程不重复扫描。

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
