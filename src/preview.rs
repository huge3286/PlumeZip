//! Bounded, read-only previews. No shell associations, scripts or external viewers.
use anyhow::{Context, Result, ensure};
use encoding_rs::{Encoding, GBK, UTF_8};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use std::{
    fs::File,
    io::{BufReader, Read},
    path::Path,
};

pub enum Preview {
    Image {
        data: Vec<u8>,
        width: u32,
        height: u32,
        dimensions: String,
    },
    Text(String),
}

const TEXT_BYTES: u64 = 64 * 1024;
const IMAGE_BYTES: u64 = 64 * 1024 * 1024;
const DECODE_BYTES: u64 = 192 * 1024 * 1024;
const MAX_EDGE: u32 = 16_384;
const MAX_PIXELS: u64 = 40_000_000;

enum Kind {
    Image(ImageFormat),
    Text,
}

fn classify(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let ext = name.rsplit_once('.').map_or(name.as_str(), |(_, ext)| ext);
    let format = match ext {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" | "jfif" => ImageFormat::Jpeg,
        "bmp" => ImageFormat::Bmp,
        "gif" => ImageFormat::Gif,
        "webp" => ImageFormat::WebP,
        "ico" => ImageFormat::Ico,
        "txt" | "md" | "mdx" | "markdown" | "rst" | "log" | "csv" | "tsv" | "ini" | "conf"
        | "cfg" | "toml" | "yaml" | "yml" | "json" | "jsonc" | "jsonl" | "xml" | "html" | "htm"
        | "css" | "svg" | "js" | "jsx" | "ts" | "tsx" | "vue" | "py" | "rs" | "slint" | "c"
        | "cpp" | "h" | "hpp" | "cs" | "go" | "java" | "lua" | "sql" | "bat" | "cmd" | "ps1"
        | "sh" | "srt" | "ass" | "vtt" | "lrc" | "readme" | "license" | "copying" | "changelog"
        | "gitignore" | "editorconfig" => return Some(Kind::Text),
        _ => return None,
    };
    Some(Kind::Image(format))
}

pub fn supported(path: &Path) -> bool {
    classify(path).is_some()
}

pub fn load(path: &Path) -> Result<Preview> {
    let kind = classify(path).context("此文件类型暂不支持预览")?;
    let file = File::open(path).context("无法读取预览文件")?;
    let size = file.metadata()?.len();
    match kind {
        Kind::Text => {
            let mut bytes = Vec::with_capacity(size.min(TEXT_BYTES) as usize);
            file.take(TEXT_BYTES).read_to_end(&mut bytes)?;
            Ok(Preview::Text(decode_text(&bytes, size > TEXT_BYTES)?))
        }
        Kind::Image(format) => {
            ensure!(size <= IMAGE_BYTES, "图片超过 64 MiB，已跳过预览");
            read_image(file, format)
        }
    }
}

fn read_image(file: File, format: ImageFormat) -> Result<Preview> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(DECODE_BYTES);
    let mut reader = ImageReader::with_format(BufReader::new(file), format);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().context("图片过大或格式无效")?;
    let (w, h) = decoder.dimensions();
    ensure!(
        w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_PIXELS,
        "图片尺寸超出预览范围"
    );
    // Some codecs treat the allocation limit as advisory. Check the output
    // buffer explicitly before asking the codec to allocate it.
    limits
        .reserve(decoder.total_bytes())
        .context("图片解码需要过多内存")?;
    decoder.set_limits(limits).context("图片尺寸超出预览范围")?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).context("无法解码图片")?;
    image.apply_orientation(orientation);
    let dimensions = format!("{} × {}", image.width(), image.height());
    if image.width() > 900 || image.height() > 720 {
        image = image.thumbnail(900, 720);
    }
    Ok(Preview::Image {
        width: image.width(),
        height: image.height(),
        data: image.into_rgba8().into_raw(),
        dimensions,
    })
}

fn decode_text(bytes: &[u8], truncated: bool) -> Result<String> {
    let (encoding, start) = Encoding::for_bom(bytes).unwrap_or_else(|| {
        let is_utf8 = match std::str::from_utf8(bytes) {
            Ok(_) => true,
            Err(err) => truncated && err.error_len().is_none(),
        };
        (if is_utf8 { UTF_8 } else { GBK }, 0)
    });
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let required = decoder
        .max_utf8_buffer_length(bytes.len())
        .context("文本超过预览限制")?;
    let mut text = String::with_capacity(required);
    // When a file exceeds the cap, ignore the incomplete character at the cut.
    let (status, _, _) = decoder.decode_to_string(&bytes[start..], &mut text, !truncated);
    ensure!(
        status == encoding_rs::CoderResult::InputEmpty,
        "文本超过预览限制"
    );
    ensure!(!text.contains('\0'), "文件含有二进制数据，无法作为文本预览");
    if truncated {
        text.push_str("\n\n…（仅显示前 64 KiB）");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_text_and_avoid_cutting_multibyte_characters() {
        assert_eq!(decode_text(b"\xef\xbb\xbfRust", false).unwrap(), "Rust");
        assert_eq!(decode_text(b"\xff\xfe\x2d\x4e", false).unwrap(), "中");
        assert_eq!(decode_text(b"\xfe\xff\x4e\x2d", false).unwrap(), "中");
        assert_eq!(decode_text(b"\xd6\xd0\xce\xc4", false).unwrap(), "中文");
        let text = decode_text("中文".as_bytes().split_at(5).0, true).unwrap();
        assert!(text.starts_with("中\n"));
        assert!(decode_text(b"a\0b", false).is_err());
    }

    #[test]
    fn preview_is_bounded_and_does_not_open_unknown_formats() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("sample.PNG");
        image::RgbaImage::new(1200, 600).save_with_format(&file, ImageFormat::Png)?;
        let Preview::Image {
            data,
            width,
            height,
            dimensions,
        } = load(&file)?
        else {
            anyhow::bail!("expected an image")
        };
        assert_eq!((width, height), (900, 450));
        assert_eq!(data.len(), 900 * 450 * 4);
        assert_eq!(dimensions, "1200 × 600");
        assert!(!supported(Path::new("archive.txt.exe")));
        assert!(supported(Path::new("LICENSE")));
        let txt = dir.path().join("测试.txt");
        std::fs::write(&txt, vec![b'a'; TEXT_BYTES as usize + 32])?;
        let Preview::Text(text) = load(&txt)? else {
            anyhow::bail!("expected text")
        };
        assert_eq!(
            text.bytes().filter(|c| *c == b'a').count(),
            TEXT_BYTES as usize
        );
        Ok(())
    }
}
