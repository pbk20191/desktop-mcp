//! The snapshot's walk of each window's UI Automation tree: which elements are interactive or scrollable (the C#
//! port's rules, from upstream Windows-MCP), bounded per parent, in total and in time. The tree comes from a
//! [`TreeSource`], UI Automation in use (`crate::uia`) or a synthetic one in tests.
use crate::windows_list::TopWindow;
use desktop_mcp_core::snapshot::{AppStatus, BoundingBox, Meta, TreeNode, TreeState, WindowView};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, SendMessageTimeoutW, WindowFromPoint, GA_ROOT, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NULL};

/// What the walk reads of one element (cached in one round trip by the UIA source).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ElementProps {
    /// The UIA control type's programmatic name without "Control": `Button`, `Edit`, …
    pub control_type: String,
    pub name: String,
    pub automation_id: String,
    pub enabled: bool,
    pub offscreen: bool,
    pub control_element: bool,
    pub keyboard_focusable: bool,
    /// left, top, right, bottom in screen pixels.
    pub rect: (f64, f64, f64, f64),
    pub legacy_role: Option<u32>,
    pub legacy_default_action: String,
    /// ExpandCollapseState (0–3) when the element supports it.
    pub expand_collapse: Option<i32>,
    /// ToggleState (0 off, 1 on, 2 mixed) when the element supports it.
    pub toggle: Option<i32>,
    pub selected: bool,
    pub password: bool,
    /// What a field holds, read for the types in [`VALUED_TYPES`] only, and never for a password.
    pub value: String,
    pub vertically_scrollable: bool,
    pub horizontally_scrollable: bool,
    pub vertical_percent: f64,
    pub horizontal_percent: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Classification {
    pub interactive: bool,
    pub scrollable: bool,
}

const INTERACTIVE_TYPES: [&str; 17] =
    ["Button", "ListItem", "MenuItem", "Edit", "CheckBox", "RadioButton", "ComboBox", "Hyperlink", "SplitButton", "TabItem", "TreeItem", "DataItem", "HeaderItem", "TextBox", "Spinner", "Slider", "ScrollBar"];
/// Types never listed as scrollable (the C# port's informative types): an interactive element is listed once, as
/// interactive.
const INFORMATIVE_TYPES: [&str; 3] = ["Text", "Image", "StatusBar"];
const FOCUSABLE_TYPES: [&str; 6] = ["Edit", "Button", "CheckBox", "RadioButton", "TabItem", "ListItem"];
/// MSAA roles that mean "something to act on": buttons, links, text fields, lists, menus, tabs, outlines, sliders,
/// headers, cells.
const INTERACTIVE_ROLES: [u32; 26] = [0x2B, 0x3E, 0x38, 0x39, 0x3A, 0x40, 0x1E, 0x2A, 0x3F, 0x32, 0x2E, 0x2F, 0x2C, 0x2D, 0x0C, 0x22, 0x25, 0x24, 0x33, 0x34, 0x31, 0x03, 0x04, 0x19, 0x1A, 0x1D];
const DEFAULT_ACTIONS: [&str; 6] = ["Click", "Press", "Jump", "Check", "Uncheck", "Double Click"];

fn area(rect: (f64, f64, f64, f64)) -> f64 {
    (rect.2 - rect.0).max(0.0) * (rect.3 - rect.1).max(0.0)
}

/// Whether an element is interactive and whether it scrolls.
pub fn classify(element: &ElementProps, browser: bool) -> Classification {
    let kind = element.control_type.as_str();
    let scrollable = !element.offscreen && element.vertically_scrollable && !INTERACTIVE_TYPES.contains(&kind) && !INFORMATIVE_TYPES.contains(&kind);
    let visible = area(element.rect) > 0.0 && (!element.offscreen || kind == "Edit" || (kind == "ListItem" && browser)) && element.control_element;
    if !visible || !element.enabled {
        return Classification { interactive: false, scrollable };
    }
    let focusable = FOCUSABLE_TYPES.contains(&kind) || element.keyboard_focusable;
    let role = element.legacy_role.is_some_and(|role| INTERACTIVE_ROLES.contains(&role));
    let interactive = if browser && kind == "DataItem" && !focusable {
        false
    } else if !browser && kind == "Image" && focusable {
        true
    } else if INTERACTIVE_TYPES.contains(&kind) || kind == "Document" {
        role
    } else if kind == "Group" && browser {
        let action = DEFAULT_ACTIONS.iter().any(|known| known.eq_ignore_ascii_case(element.legacy_default_action.trim()));
        element.expand_collapse.is_some_and(|state| (0..=3).contains(&state)) || (role && (action || focusable))
    } else {
        false
    };
    Classification { interactive: interactive || kind == "Document", scrollable }
}

/// A tree to walk: the UI Automation tree of one window, or a synthetic one.
pub trait TreeSource {
    type Node;
    /// What tells two nodes apart (UIA's runtime id), so a provider whose tree loops back is not walked twice.
    type Identity: Eq + std::hash::Hash;
    fn root(&self) -> Option<Self::Node>;
    /// `None` when the node has no identity; such a node is always walked.
    fn identity(&self, node: &Self::Node) -> Option<Self::Identity>;
    /// At most `limit` children: when there are more, those in view if they can be told.
    fn children(&self, node: &Self::Node, limit: usize) -> Vec<Self::Node>;
    fn props(&self, node: &Self::Node) -> ElementProps;
    /// Whether something could not be read so far.
    fn failed(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub children_per_parent: usize,
    /// Elements read across the whole snapshot.
    pub elements: usize,
    pub deadline: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { children_per_parent: 300, elements: 5000, deadline: Duration::from_secs(4) }
    }
}

/// The order a walk reads a tree in. Depth first reads a whole tree in document order with a small frontier: right
/// when all of it is read. Breadth first reads every branch's top before any branch's depths: right when the walk
/// may stop early (a search for a control, which is usually shallow; a tree too big for the budget, where it keeps
/// the toolbars and tabs a depth-first walk of a deep web page never reaches).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    DepthFirst,
    BreadthFirst,
}

/// A walk's frontier in either order, each node with its path from the root (child indexes), which sorts what the
/// walk found back into document order.
struct Frontier<N> {
    order: Order,
    nodes: VecDeque<(N, Vec<u32>)>,
}

impl<N> Frontier<N> {
    fn new(order: Order, root: Option<N>) -> Frontier<N> {
        Frontier { order, nodes: root.into_iter().map(|root| (root, Vec::new())).collect() }
    }

    fn next(&mut self) -> Option<(N, Vec<u32>)> {
        match self.order {
            Order::DepthFirst => self.nodes.pop_back(),
            Order::BreadthFirst => self.nodes.pop_front(),
        }
    }

    fn add_children(&mut self, path: &[u32], children: Vec<N>) {
        let with_paths = children.into_iter().enumerate().map(|(index, child)| (child, [path, &[index as u32]].concat()));
        match self.order {
            // Last child first onto the stack, so the first is read next.
            Order::DepthFirst => with_paths.rev().for_each(|child| self.nodes.push_back(child)),
            Order::BreadthFirst => self.nodes.extend(with_paths),
        }
    }
}

/// `found` in document order, without the paths.
fn in_document_order(mut found: Vec<(Vec<u32>, TreeNode)>) -> Vec<TreeNode> {
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.into_iter().map(|(_, node)| node).collect()
}

#[derive(Debug, Default)]
pub struct WindowWalk {
    pub interactive: Vec<TreeNode>,
    pub scrollable: Vec<TreeNode>,
    /// The budget or the deadline ran out before the whole tree was read.
    pub stopped_early: bool,
    /// Elements read.
    pub read: usize,
    /// A document with something in it was read: a Chromium window's page is there.
    pub page: bool,
}

/// The part of `rect` inside `window`; `None` when nothing of it is (an element scrolled out of view).
fn clipped(rect: (f64, f64, f64, f64), window: (f64, f64, f64, f64)) -> Option<BoundingBox> {
    let (left, top, right, bottom) = (rect.0.max(window.0), rect.1.max(window.1), rect.2.min(window.2), rect.3.min(window.3));
    (right > left && bottom > top).then(|| BoundingBox::from_edges(left, top, right, bottom))
}

/// Text-entry types: listed even unnamed.
const ENTRY_TYPES: [&str; 5] = ["Edit", "ComboBox", "Document", "Spinner", "Slider"];

/// Types whose value is listed. Not `Document` or `Hyperlink`, whose value is an address or a whole text.
pub const VALUED_TYPES: [&str; 4] = ["Edit", "ComboBox", "Spinner", "Slider"];

/// How much of a value is listed.
const VALUE_CHARS: usize = 200;

/// An interactive element's state, in the words macOS uses: `value` (a password's is hidden), `checked` where it can
/// be, `selected` where it is.
fn state(element: &ElementProps) -> Vec<(String, Meta)> {
    let mut state = Vec::new();
    let mut put = |key: &str, value: Meta| state.push((key.to_string(), value));
    let value = element.value.trim();
    if element.password {
        put("value", Meta::Text("(hidden)".to_string()));
    } else if VALUED_TYPES.contains(&element.control_type.as_str()) && !value.is_empty() && value != element.name.trim() {
        let mut text: String = value.chars().take(VALUE_CHARS).collect();
        if text.len() < value.len() {
            text.push('…');
        }
        put("value", Meta::Text(text));
    }
    match element.toggle {
        Some(2) => put("checked", Meta::Text("mixed".to_string())),
        Some(toggle) => put("checked", Meta::Bool(toggle == 1)),
        None => {}
    }
    if element.selected {
        put("selected", Meta::Bool(true));
    }
    state
}

/// The element's name; an unnamed one is named by its automation id, else its control type (the C# port's fallback
/// for scrollables). An automation id of digits only is a window handle (WinForms, Win32 dialogs) and names nothing.
pub fn fallback_name(element: &ElementProps) -> String {
    let id = Some(element.automation_id.as_str()).filter(|id| !id.bytes().all(|byte| byte.is_ascii_digit())).unwrap_or_default();
    [element.name.trim(), id, element.control_type.as_str()].into_iter().find(|name| !name.is_empty()).unwrap_or_default().to_string()
}

fn node(element: &ElementProps, window_name: &str, window: (f64, f64, f64, f64), metadata: Vec<(String, Meta)>) -> Option<TreeNode> {
    Some(TreeNode { bounding_box: clipped(element.rect, window)?, name: element.name.trim().to_string(), control_type: element.control_type.clone(), window_name: window_name.to_string(), metadata })
}

/// Walks one window's tree in `order` within `limits` (`window` is its frame as edges, for clipping); what it finds is
/// in document order either way.
pub fn walk_window<S: TreeSource>(source: &S, window_name: &str, browser: bool, window: (f64, f64, f64, f64), limits: &Limits, order: Order) -> WindowWalk {
    let started = Instant::now();
    let mut walk = WindowWalk::default();
    let (mut interactive, mut scrollable) = (Vec::new(), Vec::new());
    let mut frontier = Frontier::new(order, source.root());
    let mut seen = HashSet::new();
    while let Some((current, path)) = frontier.next() {
        if walk.read >= limits.elements || started.elapsed() > limits.deadline {
            walk.stopped_early = true;
            break;
        }
        if source.identity(&current).is_some_and(|identity| !seen.insert(identity)) {
            continue;
        }
        walk.read += 1;
        let element = source.props(&current);
        let class = classify(&element, browser);
        // An unnamed one is listed only when text can be entered or focus can go there (an empty text box).
        if class.interactive && (!element.name.trim().is_empty() || ENTRY_TYPES.contains(&element.control_type.as_str()) || element.keyboard_focusable) {
            interactive.extend(node(&ElementProps { name: fallback_name(&element), ..element.clone() }, window_name, window, state(&element)).map(|found| (path.clone(), found)));
        }
        if class.scrollable {
            // Only what scrolls vertically is listed; how far it scrolls sideways is said when it does.
            let mut metadata = vec![("vertical_percent".to_string(), Meta::Int(element.vertical_percent.round() as i64))];
            if element.horizontally_scrollable {
                metadata.push(("horizontal_percent".to_string(), Meta::Int(element.horizontal_percent.round() as i64)));
            }
            scrollable.extend(node(&ElementProps { name: fallback_name(&element), ..element.clone() }, window_name, window, metadata).map(|found| (path.clone(), found)));
        }
        let children = source.children(&current, limits.children_per_parent);
        // As many as were asked for: there are more, unread.
        walk.stopped_early |= children.len() >= limits.children_per_parent;
        walk.page |= element.control_type == "Document" && !children.is_empty();
        frontier.add_children(&path, children);
    }
    walk.stopped_early |= source.failed();
    walk.interactive = in_document_order(interactive);
    walk.scrollable = in_document_order(scrollable);
    walk
}

/// Whether the window's thread answers a message within 200 ms (a hung one is listed but not walked).
pub fn answers(hwnd: isize) -> bool {
    let mut result = 0usize;
    unsafe { SendMessageTimeoutW(HWND(hwnd as *mut _), WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, 200, Some(&mut result)) }.0 != 0
}

/// The top-level window the point shows; `None` off the screen.
fn root_at((x, y): (i64, i64)) -> Option<isize> {
    let at = unsafe { WindowFromPoint(POINT { x: x as i32, y: y as i32 }) };
    (!at.is_invalid()).then(|| unsafe { GetAncestor(at, GA_ROOT) }.0 as isize)
}

/// Whether the point shows the top-level window `hwnd`, not another window in front of it.
pub fn shows(hwnd: isize, point: (i64, i64)) -> bool {
    root_at(point) == Some(hwnd)
}

/// The points looked at along one side of a window: just inside both ends, where a window behind another mostly
/// shows (cascaded windows), and every 96 pixels between.
fn looks(start: f64, length: f64) -> Vec<i64> {
    const INSET: i64 = 12;
    const STEP: usize = 96;
    let (first, last) = (start as i64 + INSET, (start + length) as i64 - INSET);
    if last <= first {
        return vec![(start + length / 2.0) as i64];
    }
    (first..last).step_by(STEP).chain([last]).collect()
}

/// Whether other windows cover `window` completely, as far as a grid of points over it tells. A window that is off
/// the screen is not covered.
pub fn is_covered(window: &TopWindow) -> bool {
    let f = window.frame;
    let (across, down) = (looks(f.x, f.width), looks(f.y, f.height));
    let mut taken = false;
    for (x, y) in down.iter().flat_map(|y| across.iter().map(move |x| (*x, *y))) {
        match root_at((x, y)) {
            Some(root) if root == window.hwnd => return false,
            root => taken |= root.is_some(),
        }
    }
    taken
}

pub fn is_browser(exe: &str) -> bool {
    matches!(exe.to_ascii_lowercase().as_str(), "chrome.exe" | "msedge.exe" | "firefox.exe")
}

fn view(window: &TopWindow) -> WindowView {
    let f = window.frame;
    let status = if window.focused {
        AppStatus::Active
    } else if window.minimized {
        AppStatus::Minimized
    } else if window.fullscreen {
        AppStatus::Fullscreen
    } else {
        AppStatus::Visible
    };
    WindowView { name: window.title.clone(), status, bounding_box: BoundingBox::from_edges(f.x, f.y, f.x + f.width, f.y + f.height), pid: window.pid as i32, bundle_id: window.exe.clone(), dialog: None, english_name: None }
}

/// The snapshot's windows and elements.
#[derive(Debug, Default)]
pub struct Walk {
    pub tree: TreeState,
    pub windows: Vec<WindowView>,
    pub active: Option<WindowView>,
    pub stopped_early: bool,
    /// Whether elements were left out because another window covers them.
    pub covered: bool,
}

/// How long an Electron window's page is waited for, and between looks.
const PAGE_WAIT: Duration = Duration::from_millis(500);
const PAGE_LOOK: Duration = Duration::from_millis(50);
/// How long a process seen for the first time is looked at even when it shows a page.
const FIRST_LOOKS: Duration = Duration::from_millis(200);

/// The Electron processes whose page has been waited for once.
static ASKED: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

/// One window's elements within `limits`; `None` when UI Automation cannot reach it.
fn read_window(window: &TopWindow, limits: &Limits) -> Option<WindowWalk> {
    // The whole tree in one call, read depth first; else (too big or too slow for one call) element by element,
    // breadth first, as far as the budget goes.
    let (source, order) = match crate::uia::WindowTree::prefetched(window.hwnd) {
        Some(source) => (source, Order::DepthFirst),
        None => (crate::uia::WindowTree::new(window.hwnd)?, Order::BreadthFirst),
    };
    let f = window.frame;
    let walked = walk_window(&source, &window.title, is_browser(&window.exe), (f.x, f.y, f.x + f.width, f.y + f.height), limits, order);
    if !walked.stopped_early {
        source.read_whole();
    }
    Some(walked)
}

/// [`read_window`], waiting for the page of an Electron app's window, which is the app's whole interface. Not for a
/// browser's: web pages are left to the tools made for them (owner, 2026-12-22). Chromium builds a page's tree only
/// once UI Automation has asked for it, so the first read finds the window's own buttons and no page: VS Code gave 14
/// elements, then 167 some 90 ms later (2026-12-22). Read again until the page is there and has stopped growing. The
/// first time a process is seen, a page that is there may still be a shell around one that is not (Claude's), so it
/// is looked at for [`FIRST_LOOKS`] all the same.
fn read_app_window(window: &TopWindow, limits: &Limits) -> Option<WindowWalk> {
    let started = Instant::now();
    let mut walked = read_window(window, limits)?;
    if is_browser(&window.exe) || !crate::windows_list::is_chromium(window.hwnd) {
        return Some(walked);
    }
    let first = ASKED.lock().unwrap().insert(window.pid);
    let mut growing = false;
    let wait = PAGE_WAIT.min(limits.deadline);
    while (growing || !walked.page || first && started.elapsed() < FIRST_LOOKS) && !walked.stopped_early && started.elapsed() < wait {
        std::thread::sleep(PAGE_LOOK);
        let limits = Limits { deadline: limits.deadline.saturating_sub(started.elapsed()), ..*limits };
        let Some(again) = read_window(window, &limits) else { break };
        growing = again.read > walked.read;
        walked = again;
    }
    Some(walked)
}

/// Reads an Electron process's window once before anything is looked for in it by name, as a Snapshot would have: until
/// then it has no page.
pub fn wait_for_page(window: &TopWindow) {
    if !is_browser(&window.exe) && crate::windows_list::is_chromium(window.hwnd) && !ASKED.lock().unwrap().contains(&window.pid) {
        read_app_window(window, &Limits::default());
    }
}

/// Lists `windows` (the applications') and walks every shown top-level window (owned dialogs, menus and popups
/// too) that is not minimized and answers, front to back, sharing one budget; an element another window covers is
/// left out (its window stays listed), and a window others cover completely is not walked. The focused window is the foreground window's root, application window or
/// not. With `only`, the windows of those processes alone are walked. Blocking: on the pool.
pub fn walk(windows: &[TopWindow], limits: &Limits, only: Option<&[u32]>) -> Walk {
    let started = Instant::now();
    let shown = crate::windows_list::shown_windows();
    let foreground = crate::windows_list::foreground_root();
    let active = shown.iter().chain(windows).find(|window| Some(window.hwnd) == foreground).map(|window| WindowView { status: AppStatus::Active, ..view(window) });
    let mut result = Walk { windows: windows.iter().map(view).collect(), active, ..Walk::default() };
    let mut remaining = *limits;
    for window in shown.iter().filter(|window| !window.minimized && only.is_none_or(|only| only.contains(&window.pid))) {
        if remaining.elements == 0 || started.elapsed() > limits.deadline {
            result.stopped_early = true;
            break;
        }
        // Nothing of it would be listed, and reading it takes time (a File Explorer window 0.1 s, looking whether it
        // shows a few milliseconds; 2026-12-23).
        if is_covered(window) {
            result.covered = true;
            continue;
        }
        if !answers(window.hwnd) {
            continue;
        }
        remaining.deadline = limits.deadline.saturating_sub(started.elapsed());
        // Only an application window has a page to wait for: an Electron menu or tooltip has none.
        let application = windows.iter().any(|listed| listed.hwnd == window.hwnd);
        let Some(walked) = (if application { read_app_window(window, &remaining) } else { read_window(window, &remaining) }) else {
            result.stopped_early |= crate::uia::is_slow(window.hwnd);
            continue;
        };
        remaining.elements = remaining.elements.saturating_sub(walked.read);
        // An element whose centre (where Click lands) another window covers is not listed.
        let visible = |element: &TreeNode| shows(window.hwnd, element.bounding_box.center());
        let read = walked.interactive.len();
        let listed = result.tree.interactive.len();
        result.tree.interactive.extend(walked.interactive.into_iter().filter(visible));
        result.covered |= result.tree.interactive.len() - listed < read;
        result.tree.scrollable.extend(walked.scrollable.into_iter().filter(visible));
        result.stopped_early |= walked.stopped_early;
    }
    result
}

/// An element [`find_all`] found.
pub struct Found<N> {
    pub node: N,
    pub props: ElementProps,
    /// Its name is the title, not just one that contains it.
    pub exact: bool,
}

/// Types whose children may be more than are read.
const LIST_TYPES: [&str; 4] = ["List", "Tree", "DataGrid", "Table"];

/// Every element of `source` in view whose control type is `role` and whose name, as Snapshot lists it, contains
/// `title` (ignoring case), and the lists met on the way.
pub fn find_all<S: TreeSource>(source: &S, title: &str, role: Option<&str>, deadline: Instant) -> (Vec<Found<S::Node>>, Vec<S::Node>) {
    let title = title.trim().to_lowercase();
    let (mut found, mut lists) = (Vec::new(), Vec::new());
    let mut frontier = Frontier::new(Order::BreadthFirst, source.root());
    let mut seen = HashSet::new();
    while let Some((current, path)) = frontier.next() {
        if Instant::now() > deadline {
            break;
        }
        if source.identity(&current).is_some_and(|identity| !seen.insert(identity)) {
            continue;
        }
        let props = source.props(&current);
        frontier.add_children(&path, source.children(&current, Limits::default().children_per_parent));
        let name = fallback_name(&props).to_lowercase();
        if role.is_none_or(|role| props.control_type.eq_ignore_ascii_case(role)) && area(props.rect) > 0.0 && !props.offscreen && name.contains(&title) {
            found.push(Found { exact: name == title, node: current, props });
        } else if LIST_TYPES.contains(&props.control_type.as_str()) {
            lists.push(current);
        }
    }
    (found, lists)
}

/// The shallowest element of `source` whose control type is `role` and whose name contains `title` (ignoring case),
/// an exact name preferred; `None` past `deadline`.
pub fn find_in<S: TreeSource>(source: &S, title: Option<&str>, role: Option<&str>, deadline: Instant) -> Option<(ElementProps, bool)> {
    let title = title.map(str::to_lowercase);
    let mut best: Option<ElementProps> = None;
    // Breadth first: the shallowest match, found before the walk goes down a deep branch (a web page).
    let mut frontier = Frontier::new(Order::BreadthFirst, source.root());
    let mut seen = HashSet::new();
    while let Some((current, path)) = frontier.next() {
        if Instant::now() > deadline {
            break;
        }
        if source.identity(&current).is_some_and(|identity| !seen.insert(identity)) {
            continue;
        }
        let element = source.props(&current);
        let role_matches = role.is_none_or(|role| element.control_type.eq_ignore_ascii_case(role));
        let name = element.name.trim().to_lowercase();
        if role_matches && area(element.rect) > 0.0 && !element.offscreen {
            match &title {
                Some(title) if name == *title => return Some((element, true)),
                Some(title) if name.contains(title.as_str()) && best.is_none() => best = Some(element.clone()),
                None => return Some((element, true)),
                _ => {}
            }
        }
        frontier.add_children(&path, source.children(&current, Limits::default().children_per_parent));
    }
    best.map(|element| (element, false))
}
