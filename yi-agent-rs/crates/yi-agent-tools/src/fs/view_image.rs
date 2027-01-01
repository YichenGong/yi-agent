use crate::context::ToolsContext;
use crate::error::ToolsError;
use crate::fs::path_util::resolve_and_check_roots;
use crate::image_prep::{self, PreparedImage};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use yi_agent_core::{
    ContentBlock, ImageDetail, ImageSource, Tool, ToolMetadata, ToolResult, ToolSource,
};

/// 读取当前生效的最大长边（`vision.max_image_dimension`）。
///
/// 用回调而不是 `u32` 值：设置热生效时只需换掉快照，工具实例不必重建。
pub type ImageMaxDimResolver = Arc<dyn Fn() -> u32 + Send + Sync>;

pub struct ViewImageTool {
    ctx: Arc<ToolsContext>,
    budget: usize,
    max_dimension_resolver: ImageMaxDimResolver,
}

impl ViewImageTool {
    pub fn new(ctx: Arc<ToolsContext>) -> Self {
        Self::with_max_dimension_resolver(ctx, Arc::new(|| image_prep::DEFAULT_MAX_IMAGE_DIMENSION))
    }

    /// 同 [`ViewImageTool::new`]，但 `detail: high` 的上限每次调用现取。
    pub fn with_max_dimension_resolver(
        ctx: Arc<ToolsContext>,
        resolver: ImageMaxDimResolver,
    ) -> Self {
        Self {
            ctx,
            budget: image_prep::resolve_budget(),
            max_dimension_resolver: resolver,
        }
    }
}

/// `detail` arg, parsed by serde so an invalid value becomes `ArgsParse`.
#[derive(Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum DetailArg {
    #[default]
    High,
    Original,
}

impl From<DetailArg> for ImageDetail {
    fn from(d: DetailArg) -> Self {
        match d {
            DetailArg::High => ImageDetail::High,
            DetailArg::Original => ImageDetail::Original,
        }
    }
}

#[derive(Deserialize)]
struct ViewImageArgs {
    path: String,
    #[serde(default)]
    detail: DetailArg,
}

#[async_trait]
impl Tool for ViewImageTool {
    fn name(&self) -> &str {
        "view_image"
    }

    fn description(&self) -> &str {
        "View a local image file (png/jpeg/gif/webp) when visual inspection is \
         needed. Returns the image so you can see it."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Relative or absolute path to an image file within root"
                },
                "detail": {
                    "type": "string",
                    "enum": ["high", "original"],
                    "description": "Image detail level. 'high' (default) caps the longest edge at the configured limit (default 2048px); 'original' preserves up to 6000px."
                }
            },
            "required": ["path"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let args: ViewImageArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolsError::ArgsParse(e).into(),
        };

        let read_roots = self.ctx.read_roots();
        let resolved = match resolve_and_check_roots(&read_roots, &args.path) {
            Ok(p) => p,
            Err(e) => return e.into(),
        };

        let detail: ImageDetail = args.detail.into();

        let max_dimension = (self.max_dimension_resolver)();
        match image_prep::prepare_image_file_with_max_dim(
            &resolved,
            detail,
            self.budget,
            max_dimension,
        ) {
            Ok(PreparedImage::Ready {
                media_type,
                data,
                width,
                height,
                note,
            }) => {
                let label = match &note {
                    Some(note) => {
                        format!(
                            "viewed {} ({width}x{height}, {media_type}, {note})",
                            args.path
                        )
                    }
                    None => format!("viewed {} ({width}x{height}, {media_type})", args.path),
                };
                ToolResult::with_content(vec![
                    ContentBlock::Text(label),
                    ContentBlock::Image {
                        source: ImageSource::Base64 { media_type, data },
                        detail,
                        path: Some(args.path.clone()),
                    },
                ])
            }
            Ok(PreparedImage::Omitted { message }) => {
                ToolResult::text(format!("viewed {} ({message})", args.path))
            }
            Err(e) => e.into(),
        }
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Builtin,
            requires_confirmation: false,
            read_only: true,
            version: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use image::{ImageFormat, Rgb, RgbImage};
    use std::path::Path;
    use std::sync::OnceLock;
    use tempfile::TempDir;

    // 管线已抽到 `crate::image_prep`（见该模块文档）。这里把这些等价名字带进
    // 作用域，使既有断言与测试体逐字不变；`PreparedImage` 即原 `LoadedImage`。
    use crate::image_prep::PreparedImage as LoadedImage;
    use crate::image_prep::{
        HIGH_MAX_DIMENSION, MAX_ENCODED_BASE64_BYTES, MAX_IMAGE_BYTES, b64_len,
        encode_within_budget, lossless_target, parse_budget,
    };

    fn make_tool(tmp: &TempDir) -> ViewImageTool {
        ViewImageTool::new(Arc::new(ToolsContext::new(tmp.path().to_path_buf())))
    }

    fn write_png(path: &Path, w: u32, h: u32) {
        let img = RgbImage::from_fn(w, h, |x, y| Rgb([(x % 256) as u8, (y % 256) as u8, 128]));
        img.save_with_format(path, ImageFormat::Png).unwrap();
    }

    fn write_jpeg(path: &Path, w: u32, h: u32) {
        let img = RgbImage::from_fn(w, h, |x, y| Rgb([(x % 256) as u8, (y % 256) as u8, 64]));
        img.save_with_format(path, ImageFormat::Jpeg).unwrap();
    }

    /// 确定性伪随机噪声的 RGB 原始字节：不可压缩，确保能触发预算。
    ///
    /// 直接填充连续缓冲区再交给 `RgbImage::from_raw`，省掉 `from_fn` 的
    /// 逐像素回调开销（夹具动辄百万像素，这里是最热的一段）。
    fn noisy_rgb(w: u32, h: u32) -> Vec<u8> {
        let mut state: u32 = 0x1234_5678;
        let mut buf = Vec::with_capacity(w as usize * h as usize * 3);
        for _ in 0..(w as usize * h as usize) {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            buf.extend_from_slice(&[
                (state & 0xff) as u8,
                (state >> 8 & 0xff) as u8,
                (state >> 16 & 0xff) as u8,
            ]);
        }
        buf
    }

    /// 确定性伪随机噪声 PNG 字节：不可压缩，确保能触发预算。
    fn noisy_png_bytes(w: u32, h: u32) -> Vec<u8> {
        let img =
            RgbImage::from_raw(w, h, noisy_rgb(w, h)).expect("noisy buffer must match dimensions");
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    /// 共享 `1024×768` 噪声 PNG 夹具：只编码一次，多测试复用。
    ///
    /// 长边 1024 仍超 `256 KiB` 预算（噪声不可压缩），故照样走
    /// 重编码 / 降分辨率路径；只是不再为百万像素以上的尺寸买单。
    fn noisy_png_1024x768() -> &'static [u8] {
        static FIXTURE: OnceLock<Vec<u8>> = OnceLock::new();
        FIXTURE.get_or_init(|| noisy_png_bytes(1024, 768))
    }

    /// 共享 `128×96` 噪声 PNG 夹具：只编码一次，多测试复用。
    ///
    /// `budget = 1` 的用例只要「非空且超预算」即可走到占位分支，尺寸无关。
    fn noisy_png_128x96() -> &'static [u8] {
        static FIXTURE: OnceLock<Vec<u8>> = OnceLock::new();
        FIXTURE.get_or_init(|| noisy_png_bytes(128, 96))
    }

    fn image_block(result: &ToolResult) -> &ContentBlock {
        result
            .content
            .iter()
            .find(|b| matches!(b, ContentBlock::Image { .. }))
            .expect("expected an image block")
    }

    fn base64_bytes(block: &ContentBlock) -> (String, Vec<u8>) {
        match block {
            ContentBlock::Image {
                source: ImageSource::Base64 { media_type, data },
                ..
            } => (
                media_type.clone(),
                base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .unwrap(),
            ),
            _ => panic!("expected base64 image"),
        }
    }

    #[tokio::test]
    async fn view_image_returns_image_block_for_png() {
        let tmp = TempDir::new().unwrap();
        write_png(&tmp.path().join("pic.png"), 8, 8);
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"path": "pic.png"})).await;
        assert!(!result.is_error);
        let (media_type, bytes) = base64_bytes(image_block(&result));
        assert_eq!(media_type, "image/png");
        // Bytes must decode back to a valid image.
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (8, 8));
    }

    #[tokio::test]
    async fn view_image_accepts_jpeg() {
        let tmp = TempDir::new().unwrap();
        write_jpeg(&tmp.path().join("pic.jpg"), 8, 8);
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"path": "pic.jpg"})).await;
        assert!(!result.is_error);
        let (media_type, _) = base64_bytes(image_block(&result));
        assert_eq!(media_type, "image/jpeg");
    }

    #[tokio::test]
    async fn view_image_resizes_large_image() {
        let tmp = TempDir::new().unwrap();
        write_png(&tmp.path().join("big.png"), 3000, 1000);
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"path": "big.png"})).await;
        assert!(!result.is_error);
        let (_, bytes) = base64_bytes(image_block(&result));
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!(decoded.width().max(decoded.height()), 2048);
        // Aspect ratio preserved (3000:1000 == 3:1).
        assert_eq!(decoded.width(), 2048);
        assert!(
            (683i64 - decoded.height() as i64).abs() <= 1,
            "unexpected height {}",
            decoded.height()
        );
    }

    #[tokio::test]
    async fn view_image_original_detail_keeps_more_resolution() {
        let tmp = TempDir::new().unwrap();
        write_png(&tmp.path().join("big.png"), 3000, 1000);
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"path": "big.png", "detail": "original"}))
            .await;
        assert!(!result.is_error);
        let (_, bytes) = base64_bytes(image_block(&result));
        let decoded = image::load_from_memory(&bytes).unwrap();
        // Under the 6000 cap -> untouched at 3000 wide.
        assert_eq!(decoded.width(), 3000);
        assert_eq!(decoded.height(), 1000);
    }

    #[tokio::test]
    async fn view_image_rejects_unsupported_format() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("notes.txt"), b"just some text").unwrap();
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"path": "notes.txt"})).await;
        assert!(result.is_error);
    }

    #[tokio::test]
    async fn view_image_rejects_oversize_file() {
        let tmp = TempDir::new().unwrap();
        let big = vec![0u8; (MAX_IMAGE_BYTES + 1) as usize];
        std::fs::write(tmp.path().join("huge.png"), &big).unwrap();
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"path": "huge.png"})).await;
        assert!(result.is_error);
    }

    #[tokio::test]
    async fn view_image_missing_file_errors() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"path": "nope.png"})).await;
        assert!(result.is_error);
    }

    #[tokio::test]
    async fn view_image_rejects_invalid_detail() {
        let tmp = TempDir::new().unwrap();
        write_png(&tmp.path().join("pic.png"), 8, 8);
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"path": "pic.png", "detail": "low"}))
            .await;
        assert!(result.is_error);
    }

    #[tokio::test]
    async fn view_image_escapes_root() {
        let tmp = TempDir::new().unwrap();
        let tool = make_tool(&tmp);
        let result = tool
            .call(serde_json::json!({"path": "../../etc/passwd"}))
            .await;
        assert!(result.is_error);
    }

    #[tokio::test]
    async fn view_image_allows_image_inside_read_only_root_but_rejects_escape() {
        let primary = TempDir::new().unwrap();
        let skills = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        write_png(&skills.path().join("pic.png"), 8, 8);
        write_png(&outside.path().join("secret.png"), 8, 8);

        let tool = ViewImageTool::new(Arc::new(
            ToolsContext::with_roots(vec![primary.path().to_path_buf()])
                .with_read_only_roots(vec![skills.path().to_path_buf()]),
        ));

        let ok = tool
            .call(serde_json::json!({"path": skills.path().join("pic.png").to_string_lossy()}))
            .await;
        assert!(
            !ok.is_error,
            "view_image must allow images inside read_only_roots: {ok:?}"
        );
        let (media_type, _) = base64_bytes(image_block(&ok));
        assert_eq!(media_type, "image/png");

        let escaped = tool
            .call(serde_json::json!({"path": outside.path().join("secret.png").to_string_lossy()}))
            .await;
        assert!(
            escaped.is_error,
            "view_image must reject images outside all roots: {escaped:?}"
        );
        let escaped_text = format!("{escaped:?}");
        assert!(escaped_text.contains("escapes root"), "got: {escaped_text}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn view_image_rejects_symlink_inside_read_only_root_pointing_outside() {
        let primary = TempDir::new().unwrap();
        let skills = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        write_png(&outside.path().join("secret.png"), 8, 8);
        let link = skills.path().join("escape.png");
        std::os::unix::fs::symlink(outside.path().join("secret.png"), &link).unwrap();

        let tool = ViewImageTool::new(Arc::new(
            ToolsContext::with_roots(vec![primary.path().to_path_buf()])
                .with_read_only_roots(vec![skills.path().to_path_buf()]),
        ));
        let result = tool
            .call(serde_json::json!({"path": link.to_string_lossy()}))
            .await;
        let text = format!("{result:?}");
        assert!(
            result.is_error,
            "an escaping symlink inside a read-only root must be rejected: {text}"
        );
        assert!(text.contains("escapes root"), "got: {text}");
    }

    #[tokio::test]
    async fn view_image_label_mentions_path_and_dimensions() {
        let tmp = TempDir::new().unwrap();
        write_png(&tmp.path().join("pic.png"), 12, 7);
        let tool = make_tool(&tmp);
        let result = tool.call(serde_json::json!({"path": "pic.png"})).await;
        match &result.content[0] {
            ContentBlock::Text(t) => {
                assert!(t.contains("pic.png"));
                assert!(t.contains("12x7"));
            }
            _ => panic!("expected leading text label"),
        }
    }

    #[test]
    fn parse_budget_uses_value_when_present() {
        assert_eq!(parse_budget(Some("1048576")), 1_048_576);
    }

    #[test]
    fn parse_budget_falls_back_on_missing_or_invalid() {
        assert_eq!(parse_budget(None), MAX_ENCODED_BASE64_BYTES);
        assert_eq!(parse_budget(Some("not-a-number")), MAX_ENCODED_BASE64_BYTES);
        assert_eq!(parse_budget(Some("")), MAX_ENCODED_BASE64_BYTES);
        assert_eq!(parse_budget(Some("0")), MAX_ENCODED_BASE64_BYTES);
    }

    #[test]
    fn b64_len_matches_real_encoding() {
        for n in [0usize, 1, 2, 3, 4, 100, 1000] {
            let raw = vec![7u8; n];
            let real = base64::engine::general_purpose::STANDARD.encode(&raw).len();
            assert_eq!(b64_len(n), real, "n={n}");
        }
    }

    #[test]
    fn lossless_target_excludes_jpeg_and_gif() {
        assert!(lossless_target(ImageFormat::Png).is_some());
        assert!(lossless_target(ImageFormat::WebP).is_some());
        assert!(lossless_target(ImageFormat::Jpeg).is_none());
        assert!(lossless_target(ImageFormat::Gif).is_none());
    }

    #[test]
    fn encode_within_budget_shrinks_oversize_photo() {
        let bytes = {
            let tmp = TempDir::new().unwrap();
            let path = tmp.path().join("photo.png");
            std::fs::write(&path, noisy_png_1024x768()).unwrap();
            std::fs::read(&path).unwrap()
        };
        let decoded = image::load_from_memory(&bytes).unwrap();
        let loaded = encode_within_budget(
            &decoded,
            ImageFormat::Png,
            &bytes,
            HIGH_MAX_DIMENSION,
            256 * 1024,
        )
        .unwrap();
        match loaded {
            LoadedImage::Ready {
                data,
                media_type,
                note,
                ..
            } => {
                assert!(data.len() <= 256 * 1024, "data {} > budget", data.len());
                assert_eq!(media_type, "image/jpeg");
                assert!(note.is_some(), "degradation must be noted");
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(&data)
                    .unwrap();
                image::load_from_memory(&raw).unwrap();
            }
            LoadedImage::Omitted { message } => panic!("unexpected omitted: {message}"),
        }
    }

    #[test]
    fn encode_within_budget_passes_through_when_it_fits() {
        let bytes = {
            let tmp = TempDir::new().unwrap();
            let path = tmp.path().join("small.png");
            write_png(&path, 8, 8);
            std::fs::read(&path).unwrap()
        };
        let decoded = image::load_from_memory(&bytes).unwrap();
        let loaded = encode_within_budget(
            &decoded,
            ImageFormat::Png,
            &bytes,
            HIGH_MAX_DIMENSION,
            MAX_ENCODED_BASE64_BYTES,
        )
        .unwrap();
        match loaded {
            LoadedImage::Ready {
                data,
                media_type,
                note,
                ..
            } => {
                assert_eq!(media_type, "image/png");
                assert!(note.is_none(), "passthrough must not be noted");
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(&data)
                    .unwrap();
                assert_eq!(raw, bytes, "step 0 must keep source bytes verbatim");
            }
            LoadedImage::Omitted { .. } => panic!("should fit"),
        }
    }

    #[test]
    fn encode_within_budget_keeps_png_for_screenshots() {
        // 大片纯色 + 少量线条：PNG 极小，转 JPEG 反而更大。
        // 长边 2100 仍 > HIGH_MAX_DIMENSION = 2048，故照样跳过直通、走重编码。
        let mut img = RgbImage::from_pixel(2100, 400, Rgb([250, 250, 250]));
        for x in 0..2100 {
            img.put_pixel(x, 10, Rgb([0, 0, 0]));
        }
        let bytes = {
            let tmp = TempDir::new().unwrap();
            let path = tmp.path().join("shot.png");
            img.save_with_format(&path, ImageFormat::Png).unwrap();
            std::fs::read(&path).unwrap()
        };
        let decoded = image::load_from_memory(&bytes).unwrap();
        let loaded = encode_within_budget(
            &decoded,
            ImageFormat::Png,
            &bytes,
            HIGH_MAX_DIMENSION,
            64 * 1024,
        )
        .unwrap();
        match loaded {
            LoadedImage::Ready { media_type, .. } => assert_eq!(media_type, "image/png"),
            LoadedImage::Omitted { .. } => panic!("screenshot PNG should fit"),
        }
    }

    #[test]
    fn encode_within_budget_jpeg_source_never_becomes_png() {
        let img = RgbImage::from_raw(800, 600, noisy_rgb(800, 600))
            .expect("noisy buffer matches 800x600");
        let bytes = {
            let tmp = TempDir::new().unwrap();
            let path = tmp.path().join("pic.jpg");
            img.save_with_format(&path, ImageFormat::Jpeg).unwrap();
            std::fs::read(&path).unwrap()
        };
        let decoded = image::load_from_memory(&bytes).unwrap();
        // 预算保持 256 KiB：噪声 JPEG 在 512px 下限仍是 190184 字节 base64，
        // 64 KiB 根本不可达（会把用例翻成 Omitted 分支）。
        let loaded = encode_within_budget(
            &decoded,
            ImageFormat::Jpeg,
            &bytes,
            HIGH_MAX_DIMENSION,
            256 * 1024,
        )
        .unwrap();
        match loaded {
            LoadedImage::Ready {
                media_type, note, ..
            } => {
                assert_eq!(media_type, "image/jpeg", "jpeg source must not become png");
                assert!(note.is_some());
            }
            LoadedImage::Omitted { message } => panic!("jpeg source should fit: {message}"),
        }
    }

    #[test]
    fn encode_within_budget_omits_when_unreachable() {
        let bytes = {
            let tmp = TempDir::new().unwrap();
            let path = tmp.path().join("photo.png");
            std::fs::write(&path, noisy_png_128x96()).unwrap();
            std::fs::read(&path).unwrap()
        };
        let decoded = image::load_from_memory(&bytes).unwrap();
        let loaded =
            encode_within_budget(&decoded, ImageFormat::Png, &bytes, HIGH_MAX_DIMENSION, 1)
                .unwrap();
        match loaded {
            LoadedImage::Omitted { message } => {
                assert!(message.contains("image omitted"), "message: {message}");
            }
            LoadedImage::Ready { .. } => panic!("1-byte budget must be unreachable"),
        }
    }

    #[tokio::test]
    async fn view_image_label_notes_degradation() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("photo.png"), noisy_png_1024x768()).unwrap();
        let tool = ViewImageTool {
            ctx: Arc::new(ToolsContext::new(tmp.path().to_path_buf())),
            budget: 256 * 1024,
            max_dimension_resolver: Arc::new(|| image_prep::DEFAULT_MAX_IMAGE_DIMENSION),
        };
        let result = tool.call(serde_json::json!({"path": "photo.png"})).await;
        assert!(!result.is_error);
        match &result.content[0] {
            ContentBlock::Text(t) => {
                assert!(t.contains("viewed"));
                assert!(t.contains("jpeg") || t.contains("downscaled"), "label: {t}");
            }
            _ => panic!("expected leading text label"),
        }
    }

    #[tokio::test]
    async fn with_max_dimension_resolver_reads_live_value_per_call() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let tmp = TempDir::new().unwrap();
        write_png(&tmp.path().join("photo.png"), 1200, 600);
        let cap = Arc::new(AtomicU32::new(512));
        let live = cap.clone();
        let tool = ViewImageTool::with_max_dimension_resolver(
            Arc::new(ToolsContext::new(tmp.path().to_path_buf())),
            Arc::new(move || live.load(Ordering::Relaxed)),
        );

        let first = tool.call(serde_json::json!({"path": "photo.png"})).await;
        assert!(!first.is_error);
        let (_, bytes) = base64_bytes(image_block(&first));
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!(
            decoded.width().max(decoded.height()),
            512,
            "first call honours live cap 512"
        );

        cap.store(300, Ordering::Relaxed);
        let second = tool.call(serde_json::json!({"path": "photo.png"})).await;
        assert!(!second.is_error);
        let (_, bytes) = base64_bytes(image_block(&second));
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!(
            decoded.width().max(decoded.height()),
            300,
            "second call honours the updated cap"
        );
    }

    #[tokio::test]
    async fn with_max_dimension_resolver_does_not_cap_original_detail() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let tmp = TempDir::new().unwrap();
        write_png(&tmp.path().join("photo.png"), 1200, 600);
        let live = Arc::new(AtomicU32::new(300));
        let resolver = live.clone();
        let tool = ViewImageTool::with_max_dimension_resolver(
            Arc::new(ToolsContext::new(tmp.path().to_path_buf())),
            Arc::new(move || resolver.load(Ordering::Relaxed)),
        );
        let result = tool
            .call(serde_json::json!({"path": "photo.png", "detail": "original"}))
            .await;
        assert!(!result.is_error);
        let (_, bytes) = base64_bytes(image_block(&result));
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (1200, 600),
            "original detail ignores the resolver"
        );
    }

    #[tokio::test]
    async fn view_image_omits_image_with_note_when_budget_unreachable() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("photo.png"), noisy_png_128x96()).unwrap();
        let tool = ViewImageTool {
            ctx: Arc::new(ToolsContext::new(tmp.path().to_path_buf())),
            budget: 1,
            max_dimension_resolver: Arc::new(|| image_prep::DEFAULT_MAX_IMAGE_DIMENSION),
        };
        let result = tool.call(serde_json::json!({"path": "photo.png"})).await;
        assert!(!result.is_error, "omission is not an error");
        assert!(
            !result
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::Image { .. })),
            "omitted result must carry no image block"
        );
        let text = result
            .content
            .iter()
            .find_map(|b| match b {
                ContentBlock::Text(t) => Some(t.clone()),
                _ => None,
            })
            .expect("expected text");
        assert!(text.contains("image omitted"), "text: {text}");
        assert!(!text.contains("data:image"), "must not leak base64");
    }
}
