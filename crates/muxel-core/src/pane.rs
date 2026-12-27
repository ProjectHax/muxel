//! The recursive pane layout tree.
//!
//! A project's panes form a tree of [`PaneNode`]s: each `Leaf` is a *tab group*
//! holding one or more agent instances with one active, each `Split` arranges
//! children horizontally or vertically with relative `sizes`. Algorithms here are
//! pure and unit-tested; the renderer and persistence layers build on them.
//! Adapted from okena's `LayoutNode` (MIT).

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// How a split arranges its children.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitDirection {
    /// Children laid out left-to-right (a vertical divider between them).
    Horizontal,
    /// Children laid out top-to-bottom (a horizontal divider between them).
    Vertical,
}

impl SplitDirection {
    pub fn flipped(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }
}

/// A spatial direction for moving keyboard focus between panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusDir {
    Left,
    Right,
    Up,
    Down,
}

/// A leaf's relative rectangle within the layout ([0,1] in both axes).
#[derive(Clone, Copy, Debug)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
}

fn ranges_overlap(a0: f32, a1: f32, b0: f32, b1: f32) -> bool {
    a0 < b1 && b0 < a1
}

fn collect_leaf_rects(node: &PaneNode, rect: Rect, from: Uuid, out: &mut Vec<(Rect, Uuid, bool)>) {
    match node {
        PaneNode::Leaf(ld) => {
            out.push((rect, ld.active_instance(), ld.tabs.contains(&from)));
        }
        PaneNode::Split {
            direction,
            sizes,
            children,
        } => {
            let total: f32 = sizes.iter().sum();
            let total = if total > 0.0 {
                total
            } else {
                children.len().max(1) as f32
            };
            let mut off = 0.0;
            for (i, child) in children.iter().enumerate() {
                let frac = sizes.get(i).copied().unwrap_or(1.0) / total;
                let child_rect = match direction {
                    SplitDirection::Horizontal => Rect {
                        x: rect.x + off * rect.w,
                        w: frac * rect.w,
                        ..rect
                    },
                    SplitDirection::Vertical => Rect {
                        y: rect.y + off * rect.h,
                        h: frac * rect.h,
                        ..rect
                    },
                };
                collect_leaf_rects(child, child_rect, from, out);
                off += frac;
            }
        }
    }
}

/// The active instance of the nearest pane in `dir` from the pane currently
/// holding `from`. Panes overlapping the source's perpendicular span win (by
/// nearest edge); otherwise the nearest by straight-line distance. `None` if
/// there's no pane that way (or `from` isn't in the tree).
pub fn focus_in_direction(root: &PaneNode, from: Uuid, dir: FocusDir) -> Option<Uuid> {
    let mut leaves: Vec<(Rect, Uuid, bool)> = Vec::new();
    collect_leaf_rects(
        root,
        Rect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        },
        from,
        &mut leaves,
    );
    let src = leaves.iter().find(|(_, _, is_src)| *is_src)?.0;

    let mut best_overlap: Option<(Uuid, f32)> = None; // (instance, primary distance)
    let mut best_any: Option<(Uuid, f32)> = None; // (instance, squared distance)
    for (rect, inst, is_src) in &leaves {
        if *is_src {
            continue;
        }
        let in_dir = match dir {
            FocusDir::Left => rect.cx() < src.cx() - 1e-4,
            FocusDir::Right => rect.cx() > src.cx() + 1e-4,
            FocusDir::Up => rect.cy() < src.cy() - 1e-4,
            FocusDir::Down => rect.cy() > src.cy() + 1e-4,
        };
        if !in_dir {
            continue;
        }
        let (primary, overlaps) = match dir {
            FocusDir::Left | FocusDir::Right => (
                (rect.cx() - src.cx()).abs(),
                ranges_overlap(src.y, src.y + src.h, rect.y, rect.y + rect.h),
            ),
            FocusDir::Up | FocusDir::Down => (
                (rect.cy() - src.cy()).abs(),
                ranges_overlap(src.x, src.x + src.w, rect.x, rect.x + rect.w),
            ),
        };
        if overlaps {
            if best_overlap.is_none_or(|(_, s)| primary < s) {
                best_overlap = Some((*inst, primary));
            }
        } else {
            let (dx, dy) = (rect.cx() - src.cx(), rect.cy() - src.cy());
            let euclid = dx * dx + dy * dy;
            if best_any.is_none_or(|(_, s)| euclid < s) {
                best_any = Some((*inst, euclid));
            }
        }
    }
    best_overlap.or(best_any).map(|(inst, _)| inst)
}

/// Rect edges closer than this count as shared.
const EDGE_EPSILON: f32 = 1e-4;

/// The pane bordering `from`'s pane on its right, or on its left when nothing
/// borders the right: where a resource `from` opened belongs. Of several panes
/// along that edge, the one sharing most of it wins, then the first in reading
/// order. Returns that pane's active instance; `None` when nothing borders
/// either side (`from` is alone in its row) or `from` isn't in the tree.
pub(crate) fn side_neighbor(root: &PaneNode, from: Uuid) -> Option<Uuid> {
    let mut leaves: Vec<(Rect, Uuid, bool)> = Vec::new();
    collect_leaf_rects(
        root,
        Rect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        },
        from,
        &mut leaves,
    );
    let src = leaves.iter().find(|(_, _, is_src)| *is_src)?.0;
    let bordering = |right: bool| {
        let edge = if right { src.x + src.w } else { src.x };
        let mut best: Option<(Uuid, f32)> = None;
        for (rect, inst, is_src) in &leaves {
            let facing_edge = if right { rect.x } else { rect.x + rect.w };
            let shared = (src.y + src.h).min(rect.y + rect.h) - src.y.max(rect.y);
            if *is_src || (facing_edge - edge).abs() > EDGE_EPSILON || shared <= EDGE_EPSILON {
                continue;
            }
            if best.is_none_or(|(_, most)| shared > most + EDGE_EPSILON) {
                best = Some((*inst, shared));
            }
        }
        best.map(|(inst, _)| inst)
    };
    bordering(true).or_else(|| bordering(false))
}

/// A tabbed pane: a non-empty, ordered list of instance `tabs` plus the index of
/// the currently active (visible/focused) one. Invariants, upheld by every
/// mutating function here: `tabs` is never empty and `active < tabs.len()`.
///
/// `pane_id` is the stable identity of the visual pane, independent of which tabs
/// it currently contains or how they are ordered. `Deserialize` is hand-written
/// so layouts saved before that field existed mint one while loading, and legacy
/// single-instance leaves (`{"instance":"<uuid>"}`) still load.
#[derive(Clone, Debug, Serialize)]
pub struct LeafData {
    pub pane_id: Uuid,
    pub tabs: Vec<Uuid>,
    pub active: usize,
    /// The pane (by `pane_id`) whose space this one was split out of. When this
    /// pane leaves its split, the space goes back to the sibling holding that
    /// pane, so opening a pane and closing it again leaves the others where they
    /// were. Local history like `pane_id`: `None` in layouts saved before it
    /// existed and in layouts a peer synced without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_from: Option<Uuid>,
}

impl PartialEq for LeafData {
    fn eq(&self, other: &Self) -> bool {
        // `pane_id` and `split_from` are renderer identity and local history,
        // not user-visible layout content.
        self.tabs == other.tabs && self.active == other.active
    }
}

/// Borrowed synchronization representation: visual identity is local metadata,
/// and older peers (including iOS) legitimately omit it when saving a layout.
pub(crate) struct SemanticPane<'a>(pub &'a PaneNode);

impl Serialize for SemanticPane<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeSeq, SerializeStruct};
        struct Children<'a>(&'a [PaneNode]);
        impl Serialize for Children<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
                for child in self.0 {
                    seq.serialize_element(&SemanticPane(child))?;
                }
                seq.end()
            }
        }
        match self.0 {
            PaneNode::Leaf(leaf) => {
                let mut node = serializer.serialize_struct("PaneNode", 3)?;
                node.serialize_field("kind", "leaf")?;
                node.serialize_field("tabs", &leaf.tabs)?;
                node.serialize_field("active", &leaf.active)?;
                node.end()
            }
            PaneNode::Split {
                direction,
                sizes,
                children,
            } => {
                let mut node = serializer.serialize_struct("PaneNode", 4)?;
                node.serialize_field("kind", "split")?;
                node.serialize_field("direction", direction)?;
                node.serialize_field("sizes", sizes)?;
                node.serialize_field("children", &Children(children))?;
                node.end()
            }
        }
    }
}

impl LeafData {
    fn new(instance: Uuid) -> Self {
        Self {
            pane_id: Uuid::new_v4(),
            tabs: vec![instance],
            active: 0,
            split_from: None,
        }
    }

    /// The currently active instance (always valid given the invariants).
    pub fn active_instance(&self) -> Uuid {
        self.tabs[self.active.min(self.tabs.len().saturating_sub(1))]
    }
}

impl<'de> Deserialize<'de> for LeafData {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{self, IgnoredAny, MapAccess, Visitor};
        use std::fmt;

        struct LeafVisitor;
        impl<'de> Visitor<'de> for LeafVisitor {
            type Value = LeafData;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a leaf pane: a 'tabs' array (or legacy 'instance' uuid)")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<LeafData, A::Error> {
                let mut tabs: Option<Vec<Uuid>> = None;
                let mut instance: Option<Uuid> = None;
                let mut pane_id: Option<Uuid> = None;
                let mut split_from: Option<Uuid> = None;
                let mut active: usize = 0;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "tabs" => tabs = Some(map.next_value()?),
                        "instance" => instance = Some(map.next_value()?),
                        "pane_id" => pane_id = Some(map.next_value()?),
                        "split_from" => split_from = map.next_value()?,
                        "active" => active = map.next_value()?,
                        // Ignore unknowns — including the enum's "kind" tag, which
                        // serde leaves in the buffered map for newtype variants.
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let tabs = match (tabs, instance) {
                    (Some(t), _) if !t.is_empty() => t,
                    (_, Some(id)) => vec![id],
                    (Some(_empty), _) => return Err(de::Error::custom("leaf 'tabs' is empty")),
                    (None, None) => {
                        return Err(de::Error::custom("leaf needs 'tabs' or 'instance'"));
                    }
                };
                let active = active.min(tabs.len() - 1);
                Ok(LeafData {
                    pane_id: pane_id.unwrap_or_else(Uuid::new_v4),
                    tabs,
                    active,
                    split_from,
                })
            }
        }
        d.deserialize_map(LeafVisitor)
    }
}

/// A node in a project's pane layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PaneNode {
    /// A single pane: a tab group of one or more agent instances.
    Leaf(LeafData),
    /// A split containing two or more children with relative `sizes`
    /// (`sizes.len() == children.len()`).
    Split {
        direction: SplitDirection,
        sizes: Vec<f32>,
        children: Vec<PaneNode>,
    },
}

impl PaneNode {
    pub fn leaf(instance: Uuid) -> Self {
        PaneNode::Leaf(LeafData::new(instance))
    }

    /// If this node is a leaf, its tabs and active index; otherwise `None`.
    pub fn tabs(&self) -> Option<(&[Uuid], usize)> {
        match self {
            PaneNode::Leaf(ld) => Some((&ld.tabs, ld.active)),
            PaneNode::Split { .. } => None,
        }
    }

    /// The tabs of the pane holding `instance` (itself included), or `None` if it
    /// isn't in this subtree. Tabs share a pane, so they share its bounds — which is
    /// how a new tab learns the size it will be laid out at before it has been.
    pub fn tab_group(&self, instance: Uuid) -> Option<&[Uuid]> {
        match self {
            PaneNode::Leaf(ld) => ld.tabs.contains(&instance).then_some(ld.tabs.as_slice()),
            PaneNode::Split { children, .. } => children.iter().find_map(|c| c.tab_group(instance)),
        }
    }

    /// The leaf (tab group) holding `instance`, or `None` if it isn't in this
    /// subtree. A maximized pane renders this node, so it keeps all its tabs.
    pub fn leaf_containing(&self, instance: Uuid) -> Option<&PaneNode> {
        match self {
            PaneNode::Leaf(ld) => ld.tabs.contains(&instance).then_some(self),
            PaneNode::Split { children, .. } => {
                children.iter().find_map(|c| c.leaf_containing(instance))
            }
        }
    }

    /// The tab each tab group shows, in reading order, as rendering picks it: a
    /// group holding `focused` shows it, any other its own active tab. With
    /// `maximized` set, only the group holding it is on screen.
    pub fn shown_tabs(&self, focused: Option<Uuid>, maximized: Option<Uuid>) -> Vec<Uuid> {
        fn walk(node: &PaneNode, focused: Option<Uuid>, out: &mut Vec<Uuid>) {
            match node {
                PaneNode::Leaf(ld) => {
                    // An emptied leaf is pruned in the same mutation and can't be
                    // deserialized, but this runs every frame: never index one.
                    if ld.tabs.is_empty() {
                        return;
                    }
                    out.push(match focused {
                        Some(f) if ld.tabs.contains(&f) => f,
                        _ => ld.tabs[ld.active.min(ld.tabs.len() - 1)],
                    });
                }
                PaneNode::Split { children, .. } => {
                    for child in children {
                        walk(child, focused, out);
                    }
                }
            }
        }
        let root = maximized
            .and_then(|m| self.leaf_containing(m))
            .unwrap_or(self);
        let mut out = Vec::new();
        walk(root, focused, &mut out);
        out
    }

    /// All instance ids in this subtree, in reading order (every tab of every
    /// leaf). Drives terminal spawning and the FocusNext/Prev cycle.
    pub fn collect_instances(&self) -> Vec<Uuid> {
        let mut out = Vec::new();
        self.collect_into(&mut out);
        out
    }

    fn collect_into(&self, out: &mut Vec<Uuid>) {
        match self {
            PaneNode::Leaf(ld) => out.extend_from_slice(&ld.tabs),
            PaneNode::Split { children, .. } => {
                for c in children {
                    c.collect_into(out);
                }
            }
        }
    }

    /// Stable structural key for a split node. Persistent pane identities and
    /// their boundaries are part of the key; tab membership and order are not.
    /// Resource tabs can therefore change without recreating the renderer's
    /// cached sizes, while pane splits and relocation still replace that state.
    pub fn split_key(&self) -> String {
        fn append(node: &PaneNode, out: &mut String) {
            match node {
                PaneNode::Leaf(leaf) => {
                    out.push_str("l(");
                    out.push_str(&leaf.pane_id.simple().to_string());
                    out.push(')');
                }
                PaneNode::Split {
                    direction,
                    children,
                    ..
                } => {
                    out.push(match direction {
                        SplitDirection::Horizontal => 'h',
                        SplitDirection::Vertical => 'v',
                    });
                    out.push('(');
                    for (index, child) in children.iter().enumerate() {
                        if index > 0 {
                            out.push('|');
                        }
                        append(child, out);
                    }
                    out.push(')');
                }
            }
        }

        let mut key = String::new();
        append(self, &mut key);
        key
    }

    /// The narrowest this tree lays out in, given a pane that will not shrink below
    /// `leaf_min`.
    ///
    /// Panes have a floor (an agent TUI is unusable much under ~40 columns), so a
    /// layout does *not* always fit the window it's opened in: side-by-side panes
    /// add up, and a tree authored on a large monitor — or pulled from a remote
    /// host that had one — can need more width than a laptop has. The renderer sizes
    /// the pane area to this, so the panes that don't fit can be scrolled to instead
    /// of laying out past the window edge, where they are invisible and unreachable.
    ///
    /// Widths add across a horizontal split and are shared by a vertical one (its
    /// children are stacked, so the widest child governs). Resize handles are hairline
    /// (1px) and not counted. A childless split — which the tree's own invariants do
    /// not produce — needs nothing.
    pub fn min_width(&self, leaf_min: f32) -> f32 {
        match self {
            PaneNode::Leaf(_) => leaf_min,
            PaneNode::Split {
                direction,
                children,
                ..
            } => {
                let widths = children.iter().map(|c| c.min_width(leaf_min));
                match direction {
                    SplitDirection::Horizontal => widths.sum(),
                    SplitDirection::Vertical => widths.fold(0.0, f32::max),
                }
            }
        }
    }

    /// Minimum height, with the same recursive constraints as [`Self::min_width`].
    pub fn min_height(&self, leaf_min: f32) -> f32 {
        match self {
            Self::Leaf(_) => leaf_min,
            Self::Split {
                direction,
                children,
                ..
            } => {
                let heights = children.iter().map(|child| child.min_height(leaf_min));
                match direction {
                    SplitDirection::Vertical => heights.sum(),
                    SplitDirection::Horizontal => heights.fold(0.0, f32::max),
                }
            }
        }
    }

    /// The first instance in reading order (the first tab of the first leaf). A
    /// stable anchor — it does not change as the user switches tabs.
    pub fn first_instance(&self) -> Option<Uuid> {
        match self {
            PaneNode::Leaf(ld) => ld.tabs.first().copied(),
            PaneNode::Split { children, .. } => children.first().and_then(|c| c.first_instance()),
        }
    }

    /// The instance in the last (rightmost/bottom-most) leaf — for appending a new
    /// pane at the end of the layout.
    pub fn last_instance(&self) -> Option<Uuid> {
        match self {
            PaneNode::Leaf(ld) => ld.tabs.last().copied(),
            PaneNode::Split { children, .. } => children.last().and_then(|c| c.last_instance()),
        }
    }

    /// Which instance the leaf containing `removing` would activate if `removing`
    /// were closed, or `None` if that leaf would disappear (it was the last tab)
    /// or `removing` isn't present. Lets the caller re-target focus before/after
    /// a close. Mirrors the active-index fixup in [`remove`].
    pub fn surviving_active_after_remove(&self, removing: Uuid) -> Option<Uuid> {
        let path = self.find_path(removing)?;
        let PaneNode::Leaf(ld) = self.get_at_path(&path)? else {
            return None;
        };
        if ld.tabs.len() <= 1 {
            return None;
        }
        let idx = ld.tabs.iter().position(|&id| id == removing)?;
        let new_active = if idx < ld.active {
            ld.active - 1
        } else if idx == ld.active {
            ld.active.min(ld.tabs.len() - 2)
        } else {
            ld.active
        };
        ld.tabs
            .iter()
            .copied()
            .filter(|&id| id != removing)
            .nth(new_active)
    }

    /// Find an adjacent pane to the leaf holding `instance`, to remember where a
    /// popped-out terminal sat so it can re-dock in place. Returns `(neighbor,
    /// direction, before)` where `before` is true when `instance` sat *before*
    /// the neighbor (so re-dock must insert on that side). `None` if `instance`
    /// is the whole tree (no neighbor).
    pub fn neighbor_of(&self, instance: Uuid) -> Option<(Uuid, SplitDirection, bool)> {
        if let PaneNode::Split {
            direction,
            children,
            ..
        } = self
        {
            // Is `instance` a direct leaf child of this split?
            if let Some(ix) = children
                .iter()
                .position(|c| matches!(c, PaneNode::Leaf(ld) if ld.tabs.contains(&instance)))
            {
                // Prefer the previous sibling (instance sat after it → before=false);
                // otherwise the next sibling (instance sat before it → before=true).
                if let Some(left) = ix.checked_sub(1)
                    && let Some(anchor) = children[left].first_instance()
                {
                    return Some((anchor, *direction, false));
                }
                if ix + 1 < children.len()
                    && let Some(anchor) = children[ix + 1].first_instance()
                {
                    return Some((anchor, *direction, true));
                }
            }
            // Otherwise recurse.
            for c in children {
                if let Some(found) = c.neighbor_of(instance) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Path (child indices) from this node to the leaf holding `instance` (as any
    /// of its tabs).
    pub fn find_path(&self, instance: Uuid) -> Option<Vec<usize>> {
        let mut path = Vec::new();
        if self.find_path_into(instance, &mut path) {
            Some(path)
        } else {
            None
        }
    }

    fn find_path_into(&self, instance: Uuid, path: &mut Vec<usize>) -> bool {
        match self {
            PaneNode::Leaf(ld) => ld.tabs.contains(&instance),
            PaneNode::Split { children, .. } => {
                for (i, child) in children.iter().enumerate() {
                    path.push(i);
                    if child.find_path_into(instance, path) {
                        return true;
                    }
                    path.pop();
                }
                false
            }
        }
    }

    pub fn get_at_path(&self, path: &[usize]) -> Option<&PaneNode> {
        match path.split_first() {
            None => Some(self),
            Some((&i, rest)) => match self {
                PaneNode::Leaf(..) => None,
                PaneNode::Split { children, .. } => children.get(i)?.get_at_path(rest),
            },
        }
    }

    pub fn get_at_path_mut(&mut self, path: &[usize]) -> Option<&mut PaneNode> {
        match path.split_first() {
            None => Some(self),
            Some((&i, rest)) => match self {
                PaneNode::Leaf(..) => None,
                PaneNode::Split { children, .. } => children.get_mut(i)?.get_at_path_mut(rest),
            },
        }
    }

    /// Remove the child at `path`, collapsing a split that's left with one child.
    /// Its share of the split goes to one sibling, so every other pane keeps its
    /// size (see [`Self::detach_at_path`]). Returns the removed node, or `None`
    /// if the path is invalid/empty.
    pub fn remove_at_path(&mut self, path: &[usize]) -> Option<PaneNode> {
        self.detach_at_path(path, None)
    }

    /// [`Self::remove_at_path`], called on the root. The removed child's share
    /// goes to the sibling holding the pane it was split from; failing that, to
    /// an adjacent sibling holding `toward` (where its tab is going); failing
    /// that, to the previous sibling, or the next one if it was first. Panes that
    /// were split from a removed leaf then count as split from that leaf's own
    /// origin, which is where its space went.
    fn detach_at_path(&mut self, path: &[usize], toward: Option<Uuid>) -> Option<PaneNode> {
        let (&idx, parent_path) = path.split_last()?;
        let parent = self.get_at_path_mut(parent_path)?;
        let PaneNode::Split {
            children, sizes, ..
        } = &mut *parent
        else {
            return None;
        };
        if idx >= children.len() {
            return None;
        }
        let removed = children.remove(idx);
        if sizes.len() == children.len() + 1 {
            let freed = sizes.remove(idx);
            if let Some(heir) = heir_index(children, idx, &removed, toward) {
                sizes[heir] += freed;
            }
        } else if idx < sizes.len() {
            sizes.remove(idx);
        }
        if children.len() == 1 {
            let only = children.remove(0);
            *parent = only;
        }
        if let PaneNode::Leaf(leaf) = &removed {
            let (gone, origin) = (leaf.pane_id, leaf.split_from);
            self.for_each_split_origin(&mut |from| {
                if *from == Some(gone) {
                    *from = origin;
                }
            });
        }
        Some(removed)
    }

    /// Whether the pane with identity `pane_id` is in this subtree.
    fn holds_pane(&self, pane_id: Uuid) -> bool {
        match self {
            PaneNode::Leaf(leaf) => leaf.pane_id == pane_id,
            PaneNode::Split { children, .. } => children.iter().any(|c| c.holds_pane(pane_id)),
        }
    }

    /// Re-point split history that names a pane no longer in this layout, as
    /// removing that pane would have (see [`Self::detach_at_path`]): to the pane
    /// it was split from in `earlier`, and so on until one is here, else none.
    pub fn repoint_missing_origins(&mut self, earlier: &PaneNode) {
        let mut history = HashMap::new();
        earlier.visit_leaves(&mut |leaf| {
            history.insert(leaf.pane_id, leaf.split_from);
        });
        let mut here = HashSet::new();
        self.visit_leaves(&mut |leaf| {
            here.insert(leaf.pane_id);
        });
        self.for_each_split_origin(&mut |from| {
            // Each step moves to another recorded pane, so a walk longer than
            // the history has gone round a loop.
            for _ in 0..=history.len() {
                match *from {
                    Some(gone) if !here.contains(&gone) => {
                        *from = history.get(&gone).copied().flatten();
                    }
                    _ => return,
                }
            }
            *from = None;
        });
    }

    pub fn visit_leaves(&self, f: &mut impl FnMut(&LeafData)) {
        match self {
            PaneNode::Leaf(leaf) => f(leaf),
            PaneNode::Split { children, .. } => {
                for child in children {
                    child.visit_leaves(f);
                }
            }
        }
    }

    fn for_each_split_origin(&mut self, f: &mut impl FnMut(&mut Option<Uuid>)) {
        match self {
            PaneNode::Leaf(leaf) => f(&mut leaf.split_from),
            PaneNode::Split { children, .. } => {
                for child in children {
                    child.for_each_split_origin(f);
                }
            }
        }
    }

    /// Whether `other` has the same panes, tabs and splits, with sizes equal up
    /// to float rounding. A pane leaving a split adds its size to a sibling, so
    /// the same panes closed in another order can differ in the last bits.
    pub fn same_layout(&self, other: &PaneNode) -> bool {
        match (self, other) {
            (PaneNode::Leaf(a), PaneNode::Leaf(b)) => a == b,
            (
                PaneNode::Split {
                    direction: da,
                    sizes: sa,
                    children: ca,
                },
                PaneNode::Split {
                    direction: db,
                    sizes: sb,
                    children: cb,
                },
            ) => {
                da == db
                    && sa.len() == sb.len()
                    && ca.len() == cb.len()
                    && sa
                        .iter()
                        .zip(sb)
                        .all(|(a, b)| (a - b).abs() <= 1e-5 * a.abs().max(b.abs()))
                    && ca.iter().zip(cb).all(|(a, b)| a.same_layout(b))
            }
            _ => false,
        }
    }

    /// Normalize in place: recurse, fix `sizes` length, unwrap single-child
    /// splits, and flatten nested same-direction splits (merging sizes). Leaves
    /// (tab groups) are left untouched — their non-empty invariant is upheld by
    /// the mutating functions, not here.
    pub fn normalize(&mut self) {
        if let PaneNode::Split { children, .. } = self {
            for c in children.iter_mut() {
                c.normalize();
            }
        }

        // Keep sizes and children the same length.
        if let PaneNode::Split {
            sizes, children, ..
        } = self
            && sizes.len() != children.len()
        {
            *sizes = vec![1.0; children.len()];
        }

        // Unwrap a split with a single child, then re-normalize the result.
        let single_child = matches!(self, PaneNode::Split { children, .. } if children.len() == 1);
        if single_child {
            if let PaneNode::Split { children, .. } = self {
                let only = children.remove(0);
                *self = only;
            }
            self.normalize();
            return;
        }

        // Flatten nested splits with the same direction.
        if let PaneNode::Split {
            direction,
            sizes,
            children,
        } = self
        {
            let dir = *direction;
            let has_same_dir = children
                .iter()
                .any(|c| matches!(c, PaneNode::Split { direction: d, .. } if *d == dir));
            if has_same_dir {
                let mut new_children = Vec::new();
                let mut new_sizes = Vec::new();
                for (i, child) in std::mem::take(children).into_iter().enumerate() {
                    let parent_size = sizes.get(i).copied().unwrap_or(1.0);
                    match child {
                        PaneNode::Split {
                            direction: cd,
                            sizes: cs,
                            children: gc,
                        } if cd == dir => {
                            let total: f32 = cs.iter().sum();
                            let total = if total > 0.0 {
                                total
                            } else {
                                gc.len().max(1) as f32
                            };
                            for (j, g) in gc.into_iter().enumerate() {
                                new_children.push(g);
                                new_sizes
                                    .push(parent_size * cs.get(j).copied().unwrap_or(1.0) / total);
                            }
                        }
                        other => {
                            new_children.push(other);
                            new_sizes.push(parent_size);
                        }
                    }
                }
                *children = new_children;
                *sizes = new_sizes;
            }
        }
    }
}

/// Which of `siblings` inherits the share of a child just removed from index
/// `removed_at`, as [`PaneNode::detach_at_path`] describes.
fn heir_index(
    siblings: &[PaneNode],
    removed_at: usize,
    removed: &PaneNode,
    toward: Option<Uuid>,
) -> Option<usize> {
    if let PaneNode::Leaf(LeafData {
        split_from: Some(origin),
        ..
    }) = removed
        && let Some(heir) = siblings.iter().position(|s| s.holds_pane(*origin))
    {
        return Some(heir);
    }
    // The removed child's neighbours now sit at `removed_at - 1` and `removed_at`.
    let previous = removed_at.checked_sub(1);
    let next = (removed_at < siblings.len()).then_some(removed_at);
    if let Some(toward) = toward
        && let Some(heir) = [previous, next]
            .into_iter()
            .flatten()
            .find(|&i| siblings[i].find_path(toward).is_some())
    {
        return Some(heir);
    }
    previous.or(next)
}

/// Split the pane holding `target` in two, placing `new_instance` alongside it.
/// The new pane takes half of the target's space and gives it back when it
/// leaves. Returns `false` if `target` isn't present. Splitting a multi-tab pane
/// keeps the whole tab group together as one child and adds a fresh single-tab
/// pane beside it.
pub fn split(
    tree: &mut Option<PaneNode>,
    target: Uuid,
    direction: SplitDirection,
    new_instance: Uuid,
) -> bool {
    split_beside(tree, target, direction, new_instance, false)
}

/// Split `target`'s pane, inserting `new_instance` before or after it.
/// `before == true` places the new pane ahead of the target (left/top).
pub fn split_beside(
    tree: &mut Option<PaneNode>,
    target: Uuid,
    direction: SplitDirection,
    new_instance: Uuid,
    before: bool,
) -> bool {
    let Some(root) = tree.as_mut() else {
        return false;
    };
    let Some(path) = root.find_path(target) else {
        return false;
    };
    let Some(node) = root.get_at_path_mut(&path) else {
        return false;
    };
    // `find_path` always ends at a leaf.
    let PaneNode::Leaf(target_leaf) = &*node else {
        return false;
    };
    let fresh = PaneNode::Leaf(LeafData {
        split_from: Some(target_leaf.pane_id),
        ..LeafData::new(new_instance)
    });
    let old = node.clone();
    let children = if before {
        vec![fresh, old]
    } else {
        vec![old, fresh]
    };
    *node = PaneNode::Split {
        direction,
        sizes: vec![1.0, 1.0],
        children,
    };
    root.normalize();
    true
}

/// Pull the single tab `dragged` out of its current pane and place it as a new
/// pane split beside `target`'s pane (Zed-style "drag a tab to an edge").
/// `before == true` puts the new pane ahead of the target (left/top).
///
/// No-op (returns false) if `dragged == target`, or `dragged` is already the sole
/// tab of `target`'s pane (it's its own pane — nothing to pull out).
pub fn move_into_split(
    tree: &mut Option<PaneNode>,
    dragged: Uuid,
    target: Uuid,
    direction: SplitDirection,
    before: bool,
) -> bool {
    let (Some(pd), Some(pt)) = (
        tree.as_ref().and_then(|r| r.find_path(dragged)),
        tree.as_ref().and_then(|r| r.find_path(target)),
    ) else {
        return false;
    };
    // Which pane the new split sits beside. When the tab is dropped on its OWN
    // pane (same leaf) — including onto itself, e.g. dragging the pane's first
    // tab, which is the drop anchor — split it out beside a *sibling* tab that
    // survives the removal. A sole-tab leaf is already its own pane → no-op.
    let split_anchor = if pd == pt {
        let Some((tabs, _)) = tree
            .as_ref()
            .and_then(|r| r.get_at_path(&pd))
            .and_then(|n| n.tabs())
        else {
            return false;
        };
        let Some(sibling) = tabs.iter().copied().find(|t| *t != dragged) else {
            return false;
        };
        sibling
    } else {
        target
    };
    if !remove(tree, dragged) {
        return false;
    }
    // `split_anchor` is guaranteed to survive: a different leaf, or a sibling that
    // stayed behind in the same leaf after the removal.
    debug_assert!(
        tree.as_ref()
            .and_then(|r| r.find_path(split_anchor))
            .is_some(),
        "move_into_split: split anchor vanished after remove",
    );
    split_beside(tree, split_anchor, direction, dragged, before)
}

/// Move the whole pane (every tab + active index) holding `src_anchor` to a new
/// split beside `target`'s pane. Like [`split_beside`] but relocates an existing
/// leaf instead of creating a fresh one. No-op if the two are the same pane.
pub fn move_pane_beside(
    tree: &mut Option<PaneNode>,
    src_anchor: Uuid,
    target: Uuid,
    direction: SplitDirection,
    before: bool,
) -> bool {
    if src_anchor == target {
        return false;
    }
    let (Some(src_path), Some(tgt_path)) = (
        tree.as_ref().and_then(|r| r.find_path(src_anchor)),
        tree.as_ref().and_then(|r| r.find_path(target)),
    ) else {
        return false;
    };
    if src_path == tgt_path {
        return false; // same leaf
    }
    // Dropping a pane onto the side it already occupies is a no-op. Rebuilding
    // that same split would redistribute unequal recorded sizes even though the
    // pane order and structural render key do not change.
    if src_path.len() == tgt_path.len() && !src_path.is_empty() {
        let parent_len = src_path.len() - 1;
        let same_parent = src_path[..parent_len] == tgt_path[..parent_len];
        let src_index = src_path[parent_len];
        let tgt_index = tgt_path[parent_len];
        let matching_parent_direction = tree
            .as_ref()
            .and_then(|root| root.get_at_path(&src_path[..parent_len]))
            .is_some_and(
                |parent| matches!(parent, PaneNode::Split { direction: d, .. } if *d == direction),
            );
        let already_on_requested_side = if before {
            src_index + 1 == tgt_index
        } else {
            tgt_index + 1 == src_index
        };
        if same_parent && matching_parent_direction && already_on_requested_side {
            return false;
        }
    }
    // Snapshot the source leaf before mutating the tree.
    let mut src_leaf = match tree.as_ref().and_then(|r| r.get_at_path(&src_path)) {
        Some(PaneNode::Leaf(leaf)) => leaf.clone(),
        _ => return false,
    };
    // Detach the source leaf node (collapses its parent split if left singular,
    // and gives its space back to the pane it was split from).
    {
        let Some(root) = tree.as_mut() else {
            return false;
        };
        root.remove_at_path(&src_path);
        root.normalize();
    }
    // Re-find `target`: the removal + normalize may have shifted its path.
    let Some(root) = tree.as_mut() else {
        return false;
    };
    let Some(tgt_path) = root.find_path(target) else {
        return false;
    };
    let Some(node) = root.get_at_path_mut(&tgt_path) else {
        return false;
    };
    let PaneNode::Leaf(target_leaf) = &*node else {
        return false;
    };
    // It takes half of the target's space, as a new pane would.
    src_leaf.split_from = Some(target_leaf.pane_id);
    let src_leaf = PaneNode::Leaf(src_leaf);
    let old = node.clone();
    let children = if before {
        vec![src_leaf, old]
    } else {
        vec![old, src_leaf]
    };
    *node = PaneNode::Split {
        direction,
        sizes: vec![1.0, 1.0],
        children,
    };
    root.normalize();
    true
}

/// Add `new_instance` as the last tab of the pane holding `target`, and make it
/// active. Returns `false` if `target` isn't present or `new_instance` is already
/// a tab in that group.
pub fn add_tab(tree: &mut Option<PaneNode>, target: Uuid, new_instance: Uuid) -> bool {
    add_tab_at(tree, target, new_instance, usize::MAX)
}

/// Insert `new_instance` as a tab at `index` (clamped to `0..=len`) in the pane
/// holding `target`, and make it active. Returns `false` if `target` isn't
/// present or `new_instance` is already somewhere in the tree.
pub fn add_tab_at(
    tree: &mut Option<PaneNode>,
    target: Uuid,
    new_instance: Uuid,
    index: usize,
) -> bool {
    let Some(root) = tree.as_mut() else {
        return false;
    };
    if root.find_path(new_instance).is_some() {
        return false; // never allow the same instance twice in the tree
    }
    let Some(path) = root.find_path(target) else {
        return false;
    };
    let Some(PaneNode::Leaf(ld)) = root.get_at_path_mut(&path) else {
        return false;
    };
    let at = index.min(ld.tabs.len());
    ld.tabs.insert(at, new_instance);
    ld.active = at;
    true
}

/// Replace the tab order of the pane holding `anchor` with `ordered` (which must
/// be a permutation of that leaf's current tabs), keeping the same active tab.
/// Returns `false` if `anchor` isn't in a leaf or `ordered` isn't a permutation.
pub fn set_tab_order(tree: &mut Option<PaneNode>, anchor: Uuid, ordered: &[Uuid]) -> bool {
    let Some(root) = tree.as_mut() else {
        return false;
    };
    let Some(path) = root.find_path(anchor) else {
        return false;
    };
    let Some(PaneNode::Leaf(ld)) = root.get_at_path_mut(&path) else {
        return false;
    };
    // `ordered` must be exactly the same multiset (and, since tabs are unique,
    // set) of instances. Compare sorted copies.
    let mut a = ld.tabs.clone();
    let mut b = ordered.to_vec();
    a.sort();
    b.sort();
    if a != b {
        return false;
    }
    let was_active = ld.tabs[ld.active.min(ld.tabs.len() - 1)];
    ld.tabs = ordered.to_vec();
    ld.active = ld.tabs.iter().position(|&id| id == was_active).unwrap_or(0);
    true
}

/// Make `instance` the active tab of its pane. Returns `false` if not present.
pub fn set_active_tab(tree: &mut Option<PaneNode>, instance: Uuid) -> bool {
    let Some(root) = tree.as_mut() else {
        return false;
    };
    let Some(path) = root.find_path(instance) else {
        return false;
    };
    let Some(PaneNode::Leaf(ld)) = root.get_at_path_mut(&path) else {
        return false;
    };
    let Some(idx) = ld.tabs.iter().position(|&id| id == instance) else {
        return false;
    };
    ld.active = idx;
    true
}

/// Add `panes`, which sit in a peer's layout `peer`, to this layout. A pane joins
/// the tab group of a pane it shares one with in `peer`, when this layout has that
/// pane, leaving the group's active tab as it was. Otherwise it opens in a split
/// beside the last pane, or as the only pane of an empty layout. Panes already here
/// are skipped.
pub fn place_peer_panes(tree: &mut Option<PaneNode>, peer: &PaneNode, panes: &[Uuid]) {
    for &pane in panes {
        let present = |tree: &Option<PaneNode>, id: Uuid| {
            tree.as_ref()
                .is_some_and(|root| root.find_path(id).is_some())
        };
        if present(tree, pane) {
            continue;
        }
        let mate = peer.tab_group(pane).and_then(|group| {
            group
                .iter()
                .copied()
                .find(|&id| id != pane && present(tree, id))
        });
        let Some(root) = tree.as_ref() else {
            *tree = Some(PaneNode::leaf(pane));
            continue;
        };
        if let Some(mate) = mate {
            let active = root.leaf_containing(mate).and_then(|leaf| match leaf {
                PaneNode::Leaf(ld) => Some(ld.active_instance()),
                PaneNode::Split { .. } => None,
            });
            add_tab(tree, mate, pane);
            if let Some(active) = active {
                set_active_tab(tree, active);
            }
        } else if let Some(last) = root.last_instance() {
            split(tree, last, SplitDirection::Horizontal, pane);
        }
    }
}

/// Put `pane` back into this layout, which came from a peer and doesn't have it.
/// `before` is the layout it replaced. The pane goes back to its tab group, in front if
/// it was, or beside the pane next to it. With those gone too, it opens beside the last
/// pane. Taking it out again with [`remove`] gives back the peer's layout, down to the
/// active tabs, so it can be left out of what is shared.
pub(crate) fn keep_pane(tree: &mut Option<PaneNode>, before: &PaneNode, pane: Uuid) {
    let Some(root) = tree.as_ref() else {
        *tree = Some(PaneNode::leaf(pane));
        return;
    };
    let here = |id: Uuid| root.find_path(id).is_some();
    if here(pane) {
        return;
    }
    let group = before.leaf_containing(pane).and_then(PaneNode::tabs);
    let (mates, active) = group.unwrap_or_default();
    let mate = mates.iter().copied().find(|&id| here(id));
    if let Some((tabs, front)) = mate
        .and_then(|id| root.leaf_containing(id))
        .and_then(PaneNode::tabs)
    {
        // Just before the active tab: with this one gone, that one is active again.
        let next = tabs[front];
        add_tab_at(tree, next, pane, front);
        if mates.get(active) != Some(&pane) {
            set_active_tab(tree, next);
        }
        return;
    }
    let beside = before.neighbor_of(pane).filter(|&(id, ..)| here(id));
    let last = root
        .last_instance()
        .map(|id| (id, SplitDirection::Horizontal, false));
    if let Some((id, direction, first)) = beside.or(last) {
        split_beside(tree, id, direction, pane, first);
    }
}

/// Move `dragged` out of wherever it sits and append it as the active tab of the
/// pane holding `target` (drag-to-tabify). No-op (`false`) if `dragged == target`
/// or both are already in the same pane; otherwise see [`move_tab_to`].
pub fn move_into_tabs(tree: &mut Option<PaneNode>, dragged: Uuid, target: Uuid) -> bool {
    if dragged == target {
        return false;
    }
    let same_pane = matches!(
        (
            tree.as_ref().and_then(|r| r.find_path(dragged)),
            tree.as_ref().and_then(|r| r.find_path(target)),
        ),
        (Some(pd), Some(pt)) if pd == pt
    );
    if same_pane {
        return false;
    }
    move_tab_to(tree, dragged, target, usize::MAX)
}

/// Move `dragged` to position `index` in the pane holding `target_anchor`, and
/// make it active. Two modes:
/// - **Same pane** (`dragged` and `target_anchor` share a leaf): reorder within
///   the leaf. `index` is the desired final position (clamped to `0..=len-1`); a
///   move to the same slot is a no-op (`false`).
/// - **Different pane**: detach `dragged` (collapsing an emptied source) and
///   insert it at `index` in the target leaf.
///
/// Returns `false` if `dragged`/`target_anchor` is absent or the move is a no-op.
pub fn move_tab_to(
    tree: &mut Option<PaneNode>,
    dragged: Uuid,
    target_anchor: Uuid,
    index: usize,
) -> bool {
    let (Some(pd), Some(pt)) = (
        tree.as_ref().and_then(|r| r.find_path(dragged)),
        tree.as_ref().and_then(|r| r.find_path(target_anchor)),
    ) else {
        return false;
    };
    if pd == pt {
        // Same-leaf reorder. Insert position == desired final index; removing the
        // element first then inserting at the clamped index lands it there.
        let Some(root) = tree.as_mut() else {
            return false;
        };
        let Some(PaneNode::Leaf(ld)) = root.get_at_path_mut(&pd) else {
            return false;
        };
        let Some(src) = ld.tabs.iter().position(|&id| id == dragged) else {
            return false;
        };
        let dst = index.min(ld.tabs.len() - 1);
        if dst == src {
            return false;
        }
        ld.tabs.remove(src);
        ld.tabs.insert(dst, dragged);
        ld.active = dst;
        return true;
    }
    // Cross-leaf: detach (fixes source active / collapses empty source), then
    // re-find the target (a collapse can shift paths) and insert at `index`.
    // A source pane that empties gives its space to the pane it was split from,
    // or else to the destination when that sits beside it.
    if !remove_toward(tree, dragged, Some(target_anchor)) {
        return false;
    }
    add_tab_at(tree, target_anchor, dragged, index)
}

/// [`move_tab_to`] for a gap between the tabs of `target_anchor`'s pane as they
/// are drawn, with `dragged` still among them. A tab moving right leaves its own
/// place first, so it ends up one index before the gap.
pub fn move_tab_to_gap(
    tree: &mut Option<PaneNode>,
    dragged: Uuid,
    target_anchor: Uuid,
    gap: usize,
) -> bool {
    let passes_itself = tree
        .as_ref()
        .and_then(|root| root.tab_group(target_anchor))
        .and_then(|tabs| tabs.iter().position(|&id| id == dragged))
        .is_some_and(|from| from < gap);
    move_tab_to(
        tree,
        dragged,
        target_anchor,
        gap - usize::from(passes_itself),
    )
}

/// Remove `target` from the tree. If it's one of several tabs in its pane, only
/// that tab is removed (and the pane's active index fixed up); if it's the last
/// tab, the pane is removed, its space goes back to the pane it was split from,
/// and the tree collapses. If it was the last pane, the tree becomes empty
/// (`None`). Returns `false` if `target` is absent.
pub fn remove(tree: &mut Option<PaneNode>, target: Uuid) -> bool {
    remove_toward(tree, target, None)
}

/// [`remove`], with `toward` as the fallback heir of an emptied pane's space
/// (see [`PaneNode::detach_at_path`]).
fn remove_toward(tree: &mut Option<PaneNode>, target: Uuid, toward: Option<Uuid>) -> bool {
    let Some(path) = tree.as_ref().and_then(|r| r.find_path(target)) else {
        return false;
    };
    // Remove the tab from its leaf; learn whether the leaf is now empty.
    let emptied = {
        let Some(root) = tree.as_mut() else {
            return false;
        };
        let Some(PaneNode::Leaf(ld)) = root.get_at_path_mut(&path) else {
            return false;
        };
        let Some(idx) = ld.tabs.iter().position(|&id| id == target) else {
            return false;
        };
        ld.tabs.remove(idx);
        if ld.tabs.is_empty() {
            true
        } else {
            if idx < ld.active {
                ld.active -= 1;
            } else if idx == ld.active {
                ld.active = ld.active.min(ld.tabs.len() - 1);
            }
            false
        }
    };
    if emptied {
        if path.is_empty() {
            *tree = None;
        } else if let Some(root) = tree.as_mut() {
            root.detach_at_path(&path, toward);
            root.normalize();
        }
    }
    true
}

/// Swap the positions of two instances wherever they sit (including across tab
/// groups). Returns true only if both instances were found.
pub fn swap_instances(tree: &mut Option<PaneNode>, a: Uuid, b: Uuid) -> bool {
    if a == b {
        return false;
    }
    let Some(root) = tree.as_mut() else {
        return false;
    };
    let mut found_a = false;
    let mut found_b = false;
    swap_walk(root, a, b, &mut found_a, &mut found_b);
    found_a && found_b
}

fn swap_walk(node: &mut PaneNode, a: Uuid, b: Uuid, found_a: &mut bool, found_b: &mut bool) {
    match node {
        PaneNode::Leaf(ld) => {
            for id in ld.tabs.iter_mut() {
                if *id == a {
                    *id = b;
                    *found_a = true;
                } else if *id == b {
                    *id = a;
                    *found_b = true;
                }
            }
        }
        PaneNode::Split { children, .. } => {
            for child in children.iter_mut() {
                swap_walk(child, a, b, found_a, found_b);
            }
        }
    }
}

/// Give pane `id` the id `new`, which no pane in the layout has, and leave it in its place.
pub(crate) fn change_id(tree: &mut Option<PaneNode>, id: Uuid, new: Uuid) {
    if let Some(root) = tree {
        swap_walk(root, id, new, &mut false, &mut false);
    }
}

/// Swap two whole panes (the leaves holding `a` and `b`) in the layout — every
/// tab moves with its pane. The split structure is unchanged; only the two
/// leaves' contents trade places. Returns false if `a`/`b` share a pane or
/// either is absent. Use this for "drag a pane onto another to swap them".
pub fn swap_panes(tree: &mut Option<PaneNode>, a: Uuid, b: Uuid) -> bool {
    if a == b {
        return false;
    }
    let Some(root) = tree.as_mut() else {
        return false;
    };
    let (Some(pa), Some(pb)) = (root.find_path(a), root.find_path(b)) else {
        return false;
    };
    if pa == pb {
        return false; // same pane
    }
    let (Some(PaneNode::Leaf(mut da)), Some(PaneNode::Leaf(mut db))) = (
        root.get_at_path(&pa).cloned(),
        root.get_at_path(&pb).cloned(),
    ) else {
        return false;
    };
    // Split history belongs to places, not panes: each place keeps the record
    // of where its space came from, and a record naming either place now names
    // the pane that moved into it.
    std::mem::swap(&mut da.split_from, &mut db.split_from);
    let (ia, ib) = (da.pane_id, db.pane_id);
    if let Some(PaneNode::Leaf(slot)) = root.get_at_path_mut(&pa) {
        *slot = db;
    }
    if let Some(PaneNode::Leaf(slot)) = root.get_at_path_mut(&pb) {
        *slot = da;
    }
    root.for_each_split_origin(&mut |from| {
        if *from == Some(ia) {
            *from = Some(ib);
        } else if *from == Some(ib) {
            *from = Some(ia);
        }
    });
    true
}

/// Record the (pixel) sizes of the split identified by `key` (see
/// [`PaneNode::split_key`]) so the layout restores at those proportions.
/// Returns true if a matching split was found.
pub fn set_split_sizes(tree: &mut Option<PaneNode>, key: &str, sizes: &[f32]) -> bool {
    fn walk(node: &mut PaneNode, key: &str, sizes: &[f32]) -> bool {
        let this_key = node.split_key();
        match node {
            PaneNode::Leaf(..) => false,
            PaneNode::Split {
                sizes: node_sizes,
                children,
                ..
            } => {
                if this_key == key {
                    if sizes.len() == children.len() {
                        *node_sizes = sizes.to_vec();
                    }
                    return true;
                }
                children.iter_mut().any(|c| walk(c, key, sizes))
            }
        }
    }
    match tree {
        Some(root) => walk(root, key, sizes),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_peer_panes_keeps_tab_mates_together_and_the_active_tab() {
        let (a, b, c, d, e) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        // The peer has C as a tab beside A, and D and E in a pane of their own.
        let mut peer = Some(PaneNode::leaf(a));
        assert!(add_tab(&mut peer, a, c));
        assert!(split(&mut peer, a, SplitDirection::Vertical, d));
        assert!(add_tab(&mut peer, d, e));
        let peer = peer.unwrap();

        // Here A sits beside B, with A active in its group.
        let mut tree = Some(PaneNode::leaf(a));
        assert!(split(&mut tree, a, SplitDirection::Horizontal, b));
        place_peer_panes(&mut tree, &peer, &[c, d, e, a]);
        let root = tree.as_ref().unwrap();
        assert_eq!(root.tab_group(a), Some(&[a, c][..]));
        let Some(PaneNode::Leaf(ld)) = root.leaf_containing(a) else {
            panic!("A is in a leaf");
        };
        assert_eq!(ld.active_instance(), a);
        // D has no mate here, so it opens beside the last pane; E then joins it.
        assert_eq!(root.tab_group(d), Some(&[d, e][..]));
        assert_eq!(root.neighbor_of(d).map(|(id, ..)| id), Some(b));
        assert_eq!(root.collect_instances().len(), 5);

        // An empty layout takes the first as its only pane.
        let mut empty = None;
        place_peer_panes(&mut empty, &peer, &[d]);
        assert_eq!(empty.and_then(|t| t.first_instance()), Some(d));
    }

    #[test]
    fn a_kept_pane_leaves_no_trace_in_the_peers_layout() {
        let (a, b, c, kept) = (id(), id(), id(), id());
        let (across, down) = (SplitDirection::Horizontal, SplitDirection::Vertical);
        // A and B are tabs, and C is below them. The peer has B in front.
        let mut peer = Some(PaneNode::leaf(a));
        assert!(split(&mut peer, a, down, c));
        assert!(add_tab(&mut peer, a, b));
        let in_front = |tree: &Option<PaneNode>, id| {
            let leaf = tree.as_ref().unwrap().leaf_containing(id).unwrap();
            let (tabs, active) = leaf.tabs().unwrap();
            tabs[active]
        };
        let keep = |before: &Option<PaneNode>, peer: &Option<PaneNode>| {
            let mut tree = peer.clone();
            keep_pane(&mut tree, before.as_ref().unwrap(), kept);
            let mut shared = tree.clone();
            assert!(remove(&mut shared, kept), "it isn't there");
            assert_eq!(&shared, peer);
            tree
        };

        // It was a tab beside A, in front or not.
        let mut before = Some(PaneNode::leaf(a));
        assert!(add_tab(&mut before, a, kept));
        assert_eq!(in_front(&keep(&before, &peer), kept), kept);
        assert!(set_active_tab(&mut before, a));
        assert_eq!(in_front(&keep(&before, &peer), kept), b);

        // It had a place of its own, on the left of C.
        let mut before = Some(PaneNode::leaf(c));
        assert!(split_beside(&mut before, c, across, kept, true));
        let tree = keep(&before, &peer).unwrap();
        assert_eq!(tree.neighbor_of(kept), Some((c, across, true)));

        // Nothing that was near it is left, or nothing at all.
        let before = Some(PaneNode::leaf(kept));
        keep(&before, &peer);
        let mut tree = None;
        keep_pane(&mut tree, before.as_ref().unwrap(), kept);
        assert_eq!(tree, before);
    }

    #[test]
    fn leaf_containing_returns_the_whole_tab_group() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tree = Some(PaneNode::leaf(a));
        assert!(add_tab(&mut tree, a, b));
        assert!(split(&mut tree, a, SplitDirection::Horizontal, c));
        let root = tree.as_ref().unwrap();
        let tabs_of = |iid| {
            root.leaf_containing(iid)
                .and_then(|l| l.tabs())
                .map(|(t, _)| t.to_vec())
        };
        // Either tab of a group finds the same leaf, with every tab in it.
        assert_eq!(tabs_of(a), Some(vec![a, b]));
        assert_eq!(root.leaf_containing(b), root.leaf_containing(a));
        assert_eq!(tabs_of(c), Some(vec![c]));
        assert_eq!(tabs_of(Uuid::new_v4()), None);
    }

    #[test]
    fn shown_tabs_follow_focus_active_tabs_and_the_maximize() {
        // Left group [a, b] showing b; right group [c].
        let (a, b, c) = (id(), id(), id());
        let root = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![0.5, 0.5],
            children: vec![tabs_leaf(vec![a, b], 1), PaneNode::leaf(c)],
        };
        assert_eq!(root.shown_tabs(None, None), vec![b, c]);
        // Focusing a background tab shows it; focus elsewhere changes nothing here.
        assert_eq!(root.shown_tabs(Some(a), None), vec![a, c]);
        assert_eq!(root.shown_tabs(Some(c), None), vec![b, c]);
        assert_eq!(root.shown_tabs(Some(id()), None), vec![b, c]);
        // A maximize shows only its group, whichever of its tabs it names.
        assert_eq!(root.shown_tabs(None, Some(a)), vec![b]);
        assert_eq!(root.shown_tabs(Some(a), Some(b)), vec![a]);
        assert_eq!(root.shown_tabs(Some(a), Some(c)), vec![c]);
        // A maximize naming a pane that isn't here leaves the whole layout shown.
        assert_eq!(root.shown_tabs(None, Some(id())), vec![b, c]);
        // An out-of-range active index shows the last tab, as rendering does.
        assert_eq!(tabs_leaf(vec![a, b], 7).shown_tabs(None, None), vec![b]);
    }

    fn id() -> Uuid {
        Uuid::new_v4()
    }

    /// Build a multi-tab leaf for tests.
    fn tabs_leaf(tabs: Vec<Uuid>, active: usize) -> PaneNode {
        PaneNode::Leaf(LeafData {
            pane_id: id(),
            tabs,
            active,
            split_from: None,
        })
    }

    /// Tabs of the leaf holding `instance`, in order.
    fn leaf_tabs(tree: &Option<PaneNode>, instance: Uuid) -> Vec<Uuid> {
        let root = tree.as_ref().unwrap();
        let path = root.find_path(instance).unwrap();
        root.get_at_path(&path).unwrap().tabs().unwrap().0.to_vec()
    }

    #[test]
    fn last_instance_returns_rightmost_leaf() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        assert!(split(&mut tree, a, SplitDirection::Horizontal, b)); // [a | b]
        assert!(split(&mut tree, b, SplitDirection::Horizontal, c)); // [a | [b | c]]
        let root = tree.as_ref().unwrap();
        assert_eq!(root.first_instance(), Some(a));
        assert_eq!(root.last_instance(), Some(c));
    }

    // ---- move_into_split -------------------------------------------------

    #[test]
    fn move_into_split_pulls_tab_from_two_tab_leaf() {
        let (a, b) = (id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b], 0));
        // Pull b out to the right of a.
        assert!(move_into_split(
            &mut tree,
            b,
            a,
            SplitDirection::Horizontal,
            false
        ));
        match tree.as_ref().unwrap() {
            PaneNode::Split {
                direction,
                children,
                ..
            } => {
                assert_eq!(*direction, SplitDirection::Horizontal);
                assert_eq!(children.len(), 2);
                assert_eq!(children[0].tabs().unwrap().0.to_vec(), vec![a]);
                assert_eq!(children[1].tabs().unwrap().0.to_vec(), vec![b]);
            }
            _ => panic!("expected a split"),
        }
    }

    #[test]
    fn move_into_split_from_three_tab_leaf_keeps_group() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 0));
        // Pull c out above a (Vertical, before).
        assert!(move_into_split(
            &mut tree,
            c,
            a,
            SplitDirection::Vertical,
            true
        ));
        let root = tree.as_ref().unwrap();
        assert_ne!(root.find_path(a), root.find_path(c));
        // a and b stay together; c is on its own.
        assert_eq!(leaf_tabs(&tree, a), vec![a, b]);
        assert_eq!(leaf_tabs(&tree, c), vec![c]);
    }

    #[test]
    fn move_into_split_from_other_pane() {
        let (a, b) = (id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        // Pull a (its own pane) to the left of b.
        assert!(move_into_split(
            &mut tree,
            a,
            b,
            SplitDirection::Horizontal,
            true
        ));
        let root = tree.as_ref().unwrap();
        assert_eq!(root.collect_instances(), vec![a, b]);
        assert_ne!(root.find_path(a), root.find_path(b));
    }

    #[test]
    fn move_into_split_same_instance_noop() {
        let a = id();
        let mut tree = Some(PaneNode::leaf(a));
        assert!(!move_into_split(
            &mut tree,
            a,
            a,
            SplitDirection::Horizontal,
            false
        ));
        assert_eq!(tree, Some(PaneNode::leaf(a)));
    }

    #[test]
    fn move_into_split_first_tab_onto_own_pane() {
        // Dragging a pane's first tab out onto its own pane's edge: the drop
        // anchor is `tabs[0]` (== the dragged tab), which used to bail via the
        // `dragged == target` guard. It should split the tab out beside its
        // siblings instead.
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 0));
        assert!(move_into_split(
            &mut tree,
            a,
            a, // anchor = tabs[0] = the dragged tab
            SplitDirection::Horizontal,
            false
        ));
        assert_eq!(leaf_tabs(&tree, b), vec![b, c]);
        assert_eq!(leaf_tabs(&tree, a), vec![a]);
        let root = tree.as_ref().unwrap();
        assert_ne!(root.find_path(a), root.find_path(b));
    }

    #[test]
    fn move_into_split_path_revalidation_three_pane() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        split(&mut tree, b, SplitDirection::Horizontal, c);
        // Tree: [a | b | c]. Pull a to the left of c.
        assert!(move_into_split(
            &mut tree,
            a,
            c,
            SplitDirection::Horizontal,
            true
        ));
        let root = tree.as_ref().unwrap();
        // remove(a) → [b | c]; wrap c with a-before → normalize → [b, a, c].
        assert_eq!(root.collect_instances(), vec![b, a, c]);
        assert_ne!(root.find_path(a), root.find_path(c));
    }

    // ---- move_pane_beside ------------------------------------------------

    #[test]
    fn move_pane_beside_relocates_pane() {
        let (a, b) = (id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        // Move pane(a) to the right of pane(b).
        assert!(move_pane_beside(
            &mut tree,
            a,
            b,
            SplitDirection::Horizontal,
            false
        ));
        assert_eq!(tree.as_ref().unwrap().collect_instances(), vec![b, a]);
    }

    #[test]
    fn move_pane_beside_preserves_tabs_and_active() {
        let (a, b, c, d) = (id(), id(), id(), id());
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0],
            children: vec![tabs_leaf(vec![a, b, c], 2), PaneNode::leaf(d)],
        });
        // Move the abc pane (anchor a) below d.
        assert!(move_pane_beside(
            &mut tree,
            a,
            d,
            SplitDirection::Vertical,
            false
        ));
        let root = tree.as_ref().unwrap();
        let path = root.find_path(a).unwrap();
        match root.get_at_path(&path).unwrap() {
            PaneNode::Leaf(ld) => {
                assert_eq!(ld.tabs, vec![a, b, c]);
                assert_eq!(ld.active, 2);
            }
            _ => panic!("expected a leaf"),
        }
    }

    #[test]
    fn move_pane_beside_same_pane_noop() {
        let (a, b) = (id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b], 0));
        assert!(!move_pane_beside(
            &mut tree,
            a,
            b,
            SplitDirection::Horizontal,
            false
        ));
    }

    #[test]
    fn move_pane_beside_missing_is_noop() {
        let (a, b) = (id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        assert!(!move_pane_beside(
            &mut tree,
            id(),
            b,
            SplitDirection::Horizontal,
            false
        ));
        assert!(!move_pane_beside(
            &mut tree,
            a,
            id(),
            SplitDirection::Horizontal,
            false
        ));
    }

    #[test]
    fn move_pane_beside_already_adjacent_is_noop() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![200.0, 300.0, 500.0],
            children: vec![PaneNode::leaf(a), PaneNode::leaf(b), PaneNode::leaf(c)],
        });
        let before_key = tree.as_ref().unwrap().split_key();

        assert!(!move_pane_beside(
            &mut tree,
            b,
            c,
            SplitDirection::Horizontal,
            true
        ));
        assert_eq!(tree.as_ref().unwrap().collect_instances(), vec![a, b, c]);
        assert_eq!(tree.as_ref().unwrap().split_key(), before_key);
        let Some(PaneNode::Split { sizes, .. }) = tree.as_ref() else {
            panic!("expected the original three columns");
        };
        assert_eq!(sizes, &[200.0, 300.0, 500.0]);
    }

    #[test]
    fn move_pane_beside_first_to_right_of_last() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        split(&mut tree, b, SplitDirection::Horizontal, c);
        // Move pane(a) to the right of c.
        assert!(move_pane_beside(
            &mut tree,
            a,
            c,
            SplitDirection::Horizontal,
            false
        ));
        assert_eq!(tree.as_ref().unwrap().collect_instances(), vec![b, c, a]);
    }

    #[test]
    fn neighbor_of_finds_adjacent_pane_and_direction() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        assert!(split(&mut tree, a, SplitDirection::Horizontal, b));
        assert!(split(&mut tree, b, SplitDirection::Horizontal, c));
        let root = tree.as_ref().unwrap();
        // c's previous sibling is b (c sat after b → before=false).
        assert_eq!(
            root.neighbor_of(c),
            Some((b, SplitDirection::Horizontal, false))
        );
        // a is first; its neighbor is the next sibling and a sat before it.
        let (_, _, a_before) = root.neighbor_of(a).expect("a has a neighbor");
        assert!(a_before);
        // Unknown instance has no neighbor.
        assert_eq!(root.neighbor_of(id()), None);
    }

    #[test]
    fn split_beside_inserts_on_the_requested_side() {
        let (a, b) = (id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        assert!(split_beside(
            &mut tree,
            a,
            SplitDirection::Horizontal,
            b,
            true
        ));
        // b inserted before a.
        assert_eq!(tree.as_ref().unwrap().collect_instances(), vec![b, a]);
    }

    #[test]
    fn set_split_sizes_records_sizes_by_key() {
        let (a, b) = (id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        assert!(split(&mut tree, a, SplitDirection::Horizontal, b));
        let key = tree.as_ref().unwrap().split_key();
        assert!(set_split_sizes(&mut tree, &key, &[700.0, 300.0]));
        if let Some(PaneNode::Split { sizes, .. }) = &tree {
            assert_eq!(sizes, &vec![700.0, 300.0]);
        } else {
            panic!("expected a split");
        }
        // Unknown key + wrong-length sizes are no-ops.
        assert!(!set_split_sizes(&mut tree, "nope", &[1.0, 1.0]));
    }

    #[test]
    fn split_key_changes_when_flat_instance_order_keeps_new_leaf_boundaries() {
        let (a, b, c) = (id(), id(), id());
        let separate = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0, 1.0],
            children: vec![PaneNode::leaf(a), PaneNode::leaf(b), PaneNode::leaf(c)],
        };
        let grouped = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![2.0, 1.0],
            children: vec![tabs_leaf(vec![a, b], 0), PaneNode::leaf(c)],
        };

        assert_eq!(separate.collect_instances(), grouped.collect_instances());
        assert_ne!(separate.split_key(), grouped.split_key());
    }

    #[test]
    fn split_key_stays_stable_across_tab_membership_and_order_changes() {
        let (left, right, added) = (id(), id(), id());
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![900.0, 300.0],
            children: vec![PaneNode::leaf(left), PaneNode::leaf(right)],
        });
        let before = tree.as_ref().unwrap().split_key();

        assert!(add_tab(&mut tree, right, added));
        assert_eq!(tree.as_ref().unwrap().split_key(), before);

        assert!(set_tab_order(&mut tree, added, &[added, right]));
        assert_eq!(tree.as_ref().unwrap().split_key(), before);

        assert!(remove(&mut tree, right));
        assert_eq!(tree.as_ref().unwrap().split_key(), before);
    }

    #[test]
    fn split_key_changes_when_panes_relocate_with_the_same_shape() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![200.0, 300.0, 500.0],
            children: vec![PaneNode::leaf(a), PaneNode::leaf(b), PaneNode::leaf(c)],
        });
        let before = tree.as_ref().unwrap().split_key();

        assert!(move_pane_beside(
            &mut tree,
            a,
            c,
            SplitDirection::Horizontal,
            false,
        ));
        assert_ne!(tree.as_ref().unwrap().split_key(), before);
        let Some(PaneNode::Split {
            sizes, children, ..
        }) = tree.as_ref()
        else {
            panic!("expected the three relocated columns");
        };
        // `a`'s 200 goes to its neighbour `b`; `a` then takes half of `c`'s 500.
        assert_eq!(sizes, &[500.0, 250.0, 250.0]);
        assert_eq!(
            children
                .iter()
                .flat_map(PaneNode::collect_instances)
                .collect::<Vec<_>>(),
            [b, c, a]
        );
    }

    #[test]
    fn swap_instances_swaps_two_leaves() {
        let (a, b) = (id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        assert!(split(&mut tree, a, SplitDirection::Horizontal, b));
        assert_eq!(tree.as_ref().unwrap().collect_instances(), vec![a, b]);
        assert!(swap_instances(&mut tree, a, b));
        assert_eq!(tree.as_ref().unwrap().collect_instances(), vec![b, a]);
        assert!(!swap_instances(&mut tree, a, id()));
    }

    #[test]
    fn split_a_leaf_creates_a_two_child_split() {
        let a = id();
        let b = id();
        let mut tree = Some(PaneNode::leaf(a));
        assert!(split(&mut tree, a, SplitDirection::Horizontal, b));
        match tree.unwrap() {
            PaneNode::Split {
                direction,
                children,
                sizes,
            } => {
                assert_eq!(direction, SplitDirection::Horizontal);
                assert_eq!(children.len(), 2);
                assert_eq!(sizes.len(), 2);
            }
            _ => panic!("expected split"),
        }
    }

    #[test]
    fn same_direction_splits_flatten_to_n_way() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        split(&mut tree, b, SplitDirection::Horizontal, c);
        let root = tree.unwrap();
        assert_eq!(root.collect_instances(), vec![a, b, c]);
        match root {
            PaneNode::Split {
                children, sizes, ..
            } => {
                assert_eq!(children.len(), 3, "should flatten into one 3-way split");
                assert_eq!(sizes.len(), 3);
            }
            _ => panic!("expected split"),
        }
    }

    #[test]
    fn cross_direction_splits_nest() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        split(&mut tree, b, SplitDirection::Vertical, c);
        let root = tree.unwrap();
        match root {
            PaneNode::Split {
                direction: SplitDirection::Horizontal,
                children,
                ..
            } => {
                assert_eq!(children.len(), 2);
                assert!(matches!(
                    &children[1],
                    PaneNode::Split {
                        direction: SplitDirection::Vertical,
                        ..
                    }
                ));
            }
            _ => panic!("expected nested split"),
        }
    }

    #[test]
    fn remove_collapses_two_child_split() {
        let (a, b) = (id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        assert!(remove(&mut tree, a));
        assert_eq!(tree, Some(PaneNode::leaf(b)));
    }

    #[test]
    fn remove_last_pane_empties_tree() {
        let a = id();
        let mut tree = Some(PaneNode::leaf(a));
        assert!(remove(&mut tree, a));
        assert_eq!(tree, None);
    }

    #[test]
    fn remove_middle_of_three_keeps_two() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        split(&mut tree, b, SplitDirection::Horizontal, c);
        assert!(remove(&mut tree, b));
        let root = tree.unwrap();
        assert_eq!(root.collect_instances(), vec![a, c]);
    }

    #[test]
    fn remove_absent_is_noop() {
        let a = id();
        let mut tree = Some(PaneNode::leaf(a));
        assert!(!remove(&mut tree, id()));
        assert_eq!(tree, Some(PaneNode::leaf(a)));
    }

    #[test]
    fn find_path_and_get() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        split(&mut tree, b, SplitDirection::Vertical, c);
        let root = tree.unwrap();
        let path = root.find_path(c).unwrap();
        assert_eq!(root.get_at_path(&path), Some(&PaneNode::leaf(c)));
    }

    #[test]
    fn serde_round_trip() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        split(&mut tree, b, SplitDirection::Vertical, c);
        let json = serde_json::to_string(&tree).unwrap();
        let back: Option<PaneNode> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, tree);
    }

    // ---- tabs: serde backward/forward compatibility ----

    #[test]
    fn legacy_leaf_deserializes() {
        let u = Uuid::new_v4();
        let json = format!(r#"{{"kind":"leaf","instance":"{u}"}}"#);
        let node: PaneNode = serde_json::from_str(&json).unwrap();
        assert_eq!(
            node,
            PaneNode::Leaf(LeafData {
                pane_id: id(),
                tabs: vec![u],
                active: 0,
                split_from: None,
            })
        );
    }

    #[test]
    fn legacy_split_of_leaves_deserializes() {
        let (a, b) = (id(), id());
        let json = format!(
            r#"{{"kind":"split","direction":"horizontal","sizes":[1.0,1.0],
                 "children":[
                   {{"kind":"leaf","instance":"{a}"}},
                   {{"kind":"leaf","instance":"{b}"}}]}}"#
        );
        let node: PaneNode = serde_json::from_str(&json).unwrap();
        assert_eq!(node.collect_instances(), vec![a, b]);
    }

    #[test]
    fn new_leaf_round_trips_with_multiple_tabs() {
        let (a, b) = (id(), id());
        let node = tabs_leaf(vec![a, b], 1);
        let PaneNode::Leaf(before_leaf) = &node else {
            unreachable!();
        };
        let json = serde_json::to_string(&node).unwrap();
        assert!(json.contains("\"tabs\""));
        assert!(json.contains("\"pane_id\""));
        let back: PaneNode = serde_json::from_str(&json).unwrap();
        assert_eq!(back, node);
        let PaneNode::Leaf(after_leaf) = back else {
            unreachable!();
        };
        assert_eq!(after_leaf.pane_id, before_leaf.pane_id);
    }

    #[test]
    fn new_leaf_active_defaults_to_zero() {
        let u = Uuid::new_v4();
        let json = format!(r#"{{"kind":"leaf","tabs":["{u}"]}}"#);
        let node: PaneNode = serde_json::from_str(&json).unwrap();
        assert_eq!(node, tabs_leaf(vec![u], 0));
    }

    #[test]
    fn out_of_range_active_is_clamped() {
        let u = Uuid::new_v4();
        let json = format!(r#"{{"kind":"leaf","tabs":["{u}"],"active":5}}"#);
        let node: PaneNode = serde_json::from_str(&json).unwrap();
        assert_eq!(node, tabs_leaf(vec![u], 0));
    }

    #[test]
    fn leaf_empty_tabs_is_error() {
        assert!(serde_json::from_str::<PaneNode>(r#"{"kind":"leaf","tabs":[]}"#).is_err());
    }

    #[test]
    fn leaf_missing_fields_is_error() {
        assert!(serde_json::from_str::<PaneNode>(r#"{"kind":"leaf"}"#).is_err());
    }

    // ---- tabs: mutation ----

    #[test]
    fn add_tab_appends_and_activates() {
        let (a, b) = (id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        assert!(add_tab(&mut tree, a, b));
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[a, b][..], 1)));
        assert_eq!(tree.as_ref().unwrap().collect_instances(), vec![a, b]);
    }

    #[test]
    fn add_tab_target_not_found_is_false() {
        let a = id();
        let mut tree = Some(PaneNode::leaf(a));
        assert!(!add_tab(&mut tree, id(), id()));
    }

    #[test]
    fn add_tab_into_a_pane_of_a_split() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        assert!(add_tab(&mut tree, b, c));
        // b's leaf now holds [b, c]; a's leaf untouched.
        let root = tree.as_ref().unwrap();
        let path = root.find_path(c).unwrap();
        assert_eq!(
            root.get_at_path(&path).unwrap().tabs(),
            Some((&[b, c][..], 1))
        );
        assert_eq!(root.collect_instances(), vec![a, b, c]);
    }

    #[test]
    fn add_tab_duplicate_is_noop() {
        let a = id();
        let mut tree = Some(PaneNode::leaf(a));
        assert!(!add_tab(&mut tree, a, a));
    }

    #[test]
    fn set_active_tab_updates_index() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 0));
        assert!(set_active_tab(&mut tree, b));
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[a, b, c][..], 1)));
        assert!(!set_active_tab(&mut tree, id()));
    }

    #[test]
    fn remove_tab_keeps_group() {
        let (a, b) = (id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b], 0));
        assert!(remove(&mut tree, a));
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[b][..], 0)));
    }

    #[test]
    fn remove_active_tab_clamps_active() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 2));
        assert!(remove(&mut tree, c));
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[a, b][..], 1)));
    }

    #[test]
    fn remove_middle_tab_shifts_active_down() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 2));
        assert!(remove(&mut tree, b));
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[a, c][..], 1)));
    }

    #[test]
    fn remove_last_tab_collapses_pane() {
        let (a, b, c) = (id(), id(), id());
        // split: [ leaf(a,b) | leaf(c) ]
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0],
            children: vec![tabs_leaf(vec![a, b], 0), PaneNode::leaf(c)],
        });
        assert!(remove(&mut tree, a));
        assert!(remove(&mut tree, b)); // empties the first leaf
        assert_eq!(tree, Some(PaneNode::leaf(c)));
    }

    #[test]
    fn surviving_active_after_remove_picks_neighbor() {
        let (a, b, c) = (id(), id(), id());
        let root = tabs_leaf(vec![a, b, c], 1); // active = b
        assert_eq!(root.surviving_active_after_remove(b), Some(c));
        // Sole tab → leaf would vanish.
        assert_eq!(PaneNode::leaf(a).surviving_active_after_remove(a), None);
    }

    #[test]
    fn move_into_tabs_merges_two_panes() {
        let (a, b) = (id(), id());
        let mut tree = Some(PaneNode::leaf(a));
        split(&mut tree, a, SplitDirection::Horizontal, b);
        assert!(move_into_tabs(&mut tree, a, b));
        // Collapsed to a single tabbed leaf [b, a] with a active.
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[b, a][..], 1)));
    }

    #[test]
    fn move_into_tabs_from_multi_tab_source() {
        let (a, b, c) = (id(), id(), id());
        // [ leaf(a,b) | leaf(c) ]
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0],
            children: vec![tabs_leaf(vec![a, b], 1), PaneNode::leaf(c)],
        });
        assert!(move_into_tabs(&mut tree, b, c));
        let root = tree.as_ref().unwrap();
        // Source keeps [a] (active fixed to 0); target becomes [c, b].
        let pa = root.find_path(a).unwrap();
        assert_eq!(root.get_at_path(&pa).unwrap().tabs(), Some((&[a][..], 0)));
        let pc = root.find_path(c).unwrap();
        assert_eq!(
            root.get_at_path(&pc).unwrap().tabs(),
            Some((&[c, b][..], 1))
        );
    }

    #[test]
    fn move_into_tabs_no_ops() {
        let (a, b) = (id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b], 0));
        assert!(!move_into_tabs(&mut tree, a, a)); // same instance
        assert!(!move_into_tabs(&mut tree, a, b)); // already same pane
        assert!(!move_into_tabs(&mut tree, a, id())); // target missing
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[a, b][..], 0)));
    }

    #[test]
    fn collect_instances_yields_all_tabs() {
        let (a, b, c) = (id(), id(), id());
        let node = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0],
            children: vec![tabs_leaf(vec![a, b], 0), PaneNode::leaf(c)],
        };
        assert_eq!(node.collect_instances(), vec![a, b, c]);
    }

    #[test]
    fn swap_within_same_group() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 0));
        assert!(swap_instances(&mut tree, a, c));
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[c, b, a][..], 0)));
    }

    #[test]
    fn swap_panes_trades_whole_groups() {
        let (a, b, c, d) = (id(), id(), id(), id());
        // split: [ leaf(a,b) active=1 | leaf(c,d) active=0 ]
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0],
            children: vec![tabs_leaf(vec![a, b], 1), tabs_leaf(vec![c, d], 0)],
        });
        // Drag pane A (by tab a) onto pane B (by tab c): the groups trade places.
        assert!(swap_panes(&mut tree, a, c));
        if let Some(PaneNode::Split { children, .. }) = &tree {
            assert_eq!(children[0].tabs(), Some((&[c, d][..], 0)));
            assert_eq!(children[1].tabs(), Some((&[a, b][..], 1)));
        } else {
            panic!("expected split");
        }
        // Same-pane / missing are no-ops.
        assert!(!swap_panes(&mut tree, a, b));
        assert!(!swap_panes(&mut tree, a, id()));
    }

    // ---- add_tab_at ----

    #[test]
    fn add_tab_at_prepend_middle_append() {
        let (a, b, c, d) = (id(), id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 0));
        assert!(add_tab_at(&mut tree, a, d, 1)); // middle
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[a, d, b, c][..], 1)));
        let e = id();
        assert!(add_tab_at(&mut tree, a, e, 0)); // prepend
        assert_eq!(
            tree.as_ref().unwrap().tabs(),
            Some((&[e, a, d, b, c][..], 0))
        );
        let f = id();
        assert!(add_tab_at(&mut tree, a, f, usize::MAX)); // clamp → append
        assert_eq!(tree.as_ref().unwrap().tabs().unwrap().1, 5);
    }

    #[test]
    fn add_tab_at_rejects_duplicate_and_missing() {
        let (a, b) = (id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b], 0));
        assert!(!add_tab_at(&mut tree, a, b, 0)); // b already present
        assert!(!add_tab_at(&mut tree, id(), id(), 0)); // target missing
    }

    #[test]
    fn add_tab_appends_via_wrapper() {
        let a = id();
        let b = id();
        let mut tree = Some(PaneNode::leaf(a));
        assert!(add_tab(&mut tree, a, b));
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[a, b][..], 1)));
    }

    // ---- move_tab_to: same-leaf reorder ----

    #[test]
    fn move_tab_to_same_leaf_forward() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 0));
        assert!(move_tab_to(&mut tree, a, a, 2));
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[b, c, a][..], 2)));
    }

    #[test]
    fn move_tab_to_same_leaf_backward() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 2));
        assert!(move_tab_to(&mut tree, c, c, 0));
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[c, a, b][..], 0)));
    }

    #[test]
    fn move_tab_to_same_leaf_noop() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 1));
        assert!(!move_tab_to(&mut tree, b, b, 1)); // same slot
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[a, b, c][..], 1)));
    }

    // ---- move_tab_to_gap ----

    #[test]
    fn a_tab_lands_in_the_gap_it_was_dropped_on() {
        let (a, b, c, d) = (id(), id(), id(), id());
        for (dragged, gap, expected) in [
            // To the right.
            (a, 2, [b, a, c, d]),
            (a, 3, [b, c, a, d]),
            (b, 4, [a, c, d, b]),
            // To the left.
            (c, 1, [a, c, b, d]),
            (d, 0, [d, a, b, c]),
            // Either side of itself.
            (b, 1, [a, b, c, d]),
            (b, 2, [a, b, c, d]),
        ] {
            let mut tree = Some(tabs_leaf(vec![a, b, c, d], 0));
            let moved = move_tab_to_gap(&mut tree, dragged, a, gap);
            assert_eq!(tree.unwrap().collect_instances(), expected, "gap {gap}");
            assert_eq!(moved, expected != [a, b, c, d]);
        }
        // In another pane every gap is still where it was.
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0],
            children: vec![PaneNode::leaf(a), tabs_leaf(vec![b, c, d], 0)],
        });
        assert!(move_tab_to_gap(&mut tree, a, b, 2));
        assert_eq!(tree.unwrap().collect_instances(), [b, c, a, d]);
    }

    // ---- move_tab_to: cross-leaf precise insert ----

    #[test]
    fn move_tab_to_cross_leaf_at_index() {
        let (a, b, c, d) = (id(), id(), id(), id());
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0],
            children: vec![PaneNode::leaf(a), tabs_leaf(vec![b, c, d], 0)],
        });
        assert!(move_tab_to(&mut tree, a, b, 2));
        // left pane collapsed; a inserted at index 2 of [b, c, d] → [b, c, a, d]
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[b, c, a, d][..], 2)));
    }

    #[test]
    fn move_tab_to_transfers_vanishing_source_width_to_destination() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![200.0, 300.0, 500.0],
            children: vec![PaneNode::leaf(a), PaneNode::leaf(b), PaneNode::leaf(c)],
        });

        assert!(move_tab_to(&mut tree, a, b, usize::MAX));

        let Some(PaneNode::Split {
            sizes, children, ..
        }) = tree.as_ref()
        else {
            panic!("expected the two remaining columns");
        };
        assert_eq!(sizes, &[500.0, 500.0]);
        assert_eq!(children[0].tabs(), Some((&[b, a][..], 1)));
        assert_eq!(children[1].tabs(), Some((&[c][..], 0)));
    }

    #[test]
    fn move_tab_to_keeps_sizes_when_source_leaf_survives() {
        let (a, b, c, d) = (id(), id(), id(), id());
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![200.0, 300.0, 500.0],
            children: vec![
                tabs_leaf(vec![a, d], 0),
                PaneNode::leaf(b),
                PaneNode::leaf(c),
            ],
        });

        assert!(move_tab_to(&mut tree, a, b, usize::MAX));

        let Some(PaneNode::Split { sizes, .. }) = tree.as_ref() else {
            panic!("expected all three columns to remain");
        };
        assert_eq!(sizes, &[200.0, 300.0, 500.0]);
    }

    #[test]
    fn move_tab_to_transfers_width_to_adjacent_nested_destination_column() {
        let (a, b, c, d) = (id(), id(), id(), id());
        let destination = PaneNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![1.0, 1.0],
            children: vec![PaneNode::leaf(b), PaneNode::leaf(c)],
        };
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![200.0, 300.0, 500.0],
            children: vec![PaneNode::leaf(a), destination, PaneNode::leaf(d)],
        });

        assert!(move_tab_to(&mut tree, a, b, usize::MAX));

        let Some(PaneNode::Split {
            sizes, children, ..
        }) = tree.as_ref()
        else {
            panic!("expected the two remaining columns");
        };
        assert_eq!(sizes, &[500.0, 500.0]);
        assert_eq!(
            children[0].get_at_path(&[0]).unwrap().tabs(),
            Some((&[b, a][..], 1))
        );
    }

    #[test]
    fn move_tab_to_transfers_width_from_right_into_nested_destination_column() {
        let (a, b, c, d) = (id(), id(), id(), id());
        let destination = PaneNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![1.0, 1.0],
            children: vec![PaneNode::leaf(b), PaneNode::leaf(c)],
        };
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![500.0, 300.0, 200.0],
            children: vec![PaneNode::leaf(d), destination, PaneNode::leaf(a)],
        });

        assert!(move_tab_to(&mut tree, a, c, usize::MAX));

        let Some(PaneNode::Split {
            sizes, children, ..
        }) = tree.as_ref()
        else {
            panic!("expected the two remaining columns");
        };
        assert_eq!(sizes, &[500.0, 500.0]);
        assert_eq!(
            children[1].get_at_path(&[1]).unwrap().tabs(),
            Some((&[c, a][..], 1))
        );
    }

    #[test]
    fn move_tab_to_cross_leaf_keeps_source_when_multi() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0],
            children: vec![tabs_leaf(vec![a, b], 0), PaneNode::leaf(c)],
        });
        assert!(move_tab_to(&mut tree, a, c, 0));
        let root = tree.as_ref().unwrap();
        let pb = root.find_path(b).unwrap();
        assert_eq!(root.get_at_path(&pb).unwrap().tabs(), Some((&[b][..], 0)));
        let pc = root.find_path(c).unwrap();
        assert_eq!(
            root.get_at_path(&pc).unwrap().tabs(),
            Some((&[a, c][..], 0))
        );
    }

    #[test]
    fn move_tab_to_not_found() {
        let a = id();
        let mut tree = Some(PaneNode::leaf(a));
        assert!(!move_tab_to(&mut tree, id(), a, 0));
        assert!(!move_tab_to(&mut tree, a, id(), 0));
    }

    // ---- set_tab_order ----

    #[test]
    fn set_tab_order_permutes_and_keeps_active() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 1)); // b active
        assert!(set_tab_order(&mut tree, a, &[c, a, b]));
        assert_eq!(tree.as_ref().unwrap().tabs(), Some((&[c, a, b][..], 2)));
    }

    #[test]
    fn set_tab_order_rejects_non_permutation() {
        let (a, b, c) = (id(), id(), id());
        let mut tree = Some(tabs_leaf(vec![a, b, c], 0));
        assert!(!set_tab_order(&mut tree, a, &[a, b])); // wrong count
        assert!(!set_tab_order(&mut tree, a, &[a, b, id()])); // wrong member
        assert!(!set_tab_order(&mut tree, id(), &[a, b, c])); // anchor missing
    }

    fn vsplit(a: PaneNode, b: PaneNode) -> PaneNode {
        PaneNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![1.0, 1.0],
            children: vec![a, b],
        }
    }
    fn hsplit(a: PaneNode, b: PaneNode) -> PaneNode {
        PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1.0, 1.0],
            children: vec![a, b],
        }
    }

    // ---- min_width -------------------------------------------------------

    /// What the pane area must be at least as wide as: side-by-side panes add up,
    /// stacked ones don't. This is what decides whether a layout fits the window
    /// at all — and so whether the pane area has to scroll to reach the last pane.
    #[test]
    fn min_width_adds_across_a_row_and_shares_down_a_column() {
        // One pane needs one pane's width, however many tabs it holds.
        assert_eq!(PaneNode::leaf(id()).min_width(340.0), 340.0);
        assert_eq!(tabs_leaf(vec![id(), id(), id()], 0).min_width(340.0), 340.0);

        // [a | b] — side by side, so the widths add.
        let row = hsplit(PaneNode::leaf(id()), PaneNode::leaf(id()));
        assert_eq!(row.min_width(340.0), 680.0);

        // [a / b] — stacked, so they share the width.
        let column = vsplit(PaneNode::leaf(id()), PaneNode::leaf(id()));
        assert_eq!(column.min_width(340.0), 340.0);

        // A column of panes inside a row counts once, not once per pane: the
        // widest child governs a column. [a | [b / c]] → 2 panes wide, not 3.
        let nested = hsplit(
            PaneNode::leaf(id()),
            vsplit(PaneNode::leaf(id()), PaneNode::leaf(id())),
        );
        assert_eq!(nested.min_width(340.0), 680.0);

        // …and a row nested in a column still adds: [[a | b] / c] → 2 wide.
        let row_in_column = vsplit(
            hsplit(PaneNode::leaf(id()), PaneNode::leaf(id())),
            PaneNode::leaf(id()),
        );
        assert_eq!(row_in_column.min_width(340.0), 680.0);
    }

    /// The case that sent the last pane off the edge of the screen: a layout built
    /// on a large monitor (or pulled from a remote host that had one) needs more
    /// width than a laptop has, so the pane area must scroll rather than lay the
    /// overflow out past the window edge where it can't be seen or reached.
    #[test]
    fn min_width_exceeds_a_small_display_for_a_wide_layout() {
        let mut tree = Some(PaneNode::leaf(id()));
        let mut last = tree.as_ref().unwrap().last_instance().unwrap();
        for _ in 0..4 {
            let next = id();
            assert!(split(&mut tree, last, SplitDirection::Horizontal, next));
            last = next;
        }
        // 5 panes side by side: more than a 1440px laptop can show, less than a
        // large monitor — exactly the layout that has to scroll on the laptop.
        let needed = tree.as_ref().unwrap().min_width(340.0);
        assert_eq!(needed, 1700.0);
        assert!(needed > 1440.0, "must scroll on a laptop");
        assert!(needed < 2560.0, "fits the monitor it was built on");
    }

    #[test]
    fn focus_direction_horizontal_split() {
        let (l, r) = (id(), id());
        let tree = hsplit(PaneNode::leaf(l), PaneNode::leaf(r));
        assert_eq!(focus_in_direction(&tree, l, FocusDir::Right), Some(r));
        assert_eq!(focus_in_direction(&tree, r, FocusDir::Left), Some(l));
        assert_eq!(focus_in_direction(&tree, l, FocusDir::Up), None);
        assert_eq!(focus_in_direction(&tree, l, FocusDir::Down), None);
    }

    #[test]
    fn focus_direction_grid_2x2() {
        // Horizontal split of two vertical columns → a 2x2 grid (tl/bl | tr/br).
        let (tl, bl, tr, br) = (id(), id(), id(), id());
        let tree = hsplit(
            vsplit(PaneNode::leaf(tl), PaneNode::leaf(bl)),
            vsplit(PaneNode::leaf(tr), PaneNode::leaf(br)),
        );
        assert_eq!(focus_in_direction(&tree, tl, FocusDir::Right), Some(tr));
        assert_eq!(focus_in_direction(&tree, tl, FocusDir::Down), Some(bl));
        assert_eq!(focus_in_direction(&tree, br, FocusDir::Left), Some(bl));
        assert_eq!(focus_in_direction(&tree, br, FocusDir::Up), Some(tr));
        assert_eq!(focus_in_direction(&tree, tr, FocusDir::Left), Some(tl));
    }

    #[test]
    fn focus_direction_single_leaf_is_none() {
        let a = id();
        let tree = PaneNode::leaf(a);
        assert_eq!(focus_in_direction(&tree, a, FocusDir::Left), None);
    }

    #[test]
    fn focus_direction_targets_neighbor_active_tab() {
        // The right pane is a multi-tab leaf; focusing into it returns its ACTIVE tab.
        let l = id();
        let (r0, r1) = (id(), id());
        let tree = hsplit(PaneNode::leaf(l), tabs_leaf(vec![r0, r1], 1));
        assert_eq!(focus_in_direction(&tree, l, FocusDir::Right), Some(r1));
    }

    // ---- split geometry: a pane that leaves gives its space back ----------
    //
    // Sizes are relative weights, so a row of [1000, 500, 500] renders at those
    // pixels in a 2000px window. Every expected value below is worked out by hand
    // from that: a split halves the target's weight, and a departing pane's weight
    // goes to the pane it was split from.

    /// A horizontal row of single-tab columns with these sizes.
    fn row(sizes: &[f32]) -> (Option<PaneNode>, Vec<Uuid>) {
        let ids: Vec<Uuid> = sizes.iter().map(|_| id()).collect();
        let tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: sizes.to_vec(),
            children: ids.iter().map(|&i| PaneNode::leaf(i)).collect(),
        });
        (tree, ids)
    }

    fn root_sizes(tree: &Option<PaneNode>) -> Vec<f32> {
        match tree {
            Some(PaneNode::Split { sizes, .. }) => sizes.clone(),
            other => panic!("expected a split at the root, got {other:?}"),
        }
    }

    #[test]
    fn closing_a_split_pane_gives_its_width_back_to_the_pane_it_split_from() {
        let (mut tree, ids) = row(&[1000.0, 500.0, 500.0]);
        let new = id();
        assert!(split(&mut tree, ids[2], SplitDirection::Horizontal, new));
        assert_eq!(root_sizes(&tree), [1000.0, 500.0, 250.0, 250.0]);
        assert!(remove(&mut tree, new));
        assert_eq!(root_sizes(&tree), [1000.0, 500.0, 500.0]);
    }

    #[test]
    fn a_pane_split_off_before_its_origin_gives_its_width_back_rightward() {
        let (mut tree, ids) = row(&[1000.0, 500.0, 500.0]);
        let new = id();
        assert!(split_beside(
            &mut tree,
            ids[1],
            SplitDirection::Horizontal,
            new,
            true
        ));
        assert_eq!(root_sizes(&tree), [1000.0, 250.0, 250.0, 500.0]);
        assert!(remove(&mut tree, new));
        assert_eq!(root_sizes(&tree), [1000.0, 500.0, 500.0]);
    }

    #[test]
    fn closing_the_last_tab_of_a_split_off_pane_gives_its_width_back() {
        let (mut tree, ids) = row(&[1000.0, 500.0, 500.0]);
        let (new, tab) = (id(), id());
        assert!(split(&mut tree, ids[2], SplitDirection::Horizontal, new));
        assert!(add_tab(&mut tree, new, tab));
        assert!(remove(&mut tree, new));
        // The pane is still open (it holds `tab`), so nothing moves yet.
        assert_eq!(root_sizes(&tree), [1000.0, 500.0, 250.0, 250.0]);
        assert!(remove(&mut tree, tab));
        assert_eq!(root_sizes(&tree), [1000.0, 500.0, 500.0]);
    }

    #[test]
    fn dragging_a_split_off_tab_into_another_pane_gives_its_width_back() {
        // Into a pane that isn't beside it.
        let (mut tree, ids) = row(&[1000.0, 500.0, 500.0]);
        let new = id();
        assert!(split(&mut tree, ids[2], SplitDirection::Horizontal, new));
        assert!(move_tab_to(&mut tree, new, ids[0], usize::MAX));
        assert_eq!(root_sizes(&tree), [1000.0, 500.0, 500.0]);
        assert_eq!(leaf_tabs(&tree, ids[0]), [ids[0], new]);

        // Into the neighbour on the other side: the width still goes back to the
        // pane it came from, not to the pane it was dropped on.
        let (mut tree, ids) = row(&[1000.0, 500.0, 500.0]);
        let new = id();
        assert!(split(&mut tree, ids[1], SplitDirection::Horizontal, new));
        assert_eq!(root_sizes(&tree), [1000.0, 250.0, 250.0, 500.0]);
        assert!(move_into_tabs(&mut tree, new, ids[2]));
        assert_eq!(root_sizes(&tree), [1000.0, 500.0, 500.0]);
    }

    #[test]
    fn moving_a_split_off_pane_gives_its_width_back_and_halves_its_new_neighbour() {
        let (mut tree, ids) = row(&[1000.0, 500.0, 500.0]);
        let new = id();
        assert!(split(&mut tree, ids[2], SplitDirection::Horizontal, new));
        assert!(move_pane_beside(
            &mut tree,
            new,
            ids[0],
            SplitDirection::Horizontal,
            false
        ));
        assert_eq!(
            tree.as_ref().unwrap().collect_instances(),
            [ids[0], new, ids[1], ids[2]]
        );
        assert_eq!(root_sizes(&tree), [500.0, 500.0, 500.0, 500.0]);
        // It now came from the pane it was dropped beside.
        assert!(remove(&mut tree, new));
        assert_eq!(root_sizes(&tree), [1000.0, 500.0, 500.0]);
    }

    #[test]
    fn a_chain_of_splits_returns_width_through_a_closed_link() {
        let (mut tree, ids) = row(&[1000.0, 1000.0]);
        let (first, second) = (id(), id());
        // Split the right column leftward, then split the new pane leftward again.
        assert!(split_beside(
            &mut tree,
            ids[1],
            SplitDirection::Horizontal,
            first,
            true
        ));
        assert!(split_beside(
            &mut tree,
            first,
            SplitDirection::Horizontal,
            second,
            true
        ));
        assert_eq!(root_sizes(&tree), [1000.0, 250.0, 250.0, 500.0]);
        assert!(remove(&mut tree, first));
        assert_eq!(root_sizes(&tree), [1000.0, 250.0, 750.0]);
        // `second` came from `first`, which came from the right column. With
        // `first` gone, its width goes where `first`'s went, not to the left column.
        assert!(remove(&mut tree, second));
        assert_eq!(root_sizes(&tree), [1000.0, 1000.0]);
    }

    #[test]
    fn a_pane_flattened_into_a_row_gives_its_width_back_to_its_origin() {
        let (mut tree, ids) = row(&[600.0, 400.0]);
        let (below, beside) = (id(), id());
        assert!(split(&mut tree, ids[1], SplitDirection::Vertical, below));
        assert!(split(&mut tree, below, SplitDirection::Horizontal, beside));
        // Closing the top of the right column unwraps it: its bottom row joins
        // the outer row, sharing the column's 400.
        assert!(remove(&mut tree, ids[1]));
        assert_eq!(root_sizes(&tree), [600.0, 200.0, 200.0]);
        assert!(remove(&mut tree, beside));
        assert_eq!(root_sizes(&tree), [600.0, 400.0]);
    }

    #[test]
    fn an_origin_split_the_other_way_still_takes_its_width_back() {
        let (mut tree, ids) = row(&[1000.0, 500.0, 500.0]);
        let (new, below) = (id(), id());
        assert!(split(&mut tree, ids[2], SplitDirection::Horizontal, new));
        // The origin is now the top of a column; that column gets the width.
        assert!(split(&mut tree, ids[2], SplitDirection::Vertical, below));
        assert!(remove(&mut tree, new));
        assert_eq!(root_sizes(&tree), [1000.0, 500.0, 500.0]);
        let Some(PaneNode::Split { children, .. }) = &tree else {
            unreachable!()
        };
        assert_eq!(children[2].collect_instances(), [ids[2], below]);
    }

    #[test]
    fn a_pane_with_no_recorded_origin_gives_its_width_to_a_neighbour() {
        // Layouts saved before split history existed: the previous column takes
        // the width, or the next one when the first column closes.
        let (mut tree, ids) = row(&[200.0, 300.0, 500.0]);
        assert!(remove(&mut tree, ids[1]));
        assert_eq!(root_sizes(&tree), [500.0, 500.0]);
        let (mut tree, ids) = row(&[200.0, 300.0, 500.0]);
        assert!(remove(&mut tree, ids[0]));
        assert_eq!(root_sizes(&tree), [500.0, 500.0]);
    }

    #[test]
    fn swapped_panes_leave_split_history_with_the_places_they_left() {
        let (mut tree, ids) = row(&[800.0, 400.0, 400.0]);
        let new = id();
        assert!(split(&mut tree, ids[0], SplitDirection::Horizontal, new));
        assert_eq!(root_sizes(&tree), [400.0, 400.0, 400.0, 400.0]);
        assert!(swap_panes(&mut tree, new, ids[2]));
        assert_eq!(
            tree.as_ref().unwrap().collect_instances(),
            [ids[0], ids[2], ids[1], new]
        );
        // `new` now sits at the end, far from the pane it was split from. Its
        // width goes to its neighbour rather than jumping across the row.
        assert!(remove(&mut tree, new));
        assert_eq!(root_sizes(&tree), [400.0, 400.0, 800.0]);
        // The pane now in the place `new` was split into gives that space back.
        assert!(remove(&mut tree, ids[2]));
        assert_eq!(root_sizes(&tree), [800.0, 800.0]);
    }

    #[test]
    fn split_history_survives_a_save_and_reload() {
        // Split leftward, so a reload that dropped the history would hand the
        // width to the left neighbour instead.
        let (mut tree, ids) = row(&[1000.0, 500.0, 500.0]);
        let new = id();
        assert!(split_beside(
            &mut tree,
            ids[1],
            SplitDirection::Horizontal,
            new,
            true
        ));
        let saved = serde_json::to_string(&tree).unwrap();
        let mut reloaded: Option<PaneNode> = serde_json::from_str(&saved).unwrap();
        assert!(remove(&mut reloaded, new));
        assert_eq!(root_sizes(&reloaded), [1000.0, 500.0, 500.0]);
    }

    #[test]
    fn closing_the_same_panes_in_another_order_gives_the_same_layout() {
        // Pixel-like widths whose f32 sum depends on the order they're added in:
        // 412.7 + (333.3 + 281.9) rounds to 1027.8999, (412.7 + 333.3) + 281.9 to
        // 1027.9. Undo compares layouts closed in different orders (see
        // `same_layout`), so this must still count as the same layout.
        let (tree, ids) = row(&[412.7, 333.3, 281.9, 500.0]);
        let mut forward = tree.clone();
        assert!(remove(&mut forward, ids[1]));
        assert!(remove(&mut forward, ids[2]));
        let mut backward = tree;
        assert!(remove(&mut backward, ids[2]));
        assert!(remove(&mut backward, ids[1]));
        let (forward, backward) = (forward.unwrap(), backward.unwrap());
        // CONTROL: the rounding really differs, so an exact comparison fails.
        assert_ne!(forward, backward);
        assert!(forward.same_layout(&backward));
    }

    #[test]
    fn same_layout_sees_every_change_beyond_rounding() {
        // Undo restores the old layout outright only when nothing but rounding
        // changed, so anything else must count as a different layout.
        let (a, b, c, d) = (id(), id(), id(), id());
        let tabs = |tabs: Vec<Uuid>, active: usize| {
            PaneNode::Leaf(LeafData {
                tabs,
                active,
                ..LeafData::new(a)
            })
        };
        let layout = |outer: SplitDirection, sizes: Vec<f32>, right: PaneNode| PaneNode::Split {
            direction: outer,
            sizes,
            children: vec![tabs(vec![a, b], 0), right],
        };
        let column = |children: Vec<PaneNode>| PaneNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![1.0; children.len()],
            children,
        };
        let base = layout(
            SplitDirection::Horizontal,
            vec![400.0, 600.0],
            column(vec![PaneNode::leaf(c), PaneNode::leaf(d)]),
        );
        assert!(base.same_layout(&base.clone()));
        let PaneNode::Split { children, .. } = &base else {
            unreachable!()
        };
        let right = children[1].clone();
        let changed = [
            (
                "tab order",
                PaneNode::Split {
                    direction: SplitDirection::Horizontal,
                    sizes: vec![400.0, 600.0],
                    children: vec![tabs(vec![b, a], 0), right.clone()],
                },
            ),
            (
                "active tab",
                PaneNode::Split {
                    direction: SplitDirection::Horizontal,
                    sizes: vec![400.0, 600.0],
                    children: vec![tabs(vec![a, b], 1), right.clone()],
                },
            ),
            (
                "direction",
                layout(SplitDirection::Vertical, vec![400.0, 600.0], right.clone()),
            ),
            (
                "a size",
                layout(
                    SplitDirection::Horizontal,
                    vec![400.1, 600.0],
                    right.clone(),
                ),
            ),
            (
                "pane count",
                layout(
                    SplitDirection::Horizontal,
                    vec![400.0, 600.0],
                    column(vec![
                        PaneNode::leaf(c),
                        PaneNode::leaf(d),
                        PaneNode::leaf(id()),
                    ]),
                ),
            ),
            (
                "nesting",
                layout(
                    SplitDirection::Horizontal,
                    vec![400.0, 600.0],
                    column(vec![PaneNode::leaf(c), column(vec![PaneNode::leaf(d)])]),
                ),
            ),
        ];
        for (what, other) in changed {
            assert!(!base.same_layout(&other), "a changed {what} went unseen");
        }
    }

    #[test]
    fn a_pane_whose_origin_sits_outside_its_split_gives_its_width_to_a_neighbour() {
        // Moves, swaps and undo can leave a pane's origin in another part of the
        // layout. Its width stays inside its own split: the pane before it there
        // takes it, and nothing outside that split moves.
        let left = LeafData::new(id());
        let pane = |from: Option<Uuid>| LeafData {
            split_from: from,
            ..LeafData::new(id())
        };
        let (top, middle, bottom) = (pane(None), pane(Some(left.pane_id)), pane(None));
        let gone = middle.tabs[0];
        let mut tree = Some(PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![1000.0, 1000.0],
            children: vec![
                PaneNode::Leaf(left),
                PaneNode::Split {
                    direction: SplitDirection::Vertical,
                    sizes: vec![300.0, 300.0, 400.0],
                    children: vec![
                        PaneNode::Leaf(top),
                        PaneNode::Leaf(middle),
                        PaneNode::Leaf(bottom),
                    ],
                },
            ],
        });
        assert!(remove(&mut tree, gone));
        assert_eq!(root_sizes(&tree), [1000.0, 1000.0]);
        let Some(PaneNode::Split { children, .. }) = &tree else {
            unreachable!()
        };
        let PaneNode::Split { sizes, .. } = &children[1] else {
            panic!("the right column should still be split: {tree:?}");
        };
        assert_eq!(sizes, &[600.0, 400.0]);
    }
}
