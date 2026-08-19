//! Pure terminal split layout model.
//!
//! PTYs remain owned by the engine and tabs remain the durable session
//! identity.  This tree only describes how the native viewport tiles those
//! tabs, so reordering or closing a pane cannot accidentally close its PTY.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitNode {
    Leaf(u64),
    Branch {
        axis: SplitAxis,
        ratio_percent: u8,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitTree {
    pub root: SplitNode,
}

impl SplitTree {
    pub fn single(tab: u64) -> Self {
        Self {
            root: SplitNode::Leaf(tab),
        }
    }

    pub fn panes(&self) -> Vec<u64> {
        fn visit(node: &SplitNode, out: &mut Vec<u64>) {
            match node {
                SplitNode::Leaf(tab) => out.push(*tab),
                SplitNode::Branch { first, second, .. } => {
                    visit(first, out);
                    visit(second, out);
                }
            }
        }
        let mut out = Vec::new();
        visit(&self.root, &mut out);
        out
    }

    /// Split the first leaf matching `target`, preserving the target as the
    /// first pane and placing the new tab in the second pane.
    pub fn split(&mut self, target: u64, new_tab: u64, axis: SplitAxis) -> bool {
        fn replace(node: &mut SplitNode, target: u64, new_tab: u64, axis: SplitAxis) -> bool {
            match node {
                SplitNode::Leaf(tab) if *tab == target => {
                    *node = SplitNode::Branch {
                        axis,
                        ratio_percent: 50,
                        first: Box::new(SplitNode::Leaf(target)),
                        second: Box::new(SplitNode::Leaf(new_tab)),
                    };
                    true
                }
                SplitNode::Leaf(_) => false,
                SplitNode::Branch { first, second, .. } => {
                    replace(first, target, new_tab, axis) || replace(second, target, new_tab, axis)
                }
            }
        }
        replace(&mut self.root, target, new_tab, axis)
    }

    /// Remove a tab and collapse its parent. A tree with no panes is not
    /// representable; callers close the whole split surface in that case.
    pub fn close(&mut self, tab: u64) -> bool {
        fn remove(node: &mut SplitNode, tab: u64) -> bool {
            match node {
                SplitNode::Leaf(_) => false,
                SplitNode::Branch { first, second, .. } => {
                    if matches!(first.as_ref(), SplitNode::Leaf(existing) if *existing == tab) {
                        *node = (**second).clone();
                        true
                    } else if matches!(second.as_ref(), SplitNode::Leaf(existing) if *existing == tab)
                    {
                        *node = (**first).clone();
                        true
                    } else if remove(first, tab) {
                        true
                    } else if remove(second, tab) {
                        true
                    } else {
                        false
                    }
                }
            }
        }
        if matches!(&self.root, SplitNode::Leaf(existing) if *existing == tab) {
            return false;
        }
        remove(&mut self.root, tab)
    }
}

#[cfg(test)]
mod tests {
    use super::{SplitAxis, SplitTree};

    #[test]
    fn split_and_close_collapse_without_losing_order() {
        let mut tree = SplitTree::single(1);
        assert!(tree.split(1, 2, SplitAxis::Vertical));
        assert_eq!(tree.panes(), vec![1, 2]);
        assert!(tree.split(2, 3, SplitAxis::Horizontal));
        assert_eq!(tree.panes(), vec![1, 2, 3]);
        assert!(tree.close(2));
        assert_eq!(tree.panes(), vec![1, 3]);
        assert!(tree.close(3));
        assert_eq!(tree.panes(), vec![1]);
    }

    #[test]
    fn unknown_split_target_is_a_noop() {
        let mut tree = SplitTree::single(1);
        assert!(!tree.split(9, 2, SplitAxis::Horizontal));
        assert_eq!(tree.panes(), vec![1]);
    }
}
