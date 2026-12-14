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
}
