# 翻译请求、字典与恢复

桌面程序和标准输入输出协议共用 [Rust 翻译实现](../native/backend/src/api.rs)。配置默认值见 [defaults.json](../native/backend/defaults.json) 的 `translate_config`。

## 字典与提示词

[字典模块](../native/backend/src/dictionary.rs) 区分基础字典和项目字典。合并时按原文去重，已有项目词条优先。翻译任务启动时读取项目的人物和事物 CSV，分别填入用户模板的 `{character_glossary_section}` 和 `{entity_glossary_section}`，读取失败时对应内容为空。

默认模板包含两份完整的项目字典。请求代码不会按当前批次筛选词条，也不会按“对应原名”排除昵称。全名和昵称可以同时出现在提示词里，程序没有按字典对返回译文做二次替换。

`system_prompt` 和 `user_prompt_template` 都支持 `{source_language}` 和 `{target_language}`。字典、`{context_section}` 和 `{batch_text}` 只在用户模板里展开。

## 分批与上文

任务按文件名和条目键去重，默认每批 32 条、最多 4 批并发。每条包含批内编号 `id`、类型 `type`、说话者 `speaker` 和受保护的原文 `text`。

同一轮的并发批次共享上文。每轮结束后，程序按任务顺序收集本轮成功条目的原文和译文，保留最近 `context_lines` 条供下一轮使用，默认 8 条。设为 0 时上文为空。新任务从空上文开始。

## 校验、重试与保存

返回 JSON 应包含 `translations` 数组，每项提供原编号 `id` 和译文 `text`。程序检查编号、空译文和控制标记。普通文本还检查行数、逐行控制码顺序及结构控制码位置。图片文字单独检查回车符。

解析或校验失败时，默认再试一次，重试次数由 `max_retries` 控制。启用 `retry_failed_items_only` 后，逐项校验通过的结果会保留，仅重试失败条目。接口调用直接报错时，该批结束。

每轮结束后，程序保存已接受的译文，并在译文同目录更新 `translation_run_summary.jsonl`。该文件存放一个 JSON 对象，记录待审条目、暂停原因、请求计数和已保存条数。该轮有未解决的错误时，任务在保存后停止。
