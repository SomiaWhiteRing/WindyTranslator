# WindyTranslator 桌面程序

Windows 源码开发使用 Python 3.11 和 Rust MSVC 工具链。首次配置见 [README](../README.md)。编译前关闭本次编译要覆盖的本地程序及其后端。

```powershell
python scripts/compile_desktop.py
.\WindyTranslator.exe --game "D:\Games\作品"
```

启动时可用 `--python` 指定装好依赖的解释器。源码目录直接双击 EXE 时，程序先找 `venv_rpg\Scripts\python.exe`，找不到时使用 PATH 中的 Python。`python main.py` 把当前解释器传给主程序。源码保留 `python main.py --tk` 作为界面对照入口。

## 进程和文件

- `native/desktop/ui/windy.slint` 定义主窗口和编辑器。Rust 负责事件循环、可见列表、选择与滚动、图片解码显示及窗口生命周期。窗口使用原有的标签页、控件次序和配色。字体度量、文本输入和系统对话框由各自的运行环境处理。
- `native/desktop/src/bridge.rs` 启动单个 `main.py --desktop-backend`。每条请求或事件是单行 UTF-8 JSON，图片使用 Base64 PNG。读取、解码和写入在主界面线程外进行。协议只走子进程管道。日志写入原有的 `logs` 目录。调试时不要转储包含用户配置的管道内容。
- `ui/desktop_backend.py` 接入原有任务控制器。Python 继续处理翻译、引擎任务、文件读写、字体发现和外部工具。保留隐藏的 Tk 事件循环，用于已有任务回调、字体控件和文件选择、确认框等系统交互。主窗口由 Slint 创建。
- `ui/desktop_progress.py` 使用现有的 `ProgressProject` 和 `native/windy_core` 索引。切换路径后按请求代次丢弃旧结果。进度页按分组接收摘要，双击时才发送该组文本。关闭索引扩展可以设置 `WINDY_DISABLE_RUST=1`。
- `ui/desktop_pictures.py` 与 `ui/desktop_review.py` 继续使用原有图片任务。进入工程时预热图片编解码器，打开时先读取首屏，剩余脚本在后台合并。切换图片后只接收当前选择的预览，缩略图按可见范围请求。后台合并完成后开放保存和页面切换。筛选错误或置顶时才启动额外的逐图校验。
- `ui/desktop_dialogs.py` 处理设置和字典。外部工具仍可通过 `--run-tool` 调用。工程沿用 Works 下的 JSON、字典 CSV 和游戏目录的 StringScripts。已有预览缓存可重建，不承担工程存储。

## 发行目录约定

`WindyTranslator.exe` 是 Rust 主程序。发行配置将 Python 任务宿主放在 `_internal/WindyBackend.exe`，模块和资源位于 `_internal`。配置、字典、Works、日志和 tools 仍相对于主程序目录定位。主程序等待后端退出，更新助手等待主程序退出。版本继续取自现有构建信息。

编译脚本只编译桌面程序和索引并生成依赖声明。发行目录组装、更新清单生成与发布由独立的发行工作流负责。

## 手动回归重点

1. 从空路径输入含中文的游戏目录。确认进度表、选中计数、搜索和文件编辑器与当前工程一致。
2. 点击图片翻译，分别观察首条译文、预览和完整列表。列表仍在加载时切换图片，核对文件名、内容和高亮框。切换待处理、全部图片和导入检查后返回校对。
3. 在工程副本修改译文，检查共享图片引用的脚本、原编码与换行、翻译 JSON 的附加字段和字典 CSV。用外部工具打开副本核对。
4. 支持的软件渲染对照方式为 `$env:SLINT_BACKEND = "winit-software"`。正常使用时由 Slint 选择渲染器。
