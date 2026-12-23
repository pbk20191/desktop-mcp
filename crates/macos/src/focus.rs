//! Getting a click to a window that is behind, and knowing that typed keys go where the click did.
use crate::apps::OnScreenWindow;
use crate::ax::Element;
use crate::snapshot::rect;
use crate::tuning::{AX_MESSAGING_TIMEOUT, FOCUS_POLL, FORWARD_WAIT, TOGGLE_WAIT};
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication};
use std::time::{Duration, Instant};

/// The window server's layer of open menus.
const MENU_LEVEL: i64 = 101;
/// How far up a page is looked for.
const MAX_DEPTH: usize = 60;
/// Roles that take text.
pub const FIELD_ROLES: &[&str] = &["AXTextField", "AXTextArea", "AXComboBox"];

/// The ordinary app's window under the point. Panels of other processes (Open and Save, the menu bar) are left alone:
/// their keys go through the app that shows them.
fn window_under(x: i64, y: i64) -> Option<(Element, i32, Option<u32>)> {
    let screen = OnScreenWindow::all();
    let covers = |window: &OnScreenWindow| (window.bounds.left..window.bounds.right).contains(&(x as f64)) && (window.bounds.top..window.bounds.bottom).contains(&(y as f64));
    let system = Element::system_wide();
    system.set_messaging_timeout(AX_MESSAGING_TIMEOUT);
    // Clicks go through a see-through window, which the window server lists all the same: the app of the element there
    // tells. A web page's element may be of a process without windows.
    let hit = system.at(x as f64, y as f64).and_then(|element| element.pid());
    let window = screen
        .iter()
        .find(|window| window.is_application() && Some(window.pid) == hit && covers(window))
        .or_else(|| OnScreenWindow::at(&screen, Some((x as f64, y as f64))).filter(|window| window.is_application()))?;
    // An open menu of the app covers it there, and would close.
    let menu = |over: &OnScreenWindow| over.pid == window.pid && over.layer == MENU_LEVEL && covers(over);
    if screen.iter().any(menu) {
        return None;
    }
    let regular = NSRunningApplication::runningApplicationWithProcessIdentifier(window.pid)?.activationPolicy() == NSApplicationActivationPolicy::Regular;
    let app = Element::application(window.pid);
    app.set_messaging_timeout(AX_MESSAGING_TIMEOUT);
    regular.then_some((app, window.pid, u32::try_from(window.window_id).ok()))
}

fn until(limit: Duration, done: impl Fn() -> bool) -> bool {
    let started = Instant::now();
    loop {
        if done() {
            return true;
        }
        if started.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(FOCUS_POLL);
    }
}

/// Makes the window under the point the one keys go to; an error when it cannot be. A left click on any other may do only
/// that: a web page never hears of it. Blocks on other apps: call it off the main thread.
pub fn bring_forward(x: i64, y: i64) -> Result<(), String> {
    let Some((app, pid, Some(id))) = window_under(x, y) else { return Ok(()) };
    let started = Instant::now();
    let front = app.attribute("AXFrontmost");
    if front.is_none() && started.elapsed().as_secs_f32() >= AX_MESSAGING_TIMEOUT * 0.9 {
        return Err(format!("Nothing was clicked: the app at ({x},{y}) is not answering."));
    }
    // An app without Accessibility does not say; the window server does.
    let is_front = || app.attribute("AXFrontmost").map_or_else(|| crate::apps::frontmost() == Some(pid), |front| front.is_true());
    let focused = || app.attribute("AXFocusedWindow").and_then(|window| crate::windows::number(window.element()?)) == Some(id);
    let windows = app.elements("AXWindows").unwrap_or_default();
    // A sheet, a pop-over or an alert is not among the windows by its number.
    let window = windows.iter().find(|window| crate::windows::number(window) == Some(id));
    let is = |window: &Element, name: &str| window.attribute(name).is_some_and(|value| value.is_true());
    let elsewhere = |window: &Element| rect(window).is_some_and(|(left, top, right, bottom)| !((left..right).contains(&(x as f64)) && (top..bottom).contains(&(y as f64))));
    if window.is_some_and(|window| !is(window, "AXModal")) && windows.iter().any(|other| is(other, "AXModal") && elsewhere(other)) {
        return Err(format!("Nothing was clicked: a dialog of the app blocks the window at ({x},{y})."));
    }
    if is_front() && focused() {
        return Ok(());
    }
    // A palette takes the focus only when something in it needs keys.
    let window = window.filter(|window| window.attribute("AXSubrole").is_some_and(|subrole| ["AXStandardWindow", "AXDialog"].contains(&subrole.text())));
    if let Some(window) = window {
        window.perform("AXRaise");
        window.set_bool("AXMain", true);
    }
    if !is_front() {
        crate::apps::activate(pid);
        if let Some(window) = window {
            window.perform("AXRaise");
        }
    }
    if until(FORWARD_WAIT, || is_front() && (window.is_none() || focused())) || is_front() {
        return Ok(());
    }
    Err(format!("Nothing was clicked: the window at ({x},{y}) did not come to the front."))
}

/// Why keys typed after a click at the point would not reach what is there; `None` when they do or it cannot be told.
/// Blocks on other apps: call it off the main thread.
pub fn typing_refusal(x: i64, y: i64) -> Option<String> {
    let (app, ..) = window_under(x, y)?;
    let system = Element::system_wide();
    let element = |of: &Element, name: &str| of.attribute(name).and_then(|value| value.element().cloned());
    let role = |of: &Element| of.attribute("AXRole").map(|role| role.text().to_string()).unwrap_or_default();
    let ours = || element(&system, "AXFocusedApplication").is_none_or(|focused| focused == app);
    if !until(TOGGLE_WAIT, ours) {
        return Some(format!("Nothing was typed: the window at ({x},{y}) did not come to the front, and keys would go to another app."));
    }
    let is_field = |element: &Element| FIELD_ROLES.contains(&role(element).as_str());
    let up = |from: Option<Element>| std::iter::successors(from, |inner| element(inner, "AXParent"));
    let field = up(system.at(x as f64, y as f64)).take(crate::secure_field::MAX_ANCESTORS).find(is_field);
    // A terminal's text area cannot be set either, and takes keys; it is in no page.
    let tells = |field: &Element| match role(field).as_str() {
        "AXTextField" => true,
        "AXTextArea" => up(Some(field.clone())).take(MAX_DEPTH).any(|above| role(&above) == "AXWebArea"),
        _ => false,
    };
    if field.as_ref().is_some_and(|field| field.settable("AXValue") == Some(false) && tells(field)) {
        return Some(format!("Nothing was typed: the field at ({x},{y}) is read-only."));
    }
    let focused = || element(&app, "AXFocusedUIElement").is_none_or(|focused| is_field(&focused));
    (field.is_some() && !until(TOGGLE_WAIT, focused)).then(|| format!("Nothing was typed: the field at ({x},{y}) did not take the focus."))
}
