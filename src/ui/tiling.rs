use ratatui::layout::Rect;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    pub fn horizontal(self) -> bool {
        matches!(self, Dir::Left | Dir::Right)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Leaf(u64),
    Split {
        vertical: bool,
        ratio: f32,
        a: Box<Node>,
        b: Box<Node>,
    },
}

pub const GAP: u16 = 1;

impl Node {
    pub fn leaves(&self) -> Vec<u64> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect(&self, out: &mut Vec<u64>) {
        match self {
            Node::Leaf(id) => out.push(*id),
            Node::Split { a, b, .. } => {
                a.collect(out);
                b.collect(out);
            }
        }
    }

    pub fn contains(&self, id: u64) -> bool {
        match self {
            Node::Leaf(x) => *x == id,
            Node::Split { a, b, .. } => a.contains(id) || b.contains(id),
        }
    }

    pub fn layout(&self, area: Rect, out: &mut Vec<(u64, Rect)>) {
        match self {
            Node::Leaf(id) => out.push((*id, area)),
            Node::Split {
                vertical,
                ratio,
                a,
                b,
            } => {
                if *vertical {
                    let usable = area.width.saturating_sub(GAP);
                    let left = ((usable as f32) * ratio).round() as u16;
                    a.layout(
                        Rect {
                            width: left,
                            ..area
                        },
                        out,
                    );
                    b.layout(
                        Rect {
                            x: area.x + left + GAP,
                            width: usable.saturating_sub(left),
                            ..area
                        },
                        out,
                    );
                } else {
                    let top = ((area.height as f32) * ratio).round() as u16;
                    a.layout(
                        Rect {
                            height: top,
                            ..area
                        },
                        out,
                    );
                    b.layout(
                        Rect {
                            y: area.y + top,
                            height: area.height.saturating_sub(top),
                            ..area
                        },
                        out,
                    );
                }
            }
        }
    }

    pub fn split(&mut self, target: u64, new: u64, vertical: bool) -> bool {
        match self {
            Node::Leaf(id) if *id == target => {
                *self = Node::Split {
                    vertical,
                    ratio: 0.5,
                    a: Box::new(Node::Leaf(target)),
                    b: Box::new(Node::Leaf(new)),
                };
                true
            }
            Node::Leaf(_) => false,
            Node::Split { a, b, .. } => {
                a.split(target, new, vertical) || b.split(target, new, vertical)
            }
        }
    }

    pub fn remove(&mut self, id: u64) -> bool {
        if let Node::Split { a, b, .. } = self {
            if matches!(**a, Node::Leaf(x) if x == id) {
                *self = (**b).clone();
                return true;
            }
            if matches!(**b, Node::Leaf(x) if x == id) {
                *self = (**a).clone();
                return true;
            }
            return a.remove(id) || b.remove(id);
        }
        false
    }

    pub fn swap(&mut self, x: u64, y: u64) {
        match self {
            Node::Leaf(id) => {
                if *id == x {
                    *id = y;
                } else if *id == y {
                    *id = x;
                }
            }
            Node::Split { a, b, .. } => {
                a.swap(x, y);
                b.swap(x, y);
            }
        }
    }

    pub fn resize(&mut self, id: u64, dir: Dir, delta: f32) -> bool {
        match self {
            Node::Leaf(_) => false,
            Node::Split {
                vertical,
                ratio,
                a,
                b,
            } => {
                let inner = if a.contains(id) {
                    a.resize(id, dir, delta)
                } else if b.contains(id) {
                    b.resize(id, dir, delta)
                } else {
                    return false;
                };
                if inner {
                    return true;
                }
                if *vertical == dir.horizontal() {
                    let d = if matches!(dir, Dir::Right | Dir::Down) {
                        delta
                    } else {
                        -delta
                    };
                    *ratio = (*ratio + d).clamp(0.15, 0.85);
                    return true;
                }
                false
            }
        }
    }

    pub fn toggle(&mut self, id: u64) -> bool {
        match self {
            Node::Leaf(_) => false,
            Node::Split { vertical, a, b, .. } => {
                let direct = matches!(**a, Node::Leaf(x) if x == id)
                    || matches!(**b, Node::Leaf(x) if x == id);
                if direct {
                    *vertical = !*vertical;
                    return true;
                }
                a.toggle(id) || b.toggle(id)
            }
        }
    }
}

pub fn prefer_vertical(r: Rect) -> bool {
    r.width as f32 > r.height as f32 * 2.2
}

pub fn neighbor(rects: &[(u64, Rect)], from: u64, dir: Dir) -> Option<u64> {
    let (_, f) = rects.iter().find(|(id, _)| *id == from)?;
    let center = |r: &Rect| {
        (
            r.x as f32 + r.width as f32 / 2.0,
            r.y as f32 + r.height as f32 / 2.0,
        )
    };
    let (fx, fy) = center(f);
    rects
        .iter()
        .filter(|(id, _)| *id != from)
        .filter_map(|(id, r)| {
            let (cx, cy) = center(r);
            let overlap_y = r.y < f.bottom() && f.y < r.bottom();
            let overlap_x = r.x < f.right() && f.x < r.right();
            let (ok, along, across, overlap) = match dir {
                Dir::Left => (r.right() <= f.x + GAP, fx - cx, (cy - fy).abs(), overlap_y),
                Dir::Right => (r.x + GAP >= f.right(), cx - fx, (cy - fy).abs(), overlap_y),
                Dir::Up => (r.bottom() <= f.y + 1, fy - cy, (cx - fx).abs(), overlap_x),
                Dir::Down => (r.y + 1 >= f.bottom(), cy - fy, (cx - fx).abs(), overlap_x),
            };
            ok.then_some((
                *id,
                along + across * 2.0 + if overlap { 0.0 } else { 10_000.0 },
            ))
        })
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dwindle_split_navigate_remove() {
        let mut t = Node::Leaf(1);
        let area = Rect {
            x: 0,
            y: 0,
            width: 120,
            height: 40,
        };
        assert!(t.split(1, 2, true));
        assert!(t.split(2, 3, false));
        let mut rects = Vec::new();
        t.layout(area, &mut rects);
        assert_eq!(t.leaves(), vec![1, 2, 3]);
        let r1 = rects[0].1;
        let r2 = rects[1].1;
        let r3 = rects[2].1;
        assert_eq!(r1.width + GAP + r2.width, 120);
        assert_eq!(r2.height + r3.height, 40);
        assert_eq!(neighbor(&rects, 1, Dir::Right), Some(2));
        assert_eq!(neighbor(&rects, 2, Dir::Down), Some(3));
        assert_eq!(neighbor(&rects, 3, Dir::Up), Some(2));
        assert_eq!(neighbor(&rects, 3, Dir::Left), Some(1));
        assert_eq!(neighbor(&rects, 1, Dir::Left), None);
        assert!(t.resize(3, Dir::Left, 0.1));
        if let Node::Split { ratio, .. } = &t {
            assert!((*ratio - 0.4).abs() < 1e-6);
        }
        t.swap(1, 3);
        assert_eq!(t.leaves(), vec![3, 2, 1]);
        assert!(t.remove(2));
        assert_eq!(t.leaves(), vec![3, 1]);
        assert!(t.remove(1));
        assert_eq!(t, Node::Leaf(3));
    }
}
