pub mod annotation;
pub mod geometry;
pub mod history;
pub mod project;

pub use annotation::{Annotation, AnnotationKind, Color, StrokeStyle};
pub use geometry::{Point, Rect, skitch_arrow_polygon};
pub use history::{AnnotationDocument, EditCommand};
pub use project::{Project, ProjectRegistry, slugify};
