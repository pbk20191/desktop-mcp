//! The Snapshot text from a known state.
mod support;
use desktop_mcp_core::snapshot::{AppStatus, BoundingBox, Meta, State, TreeNode, TreeState, WindowView};
use serde_json::json;
use std::rc::Rc;
use support::{call_tool, texts, FakeDesktop};

fn node(name: &str, metadata: Vec<(String, Meta)>) -> TreeNode {
    TreeNode { bounding_box: BoundingBox::from_edges(10.9, 20.0, 51.0, 41.0), name: name.into(), control_type: "AXButton".into(), window_name: "Safari".into(), metadata }
}

#[test]
fn an_app_line_names_the_app_in_english_too_when_that_differs() {
    let app = |name: &str, english: Option<&str>| WindowView { name: name.into(), status: AppStatus::Visible, bounding_box: BoundingBox::default(), pid: 1, bundle_id: "com.apple.x".into(), dialog: None, english_name: english.map(Into::into) };
    assert_eq!(app("시스템 설정", Some("System Settings")).description(), "시스템 설정 / System Settings (com.apple.x) - Visible");
    assert_eq!(app("Safari", Some("Safari")).description(), "Safari (com.apple.x) - Visible");
    assert_eq!(app("App\u{a0}Store", Some("App Store")).description(), "App\u{a0}Store (com.apple.x) - Visible");
    assert_eq!(app("Safari", None).description(), "Safari (com.apple.x) - Visible");
}

#[test]
fn the_snapshot_text() {
    let view = WindowView { name: "Docs".into(), status: AppStatus::Active, bounding_box: BoundingBox::default(), pid: 1, bundle_id: "com.apple.Safari".into(), dialog: Some(("Save?".into(), false)), english_name: None };
    let state = State {
        active: Some(view.clone()),
        windows: vec![view],
        tree: TreeState {
            interactive: vec![node("Back | Home\nPage", vec![]), node("Go", vec![("value".into(), Meta::Text("a\"b/ü".into())), ("checked".into(), Meta::Bool(true)), ("n".into(), Meta::Float(2.0))])],
            scrollable: vec![node("Page", vec![])],
        },
        coordinate_space: "macOS logical points".into(),
        trusted: false,
        screenshot: None,
        ..State::default()
    };
    let desktop = Rc::new(FakeDesktop::default());
    *desktop.snapshot_state.borrow_mut() = state;
    let answer = call_tool(&desktop, &["Snapshot"], "Snapshot", json!({"use_vision": true}));
    let dialog = "Docs (com.apple.Safari) - Active - dialog: \"Save?\" (behind other windows; switch to the app to reach it)";
    let header = "# id|control_type|name|coords|metadata (when any), under the \"## window\" they are in; a | in a name is \\|";
    let expected = format!(
        "{}\nFocused Window:\n{dialog}\n\nInput Coordinate Space:\nmacOS logical points\n\nOpen Applications:\n{dialog}\n\nList of Interactive Elements:\n{header}\n## Safari\n0|AXButton|Back \\| Home Page|(30,30)\n1|AXButton|Go|(30,30)|{{\"value\": \"a\\\"b/ü\", \"checked\": true, \"n\": 2}}\n\nList of Scrollable Elements:\n{header}\n## Safari\n2|AXButton|Page|(30,30)\n\nNote: Screenshot capture failed, so no annotated image is attached. The elements\nlisted above are still valid; call Snapshot again if you need the screenshot.\nIf this persists, grant Screen Recording in System Settings > Privacy & Security\n(or call Permissions with request=true).\n",
        desktop_mcp_core::permissions::ACCESSIBILITY_MESSAGE
    );
    let text = texts(&answer).remove(0);
    let (id, text) = text.split_once('\n').expect("the id's line");
    assert!(id.starts_with("Snapshot ") && id.len() == "Snapshot ".len() + 6, "{id}");
    assert_eq!(text, expected);
}

#[test]
fn since_an_earlier_snapshot_only_what_changed_is_listed() {
    let desktop = Rc::new(FakeDesktop::default());
    let show = |interactive: Vec<TreeNode>| *desktop.snapshot_state.borrow_mut() = State { trusted: true, tree: TreeState { interactive, scrollable: vec![] }, ..State::default() };
    let look = |arguments| texts(&call_tool(&desktop, &["Snapshot"], "Snapshot", arguments)).remove(0);
    let id = |text: &str| text["Snapshot ".len()..][..6].to_string();
    let on = |on: bool| node("Wrap", vec![("checked".into(), Meta::Bool(on))]);
    let still = || (0..9).map(|i| node(&format!("Still {i}"), vec![])).collect::<Vec<_>>();
    show([still(), vec![node("Same", vec![]), node("Same", vec![]), node("Old", vec![]), on(false)]].concat());
    let first = look(json!({}));
    let same = look(json!({"since": id(&first)}));
    assert!(same.contains("are those of") && !same.contains("Same"), "{same}");
    show([still(), vec![node("Same", vec![]), on(true), node("New", vec![])]].concat());
    let changed = look(json!({"since": id(&first)}));
    let rows = "## Safari\n~AXButton|Wrap|(30,30)|{\"checked\": true}\n+AXButton|New|(30,30)\n-AXButton|Same|(30,30)\n-AXButton|Old|(30,30)\n";
    assert!(changed.starts_with("Snapshot ") && changed.ends_with(rows), "{changed}");
    let retitled = |node: TreeNode| TreeNode { window_name: "* Safari".into(), ..node };
    show(still().into_iter().chain([node("Same", vec![]), node("Same", vec![]), node("Old", vec![]), on(true)]).map(retitled).collect());
    let retitled = look(json!({"since": id(&first)}));
    assert!(retitled.ends_with("## * Safari\n~AXButton|Wrap|(30,30)|{\"checked\": true}\n"), "{retitled}");
    // An id that names nothing, or a snapshot of something else, gives the whole list.
    for arguments in [json!({"since": "nosuch"}), json!({"since": id(&first), "app": "Safari"})] {
        let whole = look(arguments);
        assert!(whole.contains(", whole (") && whole.contains("Still 3"), "{whole}");
    }
}

#[test]
fn notes_and_hint_are_printed() {
    let state = State { coordinate_space: "physical pixels".into(), trusted: true, notes: vec!["Virtual desktop: Work (2 of 3)".into()], screenshot_hint: Some("Capture failed; call Snapshot again.".into()), ..State::default() };
    let text = desktop_mcp_core::snapshot::text(&state, true);
    assert!(text.contains("Input Coordinate Space:
physical pixels
Virtual desktop: Work (2 of 3)
"), "{text}");
    assert!(text.trim_end().ends_with("Capture failed; call Snapshot again."), "{text}");
    assert!(!text.contains("Screen Recording"), "{text}");
}
