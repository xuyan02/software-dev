//! Read images from the agent shell and return them to the model.
//!
//! Images are capped before they reach the model. Anything above the limits is
//! resized and re-encoded here, so agents never have to compress manually and
//! the model request stays within provider limits.

use crate::{Tool, ToolContext, ToolError, ToolImage, ToolOutput};
use async_trait::async_trait;
use base64::Engine;
use image_lib::{
    DynamicImage, ExtendedColorType, GenericImageView, ImageFormat, ImageReader, Rgb, RgbImage,
    codecs::jpeg::JpegEncoder, imageops::FilterType,
};
use serde_json::{Value, json};
use std::io::Cursor;
use std::sync::Arc;

use crate::tool_shell::quote;
use crate::{Shell, ToolSpec};

/// Longest side sent to the model. The provider downsamples large images to
/// roughly 1300 px anyway, so this keeps readable UI text without wasting
/// bandwidth, and stays below the 4096 px per-side limit for batched images.
const MAX_IMAGE_DIMENSION: u32 = 2048;
/// Largest encoded image sent to the model. The provider downscales large
/// images to roughly 1300 px anyway, so a small JPEG is enough; 100 KiB keeps
/// even large batches far below the request-size limits.
const MAX_IMAGE_BYTES: usize = 100 * 1024;

/// How many bytes of a file may be downloaded before decoding it as an image. Far above
/// `MAX_IMAGE_BYTES` so any real screenshot passes, far below "whatever happens to be at that
/// path": the download used to be read whole (`tokio::fs::read`) before the limit was applied.
const MAX_READ_BYTES: u64 = 64 * 1024 * 1024;
/// Refuse absurdly large dimensions before decoding. A 16384 px RGBA image is
/// already 1 GiB in memory; larger inputs must be scaled by the caller.
const MAX_INPUT_DIMENSION: u32 = 16384;

pub struct ReadImageTool {
    shell: Arc<dyn Shell>,
}

impl ReadImageTool {
    pub fn new(shell: Arc<dyn Shell>) -> Self {
        Self { shell }
    }
}

#[async_trait]
impl Tool for ReadImageTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "read_image".to_string(),
            description: format!(
                "Read a PNG or JPEG file from the agent shell and return it as an image for \
                 visual inspection. Use the exact container path. Images larger than {} px on \
                 the longest side or {} KiB are resized and re-encoded automatically.",
                MAX_IMAGE_DIMENSION,
                MAX_IMAGE_BYTES / 1024
            ),
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "media_type": {
                        "type": "string",
                        "enum": ["image/png", "image/jpeg"],
                        "description": "Optional; inferred from the extension"
                    }
                }
            }),
        }
    }

    async fn call(
        &self,
        arguments: Value,
        _context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let path = arguments
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .ok_or_else(|| ToolError::InvalidArguments("missing path".to_string()))?;
        let media_type = arguments
            .get("media_type")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                if path.to_ascii_lowercase().ends_with(".png") {
                    Some("image/png".to_string())
                } else if path.to_ascii_lowercase().ends_with(".jpg")
                    || path.to_ascii_lowercase().ends_with(".jpeg")
                {
                    Some("image/jpeg".to_string())
                } else {
                    None
                }
            })
            .ok_or_else(|| {
                ToolError::InvalidArguments(
                    "missing media_type for a file without a png/jpeg extension".to_string(),
                )
            })?;
        if !matches!(media_type.as_str(), "image/png" | "image/jpeg") {
            return Err(ToolError::InvalidArguments(format!(
                "unsupported image media type {media_type:?}"
            )));
        }
        let bytes = read_bytes(&self.shell, path).await?;
        if bytes.is_empty() {
            return Err(ToolError::Failed(format!("{path} is empty")));
        }
        let image = limit_image(bytes, &media_type)?;
        Ok(ToolOutput::success(format!(
            "image {path} ({}, {} bytes{})",
            image.media_type,
            image.bytes.len(),
            image.note
        ))
        .with_images(vec![ToolImage {
            media_type: image.media_type,
            data_base64: base64::engine::general_purpose::STANDARD.encode(image.bytes),
        }]))
    }
}

struct LimitedImage {
    bytes: Vec<u8>,
    media_type: String,
    note: String,
}

/// Resize and re-encode an image only when it exceeds the model limits.
fn limit_image(bytes: Vec<u8>, media_type: &str) -> Result<LimitedImage, ToolError> {
    let original_len = bytes.len();
    let (width, height) = image_dimensions(&bytes)?;
    if width.max(height) <= MAX_IMAGE_DIMENSION && original_len <= MAX_IMAGE_BYTES {
        return Ok(LimitedImage {
            bytes,
            media_type: media_type.to_owned(),
            note: String::new(),
        });
    }
    if width.max(height) > MAX_INPUT_DIMENSION {
        return Err(ToolError::Failed(format!(
            "image is {width}x{height}; maximum decodable dimension is \
             {MAX_INPUT_DIMENSION} px, please scale it down first"
        )));
    }

    let note = format!("; compressed from {width}x{height}, {original_len} bytes");
    let image = image_lib::load_from_memory(&bytes)
        .map_err(|error| ToolError::Failed(format!("cannot decode image: {error}")))?;
    let image = fit_dimensions(image, MAX_IMAGE_DIMENSION);
    let has_alpha = image.color().has_alpha();

    // Lossless first. This is the best choice for UI text and keeps alpha.
    let png = encode_png(&image)?;
    if png.len() <= MAX_IMAGE_BYTES {
        return Ok(LimitedImage {
            bytes: png,
            media_type: "image/png".to_owned(),
            note,
        });
    }

    if !has_alpha && let Some(jpeg) = encode_jpeg_under(&image, &[90, 85, 80, 75, 70, 60])? {
        return Ok(LimitedImage {
            bytes: jpeg,
            media_type: "image/jpeg".to_owned(),
            note,
        });
    }

    // Still too large (or has alpha): shrink until it fits.
    let mut current = image;
    for _ in 0..8 {
        let (width, height) = current.dimensions();
        if width.max(height) <= 512 {
            break;
        }
        let next_width = ((width as f64) * 0.8).round().max(1.0) as u32;
        let next_height = ((height as f64) * 0.8).round().max(1.0) as u32;
        current = current.resize(next_width, next_height, FilterType::Lanczos3);
        let png = encode_png(&current)?;
        if png.len() <= MAX_IMAGE_BYTES {
            return Ok(LimitedImage {
                bytes: png,
                media_type: "image/png".to_owned(),
                note,
            });
        }
        if !current.color().has_alpha()
            && let Some(jpeg) = encode_jpeg_under(&current, &[85, 75, 65, 55])?
        {
            return Ok(LimitedImage {
                bytes: jpeg,
                media_type: "image/jpeg".to_owned(),
                note,
            });
        }
    }

    // Last resort: flatten transparent pixels onto white and use JPEG.
    let flattened = DynamicImage::ImageRgb8(flatten_on_white(&current));
    if let Some(jpeg) = encode_jpeg_under(&flattened, &[85, 75, 65, 55, 45, 35])? {
        return Ok(LimitedImage {
            bytes: jpeg,
            media_type: "image/jpeg".to_owned(),
            note,
        });
    }

    Err(ToolError::Failed(format!(
        "cannot compress image below {MAX_IMAGE_BYTES} bytes"
    )))
}

fn image_dimensions(bytes: &[u8]) -> Result<(u32, u32), ToolError> {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| ToolError::Failed(format!("cannot read image size: {error}")))?
        .into_dimensions()
        .map_err(|error| ToolError::Failed(format!("cannot read image size: {error}")))
}

fn fit_dimensions(image: DynamicImage, max_dimension: u32) -> DynamicImage {
    let (width, height) = image.dimensions();
    if width.max(height) <= max_dimension {
        return image;
    }
    let scale = max_dimension as f64 / width.max(height) as f64;
    let width = ((width as f64) * scale).round().max(1.0) as u32;
    let height = ((height as f64) * scale).round().max(1.0) as u32;
    image.resize(width, height, FilterType::Lanczos3)
}

fn encode_png(image: &DynamicImage) -> Result<Vec<u8>, ToolError> {
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, ImageFormat::Png)
        .map_err(|error| ToolError::Failed(format!("cannot encode PNG: {error}")))?;
    Ok(output.into_inner())
}

/// Return the first JPEG quality whose encoded size fits the limit.
fn encode_jpeg_under(image: &DynamicImage, qualities: &[u8]) -> Result<Option<Vec<u8>>, ToolError> {
    let rgb = image.to_rgb8();
    for &quality in qualities {
        let mut output = Vec::new();
        JpegEncoder::new_with_quality(&mut output, quality)
            .encode(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                ExtendedColorType::Rgb8,
            )
            .map_err(|error| ToolError::Failed(format!("cannot encode JPEG: {error}")))?;
        if output.len() <= MAX_IMAGE_BYTES {
            return Ok(Some(output));
        }
    }
    Ok(None)
}

fn flatten_on_white(image: &DynamicImage) -> RgbImage {
    let rgba = image.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let pixel = rgba.get_pixel(x, y);
        let alpha = pixel[3] as u16;
        let blend =
            |channel: u8| -> u8 { ((channel as u16 * alpha + 255 * (255 - alpha)) / 255) as u8 };
        Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])])
    })
}

async fn read_bytes(shell: &Arc<dyn Shell>, path: &str) -> Result<Vec<u8>, ToolError> {
    let local = std::env::temp_dir().join(format!("foundry-read-image-{}", uuid::Uuid::now_v7()));
    if shell.download(path, &local).await.is_ok() {
        // The size is checked on the file before it is read: `MAX_IMAGE_BYTES` only applied
        // after the whole file was in memory, so asking `read_image` for a large workspace file
        // (the path only has to end in `.png`/`.jpg`) made agentd hold its full size - and
        // agentd hosts every task of the agent.
        let size = tokio::fs::metadata(&local)
            .await
            .map(|metadata| metadata.len())
            .unwrap_or_default();
        let read = if size > MAX_READ_BYTES {
            Err(ToolError::Failed(format!(
                "{path} is {size} bytes; the limit for an image is {MAX_READ_BYTES} bytes"
            )))
        } else {
            tokio::fs::read(&local)
                .await
                .map_err(|error| ToolError::Failed(error.to_string()))
        };
        // Removed on every path: a failed read used to leave the download behind for good.
        let _ = tokio::fs::remove_file(&local).await;
        return read;
    }
    // The same limit, checked before the file is read: this fallback base64-encodes the whole
    // file and takes the output through `ShellOutput`, so a download that failed for any
    // reason (a shell that does not implement `download`, a `podman cp` that did not run)
    // would otherwise carry an arbitrarily large file into this process and decode it.
    let size = shell
        .exec(&format!("wc -c < {}", quote(path)))
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    if size.exit_code == Some(0)
        && let Ok(size) = size.stdout.trim().parse::<u64>()
        && size > MAX_READ_BYTES
    {
        return Err(ToolError::Failed(format!(
            "{path} is {size} bytes; the limit for an image is {MAX_READ_BYTES} bytes"
        )));
    }
    let output = shell
        .exec(&format!("base64 -w0 -- {}", quote(path)))
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))?;
    if output.exit_code != Some(0) {
        return Err(ToolError::Failed(format!(
            "cannot read {path}: exit {:?}\n{}",
            output.exit_code, output.stderr
        )));
    }
    base64::engine::general_purpose::STANDARD
        .decode(output.stdout.trim().as_bytes())
        .map_err(|error| ToolError::Failed(format!("invalid base64 from {path}: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShellOutput;

    fn png(width: u32, height: u32, noise: bool) -> Vec<u8> {
        let image = RgbImage::from_fn(width, height, |x, y| {
            if noise {
                let value = (x
                    .wrapping_mul(1_103_515_245)
                    .wrapping_add(y.wrapping_mul(12_345))
                    .wrapping_add(x ^ y)) as u8;
                Rgb([value, value.wrapping_mul(31), value.wrapping_mul(97)])
            } else {
                Rgb([240, 244, 248])
            }
        });
        encode_png(&DynamicImage::ImageRgb8(image)).unwrap()
    }

    #[test]
    fn small_images_pass_through_unchanged() {
        let original = png(200, 100, false);
        let limited = limit_image(original.clone(), "image/png").unwrap();
        assert_eq!(limited.bytes, original);
        assert_eq!(limited.media_type, "image/png");
        assert!(limited.note.is_empty());
    }

    #[test]
    fn large_dimensions_are_resized() {
        let limited = limit_image(png(3_000, 100, false), "image/png").unwrap();
        let (width, height) = image_dimensions(&limited.bytes).unwrap();
        assert!(width.max(height) <= MAX_IMAGE_DIMENSION);
        assert!(limited.bytes.len() <= MAX_IMAGE_BYTES);
        assert!(!limited.note.is_empty());
    }

    #[test]
    fn oversized_png_is_recompressed_under_the_byte_limit() {
        // Noise defeats PNG compression, so this is far above the byte cap.
        let original = png(1_200, 1_200, true);
        assert!(original.len() > MAX_IMAGE_BYTES);
        let limited = limit_image(original, "image/png").unwrap();
        assert!(limited.bytes.len() <= MAX_IMAGE_BYTES);
        assert_eq!(limited.media_type, "image/jpeg");
        let (width, height) = image_dimensions(&limited.bytes).unwrap();
        assert!(width.max(height) <= MAX_IMAGE_DIMENSION);
    }

    fn context() -> ToolContext {
        ToolContext {
            run_id: "run-1".to_string(),
            agent_id: Some("agent-1".to_string()),
            task_id: None,
            project_id: Some("project-1".to_string()),
        }
    }

    /// A shell that serves one file through `download`, the fast path: the tool must
    /// never fall back to a command, and the file it returns must be the exact bytes.
    struct DownloadingShell {
        bytes: Vec<u8>,
        container_path: String,
    }

    #[async_trait]
    impl Shell for DownloadingShell {
        async fn exec(&self, command: &str) -> Result<ShellOutput, ToolError> {
            Err(ToolError::Failed(format!(
                "download worked, so {command:?} must not run"
            )))
        }

        async fn upload(
            &self,
            _local: &std::path::Path,
            _container_path: &str,
        ) -> Result<(), ToolError> {
            Err(ToolError::Failed(
                "upload is not part of this test".to_string(),
            ))
        }

        async fn download(
            &self,
            container_path: &str,
            local: &std::path::Path,
        ) -> Result<(), ToolError> {
            assert_eq!(container_path, self.container_path);
            std::fs::write(local, &self.bytes).map_err(|error| ToolError::Failed(error.to_string()))
        }
    }

    /// A shell whose `download` keeps the trait's default error: `read_image` must fall
    /// back to `base64` over stdout instead of failing, because capsules without a file
    /// copy path were the reason that fallback exists.
    struct StdoutShell {
        bytes: Vec<u8>,
    }

    #[async_trait]
    impl Shell for StdoutShell {
        async fn exec(&self, command: &str) -> Result<ShellOutput, ToolError> {
            let stdout = if command.starts_with("wc -c") {
                self.bytes.len().to_string()
            } else if command.starts_with("base64 -w0") {
                base64::engine::general_purpose::STANDARD.encode(&self.bytes)
            } else {
                return Err(ToolError::Failed(format!("unexpected command {command}")));
            };
            Ok(ShellOutput {
                exit_code: Some(0),
                stdout,
                stderr: String::new(),
            })
        }

        async fn upload(
            &self,
            _local: &std::path::Path,
            _container_path: &str,
        ) -> Result<(), ToolError> {
            Err(ToolError::Failed(
                "upload is not part of this test".to_string(),
            ))
        }
    }

    #[tokio::test]
    async fn the_downloaded_file_becomes_the_image_the_model_sees() {
        let original = png(40, 30, false);
        let tool = ReadImageTool::new(Arc::new(DownloadingShell {
            bytes: original.clone(),
            container_path: "/home/project/web/console.png".to_string(),
        }));

        let output = tool
            .call(
                json!({ "path": "/home/project/web/console.png" }),
                &context(),
            )
            .await
            .expect("read a downloaded image");

        assert_eq!(output.images.len(), 1);
        assert_eq!(output.images[0].media_type, "image/png");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(output.images[0].data_base64.as_bytes())
            .expect("valid base64");
        assert_eq!(decoded, original);
        assert!(output.content.contains("console.png"), "{}", output.content);
    }

    #[tokio::test]
    async fn a_shell_without_download_still_sends_the_image_via_stdout() {
        let original = png(40, 30, false);
        let tool = ReadImageTool::new(Arc::new(StdoutShell {
            bytes: original.clone(),
        }));

        let output = tool
            .call(
                json!({ "path": "/home/project/web/console.png" }),
                &context(),
            )
            .await
            .expect("fall back to base64 over stdout");

        assert_eq!(output.images.len(), 1);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(output.images[0].data_base64.as_bytes())
            .expect("valid base64");
        assert_eq!(decoded, original);
    }
}
