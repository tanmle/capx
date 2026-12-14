use capx_core::Rect;
use image::RgbaImage;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum OcrError {
    #[error("OCR is not supported or unavailable: {0}")]
    Unavailable(String),
    #[error("OCR execution failed: {0}")]
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct OcrWord {
    pub text: String,
    pub rect: Rect,
}

#[derive(Debug, Clone, Default)]
pub struct OcrResult {
    pub full_text: String,
    pub words: Vec<OcrWord>,
}

/// Recognizes text and word bounding boxes from an RGBA image offline.
pub fn recognize_rgba(img: &RgbaImage) -> Result<OcrResult, OcrError> {
    if img.width() == 0 || img.height() == 0 {
        return Ok(OcrResult::default());
    }

    #[cfg(windows)]
    {
        if let Ok(res) = recognize_tesseract_windows(img) {
            if !res.full_text.trim().is_empty() || !res.words.is_empty() {
                return Ok(res);
            }
        }
        recognize_windows(img)
    }

    #[cfg(target_os = "macos")]
    {
        recognize_macos(img)
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = img;
        Err(OcrError::Unavailable(
            "Offline OCR is supported on Windows and macOS".to_string(),
        ))
    }
}

/// Detects PII / sensitive tokens (emails, API keys, JWTs, phone numbers, card numbers)
/// and returns padded bounding rectangles for auto-redaction.
pub fn detect_pii_boxes(words: &[OcrWord]) -> Vec<Rect> {
    let mut boxes = Vec::new();
    for w in words {
        if is_sensitive_token(&w.text) {
            boxes.push(Rect::new(
                (w.rect.x - 4.0).max(0.0),
                (w.rect.y - 3.0).max(0.0),
                w.rect.width + 8.0,
                w.rect.height + 6.0,
            ));
        }
    }
    boxes
}

pub fn is_sensitive_token(raw: &str) -> bool {
    let t = raw.trim().trim_matches(|c: char| ",;\"'()[]{}<>".contains(c));
    if t.len() < 6 {
        return false;
    }

    // 1. Email address
    if let Some((local, domain)) = t.split_once('@')
        && !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
    {
        return true;
    }

    // 2. Common API keys / secrets / JWT
    let key_prefixes = [
        "sk-",
        "pk_live_",
        "sk_live_",
        "ghp_",
        "gho_",
        "github_pat_",
        "AKIA",
        "AIza",
        "xoxb-",
        "xoxp-",
        "eyJ",
    ];
    if key_prefixes.iter().any(|p| t.starts_with(p)) && t.len() >= 14 {
        return true;
    }

    // Long high-entropy token (e.g. hex/base64 secret >= 28 chars without spaces)
    if t.len() >= 28
        && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && t.bytes().any(|b| b.is_ascii_digit())
        && t.bytes().any(|b| b.is_ascii_alphabetic())
    {
        return true;
    }

    // 3. Phone number or credit card (9-19 digits, allowing separators)
    let digit_count = t.chars().filter(|c| c.is_ascii_digit()).count();
    let non_sep_invalid = t
        .chars()
        .any(|c| !c.is_ascii_digit() && !matches!(c, '+' | '-' | ' ' | '.' | '(' | ')'));
    if !non_sep_invalid && (9..=19).contains(&digit_count) {
        if t.starts_with('+') || t.starts_with("0") || digit_count >= 13 {
            return true;
        }
    }

    false
}

#[cfg(windows)]
fn find_tesseract_exe() -> Option<std::path::PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let candidates = [
        std::path::PathBuf::from(r"C:\Program Files\Tesseract-OCR\tesseract.exe"),
        std::path::PathBuf::from(r"C:\Program Files (x86)\Tesseract-OCR\tesseract.exe"),
    ];
    for p in candidates {
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let p = std::path::PathBuf::from(local_app)
            .join("Programs")
            .join("Tesseract-OCR")
            .join("tesseract.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(out) = std::process::Command::new("where.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .arg("tesseract")
        .output()
    {
        if out.status.success() {
            let line = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if !line.is_empty() {
                return Some(std::path::PathBuf::from(line));
            }
        }
    }
    None
}

#[cfg(windows)]
fn trigger_tesseract_background_install() {
    use std::os::windows::process::CommandExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    static STARTED: AtomicBool = AtomicBool::new(false);

    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }

    std::thread::spawn(|| {
        let _ = std::process::Command::new("winget")
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "install",
                "--id",
                "UB-Mannheim.TesseractOCR",
                "-e",
                "--silent",
                "--accept-package-agreements",
                "--accept-source-agreements",
            ])
            .status();

        if let Some(exe) = find_tesseract_exe() {
            let _ = ensure_capx_tessdata(&exe);
        }
    });
}

#[cfg(windows)]
fn ensure_capx_tessdata(tesseract_exe: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let system_tessdata = tesseract_exe.parent().map(|p| p.join("tessdata"));
    if let Some(dir) = &system_tessdata {
        if dir.join("vie.traineddata").is_file() && dir.join("eng.traineddata").is_file() {
            return Some(dir.clone());
        }
    }

    let local_app = std::env::var("LOCALAPPDATA").ok()?;
    let capx_tessdata = std::path::PathBuf::from(local_app)
        .join("capx")
        .join("tessdata");
    let _ = std::fs::create_dir_all(&capx_tessdata);

    for lang in ["vie", "eng"] {
        let target = capx_tessdata.join(format!("{lang}.traineddata"));
        if target.is_file() {
            continue;
        }
        if let Some(sys_file) = system_tessdata
            .as_ref()
            .map(|d| d.join(format!("{lang}.traineddata")))
            .filter(|p| p.is_file())
        {
            if std::fs::copy(&sys_file, &target).is_ok() {
                continue;
            }
        }
        let url = format!("https://github.com/tesseract-ocr/tessdata_best/raw/main/{lang}.traineddata");
        let _ = std::process::Command::new("curl.exe")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-fsSL", "-L", "-o"])
            .arg(&target)
            .arg(&url)
            .status();
    }

    if capx_tessdata.join("vie.traineddata").is_file() {
        Some(capx_tessdata)
    } else {
        None
    }
}

#[cfg(windows)]
fn recognize_tesseract_windows(img: &RgbaImage) -> Result<OcrResult, OcrError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let exe = match find_tesseract_exe() {
        Some(p) => p,
        None => {
            trigger_tesseract_background_install();
            return Err(OcrError::Unavailable(
                "Installing Tesseract OCR in background".into(),
            ));
        }
    };
    let tessdata = ensure_capx_tessdata(&exe)
        .ok_or_else(|| OcrError::Unavailable("vie.traineddata not available".into()))?;

    let (prepared, scale) = preprocess_for_ocr(img);
    let tmp = std::env::temp_dir().join(format!("capx_tess_{}.png", std::process::id()));
    prepared
        .save(&tmp)
        .map_err(|e| OcrError::Failed(e.to_string()))?;

    let lang = if tessdata.join("eng.traineddata").is_file() {
        "vie+eng"
    } else {
        "vie"
    };

    let out = std::process::Command::new(&exe)
        .creation_flags(CREATE_NO_WINDOW)
        .arg(&tmp)
        .arg("stdout")
        .arg("--tessdata-dir")
        .arg(&tessdata)
        .arg("-l")
        .arg(lang)
        .arg("--psm")
        .arg("6")
        .arg("-c")
        .arg("tessedit_create_tsv=1")
        .output()
        .map_err(|e| OcrError::Failed(e.to_string()))?;

    let _ = std::fs::remove_file(&tmp);

    if !out.status.success() {
        return Err(OcrError::Failed(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(parse_tesseract_tsv(&stdout, scale))
}

fn parse_tesseract_tsv(tsv: &str, scale: f32) -> OcrResult {
    let mut words = Vec::new();
    let mut lines_out: Vec<String> = Vec::new();
    let mut current_key: Option<(String, String, String)> = None;
    let mut current_line: Vec<String> = Vec::new();

    for (idx, row) in tsv.lines().enumerate() {
        if idx == 0 && row.starts_with("level\t") {
            continue;
        }
        let cols: Vec<&str> = row.split('\t').collect();
        if cols.len() < 12 {
            continue;
        }
        let text = cols[11].trim();
        if text.is_empty() {
            continue;
        }
        let key = (cols[2].to_string(), cols[3].to_string(), cols[4].to_string());
        if current_key.as_ref() != Some(&key) {
            if !current_line.is_empty() {
                lines_out.push(current_line.join(" "));
                current_line.clear();
            }
            current_key = Some(key);
        }
        current_line.push(text.to_string());

        let left = cols[6].parse::<f32>().unwrap_or(0.0) / scale;
        let top = cols[7].parse::<f32>().unwrap_or(0.0) / scale;
        let width = cols[8].parse::<f32>().unwrap_or(0.0) / scale;
        let height = cols[9].parse::<f32>().unwrap_or(0.0) / scale;
        words.push(OcrWord {
            text: text.to_string(),
            rect: Rect::new(left, top, width, height),
        });
    }
    if !current_line.is_empty() {
        lines_out.push(current_line.join(" "));
    }

    OcrResult {
        full_text: lines_out.join("\n"),
        words,
    }
}

#[cfg(windows)]
fn preprocess_for_ocr(img: &RgbaImage) -> (RgbaImage, f32) {
    // Sample luminance to detect dark-mode UIs; Windows.Media.Ocr performs much better
    // on dark-text-on-light-background.
    let mut sum_luma: u64 = 0;
    let mut samples: u64 = 0;
    let step_x = (img.width() / 32).max(1);
    let step_y = (img.height() / 32).max(1);
    for y in (0..img.height()).step_by(step_y as usize) {
        for x in (0..img.width()).step_by(step_x as usize) {
            let p = img.get_pixel(x, y);
            let luma = (299 * p[0] as u64 + 587 * p[1] as u64 + 114 * p[2] as u64) / 1000;
            sum_luma += luma;
            samples += 1;
        }
    }
    let is_dark_bg = samples > 0 && (sum_luma / samples) < 115;

    let mut normalized = img.clone();
    if is_dark_bg {
        for p in normalized.pixels_mut() {
            p[0] = 255 - p[0];
            p[1] = 255 - p[1];
            p[2] = 255 - p[2];
        }
    }

    if normalized.width() <= 1800 && normalized.height() <= 1200 {
        let upscaled = image::imageops::resize(
            &normalized,
            normalized.width() * 2,
            normalized.height() * 2,
            image::imageops::FilterType::CatmullRom,
        );
        (upscaled, 2.0)
    } else {
        (normalized, 1.0)
    }
}

#[cfg(windows)]
fn recognize_windows(img: &RgbaImage) -> Result<OcrResult, OcrError> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Security::Cryptography::CryptographicBuffer;

    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|e| OcrError::Unavailable(e.to_string()))?;

    let (prepared, scale) = preprocess_for_ocr(img);
    let w = prepared.width() as i32;
    let h = prepared.height() as i32;
    let ibuffer = CryptographicBuffer::CreateFromByteArray(prepared.as_raw())
        .map_err(|e| OcrError::Failed(e.to_string()))?;

    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &ibuffer,
        BitmapPixelFormat::Rgba8,
        w,
        h,
    )
    .or_else(|_| {
        SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &ibuffer,
            BitmapPixelFormat::Rgba8,
            w,
            h,
            BitmapAlphaMode::Premultiplied,
        )
    })
    .map_err(|e| OcrError::Failed(e.to_string()))?;

    let async_op = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| OcrError::Failed(e.to_string()))?;
    let res = async_op
        .join()
        .map_err(|e| OcrError::Failed(e.to_string()))?;

    let mut words = Vec::new();
    let mut line_strings = Vec::new();
    if let Ok(lines) = res.Lines() {
        for line in lines {
            let mut cur_line = Vec::new();
            if let Ok(line_words) = line.Words() {
                for word in line_words {
                    let text = word.Text().map(|s| s.to_string()).unwrap_or_default();
                    if !text.is_empty() {
                        cur_line.push(text.clone());
                    }
                    if let Ok(r) = word.BoundingRect() {
                        words.push(OcrWord {
                            text,
                            rect: Rect::new(
                                r.X / scale,
                                r.Y / scale,
                                r.Width / scale,
                                r.Height / scale,
                            ),
                        });
                    }
                }
            }
            if !cur_line.is_empty() {
                line_strings.push(cur_line.join(" "));
            }
        }
    }

    let full_text = if !line_strings.is_empty() {
        line_strings.join("\n")
    } else {
        res.Text().map(|s| s.to_string()).unwrap_or_default()
    };

    Ok(OcrResult { full_text, words })
}

#[cfg(target_os = "macos")]
fn recognize_macos(img: &RgbaImage) -> Result<OcrResult, OcrError> {
    use std::process::Command;
    let tmp = std::env::temp_dir().join(format!("capx_ocr_{}.png", std::process::id()));
    img.save(&tmp).map_err(|e| OcrError::Failed(e.to_string()))?;

    let swift_script = r#"
import Vision
import AppKit
let url = URL(fileURLWithPath: CommandLine.arguments[1])
guard let nsImg = NSImage(contentsOf: url),
      let cgImg = nsImg.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
    exit(1)
}
let req = VNRecognizeTextRequest()
req.recognitionLevel = .accurate
req.usesLanguageCorrection = true
req.recognitionLanguages = ["vi-VN", "en-US"]
let handler = VNImageRequestHandler(cgImage: cgImg, options: [:])
try handler.perform([req])
let w = Double(cgImg.width)
let h = Double(cgImg.height)
for obs in req.results ?? [] {
    guard let top = obs.topCandidates(1).first else { continue }
    let b = obs.boundingBox
    let rx = b.origin.x * w
    let ry = (1.0 - b.origin.y - b.size.height) * h
    let rw = b.size.width * w
    let rh = b.size.height * h
    print("\(rx)|\(ry)|\(rw)|\(rh)|\(top.string)")
}
"#;

    let out = Command::new("swift")
        .arg("-e")
        .arg(swift_script)
        .arg(&tmp)
        .output()
        .map_err(|e| OcrError::Failed(e.to_string()))?;
    let _ = std::fs::remove_file(&tmp);

    if !out.status.success() {
        return Err(OcrError::Failed(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = Vec::new();
    let mut words = Vec::new();
    for row in stdout.lines() {
        let parts: Vec<&str> = row.splitn(5, '|').collect();
        if parts.len() == 5 {
            let x = parts[0].parse::<f32>().unwrap_or(0.0);
            let y = parts[1].parse::<f32>().unwrap_or(0.0);
            let rw = parts[2].parse::<f32>().unwrap_or(0.0);
            let rh = parts[3].parse::<f32>().unwrap_or(0.0);
            let text = parts[4].to_string();
            lines.push(text.clone());
            // Split line into approximate word boxes for PII detection
            let token_count = text.split_whitespace().count().max(1) as f32;
            let approx_w = rw / token_count;
            for (i, tok) in text.split_whitespace().enumerate() {
                words.push(OcrWord {
                    text: tok.to_string(),
                    rect: Rect::new(x + i as f32 * approx_w, y, approx_w, rh),
                });
            }
        }
    }

    Ok(OcrResult {
        full_text: lines.join("\n"),
        words,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pii_detector_catches_emails_keys_phones_and_ignores_normal_words() {
        let words = vec![
            OcrWord {
                text: "Hello".into(),
                rect: Rect::new(0.0, 0.0, 40.0, 14.0),
            },
            OcrWord {
                text: "tanmle@outlook.com".into(),
                rect: Rect::new(50.0, 0.0, 120.0, 14.0),
            },
            OcrWord {
                text: "sk-proj-abc1234567890xyz".into(),
                rect: Rect::new(0.0, 20.0, 180.0, 14.0),
            },
            OcrWord {
                text: "0901234567".into(),
                rect: Rect::new(0.0, 40.0, 90.0, 14.0),
            },
            OcrWord {
                text: "100a6e67515a8a41ece0047e7d2c510b".into(),
                rect: Rect::new(0.0, 60.0, 200.0, 14.0),
            },
        ];

        let boxes = detect_pii_boxes(&words);
        assert_eq!(boxes.len(), 4);
    }

    #[test]
    fn parse_tesseract_tsv_builds_lines_and_word_boxes() {
        let sample = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
5\t1\t1\t1\t1\t1\t20\t40\t60\t24\t95\tXin\n\
5\t1\t1\t1\t1\t2\t90\t40\t80\t24\t96\tchào\n\
5\t1\t1\t1\t2\t1\t20\t80\t100\t24\t94\tCapX\n";
        let res = parse_tesseract_tsv(sample, 2.0);
        assert_eq!(res.full_text, "Xin chào\nCapX");
        assert_eq!(res.words.len(), 3);
        assert_eq!(res.words[1].rect.x, 45.0);
        assert_eq!(res.words[1].rect.y, 20.0);
    }
}
