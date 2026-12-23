//! Acting on an element named rather than pointed at, through Accessibility: no pointer, no keyboard, no focus, so a
//! window other windows cover works too. What an element does not take that way is left to the caller's click.
use crate::apps::OnScreenWindow;
use crate::ax::{Element, Performed};
use crate::snapshot::{ask_for_tree, dialog, is_electron, rect, Listed, Rect};
use crate::tuning::{AX_MESSAGING_TIMEOUT, FIELD_WAIT, LOOK_LIMIT, PAGE_LOOK, PAGE_WAIT, SCROLL_SETTLE, TOGGLE_WAIT, VALUE_POLL};
use desktop_mcp_core::element::{Act, Acted, FoundElement, Target};
use std::time::{Duration, Instant};

/// Roles a text can be put in.
const FIELD_ROLES: &[&str] = &["AXTextField", "AXTextArea", "AXComboBox"];
/// Roles whose value is a state.
const TOGGLES: &[&str] = &["AXCheckBox", "AXRadioButton", "AXSwitch", "AXToggle"];
/// How many elements a refusal lists.
const LISTED: usize = 6;
/// How far up an element's parents are looked at.
const ANCESTORS: usize = 60;

fn center((left, top, right, bottom): Rect) -> (f64, f64) {
    ((left + right) / 2.0, (top + bottom) / 2.0)
}

fn contains(outer: Rect, inner: Rect) -> bool {
    outer.0 <= inner.0 && outer.1 <= inner.1 && outer.2 >= inner.2 && outer.3 >= inner.3
}

fn described(found: &Listed) -> String {
    format!("{} \"{}\"", found.role, found.name)
}

/// The title as compared: as a Snapshot row writes it, whatever its case.
fn plain(text: &str) -> String {
    text.replace(['\r', '\n'], " ").trim().to_lowercase()
}

/// Whether one of the element's names is `title`, or contains it (`Some(false)`).
pub fn named(names: &[String], title: &str) -> Option<bool> {
    let title = plain(&title.replace(r"\|", "|"));
    // Snapshot cuts a long name.
    let (start, cut) = title.strip_suffix('…').map_or((title.as_str(), false), |start| (start, true));
    let names: Vec<String> = names.iter().map(|name| plain(name)).filter(|name| !name.is_empty()).collect();
    if names.iter().any(|name| *name == title || (cut && name.starts_with(start))) {
        return Some(true);
    }
    names.iter().any(|name| name.contains(&title)).then_some(false)
}

/// The elements of `found` that `act` can be meant for: a button's own label is a match as well.
fn meant(found: Vec<Listed>, act: &Act) -> Vec<Listed> {
    let text = matches!(act, Act::SetText { .. });
    let (fitting, others): (Vec<Listed>, Vec<Listed>) = found.into_iter().partition(|found| if text { FIELD_ROLES.contains(&found.role.as_str()) } else { found.interactive });
    let mut fitting = if fitting.is_empty() && !text { others } else { fitting };
    // One inside another (a cell and its picture, a link and its image) is one to the user: what can be pressed, else
    // the outer one, which the walk gives first.
    let mut kept: Vec<Listed> = Vec::new();
    for found in fitting.drain(..) {
        match kept.iter_mut().find(|kept| contains(kept.rect, found.rect) || contains(found.rect, kept.rect)) {
            Some(outer) if !presses(&outer.element) && presses(&found.element) => *outer = found,
            Some(_) => {}
            None => kept.push(found),
        }
    }
    kept
}

fn presses(element: &Element) -> bool {
    element.action_names().iter().any(|name| name == "AXPress")
}

struct Look {
    exact: Vec<Listed>,
    partial: Vec<Listed>,
    /// A web area with something in it was read.
    page: bool,
}

/// What of `root` matches, in view, or with `whole` anywhere in its lists and pages.
fn look(root: &Element, target: &Target, act: &Act, whole: bool, deadline: Instant) -> Look {
    let (mut exact, mut partial) = (Vec::new(), Vec::new());
    let page = crate::snapshot::elements(root, whole, deadline, &|name| named(&[name.to_string()], &target.title) == Some(true), &mut |found| {
        if target.role.as_ref().is_some_and(|role| !role.eq_ignore_ascii_case(&found.role)) {
            return;
        }
        match named(&found.names, &target.title) {
            Some(true) => exact.push(found),
            Some(false) => partial.push(found),
            None => {}
        }
    });
    Look { exact: meant(exact, act), partial: meant(partial, act), page }
}

/// The one element of `root` that is meant, whether by its exact name, and whether a page was read. An exact name wins
/// over one that contains the title, wherever in its list the element is.
fn find(root: &Element, window: &str, target: &Target, act: &Act, deadline: Instant) -> Result<(Option<(Listed, bool)>, bool), String> {
    let mut seen = look(root, target, act, false, deadline);
    if seen.exact.is_empty() {
        seen.exact = look(root, target, act, true, deadline).exact;
    }
    let is_exact = !seen.exact.is_empty();
    let mut matches = if is_exact { seen.exact } else { seen.partial };
    if matches.len() > 1 {
        let mut listed: Vec<String> = matches.iter().take(LISTED).map(|found| (described(found), center(found.rect))).map(|(name, (x, y))| format!("{name} at [{x:.0},{y:.0}]")).collect();
        if matches.len() > LISTED {
            listed.push("...".to_string());
        }
        return Err(format!("{} elements in \"{window}\" match \"{}\"; name one exactly, add its role, or pass its loc: {}", matches.len(), target.title, listed.join(", ")));
    }
    Ok((matches.pop().map(|found| (found, is_exact)), seen.page))
}

/// `action`'s outcome: an app that shows a dialog or a menu in answer answers only once that is closed.
fn perform(element: &Element, action: &str, what: String) -> Option<Result<String, String>> {
    match element.perform_once(action) {
        Performed::Done => Some(Ok(what)),
        Performed::NotAnswering => Some(Ok(format!("{what} (the app has not answered yet; it may show a dialog or a menu)"))),
        Performed::Unsupported => None,
        // It may have acted all the same: a click as well could do it twice.
        Performed::Failed => Some(Err(format!("The app answered \"{what}\" with an error; call Snapshot to see whether it was done."))),
    }
}

/// Waits up to `limit` for `read` to give what `done` takes; what it gave last.
fn wait_for<T>(limit: Duration, read: impl Fn() -> T, done: impl Fn(&T) -> bool) -> T {
    let started = Instant::now();
    loop {
        let now = read();
        if done(&now) || started.elapsed() >= limit {
            return now;
        }
        std::thread::sleep(VALUE_POLL);
    }
}

/// What a click on it does; `None` when it takes no such call.
fn press(found: &Listed) -> Option<Result<String, String>> {
    let (element, name) = (&found.element, described(found));
    if presses(element) {
        if !TOGGLES.contains(&found.role.as_str()) {
            return perform(element, "AXPress", format!("Pressed {name}"));
        }
        let state = || element.attribute("AXValue");
        let before = state();
        return perform(element, "AXPress", format!("Pressed {name}")).map(|pressed| {
            pressed.map(|text| match wait_for(TOGGLE_WAIT, state, |now| *now != before) {
                now if now == before => text,
                Some(now) if now.is_true() => text + " (now on)",
                Some(_) => text + " (now off)",
                None => text,
            })
        });
    }
    // A click on a row selects it.
    if matches!(found.role.as_str(), "AXRow" | "AXCell") {
        let row = if found.role == "AXRow" { element.clone() } else { element.attribute("AXParent")?.element()?.clone() };
        let table = row.attribute("AXParent")?.element()?.clone();
        if !table.is_settable("AXSelectedRows") || !table.set_elements("AXSelectedRows", std::slice::from_ref(&row)) {
            return None;
        }
        let selected = || table.elements("AXSelectedRows").unwrap_or_default();
        return (wait_for(TOGGLE_WAIT, selected, |now| *now == [row.clone()]) == [row.clone()]).then(|| Ok(format!("Selected {name}")));
    }
    None
}

/// Gives the field its own window's focus, wherever the user's is.
fn focus(field: &Element) {
    let focused = || field.attribute("AXFocused").is_some_and(|focused| focused.is_true());
    if !focused() && field.set_bool("AXFocused", true) {
        wait_for(TOGGLE_WAIT, focused, |now| *now);
    }
}

/// Puts the text in the field; `None` when typing it is left to do.
fn set_text(found: &Listed, text: &str, clear: bool, at_start: bool) -> Option<Result<String, String>> {
    let (field, name) = (&found.element, described(found));
    // A password is never read: it can only be replaced.
    if found.secure && !clear {
        return None;
    }
    // Chromium puts a text in a page's rich text field without telling the page, and shows no difference between that and
    // a plain one of several lines.
    if found.role == "AXTextArea" && ancestors(field).any(|above| role(&above) == "AXWebArea") {
        return None;
    }
    if !field.is_settable("AXValue") {
        return Some(Err(format!("{name} takes no text this way: it is read-only, or its app takes keys only; then pass its loc.")));
    }
    let value = || field.attribute("AXValue").map(|value| value.text().to_string()).unwrap_or_default();
    let before = if found.secure { String::new() } else { value() };
    let wanted = match (clear, at_start) {
        (true, _) => text.to_string(),
        (false, true) => format!("{text}{before}"),
        (false, false) => format!("{before}{text}"),
    };
    // AppKit tells an app of a new text in the field being edited, and changes any other without a word.
    focus(field);
    if !field.set_text("AXValue", &wanted) {
        return Some(Err(format!("{name} did not take the text; pass its loc to type it.")));
    }
    if found.secure {
        return Some(Ok(format!("Put {} characters in the password field {name}", text.chars().count())));
    }
    let now = wait_for(FIELD_WAIT, value, |now| *now == wanted);
    if now == before && wanted != before {
        // It may still come: typing the text as well could put it there twice.
        return Some(Err(format!("{name} does not show the text; look before trying again, or pass its loc to type it.")));
    }
    let differs = if now == wanted { String::new() } else { format!(" (it now holds \"{}\")", now.chars().take(200).collect::<String>()) };
    Some(Ok(format!("Put \"{text}\" in {name}{differs}")))
}

fn ancestors(element: &Element) -> impl Iterator<Item = Element> {
    std::iter::successors(element.attribute("AXParent").and_then(|parent| parent.element().cloned()), |element| element.attribute("AXParent")?.element().cloned()).take(ANCESTORS)
}

fn role(element: &Element) -> String {
    element.attribute("AXRole").map(|role| role.text().to_string()).unwrap_or_default()
}

/// Where the element shows: its centre when that is inside the window and the areas that scroll it.
fn shown_at(element: &Element) -> Option<(f64, f64)> {
    let (x, y) = center(rect(element).filter(|r| r.2 - r.0 > 1.0 && r.3 - r.1 > 1.0)?);
    let inside = |r: Rect| r.0 <= x && x < r.2 && r.1 <= y && y < r.3;
    ancestors(element).filter(|above| matches!(role(above).as_str(), "AXScrollArea" | "AXWebArea" | "AXWindow" | "AXSheet")).all(|above| rect(&above).is_none_or(inside)).then_some((x, y))
}

/// Brings the element into view; where it is then.
fn reveal(element: &Element) -> Option<(f64, f64)> {
    if let Some(at) = shown_at(element) {
        return Some(at);
    }
    element.perform_once("AXScrollToVisible");
    std::thread::sleep(SCROLL_SETTLE);
    if let Some(at) = shown_at(element) {
        return Some(at);
    }
    // Lists that do not know that action: by their scroll bar.
    let mut content = element.clone();
    for above in ancestors(element) {
        let bar = above.attribute("AXVerticalScrollBar").and_then(|bar| bar.element().cloned());
        if let (Some(bar), Some(view), Some(all), Some(own)) = (bar, rect(&above), rect(&content), rect(element)) {
            let hidden = (all.3 - all.1) - (view.3 - view.1);
            if hidden > 0.0 {
                bar.set_number("AXValue", ((center(own).1 - all.1 - (view.3 - view.1) / 2.0) / hidden).clamp(0.0, 1.0));
                std::thread::sleep(SCROLL_SETTLE);
            }
        }
        content = above;
    }
    shown_at(element)
}

/// Whether a click at `at` reaches the element: its app's window is the one there, and no other window of the app.
fn reaches(element: &Element, pid: i32, at: (f64, f64)) -> bool {
    if OnScreenWindow::at(&OnScreenWindow::all(), Some(at)).is_none_or(|window| window.pid != pid) {
        return false;
    }
    let Some(hit) = Element::system_wide().at(at.0, at.1) else { return true };
    let window = |element: &Element| element.attribute("AXWindow").and_then(|window| window.element().cloned());
    match (window(&hit), window(element)) {
        (Some(there), Some(own)) => there == own,
        _ => true,
    }
}

/// Where to look in an app: its dialog alone when it shows one, else its windows, the main one first; with the title
/// of a window a dialog blocks.
fn roots(pid: i32, app: &Element) -> (Vec<Element>, Option<String>) {
    let title = |window: &Element| window.attribute("AXTitle").map(|title| title.text().to_string()).unwrap_or_default();
    let main = app.attribute("AXMainWindow").and_then(|main| main.element().cloned());
    if let Some(dialog) = dialog(pid, app, &OnScreenWindow::all()) {
        return (vec![dialog.window], main.as_ref().map(title));
    }
    let mut windows = app.elements("AXWindows").unwrap_or_default();
    windows.retain(|window| !window.attribute("AXMinimized").is_some_and(|minimized| minimized.is_true()));
    windows.sort_by_key(|window| Some(window) != main.as_ref());
    (windows, None)
}

/// Finds the element in the apps `pids`, else in the front one, and does `act` to it. `owner` is the app whose menu bar
/// shows. Blocks: call it off the main thread.
pub fn act_on(pids: Vec<i32>, owner: Option<i32>, target: &Target, act: &Act) -> Result<Acted, String> {
    let pids = if target.app.is_some() { pids } else { crate::apps::frontmost().or(owner).into_iter().collect() };
    let deadline = Instant::now() + LOOK_LIMIT;
    let (mut best, mut blocked, mut any, mut hidden) = (None, None, false, false);
    for pid in pids {
        let app = Element::application(pid);
        app.set_messaging_timeout(AX_MESSAGING_TIMEOUT);
        let electron = is_electron(pid);
        if electron {
            ask_for_tree(pid);
        }
        let started = Instant::now();
        loop {
            let (windows, behind) = roots(pid, &app);
            blocked = blocked.or(behind);
            any |= !windows.is_empty();
            let mut page = false;
            for window in windows {
                let title = window.attribute("AXTitle").map(|title| title.text().to_string()).unwrap_or_default();
                let (found, has_page) = find(&window, &title, target, act, deadline)?;
                page |= has_page;
                if let Some((found, exact)) = found {
                    if exact || best.is_none() {
                        best = Some((pid, title, found, exact));
                    }
                    if exact {
                        break;
                    }
                }
            }
            // An Electron app's page comes 2 s after it is first asked for, and not while its window is covered.
            if !electron || page || best.is_some() {
                break;
            }
            if !OnScreenWindow::shows(&OnScreenWindow::all(), pid) {
                hidden = true;
                break;
            }
            if started.elapsed() >= PAGE_WAIT {
                break;
            }
            std::thread::sleep(PAGE_LOOK);
        }
        if best.is_none() && owner == Some(pid) {
            if let Some(bar) = app.attribute("AXMenuBar").and_then(|bar| bar.element().cloned()) {
                any = true;
                best = find(&bar, "menu bar", target, act, deadline)?.0.map(|(found, exact)| (pid, "menu bar".to_string(), found, exact));
            }
        }
        if best.as_ref().is_some_and(|(_, _, _, exact)| *exact) {
            break;
        }
    }
    let place = target.app.as_deref().unwrap_or("the focused app");
    let Some((pid, window, found, _)) = best else {
        if !any {
            return Err(match &target.app {
                Some(app) => format!("Application '{app}' has no open window that is not minimized."),
                None => "No window is focused; name the 'app'.".to_string(),
            });
        }
        if hidden {
            return Err(format!("Other windows cover {place} and its page cannot be read until it shows; bring it to the front with App switch, then try again."));
        }
        let kind = if matches!(act, Act::SetText { .. }) { "field" } else { "element" };
        let role = target.role.as_deref().map(|role| format!(" of role {role}")).unwrap_or_default();
        let blocked = blocked.map(|title| format!(" (a dialog blocks \"{title}\")")).unwrap_or_default();
        let stopped = if Instant::now() >= deadline { " so far as it could be read in time" } else { "" };
        return Err(format!("No {kind} named \"{}\"{role} in {place}{blocked}{stopped}; call Snapshot to see what there is.", target.title));
    };
    let name = described(&found);
    if !found.enabled && *act != Act::Reveal {
        return Err(format!("{name} is disabled."));
    }
    found.element.set_messaging_timeout(AX_MESSAGING_TIMEOUT);
    let acted = match act {
        Act::Press => press(&found),
        Act::SetText { text, clear, at_start } => set_text(&found, text, *clear, *at_start),
        Act::Point | Act::Reveal => None,
    };
    if let Some(acted) = acted {
        return acted.map(|text| Acted::Done(if window.is_empty() { text } else { format!("{text} in \"{window}\"") }));
    }
    let Some(at) = reveal(&found.element) else { return Err(format!("{name} could not be brought into view.")) };
    if *act != Act::Reveal && !reaches(&found.element, pid, at) {
        return Err(format!("{name} needs a real click, and another window covers it; bring the app to the front with App switch, then try again."));
    }
    // The first click on a window behind may only bring it to the front.
    if *act != Act::Reveal && FIELD_ROLES.contains(&found.role.as_str()) {
        focus(&found.element);
    }
    Ok(Acted::At(FoundElement { role: found.role, title: found.name, center: at }))
}
