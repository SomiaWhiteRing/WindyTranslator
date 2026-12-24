# 局部图片文字回归样本
这些PNG由测试独立构造，并使用仓库随附美咲ゴシック8px字形；不来自任何游戏或第三方图片。
`input`只供扫描；`ground-truth`有文字前底图并保留独立星图标，供严格逐像素比较，不得提供给识别器。
预期原框、实际授权擦除区域、独立留出区域、输入SHA及原PNG位深均见 expectations.json。
样本覆盖平色与局部异色、邻图标、单字污染、线条偶合、精确阴影、逐行渐变、仍不支持的三相纹理、2/4位色板和透明色、随机底、空白及5065色的原RGB/RGBA图像。
执行 `cargo test --manifest-path native/backend/Cargo.toml --lib raster_local_test`。
