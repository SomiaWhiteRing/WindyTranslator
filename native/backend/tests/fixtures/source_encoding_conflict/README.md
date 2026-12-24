# 合成的源编码冲突测试（无游戏素材）

由随附的 `generate.cpp` 经 EasyRPG liblcf 写出四个原始工程文件。
编译时链接 liblcf（C++17、UTF-8 源文件），在一次性空目录运行
`generate make <目录> 932 masked 2000 932`；
`generate read <目录> 932` 可验证角色和对白。
CP932 编码的角色名是「テスト」，Map0001 的唯一对话是「こんにちは、テストです。」；
数据库的菜单相关词条是英文。INI 的 EasyRPG/Encoding 声明为 932。
没有素材、脚本插件、音频或来自任何真实游戏的内容。

本仓库随附的 Windows Player.exe 可在该目录运行
`--detect-encoding`。固定源码的 Kai Linux 构建实测返回
`ibm-5348_P100-1997` (1252)：这一猜测来自数据库，不等于作者对白的编码。
用正式 RPGRewriter 分别对两个临时副本运行
`RPGRewriter.exe "<副本的 RPG_RT.lmt>" -export -readcode 932 -filereadcode 932 -miscreadcode 932`，
另一个副本将三项参数设为 1252。
检查 `StringScripts/Map0001.txt` 与 `StringScripts/Database/Hero.txt`。
不得在 fixture 原件目录导出；不要运行游戏或调用翻译接口。

内置回归先验证随附 Player 实际猜测，再分别提供匹配、不匹配及缺失声明；
不依赖未来 ICU 版本是否仍复现具体 1252 猜测。
