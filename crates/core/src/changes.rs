//! What changed between two snapshots, for `Snapshot since=<id>`: an app read again and again gives mostly the same
//! rows. The id stands in the text of the snapshot it names, so only a model that has the earlier rows can ask.
use crate::snapshot::{State, TreeNode};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

/// How many snapshots are kept to compare with.
const KEPT: usize = 16;

struct Kept {
    id: String,
    app: Option<String>,
    state: Arc<State>,
}

thread_local! {
    /// Of every client: HTTP requests may each have a server of their own. An id is random, so one from before a
    /// restart names nothing.
    static SNAPSHOTS: RefCell<VecDeque<Kept>> = const { RefCell::new(VecDeque::new()) };
}

fn same_app(a: &Option<String>, b: &Option<String>) -> bool {
    let plain = |app: &Option<String>| app.as_deref().map(|app| app.trim().to_lowercase());
    plain(a) == plain(b)
}

/// Keeps `state` (without its picture) and gives its id.
pub(crate) fn keep(app: Option<String>, state: Arc<State>) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
    SNAPSHOTS.with_borrow_mut(|kept| {
        kept.truncate(KEPT - 1);
        kept.push_front(Kept { id: id.clone(), app, state });
    });
    id
}

/// The snapshot `id` of `app`, or why it cannot be compared with.
pub(crate) fn earlier(id: &str, app: &Option<String>) -> Result<Arc<State>, String> {
    SNAPSHOTS.with_borrow(|kept| match kept.iter().find(|kept| kept.id == id) {
        None => Err(format!("{id} is not known any more")),
        Some(kept) if !same_app(&kept.app, app) => Err(format!("{id} was not of the same 'app'")),
        Some(kept) => Ok(kept.state.clone()),
    })
}

fn nodes(state: &State) -> impl Iterator<Item = &TreeNode> {
    state.tree.interactive.iter().chain(&state.tree.scrollable)
}

/// The one window whose title changed (a count, an unsaved document's mark): its old title and its new one.
fn renamed(before: &State, now: &State) -> Option<(String, String)> {
    let titles = |state: &State| nodes(state).map(|node| node.window_name.clone()).collect::<BTreeSet<String>>();
    let (before, now) = (titles(before), titles(now));
    let (old, new): (Vec<_>, Vec<_>) = (before.difference(&now).collect(), now.difference(&before).collect());
    match (old.as_slice(), new.as_slice()) {
        ([old], [new]) => Some((old.to_string(), new.to_string())),
        _ => None,
    }
}

/// The rows of `now` that `before` has not (`+`, or `~` for one of the same type and name that moved or changed its
/// state), then those gone (`-`), window by window; empty when nothing changed.
pub(crate) fn rows(before: &State, now: &State) -> String {
    let renamed = renamed(before, now);
    let window = |node: &TreeNode| match &renamed {
        Some((old, new)) if node.window_name == *old => new.clone(),
        _ => node.window_name.clone(),
    };
    let whole = |node: &TreeNode| (window(node), node.columns());
    let known = |node: &TreeNode| (window(node), node.control_type.clone(), node.name.clone());
    let mut same: HashMap<_, usize> = HashMap::new();
    for node in nodes(before) {
        *same.entry(whole(node)).or_default() += 1;
    }
    let mut take = |node: &TreeNode| same.get_mut(&whole(node)).filter(|left| **left > 0).map(|left| *left -= 1).is_some();
    let new: Vec<&TreeNode> = nodes(now).filter(|node| !take(node)).collect();
    // What `now` did not take is gone, or is there in another state.
    let gone: Vec<&TreeNode> = nodes(before).filter(|node| take(node)).collect();
    let mut left: HashMap<_, usize> = HashMap::new();
    for node in &gone {
        *left.entry(known(node)).or_default() += 1;
    }
    let mut changed: HashMap<_, usize> = HashMap::new();
    let mut windows: Vec<(String, Vec<String>)> = Vec::new();
    let mut put = |window, line| match windows.iter_mut().find(|(name, _)| *name == window) {
        Some((_, lines)) => lines.push(line),
        None => windows.push((window, vec![line])),
    };
    for node in new {
        let sign = match left.get_mut(&known(node)).filter(|left| **left > 0) {
            Some(left) => {
                *left -= 1;
                *changed.entry(known(node)).or_default() += 1;
                '~'
            }
            None => '+',
        };
        put(window(node), format!("{sign}{}", node.columns()));
    }
    for node in gone {
        match changed.get_mut(&known(node)).filter(|left| **left > 0) {
            Some(left) => *left -= 1,
            None => put(window(node), format!("-{}", node.columns())),
        }
    }
    windows.into_iter().map(|(window, lines)| format!("## {window}\n{}", lines.join("\n"))).collect::<Vec<_>>().join("\n")
}
