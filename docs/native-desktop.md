# 原生桌面程序和外部调用

## 运行边界

`WindyTranslator.exe` 在同一个进程里运行 Slint 和 Rust 任务线程。界面不启动解释器，不导入 PyO3 扩展，也不查找 Python 虚拟环境。默认配置从 `native/backend/defaults.json` 编译进程序。配置信息、日志、字典和 Works 仍以主程序目录为基准。源码目录使用 `modules`，发行目录使用 `_internal/modules`。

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
| 外部字数统计脚本 | `client.run_tool("text_word_counter", "original").wait()` |

Python 脚本工具使用调用方自己的解释器和依赖。工具清单的参数解析在 Rust 端完成。桌面的小工具页直接启动独立 EXE，只有 Python 源码的工具可从外部客户端运行。程序不会自行寻找或安装解释器。

## 进程协议

其他语言也可启动 `WindyTranslator.exe --stdio`。每条消息占一行 UTF-8 JSON。收到 `ready` 后发送含 `op` 和递增 `request_id` 的对象。切换路径时使用新的 `epoch`，后续请求使用同一代次。响应中的 `event` 表示消息类型。图片事件的 `png` 字段为 Base64 编码的 PNG。遇到 `failed` 时读取 `text`，再消费同一请求的 `done`。结束会话发送 `{"op":"close"}` 并等待进程退出。交互式操作可能要求确认，自动化脚本不应直接操作未备份的工作目录。

## 兼容范围

保留按脚本分组的翻译 JSON、共用图片引用、计数块、字典 CSV 和原有工程锁。Rust 会读写原有工程。当前的位图扫描采用精确字模匹配，复杂底纹、颜色样式、自动扩张和非标准分帧需要用副本检查。导入检查和正式导入使用相同的图片检查路径。

MV/MZ 与 VX Ace 主要覆盖标准事件、选项和数据库文本。插件专用标记、脚本内部词条、共享 Marshal 对象和 WOLF 动态引用仍有兼容差异。对不确定的共享字符串、标识和脚本结构，保留原数据并返回失败。建议首次验证使用完整工程副本，将导出、翻译、释放和写回分步核对。
