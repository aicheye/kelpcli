//! Previews of files that are not plain text, made on a thread with the
//! same tools yazi uses: pdftoppm, ffmpeg, rsvg-convert, unzip, tar, 7z.
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Text,
    Image,
    Svg,
    Pdf,
    Video,
    Audio,
    /// Word, PowerPoint and OpenDocument files: zipped XML
    Office,
    Zip,
    Tar,
    SevenZip,
}

pub enum Loaded {
    Image(image::DynamicImage, Option<String>),
    /// a heading and lines of text
    Text(String, Vec<String>),
    Info(String),
}

pub fn kind(ext: &str) -> Kind {
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff" | "avif" | "qoi" | "tga" | "exr" | "hdr" | "pnm" => Kind::Image,
        "svg" => Kind::Svg,
        "pdf" => Kind::Pdf,
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "wmv" | "flv" | "mpg" | "mpeg" => Kind::Video,
        "mp3" | "flac" | "wav" | "ogg" | "opus" | "m4a" | "aac" | "wma" => Kind::Audio,
        "docx" | "pptx" | "xlsx" | "odt" | "odp" | "ods" => Kind::Office,
        "zip" | "jar" | "apk" | "whl" | "epub" | "vsix" => Kind::Zip,
        "tar" | "tgz" | "gz" | "xz" | "zst" | "bz2" | "tbz" | "txz" => Kind::Tar,
        "7z" | "rar" | "iso" | "dmg" | "deb" | "rpm" => Kind::SevenZip,
        _ => Kind::Text,
    }
}

fn run(cmd: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
}

fn lines(bytes: &[u8], max: usize) -> Vec<String> {
    String::from_utf8_lossy(bytes).lines().take(max).map(String::from).collect()
}

/// The text of zipped XML: paragraphs end at </w:p>, </a:p> or </text:p>.
fn office_text(path: &str, ext: &str) -> Option<Vec<String>> {
    let parts: Vec<String> = match ext {
        "docx" => vec!["word/document.xml".into()],
        "pptx" => {
            let list = String::from_utf8_lossy(&run("unzip", &["-Z1", path])?).into_owned();
            let mut slides: Vec<String> = list.lines().filter(|l| l.starts_with("ppt/slides/slide") && l.ends_with(".xml")).map(String::from).collect();
            slides.sort_by_key(|s| s.trim_start_matches("ppt/slides/slide").trim_end_matches(".xml").parse::<u32>().unwrap_or(0));
            slides
        }
        "xlsx" => vec!["xl/sharedStrings.xml".into()],
        _ => vec!["content.xml".into()],
    };
    let mut out = vec![];
    for (i, part) in parts.iter().enumerate() {
        let xml = String::from_utf8_lossy(&run("unzip", &["-p", path, part])?).into_owned();
        if ext == "pptx" {
            out.push(format!("── Slide {} ──", i + 1));
        }
        let xml = xml.replace("</w:p>", "\n").replace("</a:p>", "\n").replace("</text:p>", "\n").replace("</text:h>", "\n").replace("</si>", "\n");
        let mut text = String::new();
        let mut in_tag = false;
        for ch in xml.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => text.push(c),
                _ => {}
            }
        }
        let text = text.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'");
        out.extend(text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()));
        if out.len() > 2000 {
            break;
        }
    }
    Some(out)
}

pub fn load(path: &Path, kind: Kind, w: u32, h: u32, size: u64) -> Loaded {
    let p = path.to_string_lossy().into_owned();
    let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
    let px = w.max(h).to_string();
    let image = |bytes: Option<Vec<u8>>| bytes.and_then(|b| image::load_from_memory(&b).ok()).map(|i| i.thumbnail(w, h));
    let size_text = crate::browse::human_size(size);
    match kind {
        Kind::Image => match image::open(path) {
            Ok(i) => Loaded::Image(i.thumbnail(w, h), Some(format!("{}×{}, {size_text}", i.width(), i.height()))),
            Err(e) => Loaded::Info(format!("Can't read this image: {e}")),
        },
        Kind::Svg => match image(run("rsvg-convert", &["--width", &w.to_string(), "--keep-aspect-ratio", &p])) {
            Some(i) => Loaded::Image(i, None),
            None => Loaded::Info("Can't draw this SVG (needs rsvg-convert)".into()),
        },
        Kind::Pdf => {
            // first page as an image, and the page count under it
            let pages = run("pdfinfo", &[&p])
                .map(|b| String::from_utf8_lossy(&b).lines().find_map(|l| l.strip_prefix("Pages:").map(|n| n.trim().to_string())))
                .flatten();
            match image(run("pdftoppm", &["-f", "1", "-l", "1", "-singlefile", "-png", "-scale-to", &px, &p])) {
                Some(i) => Loaded::Image(i, Some(format!("Page 1{}, {size_text}", pages.map_or(String::new(), |n| format!(" of {n}"))))),
                None => match run("pdftotext", &["-l", "3", &p, "-"]) {
                    Some(t) => Loaded::Text("PDF text".into(), lines(&t, 400)),
                    None => Loaded::Info("Can't read this PDF (needs poppler)".into()),
                },
            }
        }
        Kind::Video => {
            let frame = |at: &str| {
                run("ffmpeg", &["-v", "quiet", "-ss", at, "-i", &p, "-frames:v", "1", "-vf", &format!("scale={w}:-2"), "-f", "image2pipe", "-vcodec", "png", "-"])
            };
            let length = run("ffprobe", &["-v", "quiet", "-show_entries", "format=duration", "-of", "csv=p=0", &p])
                .and_then(|b| String::from_utf8_lossy(&b).trim().parse::<f64>().ok())
                .map(|s| format!("{}:{:02}", (s / 60.0) as u64, (s % 60.0) as u64));
            match image(frame("5").or_else(|| frame("0"))) {
                Some(i) => Loaded::Image(i, Some(format!("Video{}, {size_text}", length.map_or(String::new(), |l| format!(", {l}"))))),
                None => Loaded::Info("Can't read this video (needs ffmpeg)".into()),
            }
        }
        Kind::Audio => match run("ffprobe", &["-v", "quiet", "-show_entries", "format=duration,bit_rate:format_tags", "-of", "default=nw=1", &p]) {
            Some(b) => Loaded::Text(format!("Audio, {size_text}"), lines(&b, 60).into_iter().map(|l| l.replace("TAG:", "").replacen('=', ": ", 1)).collect()),
            None => Loaded::Info(format!("Audio file, {size_text}")),
        },
        Kind::Office => match office_text(&p, &ext) {
            Some(t) if !t.is_empty() => Loaded::Text(format!("{} text, {size_text}", ext.to_uppercase()), t),
            _ => Loaded::Info(format!("{} file with no text, {size_text}", ext.to_uppercase())),
        },
        Kind::Zip => match run("unzip", &["-Z1", &p]) {
            Some(b) => {
                let l = lines(&b, 5000);
                Loaded::Text(format!("{} files in this archive, {size_text}", l.len()), l)
            }
            None => Loaded::Info(format!("Archive, {size_text}")),
        },
        Kind::Tar => match run("tar", &["tf", &p]) {
            Some(b) => {
                let l = lines(&b, 5000);
                Loaded::Text(format!("{} files in this archive, {size_text}", l.len()), l)
            }
            // a lone .gz or .xz is not a tar: say what it is
            None => other(&p, &size_text),
        },
        Kind::SevenZip => match run("7z", &["l", "-ba", &p]) {
            Some(b) => {
                // 7z lists date, time, attributes, size, packed size, then the name
                let l: Vec<String> = lines(&b, 5000).into_iter().map(|l| l.get(53..).unwrap_or(&l).to_string()).collect();
                Loaded::Text(format!("{} files in this archive, {size_text}", l.len()), l)
            }
            None => other(&p, &size_text),
        },
        Kind::Text => other(&p, &size_text),
    }
}

/// What `file` says the file is.
fn other(p: &str, size: &str) -> Loaded {
    let what = run("file", &["-b", p]).map(|b| String::from_utf8_lossy(&b).trim().to_string()).unwrap_or_else(|| "Binary file".into());
    Loaded::Info(format!("{what}, {size}"))
}
