use serde::{Deserialize, Serialize};

/// A 2D point in logical or physical pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn offset(self, dx: f32, dy: f32) -> Self {
        Self::new(self.x + dx, self.y + dy)
    }

    pub fn distance_to(self, other: Self) -> f32 {
        let dx = other.x - self.x;
        let dy = other.y - self.y;
        (dx * dx + dy * dy).sqrt()
    }

    pub fn to_physical(self, scale_factor: f32) -> Self {
        Self::new(self.x * scale_factor, self.y * scale_factor)
    }

    pub fn to_logical(self, scale_factor: f32) -> Self {
        if scale_factor <= 0.0 {
            return self;
        }
        Self::new(self.x / scale_factor, self.y / scale_factor)
    }
}

/// An axis-aligned rectangle defined by top-left `(x, y)` and `(width, height)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Creates a normalized rectangle with non-negative width/height from any two corner points.
    pub fn from_points(a: Point, b: Point) -> Self {
        let x = a.x.min(b.x);
        let y = a.y.min(b.y);
        let width = (a.x - b.x).abs();
        let height = (a.y - b.y).abs();
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    pub fn contains(self, p: Point) -> bool {
        p.x >= self.x && p.x <= self.right() && p.y >= self.y && p.y <= self.bottom()
    }

    pub fn translate(self, dx: f32, dy: f32) -> Self {
        Self::new(self.x + dx, self.y + dy, self.width, self.height)
    }

    /// Clamps this rectangle so it stays completely inside `bounds`.
    pub fn clamp_to(self, bounds: Rect) -> Self {
        let x0 = self.x.max(bounds.x).min(bounds.right());
        let y0 = self.y.max(bounds.y).min(bounds.bottom());
        let x1 = self.right().max(bounds.x).min(bounds.right());
        let y1 = self.bottom().max(bounds.y).min(bounds.bottom());
        Self::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }

    pub fn to_physical(self, scale_factor: f32) -> Self {
        Self::new(
            self.x * scale_factor,
            self.y * scale_factor,
            self.width * scale_factor,
            self.height * scale_factor,
        )
    }
}

/// Computes the 7-vertex polygon for a Skitch-style tapered arrow from `start` to `end`.
pub fn skitch_arrow_polygon(start: Point, end: Point, stroke_width: f32) -> Option<[Point; 7]> {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 4.0 {
        return None;
    }

    let ux = dx / len;
    let uy = dy / len;
    // Perpendicular unit vector
    let nx = -uy;
    let ny = ux;

    let head_len = (stroke_width * 5.2).min(len * 0.45).max(4.0);
    let neck_dist = len - head_len;
    let neck = Point::new(start.x + ux * neck_dist, start.y + uy * neck_dist);

    let tail_half = (stroke_width * 0.45).max(1.5);
    let neck_half = (stroke_width * 1.45).max(4.5);
    let head_half = (stroke_width * 3.4).max(11.0);

    Some([
        Point::new(start.x + nx * tail_half, start.y + ny * tail_half),
        Point::new(neck.x + nx * neck_half, neck.y + ny * neck_half),
        Point::new(neck.x + nx * head_half, neck.y + ny * head_half),
        end,
        Point::new(neck.x - nx * head_half, neck.y - ny * head_half),
        Point::new(neck.x - nx * neck_half, neck.y - ny * neck_half),
        Point::new(start.x - nx * tail_half, start.y - ny * tail_half),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_from_points_normalizes_reverse_drag() {
        let r = Rect::from_points(Point::new(300.0, 200.0), Point::new(100.0, 50.0));
        assert_eq!(r, Rect::new(100.0, 50.0, 200.0, 150.0));
    }

    #[test]
    fn rect_clamp_to_bounds() {
        let bounds = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let r = Rect::new(-20.0, 1000.0, 200.0, 200.0).clamp_to(bounds);
        assert_eq!(r, Rect::new(0.0, 1000.0, 180.0, 80.0));
    }

    #[test]
    fn dpi_roundtrip() {
        let logical = Point::new(100.0, 200.0);
        let physical = logical.to_physical(1.5);
        assert_eq!(physical, Point::new(150.0, 300.0));
        assert_eq!(physical.to_logical(1.5), logical);
    }

    #[test]
    fn skitch_arrow_handles_short_drags_without_panic() {
        assert!(skitch_arrow_polygon(Point::new(0.0, 0.0), Point::new(2.0, 0.0), 3.0).is_none());
        let poly = skitch_arrow_polygon(Point::new(0.0, 0.0), Point::new(6.0, 0.0), 4.0);
        assert!(poly.is_some());
    }
}
