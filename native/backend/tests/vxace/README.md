# VX Ace 原文缓存与 Marshal 回写回归

本目录只有程序生成的微型数据，没有真实游戏素材。mri48.b64 是 Ruby MRI 3.3.8 使用 Marshal.dump 写出的 6 个数据库的 Base64；生成器和独立读回断言见 oracle.rb。应用运行不需要 Ruby。

日常回归（在仓库根目录）：

    cargo test --locked --manifest-path native/desktop/Cargo.toml -p windy-backend --lib vxace_

如果已安装 Ruby，可以再由 MRI 实际解包、检查它自己的类型、编码和引用身份：

    WINDY_TEST_RUBY="$(command -v ruby)" cargo test --locked --manifest-path native/desktop/Cargo.toml -p windy-backend --lib vxace_ -- --nocapture

端到端用例走 VX Ace 导出、翻译 JSON 制作与发布、导入、重新导出，再调整同一道具的译名。逐轮验证原文键不变；另覆盖继承 Python 的既有原文缓存、拒绝游戏外部改动、拒绝错行图鉴、整批不写入。保护用例包含共享事件参数数组、未翻译脚本/资源/备注上的同一对象、嵌套移动指令、不透明 RGSS 风格载荷、跨单字节索引界限的对象链接、循环和原编码约束。只有在 Ruby 静态字面量边界可确认时提取 Vocab；插值、不能界定的 Ruby 语法和未知编码不会被猜写。

要重建夹具，用一个新建的空目录 BASE，在其中新建 Data 后运行：

    ruby native/backend/tests/vxace/oracle.rb generate BASE

mri48.b64 的每行依次为文件名、空格、该文件的 Base64（无折行），按文件名升序排列。

回原文回归还会经过实际三轮：先翻译、通过发布明确恢复原文、再翻译。恢复只触及持有上次成功导入凭据且当下仍等于该译文的 owner；原编码及非翻译引用不改变，不为从未翻译的原文字段创建写入记录。外部后来修改过的已译字段会阻止整个导入，而未曾翻译的外部更新保留。
