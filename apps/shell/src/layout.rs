//! Turns a layout tree into pixel rectangles for the current frame.

use eframe::egui::{Rect, pos2};
use velink_core::{LayoutNode, TabId};

/// Gap drawn between split panes.
pub const GUTTER: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pane {
    pub tab_id: TabId,
    pub rect: Rect,
}

/// Panes in display order. `SplitAxis::Horizontal` places panes side by side.
pub fn panes(node: &LayoutNode, area: Rect) -> Vec<Pane> {
    let mut out = Vec::new();
    collect(node, area, &mut out);
    out
}

fn collect(node: &LayoutNode, rect: Rect, out: &mut Vec<Pane>) {
    match node {
        LayoutNode::Leaf { tab_id } => out.push(Pane {
            tab_id: *tab_id,
            rect,
        }),
        LayoutNode::Split {
            axis,
            ratio,
            first,
            second,
        } => {
            let ratio = ratio.clamp(0.05, 0.95);
            let half_gutter = GUTTER / 2.0;
            match axis {
                velink_core::SplitAxis::Horizontal => {
                    let split = rect.left() + rect.width() * ratio;
                    collect(
                        first,
                        Rect::from_min_max(
                            rect.min,
                            pos2((split - half_gutter).max(rect.left()), rect.bottom()),
                        ),
                        out,
                    );
                    collect(
                        second,
                        Rect::from_min_max(
                            pos2((split + half_gutter).min(rect.right()), rect.top()),
                            rect.max,
                        ),
                        out,
                    );
                }
                velink_core::SplitAxis::Vertical => {
                    let split = rect.top() + rect.height() * ratio;
                    collect(
                        first,
                        Rect::from_min_max(
                            rect.min,
                            pos2(rect.right(), (split - half_gutter).max(rect.top())),
                        ),
                        out,
                    );
                    collect(
                        second,
                        Rect::from_min_max(
                            pos2(rect.left(), (split + half_gutter).min(rect.bottom())),
                            rect.max,
                        ),
                        out,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velink_core::{LayoutNode, SplitAxis};

    fn leaf(id: u64) -> LayoutNode {
        LayoutNode::Leaf { tab_id: TabId(id) }
    }

    #[test]
    fn a_single_leaf_fills_the_area() {
        let area = Rect::from_min_size(pos2(10.0, 20.0), eframe::egui::vec2(300.0, 200.0));
        let panes = panes(&leaf(1), area);
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].rect, area);
    }

    #[test]
    fn horizontal_split_places_panes_side_by_side() {
        let area = Rect::from_min_size(pos2(0.0, 0.0), eframe::egui::vec2(1000.0, 600.0));
        let layout = LayoutNode::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.5,
            first: Box::new(leaf(1)),
            second: Box::new(leaf(2)),
        };
        let panes = panes(&layout, area);
        assert_eq!(panes.len(), 2);
        assert!(panes[0].rect.right() < panes[1].rect.left());
        assert_eq!(panes[0].rect.height(), 600.0);
        assert!((panes[0].rect.width() - 499.0).abs() < 0.01);
    }

    #[test]
    fn vertical_split_stacks_panes() {
        let area = Rect::from_min_size(pos2(0.0, 0.0), eframe::egui::vec2(800.0, 500.0));
        let layout = LayoutNode::Split {
            axis: SplitAxis::Vertical,
            ratio: 0.3,
            first: Box::new(leaf(1)),
            second: Box::new(leaf(2)),
        };
        let panes = panes(&layout, area);
        assert!(panes[0].rect.bottom() < panes[1].rect.top());
        assert!((panes[0].rect.height() - 149.0).abs() < 0.01);
    }
}
