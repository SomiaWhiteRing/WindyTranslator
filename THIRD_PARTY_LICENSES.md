# 第三方许可证

本文件包含 WindyTranslator 项目使用的所有第三方组件的许可证信息。

## EasyRPG Player

**许可证**: GNU通用公共许可证第3版 (GPL-3.0)

EasyRPG Player是RPG Maker 2000/2003游戏的跨平台开源解释器。

**网站**: <https://easyrpg.org/>
**许可证文本**: <https://github.com/EasyRPG/Player/blob/master/COPYING>

随附 Player.exe 对应 [EasyRPG Player Kai 源码 5e8b48c7c](https://github.com/SomiaWhiteRing/EasyRPG-Player-Kai/tree/5e8b48c7cafa63e369c8b3f716e4e93c07cbc938)。

GPL-3.0许可证要求：

- 在分发EasyRPG Player时，必须提供其源代码或明确指明获取源代码的方式
- 对EasyRPG Player的修改必须以相同许可证发布
- 必须保留原版权声明

**注意**: 本项目中仅包含EasyRPG Player的预编译二进制版本，作为独立组件与主程序一起分发。主程序与EasyRPG Player通过标准系统接口通信，不构成单一衍生作品。根据GPL-3.0许可证的聚合条款，项目主体代码可以使用不同的许可证（MIT）。

## Rust 桌面界面

[Made with Slint](https://slint.dev/)

桌面主程序使用 Slint、image、Serde JSON 等依赖。版本由 `native/desktop/Cargo.lock` 固定。编译脚本汇总依赖声明、包内许可证或项目链接，发行目录中的文件为 `_internal/licenses/desktop-licenses.txt`。

## Rust 工程索引

主程序内的工程索引与桌面程序共用依赖声明。独立提供给 Python 工具的 PyO3 绑定使用 `native/windy_core/Cargo.lock`，单独编译该扩展时生成 `build/windy-core/windy-core-licenses.txt`。

## RPGRewriter

**版权**: 由vgperson创建，保留所有权利

RPGRewriter是一个RPG Maker 2000/2003游戏数据处理工具，用于翻译和修改游戏文件。

**网站**: <https://www.vgperson.com/>

**使用说明**:

- 不得将RPGRewriter用于商业目的
- 使用RPGRewriter时请尊重原作者的版权

## UberWolf

**许可证**: MIT许可证

UberWolf用于解包和重新封装WOLF RPG Editor归档；随附的WolfRPGText辅助程序使用同一项目的结构化数据读写代码。

**源代码**: <https://github.com/Sinflower/UberWolf>

完整许可证文本见 `modules/UberWolf/LICENSE`。

## Fusion Pixel Font

**版权**: Copyright (c) 2022, TakWolf

**许可证**: SIL Open Font License 1.1

Fusion Pixel Font 为 WOLF RPG Editor 汉化提供简体中文字符覆盖。项目随附
`12px proportional zh_hans` 字体及其上游组件许可证。

**源代码与发布页**: <https://github.com/TakWolf/fusion-pixel-font>

完整许可证文本见 `modules/WOLF/FusionPixel/OFL.txt`，组件声明见
`modules/WOLF/FusionPixel/LICENSES/`。

## Python运行时库和依赖

本项目使用的Python库和依赖遵循各自的许可证，包括但不限于:

- **Python**: Python软件基金会许可证 (PSF)
- **openpyxl** 和 **et_xmlfile** 用于 Python 小工具的 Excel 文件读写。

如有任何许可证问题或疑问，请联系项目维护者。 
