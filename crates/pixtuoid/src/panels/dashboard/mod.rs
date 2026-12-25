//! The agent dashboard model: a `SceneState` flattened into a navigable
//! parent→subagent row list, plus the fold + selection logic. PURE — no
//! ratatui (the painter lives in `panels::widgets::dashboard`).

use std::collections::HashSet;
use std::sync::Arc;

use pixtuoid_core::AgentId;
use pixtuoid_core::state::{ActivityState, AgentSlot, FloorDesk, SceneState, ScopeTree};
use pixtuoid_scene::footer::RungKind;
use pixtuoid_scene::nameplate::{FloorNamesakes, Nameplate};

/// Roots with more than this many direct subagents render collapsed by default,
/// so a large workflow doesn't flood the board.
pub(crate) const AUTO_COLLAPSE_THRESHOLD: usize = 5;

/// Inner visible-row count, shared by `clamp_scroll` and the painter so the
/// scroll math and the painted window can't disagree.
pub(crate) const DASHBOARD_VIEWPORT_ROWS: usize = 16;

#[derive(Debug, Clone, Default)]
pub struct DashboardFrame {
    pub open: bool,
    pub rows: Vec<DashboardRow>,
    pub selected: Option<AgentId>,
    pub scroll: usize,
}

#[derive(Debug, Clone)]
pub struct DashboardRow {
    pub agent_id: AgentId,
    /// How many leads are over it in the list: 0 for a root, the one row that
    /// folds.
    pub(crate) depth: u8,
    pub(crate) name: Nameplate,
    pub(crate) source: Arc<str>,
    /// `None` while the agent is unseated.
    pub(crate) floor: Option<usize>,
    pub(crate) state: RungKind,
    /// What it is running or waiting on, where its source says.
    pub(crate) doing: Option<Arc<str>>,
    pub(crate) child_count: usize,
    pub(crate) collapsed: bool,
}

/// Per-session fold state for root agents; persists across open/close.
#[derive(Debug, Default)]
pub struct DashboardFolds {
    collapsed: HashSet<AgentId>,
    user_toggled: HashSet<AgentId>,
}

impl DashboardFolds {
    fn is_collapsed(&self, root_id: AgentId, child_count: usize) -> bool {
        if self.user_toggled.contains(&root_id) {
            self.collapsed.contains(&root_id)
        } else {
            child_count > AUTO_COLLAPSE_THRESHOLD
        }
    }

    /// Collapse every given root and pin it; roots that appear later are not
    /// pinned, so they still auto-evaluate.
    pub(crate) fn fold_all(&mut self, roots: impl IntoIterator<Item = AgentId>) {
        for root in roots {
            self.user_toggled.insert(root);
            self.collapsed.insert(root);
        }
    }

    pub(crate) fn unfold_all(&mut self, roots: impl IntoIterator<Item = AgentId>) {
        for root in roots {
            self.user_toggled.insert(root);
            self.collapsed.remove(&root);
        }
    }
}

/// Flatten the scene into a tree-ordered row list: roots by desk, an unseated
/// root after the seated ones, each immediately followed by its visible subagents.
/// An agent whose `parent_id` is absent from the scene (an orphan) anchors its own
/// subtree, and nesting deeper than two levels is walked too, so nothing is
/// ever silently dropped.
pub fn build_dashboard_rows(scene: &SceneState, folds: &DashboardFolds) -> Vec<DashboardRow> {
    let tree = ScopeTree::of(&scene.agents);
    let mut roots: Vec<&AgentSlot> = tree.roots().collect();
    roots.sort_by_key(desk_order);

    let namesakes = FloorNamesakes::of(scene);
    let mut rows = Vec::new();
    for root in roots {
        push_subtree(&tree, folds, &namesakes, root, 0, &mut rows);
    }
    rows
}

/// Siblings by desk, an unseated one after them: it has no desk to order
/// by.
fn desk_order(slot: &&AgentSlot) -> (bool, Option<FloorDesk>) {
    (slot.desk.is_none(), slot.desk)
}

fn push_subtree(
    tree: &ScopeTree<'_>,
    folds: &DashboardFolds,
    namesakes: &FloorNamesakes<'_>,
    node: &AgentSlot,
    depth: u8,
    rows: &mut Vec<DashboardRow>,
) {
    let mut kids = tree.children(node.agent_id).to_vec();
    let child_count = kids.len();
    let collapsed = depth == 0 && folds.is_collapsed(node.agent_id, child_count);
    rows.push(row_for(node, namesakes, depth, child_count, collapsed));
    if collapsed {
        return;
    }

    kids.sort_by_key(desk_order);
    for kid in kids {
        push_subtree(tree, folds, namesakes, kid, depth + 1, rows);
    }
}

fn row_for(
    slot: &AgentSlot,
    namesakes: &FloorNamesakes<'_>,
    depth: u8,
    child_count: usize,
    collapsed: bool,
) -> DashboardRow {
    let state = RungKind::of(slot);
    let doing = match (state, &slot.state) {
        (RungKind::Exiting, _) => None,
        (_, ActivityState::Running { item }) => item.as_ref().and_then(|tool| tool.detail.clone()),
        (_, ActivityState::RequiresAction { reason }) => reason.clone(),
        (_, ActivityState::Idle) => None,
    };
    DashboardRow {
        agent_id: slot.agent_id,
        depth,
        name: namesakes.nameplate(slot),
        source: slot.source.clone(),
        floor: slot.desk.map(|desk| desk.floor),
        state,
        doing,
        child_count,
        collapsed,
    }
}

/// Move the selection one visible row up (`dir = -1`) or down (`dir = +1`),
/// clamped at the ends.
pub(crate) fn move_selection(
    rows: &[DashboardRow],
    current: Option<AgentId>,
    dir: i32,
) -> Option<AgentId> {
    if rows.is_empty() {
        return None;
    }
    let new_idx = match current.and_then(|c| rows.iter().position(|r| r.agent_id == c)) {
        Some(i) => (i as i32 + dir).clamp(0, rows.len() as i32 - 1) as usize,
        None => 0,
    };
    Some(rows[new_idx].agent_id)
}

/// The selection `rows` can show: `current`, else the nearest lead over it that
/// has a row, whose fold hides it, else the first row.
pub(crate) fn reanchor_selection(
    scene: &SceneState,
    rows: &[DashboardRow],
    current: Option<AgentId>,
) -> Option<AgentId> {
    // Ends: the reducer refuses a link that would close a parent cycle.
    std::iter::successors(current, |id| scene.agents.get(id)?.parent_id)
        .find(|id| rows.iter().any(|r| r.agent_id == *id))
        .or_else(|| rows.first().map(|r| r.agent_id))
}

pub(crate) fn resolve_floor(rows: &[DashboardRow], selected: AgentId) -> Option<usize> {
    rows.iter()
        .find(|r| r.agent_id == selected)
        .and_then(|r| r.floor)
}

pub(crate) fn clamp_scroll(
    rows: &[DashboardRow],
    selected: Option<AgentId>,
    scroll: usize,
    visible_height: usize,
) -> usize {
    // A `None` selection resets to the top HERE, unlike `clamp_scroll_idx`,
    // which keeps `scroll`.
    let Some(sel) = selected else {
        return 0;
    };
    match rows.iter().position(|r| r.agent_id == sel) {
        Some(idx) => clamp_scroll_idx(Some(idx), scroll, visible_height),
        None => scroll,
    }
}

/// The pure index core [`clamp_scroll`] and the panel's `window_range` both
/// use, so every list panel slides its viewport identically.
pub(crate) fn clamp_scroll_idx(
    selected: Option<usize>,
    scroll: usize,
    visible_height: usize,
) -> usize {
    let Some(idx) = selected else {
        return scroll;
    };
    if idx < scroll {
        idx
    } else if visible_height > 0 && idx >= scroll + visible_height {
        idx + 1 - visible_height
    } else {
        scroll
    }
}

/// Only `open` flips on close, so folds + selection survive close/reopen for
/// the session.
#[derive(Debug, Default)]
pub(crate) struct DashboardUi {
    pub open: bool,
    pub selected: Option<AgentId>,
    pub scroll: usize,
    pub folds: DashboardFolds,
}

#[cfg(test)]
mod tests;
