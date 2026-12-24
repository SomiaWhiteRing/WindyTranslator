//! Original picture_blocks.py PictureLayoutError and PictureWidthError.
//! Preserve editable text coordinates and geometry of actual old failures.
use serde_json::{json, Value};
use std::fmt;
#[derive(Debug)]
pub(crate) struct PaletteCapacityError(pub String);
impl fmt::Display for PaletteCapacityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for PaletteCapacityError {}
#[derive(Debug)]
pub(crate) struct PaintError {
    pub filename: String,
    pub picture_id: String,
    pub line: usize,
    pub column: usize,
    pub ch: Option<char>,
    pub reason: &'static str,
    pub geometry: Value,
    pub message: String,
}
impl fmt::Display for PaintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for PaintError {}
impl PaintError {
    pub(crate) fn new(
        region: &Value,
        line: usize,
        column: usize,
        ch: Option<char>,
        reason: &'static str,
        mut message: String,
        geometry: Value,
    ) -> Self {
        let filename = region["file"].as_str().unwrap_or("").to_string();
        let picture_id = region["picture_id"]
            .as_str()
            .unwrap_or(&filename)
            .to_string();
        let position = format!(
            "第{}行{}",
            line,
            ch.map_or_else(String::new, |c| format!("第{}字「{}」", column + 1, c))
        );
        if let Some(space) = region["text_space"].as_array().filter(|v| !v.is_empty()) {
            message += &format!(
                "；已核对底纹范围[{}]",
                space
                    .iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            );
        }
        Self {
            filename: filename.clone(),
            picture_id,
            line,
            column,
            ch,
            reason,
            geometry: if geometry.is_null() {
                json!({})
            } else {
                geometry
            },
            message: format!("{}：{}：{}", filename, position, message),
        }
    }
    pub(crate) fn pixels(
        region: &Value,
        line: usize,
        column: usize,
        ch: char,
        left: i32,
        right: i32,
        y: &[i32],
        width: i32,
        height: i32,
        shift: i32,
    ) -> Self {
        let overflow = [
            (-left).max(0),
            (-y.iter().min().copied().unwrap_or(0)).max(0),
            (right - width).max(0),
            (y.iter().max().copied().unwrap_or(0) + 1 - height).max(0),
        ];
        let mut over = "左上右下"
            .chars()
            .zip(overflow)
            .filter(|&(_, v)| v != 0)
            .map(|(side, v)| format!("向{}{}px", side, v))
            .collect::<Vec<_>>()
            .join("、");
        let mut geometry = json!({"width":width,"height":height,"overflow_px":overflow});
        if overflow[0] != 0 || overflow[2] != 0 {
            let needed = width + overflow[0] + overflow[2];
            geometry["needed_px"] = needed.into();
            over = format!("整行需要{}px，{}", needed, over);
        }
        let adjustment = if shift == 0 {
            String::new()
        } else {
            format!("，基线已移动{:+}px", shift)
        };
        Self::new(
            region,
            line,
            column,
            Some(ch),
            "out-of-bounds",
            format!(
                "字形超出排版范围（{}，可用{}×{}px{}）",
                over, width, height, adjustment
            ),
            geometry,
        )
    }
    pub(crate) fn width(
        region: &Value,
        line: usize,
        column: usize,
        needed: i32,
        limit: i32,
        window: bool,
        ch: Option<char>,
    ) -> Self {
        let message = if window {
            format!("横幅宽度{}像素，超过游戏窗口的{}像素", needed, limit)
        } else {
            format!(
                "整行需要{}px，可用{}px，超出{}px",
                needed,
                limit,
                needed - limit
            )
        };
        Self::new(
            region,
            line,
            column,
            ch,
            "width",
            message,
            json!({"needed_px":needed,"limit_px":limit}),
        )
    }
}
