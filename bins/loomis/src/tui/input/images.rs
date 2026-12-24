//! Stage images only on an explicit clipboard or /image action. Local files are
//! read once, remote URLs are never fetched here, and Enter submits the draft.
use super::App;
use loomis_core::Image;
use std::io::Read;

/// Bound file and encoder output before base64 expansion into a 16 MiB JSONL frame.
const MAX_BYTES: usize = 11 * 1024 * 1024;

/// Stop PNG compression once the output cannot fit in a local attachment.
#[derive(Default)]
struct PngBuffer(Vec<u8>);
impl std::io::Write for PngBuffer {
    /// Append one chunk or fail before exceeding the local budget.
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_BYTES - self.0.len() {
            return Err(std::io::Error::other(
                "PNG exceeds 11 MiB. Use an image URL",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    /// Bytes are already in memory.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Convert clipboard RGBA pixels to a PNG, rejecting malformed or oversized frames.
pub(super) fn encode(pixels: arboard::ImageData<'_>) -> Result<Image, String> {
    let (width, height) = (pixels.width, pixels.height);
    if !(1..=8192).contains(&width)
        || !(1..=8192).contains(&height)
        || pixels.bytes.len() != width * height * 4
    {
        return Err("Expected RGBA pixels with each side between 1 and 8192".into());
    }
    let mut buffer = PngBuffer::default();
    let mut encoder = png::Encoder::new(&mut buffer, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer
        .write_image_data(&pixels.bytes)
        .map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Image::from_bytes(&buffer.0).map_err(|e| e.to_string())
}

/// Resolve only explicit attachment arguments. Never include signed URLs in errors.
fn load(root: &std::path::Path, source: &str) -> Result<Image, String> {
    let source = source.trim().trim_matches('"').trim_matches('\'');
    if source.is_empty() {
        return Err("Usage: /image <path|URL|clipboard>".into());
    }
    if source == "clipboard" {
        let pixels = arboard::Clipboard::new()
            .and_then(|mut clipboard| clipboard.get_image())
            .map_err(|_| "No clipboard image available")?;
        return encode(pixels);
    }
    if source.contains("://") {
        if source.chars().count() > 8192 {
            return Err("Image URL exceeds 8192 characters".into());
        }
        return Image::from_url(source).map_err(|e| e.to_string());
    }
    let path = root.join(source);
    if !path.is_file() {
        return Err("Image path must point to an existing file".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("Cannot read image: {e}"))?;
    if bytes.len() > MAX_BYTES {
        return Err("Local image exceeds 11 MiB. Use an image URL".into());
    }
    Image::from_bytes(&bytes).map_err(|e| e.to_string())
}

impl App {
    /// Insert the attachment at the current UTF-8 boundary without starting a run.
    pub(super) fn attach_image(&mut self, image: Image) {
        let label = self.paste_store.add_image(image);
        self.input.insert_str(self.input_cursor, &label);
        self.input_cursor += label.len();
    }

    /// Consume a literal final command line before text expansion or history storage.
    /// Keep the original draft intact on failure so the path can be corrected.
    pub(super) fn stage_image_command(&mut self) -> bool {
        let draft = self.input.trim_end();
        let start = draft.rfind('\n').map_or(0, |index| index + 1);
        let line = draft[start..].trim_start();
        let Some(rest) = line.strip_prefix("/image") else {
            return false;
        };
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return false;
        }
        match load(&self.workspace_root, rest) {
            Ok(image) => {
                self.input.truncate(start);
                self.input_cursor = start;
                self.attach_image(image);
            }
            Err(error) => self.show_notice(error),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Resolve a quoted relative path without relying on the process directory.
    #[test]
    fn local_attachment_with_spaces_preserves_bytes() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let bytes = b"GIF89a";
        std::fs::write(dir.path().join("my photo.gif"), bytes)?;
        let image = load(dir.path(), r#""my photo.gif""#)?;
        assert_eq!(image, Image::from_bytes(bytes)?);
        assert!(load(dir.path(), "missing.png").is_err());
        Ok(())
    }
    /// Simulate the OS clipboard without reading or modifying real clipboard data.
    #[test]
    fn clipboard_pixels_encode_to_png_and_malformed_frames_fail() -> Result<(), String> {
        let frame = arboard::ImageData {
            width: 1,
            height: 1,
            bytes: std::borrow::Cow::Borrowed(&[255, 0, 0, 255]),
        };
        let image = encode(frame.clone())?;
        assert!(image.byte_len() > 32);
        assert!(encode(arboard::ImageData { width: 2, ..frame }).is_err());
        Ok(())
    }
}
