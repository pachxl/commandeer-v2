//! Step stack and selection arithmetic — port of v1 `paletteReducer.ts` /
//! `paletteNavigation.ts` semantics.
//!
//! Each level owns its own query and selection, so popping a level naturally
//! restores the parent's query and highlighted row (v1 kept a parallel
//! `selectionStack` for the same effect).

/// A stack of levels; `levels[0]` is the root and can never be popped/replaced.
#[derive(Debug)]
pub struct NavStack<L> {
    levels: Vec<L>,
}

impl<L> NavStack<L> {
    pub fn new(root: L) -> Self {
        NavStack { levels: vec![root] }
    }

    pub fn top(&self) -> &L {
        self.levels.last().expect("root level")
    }

    pub fn top_mut(&mut self) -> &mut L {
        self.levels.last_mut().expect("root level")
    }

    pub fn root(&self) -> &L {
        &self.levels[0]
    }

    pub fn root_mut(&mut self) -> &mut L {
        &mut self.levels[0]
    }

    /// Number of pushed steps (0 = at the root).
    pub fn depth(&self) -> usize {
        self.levels.len() - 1
    }

    pub fn levels(&self) -> &[L] {
        &self.levels
    }

    pub fn levels_mut(&mut self) -> &mut [L] {
        &mut self.levels
    }

    pub fn push(&mut self, level: L) {
        self.levels.push(level);
    }

    /// Replace the top step and return the level that left the stack. At the
    /// root this acts like [`push`](Self::push) and returns `None`.
    pub fn replace(&mut self, level: L) -> Option<L> {
        if self.depth() == 0 {
            self.levels.push(level);
            return None;
        }
        let old = self.levels.pop();
        self.levels.push(level);
        old
    }

    /// Pop the top step; `None` at the root.
    pub fn pop(&mut self) -> Option<L> {
        if self.depth() == 0 {
            None
        } else {
            self.levels.pop()
        }
    }

    /// Back to the root; returns the exited levels, top-most first.
    pub fn reset(&mut self) -> Vec<L> {
        let mut out = Vec::new();
        while let Some(l) = self.pop() {
            out.push(l);
        }
        out
    }
}

/// Clamp a selection index into `0..count` (0 when empty).
pub fn clamp_index(index: usize, count: usize) -> usize {
    if count == 0 {
        0
    } else {
        index.min(count - 1)
    }
}

/// Move by `delta` rows, wrapping around at either end.
pub fn wrap_move(index: usize, delta: isize, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let n = count as isize;
    (((index as isize + delta) % n + n) % n) as usize
}

/// Move by `delta` rows, clamping at the ends (PageUp/PageDown).
pub fn clamp_move(index: usize, delta: isize, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    (index as isize + delta).clamp(0, count as isize - 1) as usize
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

/// 2-D movement in a grid of `cols` columns. Left/Right wrap through the whole
/// list; Up/Down move a full row and wrap to the same column at the other end
/// (clamped into a short last row).
pub fn grid_move(index: usize, dir: Dir, cols: usize, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let cols = cols.max(1);
    let rows = count.div_ceil(cols);
    let (row, col) = (index / cols, index % cols);
    match dir {
        Dir::Left => wrap_move(index, -1, count),
        Dir::Right => wrap_move(index, 1, count),
        Dir::Down => {
            let next = if row + 1 >= rows { col } else { index + cols };
            next.min(count - 1)
        }
        Dir::Up => {
            if row == 0 {
                let last_row = rows - 1;
                (last_row * cols + col).min(count - 1)
            } else {
                index - cols
            }
        }
    }
}

/// Index of `id` in `ids`, or the old index clamped (selection restore after a reload).
pub fn restore_selection<'a>(
    old_id: Option<&str>,
    old_index: usize,
    ids: impl Iterator<Item = &'a str>,
    count: usize,
) -> usize {
    if let Some(old) = old_id {
        for (i, id) in ids.enumerate() {
            if id == old {
                return i;
            }
        }
    }
    clamp_index(old_index, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct L {
        id: &'static str,
        query: String,
        selected: usize,
    }

    fn l(id: &'static str) -> L {
        L {
            id,
            query: String::new(),
            selected: 0,
        }
    }

    #[test]
    fn push_pop_restores_parent_state() {
        let mut s = NavStack::new(l("root"));
        s.top_mut().query = "vol".into();
        s.top_mut().selected = 3;
        s.push(l("a"));
        assert_eq!(s.depth(), 1);
        assert_eq!(s.top().query, "");
        s.top_mut().query = "x".into();
        s.push(l("b"));
        assert_eq!(s.pop().unwrap().id, "b");
        assert_eq!(s.top().query, "x");
        assert_eq!(s.pop().unwrap().id, "a");
        assert_eq!(s.top().query, "vol");
        assert_eq!(s.top().selected, 3);
        assert!(s.pop().is_none());
        assert_eq!(s.depth(), 0);
    }

    #[test]
    fn replace_acts_as_push_at_root() {
        let mut s = NavStack::new(l("root"));
        assert!(s.replace(l("a")).is_none());
        assert_eq!(s.depth(), 1);
        let old = s.replace(l("b")).unwrap();
        assert_eq!(old.id, "a");
        assert_eq!(s.depth(), 1);
        assert_eq!(s.top().id, "b");
        assert_eq!(s.pop().unwrap().id, "b");
        assert_eq!(s.top().id, "root");
    }

    #[test]
    fn reset_returns_exited_top_first() {
        let mut s = NavStack::new(l("root"));
        s.push(l("a"));
        s.push(l("b"));
        let out: Vec<_> = s.reset().into_iter().map(|l| l.id).collect();
        assert_eq!(out, vec!["b", "a"]);
        assert_eq!(s.depth(), 0);
        assert_eq!(s.root().id, "root");
    }

    #[test]
    fn wrapping_and_clamping() {
        assert_eq!(wrap_move(0, -1, 5), 4);
        assert_eq!(wrap_move(4, 1, 5), 0);
        assert_eq!(wrap_move(2, 1, 5), 3);
        assert_eq!(wrap_move(0, 1, 0), 0);
        assert_eq!(clamp_move(1, -10, 5), 0);
        assert_eq!(clamp_move(1, 10, 5), 4);
        assert_eq!(clamp_index(9, 3), 2);
        assert_eq!(clamp_index(9, 0), 0);
    }

    #[test]
    fn grid_navigation() {
        // 3 columns, 7 items: rows [0 1 2] [3 4 5] [6]
        assert_eq!(grid_move(1, Dir::Down, 3, 7), 4);
        assert_eq!(grid_move(4, Dir::Down, 3, 7), 6); // clamped into short row
        assert_eq!(grid_move(6, Dir::Down, 3, 7), 0); // wraps to top, same column
        assert_eq!(grid_move(5, Dir::Down, 3, 7), 6); // nothing below: last item
        assert_eq!(grid_move(1, Dir::Up, 3, 7), 6); // to last row, clamped
        assert_eq!(grid_move(0, Dir::Up, 3, 7), 6);
        assert_eq!(grid_move(4, Dir::Up, 3, 7), 1);
        assert_eq!(grid_move(0, Dir::Left, 3, 7), 6);
        assert_eq!(grid_move(6, Dir::Right, 3, 7), 0);
    }

    #[test]
    fn selection_restore_by_id() {
        let ids = ["a", "b", "c"];
        assert_eq!(restore_selection(Some("c"), 0, ids.iter().copied(), 3), 2);
        assert_eq!(restore_selection(Some("z"), 7, ids.iter().copied(), 3), 2);
        assert_eq!(restore_selection(None, 1, ids.iter().copied(), 3), 1);
    }
}
