//! Click, Type, Scroll, Move and Shortcut: the events they post, in order, and the pauses between them.
mod support;
use desktop_mcp_core::input::{Button, Event, Modifier};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use support::{call_tool, texts, FakeDesktop};

const TOOLS: &[&str] = &["Click", "Type", "Scroll", "Move", "Shortcut"];

fn call(desktop: &Rc<FakeDesktop>, name: &str, arguments: Value) -> Vec<String> {
    texts(&call_tool(desktop, TOOLS, name, arguments))
}
fn millis(desktop: &FakeDesktop) -> Vec<u128> {
    desktop.slept.borrow().iter().map(Duration::as_millis).collect()
}
fn down(x: f64, y: f64, button: Button, click: i64) -> Event {
    Event::Down { x, y, button, click }
}
fn up(x: f64, y: f64, button: Button, click: i64) -> Event {
    Event::Up { x, y, button, click }
}
fn key(key: &str, modifiers: &[Modifier]) -> [Event; 2] {
    [Event::KeyDown { key: key.to_string(), modifiers: modifiers.to_vec() }, Event::KeyUp { key: key.to_string(), modifiers: modifiers.to_vec() }]
}

#[test]
fn a_double_click_carries_its_click_states() {
    let desktop = Rc::new(FakeDesktop::default());
    assert_eq!(call(&desktop, "Click", json!({"loc": [1, 2], "button": "right", "clicks": 2})), ["Double right clicked at (1,2)."]);
    let b = Button::Right;
    assert_eq!(*desktop.posted.borrow(), [Event::Move { x: 1.0, y: 2.0 }, down(1.0, 2.0, b, 1), up(1.0, 2.0, b, 1), down(1.0, 2.0, b, 2), up(1.0, 2.0, b, 2)]);
    assert_eq!(millis(&desktop), [50, 30, 50]);
}

#[test]
fn without_accessibility_nothing_is_posted() {
    let desktop = Rc::new(FakeDesktop { untrusted: true, ..FakeDesktop::default() });
    for (name, arguments) in [
        ("Click", json!({"loc": [10, 10]})),
        ("Type", json!({"loc": [10, 10], "text": "x"})),
        ("Scroll", json!({"loc": [10, 10]})),
        ("Move", json!({"loc": [10, 10], "drag": true})),
        ("Shortcut", json!({"shortcut": "command+c"})),
    ] {
        assert_eq!(call(&desktop, name, arguments), [format!("Error executing tool {name}: {}", desktop_mcp_core::permissions::ACCESSIBILITY_MESSAGE)]);
    }
    assert!(desktop.posted.borrow().is_empty());
}

#[test]
fn malformed_shortcuts_press_nothing() {
    let desktop = Rc::new(FakeDesktop::default());
    assert_eq!(call(&desktop, "Shortcut", json!({"shortcut": "command+nosuchkey"})), ["Error executing tool Shortcut: Unknown key: nosuchkey"]);
    assert_eq!(call(&desktop, "Shortcut", json!({"shortcut": "command++c"})), ["Error executing tool Shortcut: shortcut must contain non-empty key names separated by '+'"]);
    assert!(desktop.posted.borrow().is_empty());
}

#[test]
fn typing_clicks_clears_places_the_caret_and_types() {
    let desktop = Rc::new(FakeDesktop::default());
    assert_eq!(call(&desktop, "Type", json!({"loc": [1, 2], "text": "hi\r\n\t", "clear": true, "caret_position": "end", "press_enter": true})), ["Typed hi\r\n\t at (1,2)."]);
    let expected: Vec<Event> = [
        vec![Event::Move { x: 1.0, y: 2.0 }, down(1.0, 2.0, Button::Left, 1), up(1.0, 2.0, Button::Left, 1)],
        key("a", &[Modifier::Command]).to_vec(),
        key("delete", &[]).to_vec(),
        key("right", &[Modifier::Command]).to_vec(),
        vec![Event::ReleaseModifiers, Event::Text("h".into()), Event::Text("i".into())],
        key("return", &[]).to_vec(),
        key("tab", &[]).to_vec(),
        key("return", &[]).to_vec(),
    ]
    .concat();
    assert_eq!(*desktop.posted.borrow(), expected);
    assert_eq!(millis(&desktop), [50, 100, 50, 50, 50, 50, 50, 20, 20, 10, 10, 10, 10, 50]);
}

#[test]
fn typing_into_a_password_field_never_echoes_the_text() {
    let desktop = Rc::new(FakeDesktop { secure_input: true, ..FakeDesktop::default() });
    assert_eq!(call(&desktop, "Type", json!({"loc": [10, 20], "text": "secret"})), ["Typed 6 characters into a secure field at (10,20)."]);
}

#[test]
fn an_abandoned_click_releases_the_button() {
    let desktop = Rc::new(FakeDesktop::default());
    let _held = desktop.hold_next_sleep();
    support::block_on(async {
        tokio::select! {
            biased;
            _ = desktop_mcp_core::input::click(desktop.as_ref(), 5, 6, Button::Left, 1) => panic!("the click finished while held"),
            _ = async {} => {}
        }
    });
    assert_eq!(*desktop.posted.borrow(), [Event::Move { x: 5.0, y: 6.0 }, down(5.0, 6.0, Button::Left, 1), up(5.0, 6.0, Button::Left, 1)]);
}

#[test]
fn type_uses_the_platform_chords() {
    let desktop = Rc::new(FakeDesktop { windows_keys: true, ..FakeDesktop::default() });
    call(&desktop, "Type", json!({"loc": [1, 2], "text": "", "clear": true, "caret_position": "start"}));
    let posted = desktop.posted.borrow();
    assert!(posted.windows(2).any(|pair| pair == key("a", &[Modifier::Control])), "{posted:?}");
    assert!(posted.windows(2).any(|pair| pair == key("home", &[Modifier::Control])), "{posted:?}");
    assert!(!posted.iter().any(|event| matches!(event, Event::KeyDown { modifiers, .. } if modifiers.contains(&Modifier::Command))), "{posted:?}");
}

#[test]
fn extra_keys_are_accepted_only_where_offered() {
    let mac = Rc::new(FakeDesktop::default());
    assert_eq!(call(&mac, "Shortcut", json!({"shortcut": "win+r"})), ["Error executing tool Shortcut: Unknown key: win"]);
    let windows = Rc::new(FakeDesktop { windows_keys: true, ..FakeDesktop::default() });
    assert_eq!(call(&windows, "Shortcut", json!({"shortcut": "win+r"})), ["Pressed win+r."]);
    assert!(windows.posted.borrow().contains(&Event::KeyDown { key: "r".into(), modifiers: vec![Modifier::Meta] }));
    assert_eq!(call(&windows, "Shortcut", json!({"shortcut": "shift+insert"})), ["Pressed shift+insert."]);
}

#[test]
fn input_names_the_window_it_reached() {
    let desktop = Rc::new(FakeDesktop { window: Some(("New chat".into(), "Claude".into())), ..FakeDesktop::default() });
    assert_eq!(call(&desktop, "Type", json!({"loc": [1, 2], "text": "hi"})), ["Typed hi at (1,2) in \"New chat\" (Claude)."]);
}

#[test]
fn a_refused_target_gets_no_input() {
    let desktop = Rc::new(FakeDesktop { refuse_input: Some("The window at (1,2) runs as administrator.".into()), ..FakeDesktop::default() });
    for (tool, arguments) in [("Click", json!({"loc": [1, 2]})), ("Type", json!({"loc": [1, 2], "text": "x"})), ("Scroll", json!({"loc": [1, 2]})), ("Move", json!({"loc": [1, 2]})), ("Shortcut", json!({"shortcut": "ctrl+c"}))] {
        assert_eq!(call(&desktop, tool, arguments), [format!("Error executing tool {tool}: The window at (1,2) runs as administrator.")]);
    }
    assert!(desktop.posted.borrow().is_empty());
}

#[test]
fn input_the_system_dropped_is_reported() {
    for (tool, arguments) in [("Click", json!({"loc": [1, 2]})), ("Type", json!({"loc": [1, 2], "text": "x"})), ("Scroll", json!({"loc": [1, 2]})), ("Move", json!({"loc": [1, 2]})), ("Shortcut", json!({"shortcut": "ctrl+c"}))] {
        let desktop = Rc::new(FakeDesktop { input_failure: RefCell::new(Some("Input was not delivered.".into())), ..FakeDesktop::default() });
        assert_eq!(call(&desktop, tool, arguments), [format!("Error executing tool {tool}: Input was not delivered.")]);
    }
}

#[test]
fn a_platform_that_takes_bursts_gets_them_between_the_keys() {
    let desktop = Rc::new(FakeDesktop { burst: Some(3), ..FakeDesktop::default() });
    call(&desktop, "Type", json!({"loc": [1, 2], "text": "abcd\ne"}));
    let typed: Vec<Event> = desktop.posted.borrow().iter().filter(|event| matches!(event, Event::Text(_) | Event::KeyDown { .. })).cloned().collect();
    assert_eq!(typed, [Event::Text("abc".into()), Event::Text("d".into()), Event::KeyDown { key: "return".into(), modifiers: vec![] }, Event::Text("e".into())]);
}

#[test]
fn an_element_is_acted_on_by_name_and_clicked_where_it_takes_no_such_act() {
    use desktop_mcp_core::element::{Act, Acted, FoundElement, Target};
    let direct = Rc::new(FakeDesktop { acted: Some(Ok(Acted::Done("Pressed Button \"Save\"".into()))), ..FakeDesktop::default() });
    assert_eq!(call(&direct, "Click", json!({"title": " Save ", "app": "Notes"})), ["Pressed Button \"Save\"."]);
    call(&direct, "Type", json!({"title": "Name", "text": "Kim", "clear": true}));
    let target = |title: &str, app: Option<&str>| Target { title: title.into(), role: None, app: app.map(Into::into) };
    assert_eq!(*direct.acts.borrow(), [(target("Save", Some("Notes")), Act::Press), (target("Name", None), Act::SetText { text: "Kim".into(), clear: true, at_start: false })]);
    assert!(direct.posted.borrow().is_empty());

    let at = Acted::At(FoundElement { role: "Button".into(), title: "Save".into(), center: (4.0, 5.0) });
    let pointed = Rc::new(FakeDesktop { acted: Some(Ok(at)), ..FakeDesktop::default() });
    assert_eq!(call(&pointed, "Click", json!({"title": "Save", "button": "right"})), ["Single right clicked at (4,5)."]);
    assert_eq!(pointed.acts.borrow()[0].1, Act::Point);
    assert_eq!(call(&pointed, "Scroll", json!({"title": "Save"})), ["In view: Button \"Save\" at [4,5]."]);
    assert_eq!(call(&pointed, "Click", json!({"title": "Save", "loc": [1, 2]})), ["Error executing tool Click: Pass loc or title, not both."]);
}

#[test]
fn text_typed_into_a_named_field_goes_around_all_it_holds() {
    use desktop_mcp_core::element::{Acted, FoundElement};
    let at = Acted::At(FoundElement { role: "TextArea".into(), title: "Notes".into(), center: (4.0, 5.0) });
    for (caret, arrow) in [("idle", "down"), ("end", "down"), ("start", "up")] {
        let desktop = Rc::new(FakeDesktop { acted: Some(Ok(at.clone())), ..FakeDesktop::default() });
        call(&desktop, "Type", json!({"title": "Notes", "text": "a\nb", "caret_position": caret}));
        assert!(desktop.posted.borrow().windows(2).any(|pair| pair == key(arrow, &[Modifier::Command])), "{caret}: {:?}", desktop.posted.borrow());
    }
}

#[test]
fn nothing_is_typed_or_cleared_when_the_field_did_not_get_the_focus() {
    let desktop = Rc::new(FakeDesktop { typing_refusal: Some("Nothing was typed."), ..FakeDesktop::default() });
    assert_eq!(call(&desktop, "Type", json!({"loc": [1, 2], "text": "hi", "clear": true})), ["Error executing tool Type: Nothing was typed."]);
    assert!(!desktop.posted.borrow().iter().any(|event| matches!(event, Event::Text(_) | Event::KeyDown { .. })));
}

#[test]
fn nothing_is_clicked_or_typed_when_the_window_stays_behind() {
    let desktop = Rc::new(FakeDesktop { stays_behind: Some("Nothing was clicked."), ..FakeDesktop::default() });
    assert_eq!(call(&desktop, "Click", json!({"loc": [1, 2]})), ["Error executing tool Click: Nothing was clicked."]);
    assert_eq!(call(&desktop, "Type", json!({"loc": [1, 2], "text": "hi"})), ["Error executing tool Type: Nothing was clicked."]);
    assert!(desktop.posted.borrow().is_empty());
}
