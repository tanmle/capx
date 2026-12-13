use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::geometry::{Point, Rect};

/// RGBA color stored as 8-bit channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const RED: Self = Self::rgb(239, 68, 68);
    pub const YELLOW: Self = Self::rgb(250, 204, 21);
    pub const GREEN: Self = Self::rgb(34, 197, 94);
    pub const BLUE: Self = Self::rgb(59, 130, 246);
    pub const WHITE: Self = Self::rgb(255, 255, 255);
    pub const BLACK: Self = Self::rgb(15, 23, 42);

    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let trimmed = hex.trim().trim_start_matches('#');
        if trimmed.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&trimmed[0..2], 16).ok()?;
        let g = u8::from_str_radix(&trimmed[2..4], 16).ok()?;
        let b = u8::from_str_radix(&trimmed[4..6], 16).ok()?;
        Some(Self::rgb(r, g, b))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StrokeStyle {
    pub color: Color,
    pub width: f32,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            color: Color::RED,
            width: 3.0,
        }
    }
}

/// Non-destructive vector annotation variants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnnotationKind {
    Arrow { start: Point, end: Point },
    Line { start: Point, end: Point },
    Rect { rect: Rect, filled: bool },
    Ellipse { rect: Rect, filled: bool },
    Freehand { points: Vec<Point> },
    Highlight { rect: Rect },
    Blur { rect: Rect, radius: u32 },
    Pixelate { rect: Rect, block_size: u32 },
    StepCounter { center: Point, number: u32, radius: f32 },
    Text { position: Point, content: String, font_size: f32 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    pub id: Uuid,
    pub kind: AnnotationKind,
    pub style: StrokeStyle,
}

impl Annotation {
    pub fn new(kind: AnnotationKind, style: StrokeStyle) -> Self {
        Self {
            id: Uuid::new_v4(),
            kind,
            style,
        }
    }

    pub fn bounding_box(&self) -> Rect {
        match &self.kind {
            AnnotationKind::Arrow { start, end } | AnnotationKind::Line { start, end } => {
                Rect::from_points(*start, *end)
            }
            AnnotationKind::Rect { rect, .. }
            | AnnotationKind::Ellipse { rect, .. }
            | AnnotationKind::Highlight { rect }
            | AnnotationKind::Blur { rect, .. }
            | AnnotationKind::Pixelate { rect, .. } => *rect,
            AnnotationKind::Freehand { points } => {
                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for p in points {
                    min_x = min_x.min(p.x);
                    min_y = min_y.min(p.y);
                    max_x = max_x.max(p.x);
                    max_y = max_y.max(p.y);
                }
                if points.is_empty() {
                    Rect::new(0.0, 0.0, 0.0, 0.0)
                } else {
                    Rect::new(min_x, min_y, max_x - min_x, max_y - min_y)
                }
            }
            AnnotationKind::StepCounter { center, radius, .. } => {
                Rect::new(center.x - radius, center.y - radius, radius * 2.0, radius * 2.0)
            }
            AnnotationKind::Text {
                position,
                content,
                font_size,
            } => {
                let approx_w = (content.chars().count() as f32 * font_size * 0.6).max(24.0);
                Rect::new(position.x, position.y, approx_w, font_size * 1.4)
            }
        }
    }

    pub fn hit_test(&self, p: Point, tolerance: f32) -> bool {
        let b = self.bounding_box();
        let expanded = Rect::new(
            b.x - tolerance,
            b.y - tolerance,
            b.width + tolerance * 2.0,
            b.height + tolerance * 2.0,
        );
        expanded.contains(p)
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        match &mut self.kind {
            AnnotationKind::Arrow { start, end } | AnnotationKind::Line { start, end } => {
                *start = start.offset(dx, dy);
                *end = end.offset(dx, dy);
            }
            AnnotationKind::Rect { rect, .. }
            | AnnotationKind::Ellipse { rect, .. }
            | AnnotationKind::Highlight { rect }
            | AnnotationKind::Blur { rect, .. }
            | AnnotationKind::Pixelate { rect, .. } => {
                *rect = rect.translate(dx, dy);
            }
            AnnotationKind::Freehand { points } => {
                for pt in points {
                    *pt = pt.offset(dx, dy);
                }
            }
            AnnotationKind::StepCounter { center, .. } => {
                *center = center.offset(dx, dy);
            }
            AnnotationKind::Text { position, .. } => {
                *position = position.offset(dx, dy);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_hex_roundtrip() {
        let c = Color::from_hex("#3B82F6").unwrap();
        assert_eq!(c, Color::BLUE);
        assert_eq!(c.to_hex(), "#3B82F6");
    }

    #[test]
    fn annotation_translate_and_hit_test() {
        let mut ann = Annotation::new(
            AnnotationKind::Rect {
                rect: Rect::new(10.0, 20.0, 100.0, 50.0),
                filled: false,
            },
            StrokeStyle::default(),
        );
        assert!(ann.hit_test(Point::new(50.0, 40.0), 4.0));
        ann.translate(30.0, 10.0);
        assert_eq!(ann.bounding_box(), Rect::new(40.0, 30.0, 100.0, 50.0));
    }
}
