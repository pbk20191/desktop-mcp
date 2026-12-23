//! UI Automation as a [`TreeSource`]: one window's control view, with every property the walk reads fetched in
//! the same round trip (a cache request). Runs on pool threads in the multithreaded apartment.
use crate::tree::{ElementProps, TreeSource, VALUED_TYPES};
use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};
use windows::core::{Interface, BSTR};
use windows::Win32::System::Variant::VARIANT;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Controls::{LVM_GETITEMCOUNT, TVM_GETCOUNT};
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetClassNameW, SendMessageTimeoutW, LB_FINDSTRINGEXACT, LB_GETCOUNT, LB_SETTOPINDEX, SMTO_ABORTIFHUNG};
use windows::Win32::System::Com::{CoCreateInstance, CoIncrementMTAUsage, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Accessibility::{
    IUIAutomationItemContainerPattern, IUIAutomationScrollItemPattern, IUIAutomationVirtualizedItemPattern, PropertyConditionFlags_IgnoreCase, TreeScope_Children, TreeScope_Descendants, UIA_ItemContainerPatternId,
    UIA_ScrollItemPatternId, UIA_VirtualizedItemPatternId, UIA_E_TIMEOUT,
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationSelectionPattern, IUIAutomationTreeWalker, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_IsControlElementPropertyId, UIA_IsEnabledPropertyId, UIA_IsKeyboardFocusablePropertyId,
    UIA_IsOffscreenPropertyId, UIA_LegacyIAccessibleDefaultActionPropertyId, UIA_LegacyIAccessibleRolePropertyId, UIA_NamePropertyId, UIA_PROPERTY_ID,
    UIA_IsPasswordPropertyId, UIA_SelectionPatternId, UIA_RangeValueValuePropertyId, UIA_SelectionItemIsSelectedPropertyId, UIA_ToggleToggleStatePropertyId, UIA_ValueValuePropertyId,
    UIA_RuntimeIdPropertyId, UIA_ScrollHorizontalScrollPercentPropertyId, UIA_ScrollHorizontallyScrollablePropertyId, UIA_ScrollVerticalScrollPercentPropertyId, UIA_ScrollVerticallyScrollablePropertyId,
};

/// Pool threads join the process's multithreaded apartment, which this keeps alive.
pub fn ensure_mta() {
    static MTA: Once = Once::new();
    MTA.call_once(|| {
        // The cookie is never released: the apartment lives as long as the process.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

const CONTROL_TYPES: [&str; 41] = [
    "Button", "Calendar", "CheckBox", "ComboBox", "Edit", "Hyperlink", "Image", "ListItem", "List", "Menu", "MenuBar", "MenuItem", "ProgressBar", "RadioButton", "ScrollBar", "Slider",
    "Spinner", "StatusBar", "Tab", "TabItem", "Text", "ToolBar", "ToolTip", "Tree", "TreeItem", "Custom", "Group", "Thumb", "DataGrid", "DataItem", "Document", "SplitButton", "Window",
    "Pane", "Header", "HeaderItem", "Table", "TitleBar", "Separator", "SemanticZoom", "AppBar",
];

/// A UIA control type id's name without "Control" (`Button`); `Unknown` outside the known range.
pub fn control_type_name(id: i32) -> &'static str {
    id.checked_sub(50000).and_then(|index| usize::try_from(index).ok()).and_then(|index| CONTROL_TYPES.get(index)).copied().unwrap_or("Unknown")
}

const PROPERTIES: [UIA_PROPERTY_ID; 21] = [
    UIA_RuntimeIdPropertyId,
    UIA_ControlTypePropertyId,
    UIA_NamePropertyId,
    UIA_AutomationIdPropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_IsEnabledPropertyId,
    UIA_IsControlElementPropertyId,
    UIA_IsKeyboardFocusablePropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_LegacyIAccessibleRolePropertyId,
    UIA_LegacyIAccessibleDefaultActionPropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_ScrollVerticallyScrollablePropertyId,
    UIA_ScrollHorizontallyScrollablePropertyId,
    UIA_ScrollVerticalScrollPercentPropertyId,
    UIA_ScrollHorizontalScrollPercentPropertyId,
    UIA_IsPasswordPropertyId,
    UIA_ValueValuePropertyId,
    UIA_RangeValueValuePropertyId,
    UIA_ToggleToggleStatePropertyId,
    UIA_SelectionItemIsSelectedPropertyId,
];

pub struct WindowTree {
    cache: IUIAutomationCacheRequest,
    walker: IUIAutomationTreeWalker,
    root: IUIAutomationElement,
    /// The whole control view came in one call: children are read from the cache.
    prefetched: bool,
    automation: IUIAutomation,
    hwnd: isize,
    /// The app took so long over some children that they may be missing.
    failed: Cell<bool>,
    scaled: bool,
    /// A list with rows out of view was met.
    long: Cell<bool>,
}

/// A window whose whole tree takes longer than this and still does not come in one call is read element by element,
/// without trying again, for [`SLOW_FOR`].
const SLOW_PREFETCH: Duration = Duration::from_secs(1);
const SLOW_FOR: Duration = Duration::from_secs(300);
static SLOW: Mutex<Option<HashMap<isize, Instant>>> = Mutex::new(None);

/// Whether the window's tree was too slow to read in one call a moment ago, so the window may still be busy with it.
pub fn is_slow(hwnd: isize) -> bool {
    SLOW.lock().unwrap().get_or_insert_default().get(&hwnd).is_some_and(|since| since.elapsed() < SLOW_FOR)
}

/// The WPF windows read whole without meeting a long list. One not known is read element by element first: a WPF list
/// that does not virtualize makes a call for the whole tree time out, and the app is busy for 5 s in all (2,000 rows,
/// 2026-12-23).
static SHORT_WPF: Mutex<BTreeSet<isize>> = Mutex::new(BTreeSet::new());

fn is_wpf(hwnd: isize) -> bool {
    let mut class = [0u16; 128];
    let length = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..length]).starts_with("HwndWrapper[")
}

/// Waits until the window answers UI Automation quickly again. An app goes on with a call that timed out (WPF for 3 s
/// more), and meanwhile its elements are missing from other answers without an error.
fn wait_until_free(hwnd: isize) {
    let Some(automation) = automation() else { return };
    let Ok(walker) = (unsafe { automation.ControlViewWalker() }) else { return };
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(4) {
        let asked = Instant::now();
        let _ = unsafe { automation.ElementFromHandle(HWND(hwnd as *mut _)).and_then(|root| walker.GetLastChildElement(&root)) };
        if asked.elapsed() < Duration::from_millis(200) {
            return;
        }
    }
}

/// A Win32 list of more rows is not read in one call: that costs over a millisecond a row, and neither the timeouts
/// below nor giving up on it end it (three lists of 2,000 rows took 8 s to fail, and the window answered nothing
/// else meanwhile; 2026-12-23).
const MANY_ROWS: usize = 200;

/// Whether a Win32 list box, list view or tree in the window holds more than [`MANY_ROWS`].
fn has_long_list(hwnd: isize) -> bool {
    unsafe extern "system" fn look(hwnd: HWND, found: LPARAM) -> BOOL {
        let mut class = [0u16; 128];
        let length = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
        // Windows Forms puts its own words around the class: WindowsForms10.SysListView32.app.0.1.
        let class = String::from_utf16_lossy(&class[..length]).to_ascii_uppercase();
        let counts = [("LISTBOX", LB_GETCOUNT), ("SYSLISTVIEW32", LVM_GETITEMCOUNT), ("SYSTREEVIEW32", TVM_GETCOUNT)];
        let Some((_, message)) = counts.into_iter().find(|(name, _)| class.contains(name)) else { return true.into() };
        let mut rows = 0usize;
        unsafe { SendMessageTimeoutW(hwnd, message, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 200, Some(&mut rows)) };
        // LB_ERR is -1.
        let long = rows > MANY_ROWS && rows as i32 > 0;
        if long {
            unsafe { *(found.0 as *mut bool) = true };
        }
        (!long).into()
    }
    let mut found = false;
    let _ = unsafe { EnumChildWindows(Some(HWND(hwnd as *mut _)), Some(look), LPARAM(&mut found as *mut bool as isize)) };
    found
}

/// More children than this are a long list, of which only the part in view is looked for.
const LONG: usize = 50;
/// The part in view ends after this many siblings in a row that are not.
const OUT_OF_VIEW: usize = 10;
/// The list's first children are past the view when this many of them are in it (more than a scroll bar and a header,
/// which always are) and this many of the last read are not.
const PASSED: usize = 5;
/// Levels climbed from what a point shows to the list's own row.
const ROW_DEPTH: usize = 30;

fn overlap(a: RECT, b: RECT) -> Option<RECT> {
    let both = RECT { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) };
    (both.right > both.left && both.bottom > both.top).then_some(both)
}

/// Whether a call gave up on an app that did not answer in time.
pub fn is_timeout(error: &windows::core::Error) -> bool {
    error.code().0 as u32 == UIA_E_TIMEOUT
}

/// Scrolls to the row named `title` (ignoring case) in a Win32 list box of the window, which gives UI Automation no way
/// to; whether there is one.
fn show_list_box_row(hwnd: isize, title: &str) -> bool {
    struct Look {
        title: Vec<u16>,
        found: bool,
    }
    unsafe extern "system" fn look(hwnd: HWND, look: LPARAM) -> BOOL {
        let look = unsafe { &mut *(look.0 as *mut Look) };
        let mut class = [0u16; 128];
        let length = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
        if String::from_utf16_lossy(&class[..length]).to_ascii_uppercase().contains("LISTBOX") {
            let send = |message, wparam, lparam, answer: &mut usize| unsafe { SendMessageTimeoutW(hwnd, message, WPARAM(wparam), LPARAM(lparam), SMTO_ABORTIFHUNG, 1000, Some(answer)) }.0 != 0;
            let (mut row, mut answer) = (0usize, 0usize);
            // The system carries the text to the other process. LB_ERR is -1, also where a search starts at the top.
            if send(LB_FINDSTRINGEXACT, usize::MAX, look.title.as_ptr() as isize, &mut row) && row as i32 >= 0 {
                look.found = send(LB_SETTOPINDEX, row, 0, &mut answer);
            }
        }
        (!look.found).into()
    }
    let mut search = Look { title: title.encode_utf16().chain([0]).collect(), found: false };
    let _ = unsafe { EnumChildWindows(Some(HWND(hwnd as *mut _)), Some(look), LPARAM(&mut search as *mut Look as isize)) };
    search.found
}

/// Whether the system scales the window, its app not being aware of the display's DPI.
fn is_scaled(hwnd: isize) -> bool {
    let hwnd = HWND(hwnd as *mut _);
    let (mut x, mut y) = (0, 0);
    let known = unsafe { GetDpiForMonitor(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut x, &mut y) };
    known.is_ok() && unsafe { GetDpiForWindow(hwnd) } != x
}


/// How long one UI Automation call may wait for a provider: an app that hangs mid-walk costs at most this.
const CONNECTION_TIMEOUT_MS: u32 = 1000;
const TRANSACTION_TIMEOUT_MS: u32 = 2000;

/// A UI Automation client whose calls give up on a provider after the timeouts above.
pub fn automation() -> Option<IUIAutomation> {
    ensure_mta();
    let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }.ok()?;
    if let Ok(bounded) = automation.cast::<IUIAutomation2>() {
        unsafe {
            let _ = bounded.SetConnectionTimeout(CONNECTION_TIMEOUT_MS);
            let _ = bounded.SetTransactionTimeout(TRANSACTION_TIMEOUT_MS);
        }
    }
    Some(automation)
}

impl WindowTree {
    /// The tree of the window `hwnd`; `None` when UI Automation cannot reach it (an elevated window, one that
    /// closed).
    pub fn new(hwnd: isize) -> Option<WindowTree> {
        let automation = automation()?;
        let cache = unsafe { automation.CreateCacheRequest() }.ok()?;
        for property in PROPERTIES {
            unsafe { cache.AddProperty(property) }.ok()?;
        }
        let walker = unsafe { automation.ControlViewWalker() }.ok()?;
        let root = unsafe { automation.ElementFromHandleBuildCache(HWND(hwnd as *mut _), &cache) }.ok()?;
        Some(WindowTree { cache, walker, root, prefetched: false, automation, hwnd, failed: Cell::new(false), long: Cell::new(false), scaled: is_scaled(hwnd) })
    }

    /// The window's whole control view, fetched in one cross-process call (several times faster than asking for
    /// each element: Chrome's 2,700 elements in 0.3 s, not 1.5 s); `None` also when the call fails or times out (a
    /// tree too big for one transaction), and without trying when it is known to be slow, for the caller to walk it
    /// element by element.
    pub fn prefetched(hwnd: isize) -> Option<WindowTree> {
        if is_slow(hwnd) || has_long_list(hwnd) || is_wpf(hwnd) && !SHORT_WPF.lock().unwrap().contains(&hwnd) {
            return None;
        }
        let started = Instant::now();
        let tree = WindowTree::prefetch(hwnd);
        if tree.is_none() && started.elapsed() > SLOW_PREFETCH {
            let mut slow_windows = SLOW.lock().unwrap();
            let slow = slow_windows.get_or_insert_default();
            slow.retain(|_, since| since.elapsed() < SLOW_FOR);
            slow.insert(hwnd, Instant::now());
            drop(slow_windows);
            wait_until_free(hwnd);
        }
        tree
    }

    /// Scrolls to the element named exactly `title` (ignoring case), which is not in view; whether there is one. `lists`
    /// are the window's: a list that makes its rows only as they come into view is asked for the row itself.
    pub fn bring_into_view(&self, title: &str, role: Option<&str>, lists: &[IUIAutomationElement]) -> bool {
        if show_list_box_row(self.hwnd, title) {
            return true;
        }
        let show = |row: IUIAutomationElement| unsafe {
            if let Ok(row) = row.GetCurrentPatternAs::<IUIAutomationVirtualizedItemPattern>(UIA_VirtualizedItemPatternId) {
                let _ = row.Realize();
            }
            row.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId).and_then(|row| row.ScrollIntoView()).is_ok()
        };
        let name = VARIANT::from(BSTR::from(title));
        for list in lists {
            let row = unsafe { list.GetCurrentPatternAs::<IUIAutomationItemContainerPattern>(UIA_ItemContainerPatternId).and_then(|list| list.FindItemByProperty(None, UIA_NamePropertyId, &name)) };
            if row.is_ok_and(show) {
                return true;
            }
        }
        let condition = || unsafe {
            let named = self.automation.CreatePropertyConditionEx(UIA_NamePropertyId, &name, PropertyConditionFlags_IgnoreCase)?;
            match role.and_then(|role| CONTROL_TYPES.iter().position(|known| known.eq_ignore_ascii_case(role))) {
                Some(index) => self.automation.CreateAndCondition(&named, &self.automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(50000 + index as i32))?),
                None => Ok(named),
            }
        };
        let Ok(condition) = condition() else { return false };
        // Over all of a window with long Win32 lists the call times out; over one list it takes 0.3 to 2 s.
        if has_long_list(self.hwnd) {
            return lists.iter().any(|list| unsafe { list.FindFirst(TreeScope_Children, &condition) }.is_ok_and(show));
        }
        unsafe { self.root.FindFirst(TreeScope_Descendants, &condition) }.is_ok_and(show)
    }

    /// The row named exactly `title` (ignoring case) in one of `lists`, asked of the list itself: where another window
    /// covers it, a long list's rows in view cannot be told from what the screen shows. 0.3 to 2 s a list of 2,000 rows.
    pub fn row_named(&self, title: &str, lists: &[IUIAutomationElement]) -> Option<IUIAutomationElement> {
        let named = unsafe { self.automation.CreatePropertyConditionEx(UIA_NamePropertyId, &VARIANT::from(BSTR::from(title)), PropertyConditionFlags_IgnoreCase) }.ok()?;
        lists.iter().find_map(|list| unsafe { list.FindFirstBuildCache(TreeScope_Children, &named, &self.cache) }.ok())
    }

    /// The whole tree was read element by element: whether it can come in one call next time.
    pub fn read_whole(&self) {
        if !self.prefetched && !self.long.get() && !self.failed.get() && is_wpf(self.hwnd) {
            SHORT_WPF.lock().unwrap().insert(self.hwnd);
        }
    }

    fn prefetch(hwnd: isize) -> Option<WindowTree> {
        let automation = automation()?;
        let cache = unsafe { automation.CreateCacheRequest() }.ok()?;
        for property in PROPERTIES {
            unsafe { cache.AddProperty(property) }.ok()?;
        }
        unsafe {
            cache.SetTreeScope(windows::Win32::UI::Accessibility::TreeScope_Subtree).ok()?;
            cache.SetTreeFilter(&automation.ControlViewCondition().ok()?).ok()?;
        }
        let walker = unsafe { automation.ControlViewWalker() }.ok()?;
        let root = unsafe { automation.ElementFromHandleBuildCache(HWND(hwnd as *mut _), &cache) }.ok()?;
        Some(WindowTree { cache, walker, root, prefetched: true, automation, hwnd, failed: Cell::new(false), long: Cell::new(false), scaled: is_scaled(hwnd) })
    }

    /// The element's place. In a window the system scales, a row found by point comes with a place that is not scaled,
    /// and so do its siblings; asked again, it answers with the right one (2026-12-23).
    fn place(&self, element: &IUIAutomationElement) -> RECT {
        let asked = if self.scaled && !self.prefetched { unsafe { element.CurrentBoundingRectangle() }.ok() } else { None };
        asked.unwrap_or_else(|| unsafe { element.CachedBoundingRectangle() }.unwrap_or_default())
    }

    /// The children of a long list that are in view, found from what the screen shows inside it, so a list of
    /// thousands costs no more than what is seen of it; `None` when no point of it shows one.
    /// `known` are children read already, whose places say where the others may be.
    fn in_view(&self, list: &IUIAutomationElement, known: &[IUIAutomationElement], limit: usize) -> Option<Vec<IUIAutomationElement>> {
        let view = overlap(self.place(list), self.place(&self.root))?;
        let at = |start: i32, end: i32, eighths: i32| start + (end - start) * eighths / 8;
        let column = known.iter().rev().map(|row| self.place(row)).find(|rect| rect.right > rect.left && rect.left < view.right && rect.right > view.left).map(|rect| (rect.left + rect.right) / 2);
        let across: Vec<i32> = column.into_iter().chain([4, 1, 7].map(|eighths| at(view.left, view.right, eighths))).collect();
        // A list may stand in several columns or parts: each point that shows a row not found yet starts one.
        let mut parts: Vec<Vec<IUIAutomationElement>> = Vec::new();
        let mut places: Vec<RECT> = Vec::new();
        for point in [4, 2, 6, 1, 7].into_iter().flat_map(|down| across.iter().map(move |&x| POINT { x, y: at(view.top, view.bottom, down) })) {
            let holds = |rect: &RECT| {
                (rect.left..rect.right).contains(&point.x) && (rect.top..rect.bottom).contains(&point.y)
            };
            if places.iter().any(holds) || parts.iter().map(Vec::len).sum::<usize>() >= limit {
                continue;
            }
            let Some(row) = self.child_at(list, point) else { continue };
            // A tree's row is found beside its text too, outside its place.
            if places.contains(&self.place(&row)) {
                continue;
            }
            let mut rows = self.rows_from(list, &row, view, point.x, limit, false);
            rows.reverse();
            rows.push(row.clone());
            rows.extend(self.rows_from(list, &row, view, point.x, limit, true));
            places.extend(rows.iter().map(|row| self.place(row)));
            parts.push(rows);
        }
        parts.sort_by_key(|rows| {
            let first = self.place(&rows[0]);
            (first.left, first.top)
        });
        let rows: Vec<_> = parts.into_iter().flatten().take(limit).collect();
        (!rows.is_empty()).then_some(rows)
    }

    /// The siblings in `view` after `row` (or before it), nearest first; `row` is at `x`.
    fn rows_from(&self, list: &IUIAutomationElement, row: &IUIAutomationElement, view: RECT, x: i32, limit: usize, after: bool) -> Vec<IUIAutomationElement> {
        // A Windows Forms list box gives its rows no id, and takes 70-85 ms to step to the next at row 1,500 (2026-12-23):
        // its rows are found by point alone. So are those of a window the system scales, for their places.
        if self.scaled || cached_runtime_id(row).is_none() {
            return self.rows_by_point(list, row, view, x, limit, after);
        }
        let (mut found, mut current, mut missed) = (Vec::new(), row.clone(), 0);
        while missed < OUT_OF_VIEW && found.len() < limit {
            let next = unsafe {
                if after { self.walker.GetNextSiblingElementBuildCache(&current, &self.cache) } else { self.walker.GetPreviousSiblingElementBuildCache(&current, &self.cache) }
            };
            let Ok(next) = next else { break };
            if overlap(self.place(&next), view).is_some() {
                missed = 0;
                found.push(next.clone());
            } else {
                missed += 1;
            }
            current = next;
        }
        self.long.set(self.long.get() || missed == OUT_OF_VIEW);
        found
    }

    /// The rows below `row` (or above it) down the column `x`, as far as the screen shows them.
    fn rows_by_point(&self, list: &IUIAutomationElement, row: &IUIAutomationElement, view: RECT, x: i32, limit: usize, below: bool) -> Vec<IUIAutomationElement> {
        let mut found = Vec::new();
        let mut last = self.place(row);
        while found.len() < limit {
            let y = if below { last.bottom + 1 } else { last.top - 2 };
            if !(view.top..view.bottom).contains(&y) {
                break;
            }
            let Some(next) = self.child_at(list, POINT { x, y }) else { break };
            let rect = self.place(&next);
            if if below { rect.bottom <= last.bottom } else { rect.top >= last.top } {
                break;
            }
            found.push(next);
            last = rect;
        }
        found
    }

    /// The child of `list` that the point shows; `None` where another window covers it.
    fn child_at(&self, list: &IUIAutomationElement, point: POINT) -> Option<IUIAutomationElement> {
        if !crate::tree::shows(self.hwnd, (point.x as i64, point.y as i64)) {
            return None;
        }
        let mut element = unsafe { self.automation.ElementFromPointBuildCache(point, &self.cache) }.ok()?;
        for _ in 0..ROW_DEPTH {
            let parent = unsafe { self.walker.GetParentElementBuildCache(&element, &self.cache) }.ok()?;
            if unsafe { self.automation.CompareElements(&parent, list) }.is_ok_and(|same| same.as_bool()) {
                return Some(element);
            }
            element = parent;
        }
        None
    }
}

fn cached(element: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> Option<VARIANT> {
    unsafe { element.GetCachedPropertyValue(property) }.ok()
}

fn cached_bool(element: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> bool {
    cached(element, property).and_then(|value| bool::try_from(&value).ok()).unwrap_or(false)
}

fn cached_f64(element: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> f64 {
    cached(element, property).and_then(|value| f64::try_from(&value).ok()).unwrap_or(0.0)
}

fn cached_i32(element: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> Option<i32> {
    cached(element, property).and_then(|value| i32::try_from(&value).ok())
}

fn cached_text(element: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> String {
    cached(element, property).and_then(|value| BSTR::try_from(&value).ok()).map(|text| text.to_string()).unwrap_or_default()
}

/// The property when the element supports it: an unsupported one would otherwise read as its default (a toggle state
/// of "mixed", a range value of 0).
fn supported(element: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> Option<VARIANT> {
    unsafe { element.GetCachedPropertyValueEx(property, true) }.ok()
}

/// The name of what is selected in `element`, asked of the app itself (not cached).
fn selection(element: &IUIAutomationElement) -> Option<String> {
    let pattern: IUIAutomationSelectionPattern = unsafe { element.GetCurrentPatternAs(UIA_SelectionPatternId) }.ok()?;
    let selected = unsafe { pattern.GetCurrentSelection().ok()?.GetElement(0) }.ok()?;
    unsafe { selected.CurrentName() }.ok().map(|name| name.to_string())
}

/// What a field holds: its text, else its number (a slider's), else a combo box's selection (WPF's have no text).
fn field_value(element: &IUIAutomationElement, control_type: &str) -> String {
    let text = cached_text(element, UIA_ValueValuePropertyId);
    if !text.is_empty() {
        return text;
    }
    if control_type == "ComboBox" {
        return selection(element).unwrap_or_default();
    }
    let number = supported(element, UIA_RangeValueValuePropertyId).and_then(|value| f64::try_from(&value).ok()).filter(|number| number.is_finite());
    number.map(|number| ((number * 100.0).round() / 100.0).to_string()).unwrap_or_default()
}

/// The element's cached runtime id (a `VT_ARRAY | VT_I4`); `None` when the provider gives none.
fn cached_runtime_id(element: &IUIAutomationElement) -> Option<Vec<i32>> {
    use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData};
    use windows::Win32::System::Variant::{VT_ARRAY, VT_I4};
    let value = cached(element, UIA_RuntimeIdPropertyId)?;
    let inner = unsafe { &value.Anonymous.Anonymous };
    let array = unsafe { inner.Anonymous.parray };
    if inner.vt != (VT_ARRAY | VT_I4) || array.is_null() {
        return None;
    }
    let (low, high) = unsafe { (SafeArrayGetLBound(array, 1).ok()?, SafeArrayGetUBound(array, 1).ok()?) };
    let length = usize::try_from(high - low + 1).ok().filter(|&length| length > 0)?;
    let mut data = std::ptr::null_mut();
    unsafe { SafeArrayAccessData(array, &mut data) }.ok()?;
    let id = unsafe { std::slice::from_raw_parts(data as *const i32, length) }.to_vec();
    let _ = unsafe { SafeArrayUnaccessData(array) };
    Some(id)
}

impl TreeSource for WindowTree {
    type Node = IUIAutomationElement;
    type Identity = Vec<i32>;

    fn identity(&self, node: &IUIAutomationElement) -> Option<Vec<i32>> {
        cached_runtime_id(node)
    }

    fn root(&self) -> Option<IUIAutomationElement> {
        Some(self.root.clone())
    }

    /// One sibling at a time, so the cap also bounds what the provider is asked for. Of more than it lists, those in
    /// view.
    fn children(&self, node: &IUIAutomationElement, limit: usize) -> Vec<IUIAutomationElement> {
        let mut children = Vec::new();
        if self.prefetched {
            let Ok(array) = (unsafe { node.GetCachedChildren() }) else { return children };
            let length = unsafe { array.Length() }.unwrap_or(0).max(0) as usize;
            let all = || (0..length).filter_map(|i| unsafe { array.GetElement(i as i32) }.ok());
            if length > limit {
                let window = self.place(&self.root);
                children = all().filter(|child| overlap(self.place(child), window).is_some()).take(limit).collect();
            }
            return if children.is_empty() { all().take(limit).collect() } else { children };
        }
        let started = Instant::now();
        let first = unsafe { self.walker.GetFirstChildElementBuildCache(node, &self.cache) }.ok();
        // An app too busy to answer in time gives no error, only no children.
        self.failed.set(self.failed.get() || started.elapsed() > SLOW_PREFETCH);
        let mut next = first;
        while let Some(child) = next {
            if children.len() >= limit {
                break;
            }
            if children.len() == LONG {
                let window = self.place(&self.root);
                let shown = |child: &IUIAutomationElement| overlap(self.place(child), window).is_some();
                // At its top, the list is seen already, and what follows is below.
                if children.iter().filter(|child| shown(child)).count() >= PASSED && !children[LONG - PASSED..].iter().any(shown) {
                    self.long.set(true);
                    children.retain(shown);
                    return children;
                }
                if let Some(rows) = self.in_view(node, &children, limit) {
                    // What is read already may show too (a header, the first rows).
                    let places: Vec<RECT> = rows.iter().map(|row| self.place(row)).collect();
                    children.retain(|child| shown(child) && !places.contains(&self.place(child)));
                    children.extend(rows);
                    children.truncate(limit);
                    return children;
                }
            }
            next = unsafe { self.walker.GetNextSiblingElementBuildCache(&child, &self.cache) }.ok();
            children.push(child);
        }
        children
    }

    fn failed(&self) -> bool {
        self.failed.get()
    }

    fn props(&self, node: &IUIAutomationElement) -> ElementProps {
        let rect = self.place(node);
        let control_type = control_type_name(cached_i32(node, UIA_ControlTypePropertyId).unwrap_or(0));
        let password = cached_bool(node, UIA_IsPasswordPropertyId);
        ElementProps {
            control_type: control_type.to_string(),
            toggle: supported(node, UIA_ToggleToggleStatePropertyId).and_then(|value| i32::try_from(&value).ok()),
            selected: supported(node, UIA_SelectionItemIsSelectedPropertyId).and_then(|value| bool::try_from(&value).ok()).unwrap_or(false),
            password,
            value: if !password && VALUED_TYPES.contains(&control_type) { field_value(node, control_type) } else { String::new() },
            name: cached_text(node, UIA_NamePropertyId),
            automation_id: cached_text(node, UIA_AutomationIdPropertyId),
            enabled: cached_bool(node, UIA_IsEnabledPropertyId),
            offscreen: cached_bool(node, UIA_IsOffscreenPropertyId),
            control_element: cached_bool(node, UIA_IsControlElementPropertyId),
            keyboard_focusable: cached_bool(node, UIA_IsKeyboardFocusablePropertyId),
            rect: (rect.left as f64, rect.top as f64, rect.right as f64, rect.bottom as f64),
            legacy_role: cached_i32(node, UIA_LegacyIAccessibleRolePropertyId).map(|role| role as u32),
            legacy_default_action: cached_text(node, UIA_LegacyIAccessibleDefaultActionPropertyId),
            expand_collapse: cached_i32(node, UIA_ExpandCollapseExpandCollapseStatePropertyId),
            vertically_scrollable: cached_bool(node, UIA_ScrollVerticallyScrollablePropertyId),
            horizontally_scrollable: cached_bool(node, UIA_ScrollHorizontallyScrollablePropertyId),
            vertical_percent: cached_f64(node, UIA_ScrollVerticalScrollPercentPropertyId),
            horizontal_percent: cached_f64(node, UIA_ScrollHorizontalScrollPercentPropertyId),
        }
    }
}

/// How long a clicked field may take to get the focus.
const FOCUS_WAIT: Duration = Duration::from_millis(300);
/// How far above the element at a point its field is looked for: Chromium gives the text in it.
const FIELD_ANCESTORS: usize = 3;

/// Why text typed after a click at (x, y) would not go into the field there. A disabled one leaves the focus where it
/// was: in WinForms and WPF the text went into the field used before, and with `clear` replaced what that held
/// (2026-12-23). `None` where no field is, and when UI Automation does not tell.
pub fn typing_refusal(x: i32, y: i32) -> Option<String> {
    let automation = automation()?;
    let is_field = |element: &IUIAutomationElement| unsafe { element.CurrentControlType() }.is_ok_and(|kind| kind == windows::Win32::UI::Accessibility::UIA_EditControlTypeId);
    let hit = unsafe { automation.ElementFromPoint(windows::Win32::Foundation::POINT { x, y }) }.ok()?;
    let walker = unsafe { automation.ControlViewWalker() }.ok()?;
    let field = std::iter::successors(Some(hit), |inner| unsafe { walker.GetParentElement(inner) }.ok()).take(FIELD_ANCESTORS).find(is_field)?;
    let refusal = |why: &str| Some(format!("Nothing was typed: the field at ({x},{y}) {why}."));
    if unsafe { field.CurrentIsEnabled() }.is_ok_and(|enabled| !enabled.as_bool()) {
        return refusal("is disabled");
    }
    let value: Option<windows::Win32::UI::Accessibility::IUIAutomationValuePattern> = unsafe { field.GetCurrentPatternAs(windows::Win32::UI::Accessibility::UIA_ValuePatternId) }.ok();
    if value.is_some_and(|value| unsafe { value.CurrentIsReadOnly() }.is_ok_and(|only| only.as_bool())) {
        return refusal("is read-only");
    }
    // Only another field with the focus is a reason: what else has it may well pass the keys on.
    let elsewhere = || {
        unsafe { automation.GetFocusedElement() }.is_ok_and(|focused| {
            is_field(&focused) && unsafe { focused.CurrentBoundingRectangle() }.is_ok_and(|at| !(at.left..at.right).contains(&x) || !(at.top..at.bottom).contains(&y))
        })
    };
    let started = Instant::now();
    while elsewhere() {
        if started.elapsed() > FOCUS_WAIT {
            return refusal("did not take the focus");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// Whether the element at (x, y) in screen pixels is a password field; false when nothing can be read there.
pub fn is_password_at(x: i32, y: i32) -> bool {
    let Some(automation) = automation() else { return false };
    let point = windows::Win32::Foundation::POINT { x, y };
    unsafe { automation.ElementFromPoint(point) }.and_then(|element| unsafe { element.CurrentIsPassword() }).map(|password| password.as_bool()).unwrap_or(false)
}
