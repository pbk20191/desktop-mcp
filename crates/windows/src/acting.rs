//! Acting on an element named rather than pointed at, through UI Automation: no pointer, no keyboard, no focus, so a
//! window other windows cover works too. What an element does not take that way is left to the caller's click.
#![allow(non_upper_case_globals)] // UI Automation's constants in patterns
use crate::tree::{classify, fallback_name, find_all, is_browser, shows, wait_for_page, ElementProps, Found, TreeSource};
use crate::uia::{is_timeout, WindowTree};
use crate::windows_list::TopWindow;
use desktop_mcp_core::element::{Act, Acted, FoundElement, Target};
use std::time::{Duration, Instant};
use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, PostMessageW, BM_CLICK};

/// How long looking for the element may take, over all of the app's windows.
const LOOK: Duration = Duration::from_secs(8);
/// After scrolling, before the element's place is read: apps move their rows a moment later.
const SCROLL_SETTLE: Duration = Duration::from_millis(150);
/// How long a field may take to show the text it was given: Chromium's page runs in another process, and is slow while
/// other windows cover it.
const VALUE_WAIT: Duration = Duration::from_millis(2500);
/// How long a check box may take to show its new state.
const TOGGLE_WAIT: Duration = Duration::from_millis(300);
/// How many elements a refusal lists.
const LISTED: usize = 6;

/// Types a text can be put in.
const FIELD_TYPES: [&str; 4] = ["Edit", "Document", "ComboBox", "Spinner"];

type Match = Found<IUIAutomationElement>;

/// The app's windows, menus and dialogs too, front first; without `app`, those of the focused window's.
fn windows(app: Option<&str>) -> Result<Vec<TopWindow>, String> {
    use crate::windows_list::{app_processes, foreground_root, shown_windows, top_windows_for};
    let shown = shown_windows();
    let processes = match app {
        Some(app) => app_processes(app, &top_windows_for(app)),
        None => shown.iter().filter(|window| Some(window.hwnd) == foreground_root()).map(|window| window.pid).collect(),
    };
    let windows: Vec<TopWindow> = shown.into_iter().filter(|window| processes.contains(&window.pid) && !window.minimized).collect();
    match (windows.is_empty(), app) {
        (false, _) => Ok(windows),
        (true, Some(app)) => Err(format!("Application '{app}' has no open window that is not minimized.")),
        (true, None) => Err("No window is focused; name the 'app'.".to_string()),
    }
}

fn center(element: &ElementProps) -> (f64, f64) {
    let (left, top, right, bottom) = element.rect;
    ((left + right) / 2.0, (top + bottom) / 2.0)
}

fn described(element: &ElementProps) -> String {
    format!("{} \"{}\"", element.control_type, fallback_name(element))
}

/// The matches that `act` can be meant for: a button's own label is a match as well, and so is a field's.
fn meant(matches: Vec<Match>, act: &Act, browser: bool) -> Vec<Match> {
    let fits = |found: &Match| match act {
        Act::SetText { .. } => FIELD_TYPES.contains(&found.props.control_type.as_str()),
        // A disabled button is still what is meant, not the text on it.
        _ => classify(&ElementProps { enabled: true, ..found.props.clone() }, browser).interactive,
    };
    let (fitting, others): (Vec<Match>, Vec<Match>) = matches.into_iter().partition(fits);
    let mut meant = if fitting.is_empty() && !matches!(act, Act::SetText { .. }) { others } else { fitting };
    // Two elements of one type at one place are one to the user.
    let mut places = Vec::new();
    meant.retain(|found| {
        let place = (found.props.control_type.clone(), found.props.rect);
        let new = !places.contains(&place);
        places.push(place);
        new
    });
    meant
}

/// The one element of `window` that is meant; `Ok(None)` when none is. An exact name wins over one that contains the
/// title, wherever in its list the element is.
fn find(window: &TopWindow, target: &Target, act: &Act, deadline: Instant) -> Result<Option<Match>, String> {
    let browser = is_browser(&window.exe);
    let look = || {
        let source = WindowTree::prefetched(window.hwnd).or_else(|| WindowTree::new(window.hwnd))?;
        let (matches, lists) = find_all(&source, &target.title, target.role.as_deref(), deadline);
        let (exact, partial): (Vec<Match>, Vec<Match>) = meant(matches, act, browser).into_iter().partition(|found| found.exact);
        Some((source, exact, partial, lists))
    };
    let Some((source, mut exact, partial, lists)) = look() else { return Ok(None) };
    if exact.is_empty() && Instant::now() < deadline && source.bring_into_view(&target.title, target.role.as_deref(), &lists) {
        std::thread::sleep(SCROLL_SETTLE);
        exact = look().map(|(_, exact, _, _)| exact).unwrap_or_default();
        if exact.is_empty() {
            exact.extend(source.row_named(&target.title, &lists).map(|node| Found { props: source.props(&node), node, exact: true }));
        }
    }
    let mut matches = if exact.is_empty() { partial } else { exact };
    if matches.len() > 1 {
        let mut listed: Vec<String> = matches.iter().take(LISTED).map(|found| (described(&found.props), center(&found.props))).map(|(name, (x, y))| format!("{name} at [{x:.0},{y:.0}]")).collect();
        if matches.len() > LISTED {
            listed.push("...".to_string());
        }
        return Err(format!("{} elements in \"{}\" match \"{}\"; name one exactly, add its role, or pass its loc: {}", matches.len(), window.title, target.title, listed.join(", ")));
    }
    Ok(matches.pop())
}

fn pattern<T: Interface>(element: &IUIAutomationElement, id: UIA_PATTERN_ID) -> Option<T> {
    unsafe { element.GetCurrentPatternAs(id) }.ok()
}

/// `call`'s outcome: an app that shows a dialog in answer answers only once that is closed.
fn done(call: windows::core::Result<()>, what: String) -> Option<Result<String, String>> {
    match call {
        Ok(()) => Some(Ok(what)),
        Err(error) if is_timeout(&error) => Some(Ok(format!("{what} (the app has not answered yet; it may show a dialog)"))),
        Err(_) => None,
    }
}

/// Clicks a Win32 button without waiting for what the app does then. UI Automation's own call ends only with the dialog
/// the button opens, and until then no other call reaches the window (a Snapshot took over 20 s; 2026-12-23).
fn click_win32_button(element: &IUIAutomationElement) -> Option<windows::core::Result<()>> {
    let hwnd = unsafe { element.CurrentNativeWindowHandle() }.ok().filter(|hwnd| !hwnd.is_invalid())?;
    let mut class = [0u16; 128];
    let length = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..length]).to_ascii_uppercase().contains("BUTTON").then(|| unsafe { PostMessageW(Some(hwnd), BM_CLICK, WPARAM(0), LPARAM(0)) })
}

/// What a click on it does; `None` when it takes no such call, or refused it.
fn press(found: &Match) -> Option<Result<String, String>> {
    let (element, name) = (&found.node, described(&found.props));
    let opens = || {
        let menu = pattern::<IUIAutomationExpandCollapsePattern>(element, UIA_ExpandCollapsePatternId)?;
        match unsafe { menu.CurrentExpandCollapseState() }.ok()? {
            ExpandCollapseState_LeafNode => None,
            ExpandCollapseState_Expanded => done(unsafe { menu.Collapse() }, format!("Closed {name}")),
            _ => done(unsafe { menu.Expand() }, format!("Opened {name}")),
        }
    };
    if matches!(found.props.control_type.as_str(), "MenuItem" | "ComboBox") {
        if let Some(opened) = opens() {
            return Some(opened);
        }
    }
    if let Some(toggle) = pattern::<IUIAutomationTogglePattern>(element, UIA_TogglePatternId) {
        return done(unsafe { toggle.Toggle() }, format!("Toggled {name}")).map(|toggled| {
            // Chromium's page answers before it has changed.
            let state = || unsafe { toggle.CurrentToggleState() }.ok();
            let (started, before) = (Instant::now(), found.props.toggle);
            let mut now = state();
            while now.map(|now| now.0) == before && started.elapsed() < TOGGLE_WAIT {
                std::thread::sleep(Duration::from_millis(20));
                now = state();
            }
            let state = match now.filter(|now| Some(now.0) != before) {
                Some(ToggleState_On) => " (now on)",
                Some(ToggleState_Off) => " (now off)",
                _ => "",
            };
            toggled.map(|text| text + state)
        });
    }
    if let Some(item) = pattern::<IUIAutomationSelectionItemPattern>(element, UIA_SelectionItemPatternId) {
        return done(unsafe { item.Select() }, format!("Selected {name}"));
    }
    if let Some(button) = pattern::<IUIAutomationInvokePattern>(element, UIA_InvokePatternId) {
        return done(click_win32_button(element).unwrap_or_else(|| unsafe { button.Invoke() }), format!("Pressed {name}"));
    }
    opens()
}

/// Whether it is a field of several lines in a page, Electron's too. Chromium changes a contenteditable one without
/// telling the page: the text shows, but the page would not send or save it. UI Automation shows no difference between
/// that and a textarea, so both are typed into (2026-12-23). Only web engines fill in these properties.
fn is_multiline_web_field(element: &IUIAutomationElement) -> bool {
    unsafe { element.CurrentAriaProperties() }.is_ok_and(|properties| properties.to_string().contains("multiline=true"))
}

/// Puts the text in the field; `None` when it takes no such call, or shows no sign of it and typing over it does no harm.
fn set_text(found: &Match, text: &str, clear: bool, at_start: bool) -> Option<Result<String, String>> {
    let name = described(&found.props);
    let field = pattern::<IUIAutomationValuePattern>(&found.node, UIA_ValuePatternId)?;
    if unsafe { field.CurrentIsReadOnly() }.is_ok_and(|only| only.as_bool()) {
        return Some(Err(format!("{name} is read-only.")));
    }
    if is_multiline_web_field(&found.node) {
        return None;
    }
    let password = found.props.password;
    // A password is never read: it can only be replaced.
    if password && !clear {
        return None;
    }
    let value = || unsafe { field.CurrentValue() }.map(|value| value.to_string()).unwrap_or_default();
    let before = if password { String::new() } else { value() };
    let wanted = match (clear, at_start) {
        (true, _) => text.to_string(),
        (false, true) => format!("{text}{before}"),
        (false, false) => format!("{before}{text}"),
    };
    unsafe { field.SetValue(&BSTR::from(wanted.as_str())) }.ok()?;
    if password {
        return Some(Ok(format!("Put {} characters in the password field {name}", text.chars().count())));
    }
    let started = Instant::now();
    let mut now = value();
    while now != wanted && started.elapsed() < VALUE_WAIT {
        std::thread::sleep(Duration::from_millis(20));
        now = value();
    }
    if now == before && wanted != before {
        // It may still come: typing the text as well could put it there twice.
        return (!clear).then(|| Ok(format!("Put \"{text}\" in {name} (it does not show it yet; look before typing it again)")));
    }
    // Either the app changed the text, or it still shows what an earlier call left: a covered Chromium page is late.
    let differs = if now == wanted { String::new() } else { format!(" (it shows \"{}\" so far; look before typing it again)", now.chars().take(200).collect::<String>()) };
    Some(Ok(format!("Put \"{text}\" in {name}{differs}")))
}

/// Finds the element and does `act` to it. Blocking: on the pool.
pub fn act_on(target: &Target, act: &Act) -> Result<Acted, String> {
    let deadline = Instant::now() + LOOK;
    let (mut found, mut blocked) = (None, None);
    for window in windows(target.app.as_deref())? {
        // The dialog in front of it takes the user's clicks too.
        if !unsafe { IsWindowEnabled(HWND(window.hwnd as *mut _)) }.as_bool() {
            blocked = Some(window.title);
            continue;
        }
        if !crate::tree::answers(window.hwnd) {
            continue;
        }
        wait_for_page(&window);
        if let Some(element) = find(&window, target, act, deadline)? {
            let exact = element.exact;
            if exact || found.is_none() {
                found = Some((window, element));
            }
            if exact {
                break;
            }
        }
    }
    let Some((window, found)) = found else {
        let kind = if matches!(act, Act::SetText { .. }) { "field" } else { "element" };
        let role = target.role.as_deref().map(|role| format!(" of role {role}")).unwrap_or_default();
        let blocked = blocked.map(|title| format!(" (a dialog blocks \"{title}\")")).unwrap_or_default();
        return Err(format!("No {kind} named \"{}\"{role} in {}{blocked}; call Snapshot to see what there is.", target.title, target.app.as_deref().unwrap_or("the focused app")));
    };
    let name = described(&found.props);
    if !found.props.enabled && *act != Act::Reveal {
        return Err(format!("{name} is disabled."));
    }
    let acted = match act {
        Act::Press => press(&found),
        Act::SetText { text, clear, at_start } => set_text(&found, text, *clear, *at_start),
        Act::Point | Act::Reveal => None,
    };
    if let Some(acted) = acted {
        return acted.map(|text| Acted::Done(format!("{text} in \"{}\" ({})", window.title, window.app)));
    }
    let at = center(&found.props);
    if *act != Act::Reveal && !shows(window.hwnd, (at.0 as i64, at.1 as i64)) {
        return Err(format!("{name} needs a real click, and another window covers it; bring the app to the front with App switch, then try again."));
    }
    Ok(Acted::At(FoundElement { role: found.props.control_type.clone(), title: fallback_name(&found.props), center: at }))
}
