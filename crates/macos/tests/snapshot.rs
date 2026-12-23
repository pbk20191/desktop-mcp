//! A real snapshot, read-only: apps are listed, and with Accessibility, elements with unique ids.
use desktop_mcp_macos::snapshot::state;

#[test]
fn a_snapshot_lists_apps_and_elements() {
    let (state, _) = state(None, None);
    assert!(!state.coordinate_space.is_empty());
    if !state.trusted {
        return eprintln!("    skipped: Accessibility is not granted to the test runner");
    }
    assert!(!state.tree.interactive.is_empty(), "the Dock and the menu bar always have elements");
    let text = state.tree.interactive_text();
    assert!(text.starts_with("# id|control_type|name|coords|metadata") && text.contains("\n0|"), "{text}");
}

#[test]
fn a_snapshot_of_one_app_lists_only_its_elements() {
    let finder = desktop_mcp_macos::apps::by_bundle_id("com.apple.finder").expect("the Finder runs");
    let (state, _) = state(None, Some(&[finder]));
    if !state.trusted {
        return eprintln!("    skipped: Accessibility is not granted to the test runner");
    }
    let windows: std::collections::BTreeSet<&str> = state.tree.interactive.iter().map(|node| node.window_name.as_str()).collect();
    assert!(windows.len() <= 1, "{windows:?}");
}

#[test]
fn a_window_shows_unless_other_apps_cover_all_of_it() {
    use desktop_mcp_macos::apps::OnScreenWindow;
    let window = |pid: i32, layer: i64, x: i64| serde_json::json!({"kCGWindowOwnerPID": pid, "kCGWindowLayer": layer, "kCGWindowBounds": {"X": x, "Y": 0, "Width": 100, "Height": 100}});
    let shows = |windows: &[serde_json::Value]| OnScreenWindow::shows(&OnScreenWindow::parse(windows), 1);
    assert!(!shows(&[window(2, 0, 0), window(1, 0, 0)]), "covered");
    assert!(shows(&[window(2, 0, 50), window(1, 0, 0)]), "half covered");
    assert!(shows(&[window(1, 0, 0), window(2, 0, 0)]), "in front");
    assert!(shows(&[window(2, 3, 0), window(1, 0, 0)]), "under a floating overlay");
    assert!(!shows(&[window(2, 0, 0)]), "on another Space");
}

#[test]
fn long_texts_are_cut_but_not_a_url() {
    use desktop_mcp_core::snapshot::{BoundingBox, Meta, TreeNode};
    let (long, short) = ("가".repeat(300), format!("{}…", "가".repeat(200)));
    let text = |key: &str, text: &str| (key.to_string(), Meta::Text(text.to_string()));
    let mut node = TreeNode { bounding_box: BoundingBox::default(), name: long.clone(), control_type: "AXTextArea".into(), window_name: "w".into(), metadata: vec![text("value", &long), text("url", &long), text("placeholder", "short")] };
    desktop_mcp_macos::snapshot::shorten(&mut node);
    assert_eq!(node.name, short);
    assert_eq!(node.metadata, [text("value", &short), text("url", &long), text("placeholder", "short")]);
}

#[test]
fn only_the_rows_of_a_long_table_in_view_are_kept() {
    use desktop_mcp_macos::snapshot::rows_within;
    let mut looked = 0;
    let mut rows = |top, bottom| rows_within(28394, top, bottom, |row| { looked += 1; Some((row as i64 * 26, row as i64 * 26 + 26)) });
    assert_eq!(rows(2600, 2860), Some(99..111), "ten rows and one on each side");
    assert_eq!(rows(-100, 26), Some(0..2), "at the top");
    assert!(looked < 100, "{looked}");
    assert_eq!(rows_within(100, 0, 50, |_| None), None, "rows without a place");
}
