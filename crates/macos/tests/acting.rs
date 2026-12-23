//! Matching names, and an alert's window: what acting by name decides without an app.
use desktop_mcp_macos::acting::named;

#[test]
fn a_title_names_an_element_as_snapshot_writes_it() {
    let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
    assert_eq!(named(&names(&["", "Save"]), "save"), Some(true));
    assert_eq!(named(&names(&["Save As"]), "save"), Some(false));
    assert_eq!(named(&names(&["", "Open"]), "save"), None);
    assert_eq!(named(&names(&["a|b\nc"]), r"a\|b c"), Some(true), "a row's escapes");
    assert_eq!(named(&names(&["long text"]), "long…"), Some(true), "a name Snapshot cut");
}

#[test]
fn an_alert_is_known_by_its_shadow() {
    use desktop_mcp_macos::{apps::Rect, snapshot::frames};
    let alert = (830.0, 227.0, 1090.0, 403.0);
    assert!(frames(alert, &Rect::new(830.0, 227.0, 260.0, 176.0)), "its own frame");
    assert!(frames(alert, &Rect::new(755.0, 152.0, 410.0, 326.0)), "with an even margin");
    assert!(!frames(alert, &Rect::new(700.0, 152.0, 465.0, 326.0)), "another window around it");
}
