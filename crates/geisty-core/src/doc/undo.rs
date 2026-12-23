//! Vim's undo tree.
//!
//! Every change is a node whose parent is the state it was made from, so
//! undoing and then making a new change starts a branch instead of losing
//! the undone work. `u`/Ctrl-r walk up and down the current branch; `g-`/`g+`
//! (and `:earlier`/`:later`) visit states in the order they were created,
//! across branches. Node `n` is the `n`th state ever created; node 0 is the
//! file as opened.

/// One step to get from one state to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Revert node `n`'s change (moving to its parent).
    Undo(usize),
    /// Apply node `n`'s change (moving to it from its parent).
    Redo(usize),
}

#[derive(Clone, Debug)]
struct Node<C> {
    parent: usize,
    /// The child `redo` goes to: the most recently created or visited.
    redo_child: Option<usize>,
    change: Option<C>,
}

/// The undo tree, over changes of type `C`.
#[derive(Clone, Debug)]
pub(crate) struct UndoTree<C> {
    nodes: Vec<Node<C>>,
    current: usize,
}

impl<C> Default for UndoTree<C> {
    fn default() -> Self {
        Self {
            nodes: vec![Node {
                parent: 0,
                redo_child: None,
                change: None,
            }],
            current: 0,
        }
    }
}

impl<C> UndoTree<C> {
    /// The current state's number (0 = as opened).
    pub(crate) fn current(&self) -> usize {
        self.current
    }

    /// The newest state's number.
    pub(crate) fn newest(&self) -> usize {
        self.nodes.len() - 1
    }

    /// The change that node `n` made.
    pub(crate) fn change(&self, n: usize) -> &C {
        self.nodes[n]
            .change
            .as_ref()
            .expect("only the root has no change, and it is never undone or redone")
    }

    /// Records a change made from the current state; it becomes current.
    pub(crate) fn push(&mut self, change: C) {
        let n = self.nodes.len();
        self.nodes.push(Node {
            parent: self.current,
            redo_child: None,
            change: Some(change),
        });
        self.nodes[self.current].redo_child = Some(n);
        self.current = n;
    }

    /// The step for `u`, if not at the oldest state.
    pub(crate) fn undo_step(&self) -> Option<Step> {
        (self.current != 0).then_some(Step::Undo(self.current))
    }

    /// The step for Ctrl-r, if the current state has a redo child.
    pub(crate) fn redo_step(&self) -> Option<Step> {
        self.nodes[self.current].redo_child.map(Step::Redo)
    }

    /// The steps from the current state to state `target` (clamped): up to
    /// their common ancestor, then down.
    pub(crate) fn path_to(&self, target: usize) -> Vec<Step> {
        let target = target.min(self.newest());
        let up = self.ancestors(self.current);
        let down = self.ancestors(target);
        let common = up.iter().find(|n| down.contains(n)).copied().unwrap_or(0);
        let mut steps: Vec<Step> = up
            .iter()
            .take_while(|&&n| n != common)
            .map(|&n| Step::Undo(n))
            .collect();
        let mut redo: Vec<Step> = down
            .iter()
            .take_while(|&&n| n != common)
            .map(|&n| Step::Redo(n))
            .collect();
        redo.reverse();
        steps.extend(redo);
        steps
    }

    /// Records that `step` was performed.
    pub(crate) fn did(&mut self, step: Step) {
        match step {
            Step::Undo(n) => self.current = self.nodes[n].parent,
            Step::Redo(n) => {
                let parent = self.nodes[n].parent;
                self.nodes[parent].redo_child = Some(n);
                self.current = n;
            }
        }
    }

    /// Every node in creation order: parent, redo child and change (none
    /// for the root).
    pub(crate) fn parts(&self) -> impl Iterator<Item = (usize, Option<usize>, Option<&C>)> {
        self.nodes
            .iter()
            .map(|n| (n.parent, n.redo_child, n.change.as_ref()))
    }

    /// A tree from [`UndoTree::parts`], at state `current`. `None` unless
    /// it is a tree: one root first, every other node after its parent, and
    /// every redo child one of the node's children.
    pub(crate) fn from_parts(
        parts: Vec<(usize, Option<usize>, Option<C>)>,
        current: usize,
    ) -> Option<Self> {
        let n = parts.len();
        if n == 0 || current >= n {
            return None;
        }
        for (i, (parent, redo, change)) in parts.iter().enumerate() {
            let shape_ok = if i == 0 {
                *parent == 0 && change.is_none()
            } else {
                *parent < i && change.is_some()
            };
            let redo_ok = redo.is_none_or(|r| r < n && r > i && parts[r].0 == i);
            if !shape_ok || !redo_ok {
                return None;
            }
        }
        Some(Self {
            nodes: parts
                .into_iter()
                .map(|(parent, redo_child, change)| Node {
                    parent,
                    redo_child,
                    change,
                })
                .collect(),
            current,
        })
    }

    /// `n` and its ancestors up to the root, nearest first.
    fn ancestors(&self, mut n: usize) -> Vec<usize> {
        let mut out = vec![n];
        while n != 0 {
            n = self.nodes[n].parent;
            out.push(n);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replays steps on a tree of string changes, tracking the visible text
    /// as the list of applied changes.
    fn run(tree: &mut UndoTree<&'static str>, steps: Vec<Step>, text: &mut Vec<&'static str>) {
        for step in steps {
            match step {
                Step::Undo(n) => assert_eq!(text.pop(), Some(*tree.change(n))),
                Step::Redo(n) => text.push(tree.change(n)),
            }
            tree.did(step);
        }
    }

    #[test]
    fn undo_and_redo_walk_the_branch() {
        let mut t = UndoTree::default();
        let mut text = Vec::new();
        for c in ["a", "b", "c"] {
            t.push(c);
            text.push(c);
        }
        let steps = t.undo_step().into_iter().collect();
        run(&mut t, steps, &mut text);
        let steps = t.undo_step().into_iter().collect();
        run(&mut t, steps, &mut text);
        assert_eq!(text, ["a"]);
        let steps = t.redo_step().into_iter().collect();
        run(&mut t, steps, &mut text);
        assert_eq!(text, ["a", "b"]);
    }

    #[test]
    fn a_change_after_undo_starts_a_branch_and_keeps_the_old_one() {
        let mut t = UndoTree::default();
        let mut text = Vec::new();
        t.push("a");
        text.push("a");
        t.push("b");
        text.push("b");
        let steps = t.undo_step().into_iter().collect();
        run(&mut t, steps, &mut text);
        t.push("x"); // branch: a -> x
        text.push("x");
        assert_eq!(t.current(), 3);

        // g- goes to state 2 ("a", "b") across branches.
        let steps = t.path_to(2);
        run(&mut t, steps, &mut text);
        assert_eq!(text, ["a", "b"]);
        // and :later back to the newest.
        let steps = t.path_to(t.newest());
        run(&mut t, steps, &mut text);
        assert_eq!(text, ["a", "x"]);
        // To the file as opened.
        let steps = t.path_to(0);
        run(&mut t, steps, &mut text);
        assert!(text.is_empty());
        assert_eq!(t.undo_step(), None);
    }

    #[test]
    fn redo_follows_the_most_recently_visited_branch() {
        let mut t = UndoTree::default();
        let mut text = Vec::new();
        t.push("a");
        text.push("a");
        let steps = t.undo_step().into_iter().collect();
        run(&mut t, steps, &mut text);
        t.push("b");
        text.push("b");
        let steps = t.path_to(1);
        run(&mut t, steps, &mut text); // visit "a" again
        let steps = t.undo_step().into_iter().collect();
        run(&mut t, steps, &mut text);
        let steps = t.redo_step().into_iter().collect();
        run(&mut t, steps, &mut text);
        assert_eq!(text, ["a"]);
    }
}
