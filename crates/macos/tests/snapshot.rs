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
