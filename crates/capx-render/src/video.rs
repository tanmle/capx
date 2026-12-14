use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use capx_capture::{ClickEvent, RecordedFrame, RecordedSession};
use image::codecs::gif::{GifEncoder, Repeat};
use image::{Delay, Frame, RgbaImage};
use tiny_skia::{Paint, PathBuilder, Pixmap, Stroke, Transform};

use crate::RenderError;

const RIPPLE_DURATION_MS: u64 = 450;

/// Draws expanding click-ripple rings onto `img` for any click within `[time_ms - 450, time_ms]`.
pub fn apply_click_ripples(
    img: &mut RgbaImage,
    time_ms: u64,
    clicks: &[ClickEvent],
    scale_x: f32,
    scale_y: f32,
) {
    let active: Vec<(&ClickEvent, f32)> = clicks
        .iter()
        .filter_map(|c| {
            if time_ms >= c.time_ms && time_ms - c.time_ms <= RIPPLE_DURATION_MS {
                let p = (time_ms - c.time_ms) as f32 / RIPPLE_DURATION_MS as f32;
                Some((c, p))
            } else {
                None
            }
        })
        .collect();

    if active.is_empty() {
        return;
    }

    let w = img.width();
    let h = img.height();
    let Some(mut pixmap) = Pixmap::from_vec(img.as_raw().clone(), tiny_skia::IntSize::from_wh(w, h).unwrap()) else {
        return;
    };
    // Tiny-skia uses premultiplied RGBA; convert from straight RGBA
    for px in pixmap.pixels_mut() {
        let a = px.alpha();
        if a < 255 {
            let af = a as f32 / 255.0;
            *px = tiny_skia::PremultipliedColorU8::from_rgba(
                (px.red() as f32 * af) as u8,
                (px.green() as f32 * af) as u8,
                (px.blue() as f32 * af) as u8,
                a,
            )
            .unwrap_or(*px);
        }
    }

    for (click, progress) in active {
        let cx = click.x * scale_x;
        let cy = click.y * scale_y;
        let radius = 6.0 + 24.0 * progress;
        let alpha = ((1.0 - progress) * 220.0).clamp(0.0, 220.0) as u8;

        let mut paint = Paint::default();
        paint.set_color_rgba8(129, 140, 248, alpha);
        paint.anti_alias = true;

        let mut stroke = Stroke {
            width: 3.0 * (1.0 - progress * 0.4),
            ..Stroke::default()
        };
        stroke.line_cap = tiny_skia::LineCap::Round;

        if let Some(rect) =
            tiny_skia::Rect::from_xywh(cx - radius, cy - radius, radius * 2.0, radius * 2.0)
            && let Some(path) = PathBuilder::from_oval(rect)
        {
            pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }

    // Demultiply back into img
    let raw = pixmap.data();
    let dst = img.as_mut();
    for (i, chunk) in raw.chunks_exact(4).enumerate() {
        let a = chunk[3];
        let o = i * 4;
        if a == 0 {
            dst[o] = 0;
            dst[o + 1] = 0;
            dst[o + 2] = 0;
            dst[o + 3] = 0;
        } else if a == 255 {
            dst[o..o + 4].copy_from_slice(chunk);
        } else {
            let af = 255.0 / a as f32;
            dst[o] = ((chunk[0] as f32 * af).min(255.0)) as u8;
            dst[o + 1] = ((chunk[1] as f32 * af).min(255.0)) as u8;
            dst[o + 2] = ((chunk[2] as f32 * af).min(255.0)) as u8;
            dst[o + 3] = a;
        }
    }
}

fn select_frames<'a>(
    session: &'a RecordedSession,
    trim_start_ms: u64,
    trim_end_ms: u64,
) -> Vec<&'a RecordedFrame> {
    let selected: Vec<&RecordedFrame> = session
        .frames
        .iter()
        .filter(|f| f.time_ms >= trim_start_ms && f.time_ms <= trim_end_ms)
        .collect();
    if selected.is_empty() && !session.frames.is_empty() {
        session.frames.iter().collect()
    } else {
        selected
    }
}

/// Encodes a trimmed region recording into an optimized animated GIF (pure Rust).
pub fn encode_gif(
    session: &RecordedSession,
    trim_start_ms: u64,
    trim_end_ms: u64,
    speed: f32,
    show_ripples: bool,
) -> Result<Vec<u8>, RenderError> {
    let frames = select_frames(session, trim_start_ms, trim_end_ms);
    if frames.is_empty() {
        return Err(RenderError::Video("no frames captured".into()));
    }

    let speed = speed.clamp(0.5, 4.0);
    let src_w = session.width.max(1);
    let src_h = session.height.max(1);
    let max_w = 1280u32;
    let (dst_w, dst_h) = if src_w > max_w {
        let ratio = max_w as f32 / src_w as f32;
        (max_w, ((src_h as f32 * ratio).round() as u32).max(1))
    } else {
        (src_w, src_h)
    };
    let scale_x = dst_w as f32 / src_w as f32;
    let scale_y = dst_h as f32 / src_h as f32;

    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new_with_speed(&mut out, 10);
        encoder.set_repeat(Repeat::Infinite)?;

        let default_delay = (1000 / session.fps.max(1)).max(20) as u32;
        for (i, f) in frames.iter().enumerate() {
            let mut img = if dst_w != src_w || dst_h != src_h {
                image::imageops::resize(
                    &f.image,
                    dst_w,
                    dst_h,
                    image::imageops::FilterType::Triangle,
                )
            } else {
                f.image.clone()
            };

            if show_ripples && !session.clicks.is_empty() {
                apply_click_ripples(&mut img, f.time_ms, &session.clicks, scale_x, scale_y);
            }

            let raw_dt = if i + 1 < frames.len() {
                frames[i + 1]
                    .time_ms
                    .saturating_sub(f.time_ms)
                    .clamp(20, 2000) as u32
            } else {
                default_delay
            };
            let scaled_dt = ((raw_dt as f32 / speed).round() as u32).max(20);
            let gif_frame = Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(scaled_dt, 1));
            encoder.encode_frame(gif_frame)?;
        }
    }
    Ok(out)
}

/// Encodes a trimmed region recording into an H.264 MP4 (`yuv420p` + `faststart`) via `ffmpeg`.
pub fn encode_mp4(
    session: &RecordedSession,
    trim_start_ms: u64,
    trim_end_ms: u64,
    speed: f32,
    show_ripples: bool,
) -> Result<Vec<u8>, RenderError> {
    let frames = select_frames(session, trim_start_ms, trim_end_ms);
    if frames.is_empty() {
        return Err(RenderError::Video("no frames captured".into()));
    }

    let ffmpeg = find_or_install_ffmpeg()?;
    let speed = speed.clamp(0.5, 4.0);
    let src_w = session.width.max(2);
    let src_h = session.height.max(2);
    // H.264 yuv420p requires even width and height
    let dst_w = (src_w & !1).max(2);
    let dst_h = (src_h & !1).max(2);

    let out_fps = ((session.fps.max(1) as f32 * speed).round() as u32).clamp(5, 60);
    let tmp_out = std::env::temp_dir().join(format!(
        "capx_rec_{}_{}.mp4",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));

    let mut cmd = Command::new(&ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.args([
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "-s",
        &format!("{dst_w}x{dst_h}"),
        "-r",
        &out_fps.to_string(),
        "-i",
        "-",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "23",
        "-pix_fmt",
        "yuv420p",
        "-movflags",
        "+faststart",
    ])
    .arg(&tmp_out)
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| RenderError::Video(format!("failed to start ffmpeg: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        for f in &frames {
            let mut img = if f.image.width() != dst_w || f.image.height() != dst_h {
                image::imageops::crop_imm(&f.image, 0, 0, dst_w.min(f.image.width()), dst_h.min(f.image.height())).to_image()
            } else {
                f.image.clone()
            };
            if img.width() != dst_w || img.height() != dst_h {
                img = image::imageops::resize(&img, dst_w, dst_h, image::imageops::FilterType::Triangle);
            }
            if show_ripples && !session.clicks.is_empty() {
                apply_click_ripples(&mut img, f.time_ms, &session.clicks, 1.0, 1.0);
            }
            if let Err(e) = stdin.write_all(img.as_raw()) {
                let _ = child.wait();
                let _ = std::fs::remove_file(&tmp_out);
                return Err(RenderError::Video(format!("ffmpeg pipe write failed: {e}")));
            }
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|e| RenderError::Video(format!("ffmpeg wait failed: {e}")))?;

    if !output.status.success() {
        let err_msg = String::from_utf8_lossy(&output.stderr).into_owned();
        let _ = std::fs::remove_file(&tmp_out);
        return Err(RenderError::Video(format!("ffmpeg failed: {err_msg}")));
    }

    let bytes = std::fs::read(&tmp_out)
        .map_err(|e| RenderError::Video(format!("failed to read mp4 output: {e}")))?;
    let _ = std::fs::remove_file(&tmp_out);
    Ok(bytes)
}

pub fn find_ffmpeg_exe() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let p = PathBuf::from(&local)
                .join("capx")
                .join("bin")
                .join("ffmpeg.exe");
            if p.is_file() {
                return Some(p);
            }
        }
        if let Ok(out) = Command::new("where.exe")
            .creation_flags(0x0800_0000)
            .arg("ffmpeg")
            .output()
            && out.status.success()
        {
            let first = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if !first.is_empty() {
                return Some(PathBuf::from(first));
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let p = PathBuf::from(home).join(".capx").join("bin").join("ffmpeg");
            if p.is_file() {
                return Some(p);
            }
        }
        for p in ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg", "/usr/bin/ffmpeg"] {
            let path = PathBuf::from(p);
            if path.is_file() {
                return Some(path);
            }
        }
        if let Ok(out) = Command::new("which").arg("ffmpeg").output()
            && out.status.success()
        {
            let first = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !first.is_empty() {
                return Some(PathBuf::from(first));
            }
        }
        None
    }
}

fn find_or_install_ffmpeg() -> Result<PathBuf, RenderError> {
    if let Some(p) = find_ffmpeg_exe() {
        return Ok(p);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("winget")
            .creation_flags(0x0800_0000)
            .args([
                "install",
                "--id",
                "Gyan.FFmpeg",
                "-e",
                "--silent",
                "--accept-package-agreements",
                "--accept-source-agreements",
            ])
            .status();
        if let Some(p) = find_ffmpeg_exe() {
            return Ok(p);
        }
    }

    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("brew").args(["install", "ffmpeg"]).status();
        if let Some(p) = find_ffmpeg_exe() {
            return Ok(p);
        }
    }

    Err(RenderError::Video(
        "ffmpeg not found (install via `winget install Gyan.FFmpeg` on Windows or `brew install ffmpeg` on macOS)".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_gif_produces_valid_animated_gif_with_ripples() {
        let mut f1 = RgbaImage::new(64, 48);
        let mut f2 = RgbaImage::new(64, 48);
        for p in f1.pixels_mut() {
            *p = image::Rgba([20, 30, 50, 255]);
        }
        for p in f2.pixels_mut() {
            *p = image::Rgba([40, 60, 90, 255]);
        }
        let session = RecordedSession {
            width: 64,
            height: 48,
            fps: 15,
            duration_ms: 200,
            frames: vec![
                RecordedFrame { image: f1, time_ms: 0 },
                RecordedFrame { image: f2, time_ms: 100 },
            ],
            clicks: vec![ClickEvent { x: 32.0, y: 24.0, time_ms: 20 }],
        };
        let bytes = encode_gif(&session, 0, 200, 1.0, true).unwrap();
        assert!(bytes.starts_with(b"GIF89a"));
        assert!(bytes.len() > 100);
    }
}
