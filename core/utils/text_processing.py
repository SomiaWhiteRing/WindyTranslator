# core/utils/text_processing.py
import re
import datetime
import logging # 使用标准日志库记录更底层的细节
from core.utils import control_tokens

# 配置一个基础的日志记录器，供 utils 模块内部使用
# 在主应用中可能会有更高级的日志配置
log = logging.getLogger(__name__)

# --- 翻译污染（提示词/元数据）防护 ---
# 说明：项目会在 prompt 中注入如 [MARKER: ...] / [FACE: ...] 以及编号前缀（见 core/tasks/translate.py），
# 模型有时会将其回显到译文里。这里在后处理与校验阶段做清洗与兜底拒收，避免污染写入最终译文。
TRANSLATION_METADATA_PREFIX_RE = re.compile(r'^(?:\s*\[(?:MARKER|FACE):[^\]]+\]\s*)+')
TRANSLATION_METADATA_ANYWHERE_RE = re.compile(r'\[(?:MARKER|FACE):[^\]]+\]')
# 兼容多种编号分隔符：1. / 1: / 1：/ 1、/ 1) / 1]
# 额外限制：分隔符后不能直接跟数字，避免误判日期/版本号（如 2025.12.31）。
TRANSLATION_NUMBER_PREFIX_RE = re.compile(r'^\s*\d{1,3}[\.:：、\)\]]\s*(?!\d)')

# Only kana letters belong in the hard residual-language check. Whole Unicode
# blocks also contain punctuation such as ・, ー, ゛ and ゜.
KANA_LETTER_RE = re.compile(
    r"[\u3041-\u3096\u309D-\u309F\u30A1-\u30FA\u30FD-\u30FF\u31F0-\u31FF\uFF66-\uFF9D]"
)
CJK_RE = re.compile(r"[\u3400-\u9FFF]")
_DECORATIVE_HANDS_RE = re.compile(
    r"(?:(?<=[(（*＊≧≦<>＜＞▽△☆★.+ﾟ゜゛])(?:ノ{2,}[゛゜]?|ﾉ{2,}[ﾞﾟ]?)"
    r"|(?:ノ{2,}[゛゜]?|ﾉ{2,}[ﾞﾟ]?)(?=[)）*＊≧≦<>＜＞▽△☆★.+ﾟ゜゛]))"
)


def contains_japanese_kana(text):
    """Return whether text contains kana letters rather than kana-block punctuation."""
    if not isinstance(text, str) or not text:
        return False
    text_without_decorative_hands = _DECORATIVE_HANDS_RE.sub("", text)
    return KANA_LETTER_RE.search(text_without_decorative_hands) is not None

# --- 文本验证 ---

def validate_translation(original, translated, post_processed_translation, allowed_source_literals=(), allow_japanese=False):
    """
    验证译文是否符合特定规则（如保留标记、无假名等）。

    Args:
        original (str): 原文文本。
        translated (str): 原始译文文本 (API直接返回，未 PUA 还原和后处理)。
        post_processed_translation (str): 经过 PUA 还原和 post_process_translation 处理后的译文。

    Returns:
        bool: True 如果验证通过，False 否则。
        str: 如果失败，返回失败原因描述；如果成功，返回空字符串。
    """
    try:
        # 规则 0: 提示词/元数据污染兜底拒收（后处理后仍残留则判失败，触发上层重试/拆分/回退）
        if isinstance(post_processed_translation, str) and isinstance(original, str):
            if not TRANSLATION_METADATA_ANYWHERE_RE.search(original) and TRANSLATION_METADATA_ANYWHERE_RE.search(post_processed_translation):
                reason = (
                    f"验证失败: 译文包含元数据标记([MARKER]/[FACE])污染。原文: '{original[:50]}...', "
                    f"处理后译文: '{post_processed_translation[:50]}...'"
                )
                log.warning(reason)
                return False, reason

            original_has_numbered_lines = any(TRANSLATION_NUMBER_PREFIX_RE.match(line or "") for line in original.splitlines())
            translated_has_numbered_lines = any(TRANSLATION_NUMBER_PREFIX_RE.match(line or "") for line in post_processed_translation.splitlines())
            if not original_has_numbered_lines and translated_has_numbered_lines:
                reason = (
                    f"验证失败: 译文包含编号前缀污染。原文: '{original[:50]}...', "
                    f"处理后译文: '{post_processed_translation[:50]}...'"
                )
                log.warning(reason)
                return False, reason

        # 规则 1: 检查后处理后的译文中是否残留日语假名
        text_for_kana_check = control_tokens.strip_token_literals(post_processed_translation)
        for literal in sorted({item for item in allowed_source_literals if item}, key=len, reverse=True):
            text_for_kana_check = text_for_kana_check.replace(literal, "")
        if not allow_japanese and contains_japanese_kana(text_for_kana_check):
            examples = list(dict.fromkeys(line.strip()[:120] for line in text_for_kana_check.splitlines()
                                         if contains_japanese_kana(line)))[:8]
            reason = (
                "验证失败: 译文残留日语假名。请按配置的翻译要求检查以下片段: "
                + repr(examples)
            )
            log.warning(reason)
            return False, reason

        # 规则 2: 控制码精确保留校验。
        control_ok, control_reason = control_tokens.validate_restored_text(original, post_processed_translation)
        if not control_ok:
            reason = f"验证失败: {control_reason}"
            log.warning(reason)
            return False, reason

        # 规则 3: 旧版 RPG 控制码按类型逐一对齐，保留为兼容性兜底。
        allowed_codes = [r'\\\.', r'\\<', r'\\>', r'\\\|', r'\\\^', r'\\!']
        def _count_codes(text: str):
            return {pat: len(re.findall(pat, text)) for pat in allowed_codes}
        orig_counts = _count_codes(original)
        tran_counts = _count_codes(translated)
        if any(orig_counts[k] != tran_counts[k] for k in allowed_codes):
            diff_repr = ", ".join([f"{k}:{orig_counts[k]}->{tran_counts[k]}" for k in allowed_codes])
            reason = (
                f"验证失败: 反斜杠标记数量不匹配。原文({sum(orig_counts.values())}): '{original[:50]}...', "
                f"译文({sum(tran_counts.values())}): '{translated[:50]}...'；差异: {diff_repr}"
            )
            log.warning(reason)
            return False, reason

        # 规则 4: 检查 PUA 占位符是否完全还原（检查后处理后的文本）
        # 如果后处理后的文本仍然包含 PUA 字符，说明还原失败或 API 返回了 PUA 字符
        pua_pattern = re.compile(r'[\uE000-\uF8FF]') # PUA 范围
        if pua_pattern.search(post_processed_translation):
            reason = f"验证失败: 译文包含未还原的 PUA 占位符。处理后译文: '{post_processed_translation[:50]}...'"
            log.warning(reason)
            return False, reason

        # 所有检查通过
        return True, ""
    except Exception as e:
        error_msg = f"验证函数内部出错: {e}"
        log.exception(error_msg) # 使用 log.exception 记录堆栈跟踪
        return False, error_msg # 出错时视为验证失败

# --- 文本预处理/后处理 ---

def pre_process_text_for_llm(text):
    """在发送给 LLM 前替换特殊标记为 PUA 占位符"""
    if not isinstance(text, str): return text
    return control_tokens.protect_text(text).text

def restore_pua_placeholders(text):
    """将译文中的 PUA 占位符还原为原始标记"""
    if not isinstance(text, str): return text
    # 兼容旧版本固定 PUA 输出；新翻译链路使用 control_tokens.restore_protected_text。
    processed_text = text.replace('\uE000', '「')
    processed_text = processed_text.replace('\uE001', '」')
    processed_text = processed_text.replace('\uE002', r'\!')
    processed_text = processed_text.replace('\uE003', '『')
    processed_text = processed_text.replace('\uE004', '』')
    processed_text = processed_text.replace('\uE005', r'\.')
    processed_text = processed_text.replace('\uE006', r'\<')
    processed_text = processed_text.replace('\uE007', r'\>')
    processed_text = processed_text.replace('\uE008', r'\|')
    processed_text = processed_text.replace('\uE009', r'\^')
    processed_text = processed_text.replace('\uE010', r'\!\n')
    return processed_text


def repair_translation_format(original_text: str, restored_translation: str) -> str:
    """
    对译文的控制码进行最小化修复：
    - 移除原文不存在的“未知”反斜杠序列（白名单之外）。
    - 按类型对齐白名单控制码数量；缺少则前置补齐，多余则自末尾移除。

    尽量不影响可行流程，仅为提高通过率与可用性。
    """
    if not isinstance(restored_translation, str):
        return restored_translation

    text = restored_translation

    # 1) 移除未知反斜杠序列（白名单之外）
    # 若原文或译文含通用控制码，删除未知序列可能破坏插件语法；交由控制码校验处理。
    if control_tokens.extract_control_literals(original_text) or control_tokens.extract_control_literals(text):
        return text

    whitelist = [r'\.', r'\<', r'\>', r'\|', r'\^', r'\!']
    any_bs_ascii = re.compile(r'(?<!\\)\\[ -~]')
    whitelist_set = set(whitelist)

    def _is_whitelisted(seq: str) -> bool:
        return seq in whitelist_set

    original_unknown = [m.group(0) for m in any_bs_ascii.finditer(original_text)
                        if not _is_whitelisted(m.group(0))]
    if not original_unknown:
        matches = [m for m in any_bs_ascii.finditer(text) if not _is_whitelisted(m.group(0))]
        if matches:
            new_text_chars = list(text)
            for m in reversed(matches):
                s, e = m.span()
                for i in range(s, e):
                    new_text_chars[i] = ''
            text = ''.join(new_text_chars)

    # 2) 按类型对齐白名单控制码数量
    def _count_type(t: str, s: str) -> int:
        return len(re.findall(re.escape(t), s))

    # 记录译文修复前的前导换行位置（用于插入）
    leading_nl_len = len(text) - len(text.lstrip('\n'))

    for code in whitelist:
        o_cnt = _count_type(code, original_text)
        t_cnt = _count_type(code, text)
        if t_cnt > o_cnt:
            for _ in range(t_cnt - o_cnt):
                last_idx = text.rfind(code)
                if last_idx >= 0:
                    text = text[:last_idx] + text[last_idx + len(code):]
        elif t_cnt < o_cnt:
            missing = o_cnt - t_cnt
            insert_at = leading_nl_len
            text = text[:insert_at] + (code * missing) + text[insert_at:]

    return text

def repair_translation_quotes(text, original_text):
    """Clean up quotes using a complete item's source, never a fragment."""
    if not isinstance(text, str):
        return text
    processed_text = text

    for quote in ('「', '」', '『', '』'):
        if quote not in original_text and quote in processed_text:
            log.debug("Removing extra %r from translation: %r", quote, processed_text[:50])
            processed_text = processed_text.replace(quote, '')

    processed_text = processed_text.replace('“『', '『')
    processed_text = processed_text.replace('“「', '「')
    processed_text = processed_text.replace('』”', '』')
    processed_text = processed_text.replace('」”', '」')

    source_lines = original_text.split('\n')
    target_lines = processed_text.split('\n')
    for opening, closing in (('「', '」'), ('『', '』')):
        # A message may leave a quotation open for the next message box.
        source_unclosed = max(0, original_text.count(opening) - original_text.count(closing))
        missing_count = processed_text.count(opening) - processed_text.count(closing) - source_unclosed
        if missing_count <= 0:
            continue
        open_in_translation = 0
        for index, (source_line, target_line) in enumerate(zip(source_lines, target_lines)):
            open_in_translation += target_line.count(opening) - target_line.count(closing)
            to_restore = min(missing_count, open_in_translation, source_line.count(closing) - target_line.count(closing))
            if to_restore > 0:
                target_lines[index] = _append_before_trailing_structural_controls(target_line, closing * to_restore)
                open_in_translation -= to_restore
                missing_count -= to_restore
                if not missing_count:
                    break
    processed_text = '\n'.join(target_lines)

    if isinstance(original_text, str) and '『“' not in original_text and '”』' not in original_text:
        processed_text = re.sub(r'『“([\s\S]*?)”』', r'『\1』', processed_text)
    return processed_text


def apply_gbk_compatibility(text):
    """仅用于导入副本的有损字符兼容处理，不修改保存的译文。"""
    if not isinstance(text, str):
        return text
    for original, replacement in (
        ('・', '·'), ('ー', '―'), ('—', '―'), ('♪', '～'), ('~', '～'),
        ('⋯', '…'), ('≫', '》'), ('≪', '《'), ('⇒', '→'),
    ):
        text = text.replace(original, replacement)
    return text


def clean_translation_echo(text, original_text, *, layout_tags=None):
    """Remove model-added prefixes. PictureText layout tags survive prefix cleanup."""
    if not isinstance(original_text, str) or TRANSLATION_METADATA_ANYWHERE_RE.search(original_text):
        return text
    numbered = any(TRANSLATION_NUMBER_PREFIX_RE.match(line) for line in original_text.splitlines())
    lines = text.split("\n") if layout_tags is not None else text.splitlines()
    for i, line in enumerate(lines):
        # A protected indent can be before the echo, between two prefixes, or after it.
        prefix = ""
        while True:
            line = TRANSLATION_METADATA_PREFIX_RE.sub("", line)
            if not numbered:
                line = TRANSLATION_NUMBER_PREFIX_RE.sub("", line)
            line = TRANSLATION_METADATA_PREFIX_RE.sub("", line)
            tag = next((t for t in layout_tags if line.startswith(t)), None) if layout_tags else None
            if tag is None:
                break
            prefix += tag
            line = line[len(tag):]
        lines[i] = prefix + line
    return "\n".join(lines)


def post_process_translation(text, original_text, *, process_quotes=True):
    """
    对译文的控制码、模型回显及排版进行清理。分段翻译时在整条拼接后处理引号。
    """
    if not isinstance(text, str): return text
    processed_text = clean_translation_echo(text, original_text)

    # 规则 2–3: 引号清理和平衡只针对完整条目处理。
    if process_quotes:
        processed_text = repair_translation_quotes(processed_text, original_text)

    # 规则 4: 恢复前导排版空白行。
    # RPG Maker 文本常用“全角空格组成的空白行 + 正文行”做标题居中。
    # 模型通常会保留换行但省略空白行里的空格；这里用原文的空白行前缀替换译文前缀，
    # 避免后续控制码行数校验稳定误判。
    original_leading_blank_prefix = _leading_blank_line_prefix(original_text)
    if original_leading_blank_prefix:
        processed_text = original_leading_blank_prefix + _strip_leading_blank_lines(processed_text)
    else:
        processed_text = _strip_leading_blank_lines(processed_text)
    
    # 规则 5: 空格数量修正
    original_lines = original_text.split('\n')
    processed_lines = processed_text.split('\n')
    
    final_processed_lines = []
    
    num_original_lines = len(original_lines)
    num_processed_lines = len(processed_lines)
    fullwidth_space = '\u3000'

    for i in range(num_processed_lines):
        current_p_line = processed_lines[i]
        
        # 获取对应的原文行，如果存在的话
        o_line_exists = i < num_original_lines
        current_o_line = original_lines[i] if o_line_exists else "" # 如果原文行不存在，视为空串

        # 0) 修复行首全角空格（对齐原文）
        if o_line_exists and current_o_line.startswith(fullwidth_space):
            o_fw = len(current_o_line) - len(current_o_line.lstrip(fullwidth_space))
            p_fw = len(current_p_line) - len(current_p_line.lstrip(fullwidth_space))
            if p_fw < o_fw:
                current_p_line = (fullwidth_space * (o_fw - p_fw)) + current_p_line

        # a. 处理当前译文行行首的空格 (即上一行换行符之后的空格)
        # 只有当不是整个文本的第一行时，行首空格才是在换行符“之后”
        if i > 0:
            if current_p_line.startswith(' ') and (not o_line_exists or not current_o_line.startswith(' ')):
                # 如果译文行以空格开头，但原文对应行没有以空格开头 (或原文行不存在)
                # 则移除译文行的行首空格
                original_len = len(current_p_line)
                current_p_line = current_p_line.lstrip(' ')
                

        # b. 处理当前译文行行尾的空格 (即下一行换行符之前的空格)
        # 只有当不是整个文本的最后一行时，行尾空格才是在换行符“之前”
        if i < num_processed_lines - 1:
            if current_p_line.endswith(' ') and (not o_line_exists or not current_o_line.endswith(' ')):
                # 如果译文行以空格结尾，但原文对应行没有以空格结尾 (或原文行不存在)
                # 则移除译文行的行尾空格
                original_len = len(current_p_line)
                current_p_line = current_p_line.rstrip(' ')
                
        final_processed_lines.append(current_p_line)
        
    processed_text = control_tokens.restore_blank_control_lines(
        original_text, '\n'.join(final_processed_lines)
    )

    # log.debug(f"Post-processed: '{text[:50]}...' -> '{processed_text[:50]}...'")
    return processed_text


# --- 其他文本工具 ---

def _leading_blank_line_prefix(text: str) -> str:
    """Return exact leading lines that contain only whitespace and end in '\n'."""
    if not isinstance(text, str) or not text:
        return ""

    cursor = 0
    pieces = []
    while cursor < len(text):
        newline_index = text.find('\n', cursor)
        if newline_index < 0:
            break
        line = text[cursor:newline_index]
        if line.strip() != "":
            break
        pieces.append(text[cursor:newline_index + 1])
        cursor = newline_index + 1
    return "".join(pieces)


def _strip_leading_blank_lines(text: str) -> str:
    """Remove leading whitespace-only lines, preserving indentation on the first content line."""
    if not isinstance(text, str) or not text:
        return text

    cursor = 0
    while cursor < len(text):
        newline_index = text.find('\n', cursor)
        if newline_index < 0:
            break
        line = text[cursor:newline_index]
        if line.strip() != "":
            break
        cursor = newline_index + 1
    return text[cursor:]


def _append_before_trailing_structural_controls(text: str, suffix: str) -> str:
    """Append text without moving RPG Maker wait/end controls away from line end."""
    if not suffix:
        return text
    if not isinstance(text, str) or not text:
        return text + suffix

    last_newline = text.rfind('\n')
    line_start = 0 if last_newline < 0 else last_newline + 1
    last_line = text[line_start:]
    expected_end = len(last_line)
    insert_column = len(last_line)
    for token in reversed(list(control_tokens.iter_token_occurrences(last_line, include_quotes=False))):
        if token.kind not in {"structural-control", "plugin:LL_StandingPicture"}:
            break
        if token.end != expected_end:
            break
        insert_column = token.start
        expected_end = token.start

    insert_at = line_start + insert_column
    return text[:insert_at] + suffix + text[insert_at:]

def sanitize_filename(filename):
    """移除或替换文件名中的非法字符，用于创建基于游戏名的目录等。"""
    # 移除 Windows 和 Linux/Mac 不允许的字符
    sanitized = re.sub(r'[\\/*?:"<>|]', '_', filename)
    # 移除控制字符 (ASCII 0-31)
    sanitized = re.sub(r'[\x00-\x1f]', '', sanitized)
    # 可以选择性地替换空格
    # sanitized = sanitized.replace(' ', '_')
    # 避免文件名以点或空格结尾（Windows限制）
    sanitized = sanitized.rstrip('. ')
    # 避免使用保留名称 (CON, PRN, AUX, NUL, COM1-9, LPT1-9)，虽然不太可能遇到
    reserved_names = {'CON', 'PRN', 'AUX', 'NUL'} | {f'COM{i}' for i in range(1, 10)} | {f'LPT{i}' for i in range(1, 10)}
    if sanitized.upper() in reserved_names:
        sanitized = "_" + sanitized
    # 防止空文件名
    if not sanitized:
        sanitized = "untitled"
    return sanitized

# **** 新增：半角片假名转全角片假名函数 ****
def convert_half_to_full_katakana(text):
    """
    将字符串中的半角片假名（包括标点、浊音/半浊音符号）转换为全角形式。

    Args:
        text (str): 输入字符串。

    Returns:
        str: 转换后的字符串。
    """
    if not isinstance(text, str):
        return text

    # 半角片假名、标点、特殊符号 -> 全角对应字符 映射表
    # 包含 U+FF61 到 U+FF9F 的范围
    hankaku_chars = "｡｢｣､･ｦｧｨｩｪｫｬｭｮｯｰｱｲｳｴｵｶｷｸｹｺｻｼｽｾｿﾀﾁﾂﾃﾄﾅﾆﾇﾈﾉﾊﾋﾌﾍﾎﾏﾐﾑﾒﾓﾔﾕﾖﾗﾘﾙﾚﾛﾜﾝﾞﾟ"
    zenkaku_chars = "。「」、・ヲァィゥェォャュョッーアイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン゛゜"

    if len(hankaku_chars) != len(zenkaku_chars):
        log.error("内部错误：半角/全角片假名映射长度不匹配！")
        return text # 避免出错，返回原文

    # 创建基础转换表
    trans_table = str.maketrans(hankaku_chars, zenkaku_chars)

    # 应用基础转换
    text = text.translate(trans_table)

    # 处理需要合并的浊音和半浊音
    # 顺序很重要，先处理带浊音/半浊音的组合
    replacements = {
        'カ゛': 'ガ', 'キ゛': 'ギ', 'ク゛': 'グ', 'ケ゛': 'ゲ', 'コ゛': 'ゴ',
        'サ゛': 'ザ', 'シ゛': 'ジ', 'ス゛': 'ズ', 'セ゛': 'ゼ', 'ソ゛': 'ゾ',
        'タ゛': 'ダ', 'チ゛': 'ヂ', 'ツ゛': 'ヅ', 'テ゛': 'デ', 'ト゛': 'ド',
        'ハ゛': 'バ', 'ヒ゛': 'ビ', 'フ゛': 'ブ', 'ヘ゛': 'ベ', 'ホ゛': 'ボ',
        'ウ゛': 'ヴ', # 特殊的ウ浊音
        'ハ゜': 'パ', 'ヒ゜': 'ピ', 'フ゜': 'プ', 'ヘ゜': 'ペ', 'ホ゜': 'ポ',
    }

    # 执行替换
    for half_comb, full_comb in replacements.items():
        text = text.replace(half_comb, full_comb)

    return text


# --- 语言相关的简单检测 ---
def is_japanese_source(language):
    language = str(language).lower()
    return "日" in language or language.startswith("ja") or "japanese" in language


def has_japanese_letters(text):
    """
    粗略检测文本中是否包含日文字符（假名或汉字）。
    包含范围：平假名、片假名、半角片假名、CJK汉字。

    用途：用于在源语言为日语时，判断某条文本是否需要翻译。
    """
    if not isinstance(text, str) or not text:
        return False
    return contains_japanese_kana(text) or CJK_RE.search(text) is not None
