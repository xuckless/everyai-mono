//! Split-pane tree. Pattern ported from skink-ui panes (MIT/Apache-2.0):
//! binary tree, share in thousandths, layout recomputed top-down per frame.

use ratatui::layout::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Columns,
    Rows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PaneId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Leaf(PaneId),
    Split {
        axis: Axis,
        share: u16,
        first: Box<Node>,
        second: Box<Node>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    First,
    Second,
}

#[derive(Debug, Clone, Copy)]
pub struct PaneRect {
    pub id: PaneId,
    pub outer: Rect,
}

#[derive(Debug, Clone)]
pub struct Divider {
    pub path: Vec<Side>,
    pub axis: Axis,
    pub grip: Rect,
    /// The split node's whole rect (mouse position -> share).
    pub node: Rect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drag {
    Idle,
    Resizing { path: Vec<Side> },
}

const MIN_SHARE: u16 = 100;
const MAX_SHARE: u16 = 900;

#[derive(Debug, Clone)]
pub struct Panes {
    root: Node,
    focused: PaneId,
    next: u32,
    pub drag: Drag,
}

impl Panes {
    pub fn new() -> Self {
        Self {
            root: Node::Leaf(PaneId(0)),
            focused: PaneId(0),
            next: 1,
            drag: Drag::Idle,
        }
    }
    pub fn focused(&self) -> PaneId {
        self.focused
    }
    pub fn is_split(&self) -> bool {
        leaves(&self.root).len() > 1
    }
    pub fn len(&self) -> usize {
        leaves(&self.root).len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Split the focused pane (Columns, 50/50); the new pane takes focus.
    pub fn split_current(&mut self) -> PaneId {
        let new = PaneId(self.next);
        self.next += 1;
        let old = self.focused;
        replace_leaf(&mut self.root, old, &mut |leaf| Node::Split {
            axis: Axis::Columns,
            share: 500,
            first: Box::new(leaf),
            second: Box::new(Node::Leaf(new)),
        });
        self.focused = new;
        new
    }

    pub fn focus(&mut self, id: PaneId) {
        if leaves(&self.root).contains(&id) {
            self.focused = id;
        }
    }

    /// Close the focused pane; false when it is the only pane.
    pub fn close_focused(&mut self) -> bool {
        if !self.is_split() {
            return false;
        }
        let gone = self.focused;
        self.close(gone)
    }

    /// Close pane `id` (focus moves to the first remaining leaf if needed).
    pub fn close(&mut self, id: PaneId) -> bool {
        if !self.is_split() || !leaves(&self.root).contains(&id) {
            return false;
        }
        remove_leaf(&mut self.root, id);
        if self.focused == id {
            self.focused = first_leaf(&self.root);
        }
        true
    }

    /// Move focus by `delta` in reading order (wrapping); returns it.
    pub fn cycle(&mut self, delta: isize) -> PaneId {
        let order = leaves(&self.root);
        let i = order.iter().position(|&p| p == self.focused).unwrap_or(0) as isize;
        self.focused = order[(i + delta).rem_euclid(order.len() as isize) as usize];
        self.focused
    }

    /// Grow (positive) or shrink the focused pane in its parent split.
    pub fn resize_focused(&mut self, delta: i32) {
        let Some(path) = path_to(&self.root, self.focused) else {
            return;
        };
        let Some((last, parent)) = path.split_last() else {
            return;
        };
        let delta = if *last == Side::First { delta } else { -delta };
        if let Some(Node::Split { share, .. }) = node_at_mut(&mut self.root, parent) {
            *share = clamp_share(i32::from(*share) + delta);
        }
    }

    pub fn share_at(&self, path: &[Side]) -> Option<u16> {
        match node_at(&self.root, path) {
            Some(Node::Split { share, .. }) => Some(*share),
            _ => None,
        }
    }

    /// Set the share of the split at `path` from a mouse position in `node`.
    pub fn drag_to(&mut self, path: &[Side], node: Rect, x: u16, y: u16) {
        if let Some(Node::Split { axis, share, .. }) = node_at_mut(&mut self.root, path) {
            let (pos, origin, len) = match axis {
                Axis::Columns => (x, node.x, node.width),
                Axis::Rows => (y, node.y, node.height),
            };
            if len > 2 {
                let rel = i32::from(pos.saturating_sub(origin));
                *share = clamp_share(rel * 1000 / i32::from(len));
            }
        }
    }

    pub fn layout(&self, area: Rect) -> (Vec<PaneRect>, Vec<Divider>) {
        let mut rects = Vec::new();
        let mut dividers = Vec::new();
        walk(&self.root, area, &mut Vec::new(), &mut rects, &mut dividers);
        (rects, dividers)
    }
}

impl Default for Panes {
    fn default() -> Self {
        Self::new()
    }
}

fn clamp_share(v: i32) -> u16 {
    v.clamp(i32::from(MIN_SHARE), i32::from(MAX_SHARE)) as u16
}

fn leaves(n: &Node) -> Vec<PaneId> {
    match n {
        Node::Leaf(id) => vec![*id],
        Node::Split { first, second, .. } => {
            let mut v = leaves(first);
            v.extend(leaves(second));
            v
        }
    }
}

fn first_leaf(n: &Node) -> PaneId {
    match n {
        Node::Leaf(id) => *id,
        Node::Split { first, .. } => first_leaf(first),
    }
}

fn split_rect(area: Rect, axis: Axis, share: u16) -> (Rect, Rect, Rect) {
    match axis {
        Axis::Columns => {
            let usable = area.width.saturating_sub(1);
            let w = (u32::from(usable) * u32::from(share) / 1000) as u16;
            let a = Rect { width: w, ..area };
            let grip = Rect {
                x: area.x + w,
                width: u16::from(area.width > 0),
                ..area
            };
            let b = Rect {
                x: area.x + w + 1,
                width: usable - w,
                ..area
            };
            (a, grip, b)
        }
        Axis::Rows => {
            let h = (u32::from(area.height) * u32::from(share) / 1000) as u16;
            let a = Rect { height: h, ..area };
            let b = Rect {
                y: area.y + h,
                height: area.height - h,
                ..area
            };
            let grip = Rect {
                height: u16::from(b.height > 0),
                ..b
            };
            (a, grip, b)
        }
    }
}

fn walk(
    n: &Node,
    area: Rect,
    path: &mut Vec<Side>,
    rects: &mut Vec<PaneRect>,
    dividers: &mut Vec<Divider>,
) {
    match n {
        Node::Leaf(id) => rects.push(PaneRect {
            id: *id,
            outer: area,
        }),
        Node::Split {
            axis,
            share,
            first,
            second,
        } => {
            let (a, grip, b) = split_rect(area, *axis, *share);
            dividers.push(Divider {
                path: path.clone(),
                axis: *axis,
                grip,
                node: area,
            });
            path.push(Side::First);
            walk(first, a, path, rects, dividers);
            path.pop();
            path.push(Side::Second);
            walk(second, b, path, rects, dividers);
            path.pop();
        }
    }
}

fn replace_leaf(n: &mut Node, id: PaneId, f: &mut dyn FnMut(Node) -> Node) -> bool {
    match n {
        Node::Leaf(l) if *l == id => {
            let leaf = std::mem::replace(n, Node::Leaf(id));
            *n = f(leaf);
            true
        }
        Node::Leaf(_) => false,
        Node::Split { first, second, .. } => {
            replace_leaf(first, id, f) || replace_leaf(second, id, f)
        }
    }
}

fn remove_leaf(n: &mut Node, id: PaneId) -> bool {
    let Node::Split { first, second, .. } = n else {
        return false;
    };
    if matches!(**first, Node::Leaf(l) if l == id) {
        let taken = std::mem::replace(second.as_mut(), Node::Leaf(id));
        *n = taken;
        return true;
    }
    if matches!(**second, Node::Leaf(l) if l == id) {
        let taken = std::mem::replace(first.as_mut(), Node::Leaf(id));
        *n = taken;
        return true;
    }
    remove_leaf(first, id) || remove_leaf(second, id)
}

fn path_to(n: &Node, id: PaneId) -> Option<Vec<Side>> {
    match n {
        Node::Leaf(l) if *l == id => Some(Vec::new()),
        Node::Leaf(_) => None,
        Node::Split { first, second, .. } => {
            if let Some(mut p) = path_to(first, id) {
                p.insert(0, Side::First);
                Some(p)
            } else if let Some(mut p) = path_to(second, id) {
                p.insert(0, Side::Second);
                Some(p)
            } else {
                None
            }
        }
    }
}

fn node_at<'a>(n: &'a Node, path: &[Side]) -> Option<&'a Node> {
    let mut cur = n;
    for side in path {
        cur = match (cur, side) {
            (Node::Split { first, .. }, Side::First) => first,
            (Node::Split { second, .. }, Side::Second) => second,
            _ => return None,
        };
    }
    Some(cur)
}

fn node_at_mut<'a>(n: &'a mut Node, path: &[Side]) -> Option<&'a mut Node> {
    let mut cur = n;
    for side in path {
        cur = match (cur, side) {
            (Node::Split { first, .. }, Side::First) => first,
            (Node::Split { second, .. }, Side::Second) => second,
            _ => return None,
        };
    }
    Some(cur)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(w: u16, h: u16) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        }
    }

    #[test]
    fn split_close_cycle() {
        let mut p = Panes::new();
        assert!(!p.is_split());
        assert!(!p.close_focused());
        let a = p.focused();
        let b = p.split_current();
        assert!(p.is_split());
        assert_eq!(p.focused(), b);
        assert_eq!(p.cycle(1), a);
        assert_eq!(p.cycle(-1), b);
        assert!(p.close_focused());
        assert_eq!(p.focused(), a);
        assert!(!p.is_split());
    }

    #[test]
    fn layout_columns_500_and_divider() {
        let mut p = Panes::new();
        p.split_current();
        let (rects, dividers) = p.layout(area(101, 10));
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].outer.width, 50); // 100 usable * 500/1000
        assert_eq!(rects[1].outer.width, 50);
        assert_eq!(rects[1].outer.x, 51);
        assert_eq!(dividers.len(), 1);
        assert_eq!(dividers[0].grip.x, 50);
        assert_eq!(dividers[0].axis, Axis::Columns);
    }

    #[test]
    fn resize_clamps_and_drag_sets_share() {
        let mut p = Panes::new();
        p.split_current(); // focus = second pane
        p.resize_focused(10_000); // grow second -> share shrinks to min
        assert_eq!(p.share_at(&[]), Some(100));
        p.resize_focused(-10_000);
        assert_eq!(p.share_at(&[]), Some(900));
        p.drag_to(&[], area(100, 10), 25, 0);
        assert_eq!(p.share_at(&[]), Some(250));
        p.drag_to(&[], area(100, 10), 10_000u16, 0);
        assert_eq!(p.share_at(&[]), Some(900));
    }
}
