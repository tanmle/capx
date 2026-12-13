use uuid::Uuid;

use crate::annotation::Annotation;

/// Reversible editing commands for non-destructive annotations.
#[derive(Debug, Clone)]
pub enum EditCommand {
    Add(Annotation),
    Delete { index: usize, annotation: Annotation },
    Move { id: Uuid, dx: f32, dy: f32 },
    Update { before: Annotation, after: Annotation },
}

/// Manages the active list of annotations alongside full Undo/Redo stacks.
#[derive(Debug, Default, Clone)]
pub struct AnnotationDocument {
    items: Vec<Annotation>,
    undo_stack: Vec<EditCommand>,
    redo_stack: Vec<EditCommand>,
}

impl AnnotationDocument {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn items(&self) -> &[Annotation] {
        &self.items
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn apply(&mut self, cmd: EditCommand) {
        self.execute(&cmd);
        self.undo_stack.push(cmd);
        self.redo_stack.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(cmd) = self.undo_stack.pop() else {
            return false;
        };
        self.revert(&cmd);
        self.redo_stack.push(cmd);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(cmd) = self.redo_stack.pop() else {
            return false;
        };
        self.execute(&cmd);
        self.undo_stack.push(cmd);
        true
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Returns the next sequential step counter number (1-based).
    pub fn next_step_number(&self) -> u32 {
        let max_num = self
            .items
            .iter()
            .filter_map(|a| match a.kind {
                crate::annotation::AnnotationKind::StepCounter { number, .. } => Some(number),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        max_num + 1
    }

    fn execute(&mut self, cmd: &EditCommand) {
        match cmd {
            EditCommand::Add(ann) => self.items.push(ann.clone()),
            EditCommand::Delete { index, .. } => {
                if *index < self.items.len() {
                    self.items.remove(*index);
                }
            }
            EditCommand::Move { id, dx, dy } => {
                if let Some(item) = self.items.iter_mut().find(|a| a.id == *id) {
                    item.translate(*dx, *dy);
                }
            }
            EditCommand::Update { after, .. } => {
                if let Some(item) = self.items.iter_mut().find(|a| a.id == after.id) {
                    *item = after.clone();
                }
            }
        }
    }

    fn revert(&mut self, cmd: &EditCommand) {
        match cmd {
            EditCommand::Add(ann) => {
                if let Some(pos) = self.items.iter().rposition(|a| a.id == ann.id) {
                    self.items.remove(pos);
                }
            }
            EditCommand::Delete { index, annotation } => {
                let idx = (*index).min(self.items.len());
                self.items.insert(idx, annotation.clone());
            }
            EditCommand::Move { id, dx, dy } => {
                if let Some(item) = self.items.iter_mut().find(|a| a.id == *id) {
                    item.translate(-*dx, -*dy);
                }
            }
            EditCommand::Update { before, .. } => {
                if let Some(item) = self.items.iter_mut().find(|a| a.id == before.id) {
                    *item = before.clone();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotation::{AnnotationKind, StrokeStyle};
    use crate::geometry::{Point, Rect};

    #[test]
    fn undo_redo_add_move_delete() {
        let mut doc = AnnotationDocument::new();
        let rect_ann = Annotation::new(
            AnnotationKind::Rect {
                rect: Rect::new(0.0, 0.0, 50.0, 50.0),
                filled: false,
            },
            StrokeStyle::default(),
        );
        let id = rect_ann.id;

        doc.apply(EditCommand::Add(rect_ann));
        assert_eq!(doc.items().len(), 1);

        doc.apply(EditCommand::Move {
            id,
            dx: 20.0,
            dy: 15.0,
        });
        assert_eq!(
            doc.items()[0].bounding_box(),
            Rect::new(20.0, 15.0, 50.0, 50.0)
        );

        assert!(doc.undo());
        assert_eq!(doc.items()[0].bounding_box(), Rect::new(0.0, 0.0, 50.0, 50.0));

        assert!(doc.redo());
        assert_eq!(
            doc.items()[0].bounding_box(),
            Rect::new(20.0, 15.0, 50.0, 50.0)
        );

        let removed = doc.items()[0].clone();
        doc.apply(EditCommand::Delete {
            index: 0,
            annotation: removed,
        });
        assert!(doc.items().is_empty());
        assert!(doc.undo());
        assert_eq!(doc.items().len(), 1);
    }

    #[test]
    fn step_counter_increments() {
        let mut doc = AnnotationDocument::new();
        assert_eq!(doc.next_step_number(), 1);
        doc.apply(EditCommand::Add(Annotation::new(
            AnnotationKind::StepCounter {
                center: Point::new(10.0, 10.0),
                number: 1,
                radius: 14.0,
            },
            StrokeStyle::default(),
        )));
        assert_eq!(doc.next_step_number(), 2);
    }
}
