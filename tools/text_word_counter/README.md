# 翻译文本字数统计

这是一个 CLI 小工具，提供“仅原文”或“仅译文”两个启动预设。主程序按预设传入当前游戏的 JSON 文件，并输出字数、字符数（计/不计空格）、段落数和显式行数。文件数与条目数用于说明统计范围；JSON 不包含页面版式信息，因此不统计页数。缺少所需文件时，工具会报告对应路径并返回非零退出码。

在 WindyTranslator.exe 所在目录打开 PowerShell，将路径换成实际工程文件。

```powershell
.\WindyTranslator.exe --run-tool text_word_counter --mode original --original-json "D:\Works\Game\untranslated\translation.json" | Out-Host
.\WindyTranslator.exe --run-tool text_word_counter --mode translated --translated-json "D:\Works\Game\translated\translation_translated.json" | Out-Host
```
