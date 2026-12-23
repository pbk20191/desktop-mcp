//! Values found by trying them on macOS, not given by any API: timeouts for other apps, polling, run loop ticks.
//! Kept together so they can be reviewed and retuned in one place; each says where it came from.
use std::time::Duration;

/// The Accessibility messaging timeout set before reading another app's elements (the system default is about
/// 6 s). Long enough for a busy app to answer one read, short enough that a hung app costs a call half a second
/// rather than freezing it (Swift port).
pub const AX_MESSAGING_TIMEOUT: f32 = 0.5;

/// How long Snapshot reads one app's elements before it answers with what it has. Finder, Xcode, Safari, Slack and
/// Chrome took 0.07 to 0.5 s (2026-12-23); the same limit as on Windows.
pub const READ_LIMIT: Duration = Duration::from_secs(4);

/// Acting on an element by name: how long looking for it may take over all of the app's windows; after scrolling, before
/// its place is read; how long a field may take to show its text and a check box its state, and between looks (the
/// limits Windows uses, where they were measured; 2026-12-23).
pub const LOOK_LIMIT: Duration = Duration::from_secs(8);
pub const SCROLL_SETTLE: Duration = Duration::from_millis(150);
pub const FIELD_WAIT: Duration = Duration::from_millis(2500);
pub const TOGGLE_WAIT: Duration = Duration::from_millis(300);
pub const VALUE_POLL: Duration = Duration::from_millis(20);
/// How long a window behind may take to come forward before it is clicked.
pub const FORWARD_WAIT: Duration = Duration::from_millis(1000);
pub const FOCUS_POLL: Duration = Duration::from_millis(10);

/// Characters typed as one event. 188 with Korean and emoji arrived whole in AppKit, WebKit and Electron fields, in 0.65 s
/// and not 2.8 s; 32 were hardly faster (2026-12-23).
pub const TEXT_BURST: usize = 20;

/// How long an Electron window's page is waited for the first time it is read, and between looks. Chromium turns a
/// page's accessibility on 2 s after the last request (kTwoSecondDelay in Electron's electron_application.mm);
/// GitHub Desktop's page was there 2.2 to 2.3 s after the first Snapshot (2026-12-23).
pub const PAGE_WAIT: Duration = Duration::from_millis(3000);
pub const PAGE_LOOK: Duration = Duration::from_millis(100);

/// A menu bar item whose menu is built only when it opens is pressed once, then its items are looked for this
/// often, this many times (Swift port; Safari and Xcode take one or two polls).
pub const MENU_POPULATE_POLL: Duration = Duration::from_millis(50);
pub const MENU_POPULATE_POLLS: usize = 10;

/// The share of a Spotlight search's time its MDQueryExecute gets before it is stopped, leaving the rest to read
/// the first results (Swift port).
pub const SPOTLIGHT_EXECUTE_SHARE: f64 = 0.8;

/// How often a child process is looked for without waiting, in case its exit event was lost or came too early
/// (seen under load: stalls 1 to 3 per 300 servers before this backstop, none in 960 after).
pub const REAP_BACKSTOP: Duration = Duration::from_secs(1);

/// Run loop turns of the guest runtime while a request is in flight, and while a connection or session merely
/// exists (spikes in async-swift-rs; the slow tick bounds a forgotten timer to one second).
pub const FAST_TICK: f64 = 0.05;
pub const SLOW_TICK: f64 = 1.0;

/// Bytes queued for writing before a stream stops accepting more (spike: enough for an SSE burst, small enough to
/// keep a slow client's backlog bounded).
pub const WRITE_HIGH_WATER: usize = 256 * 1024;

/// How long `open -a` / `open -b` may take to launch an app (Swift port).
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(15);
/// How long `osascript` may take to post a notification (Swift port).
pub const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);

/// Creating a Space through Mission Control (Swift port): how often the Dock is searched for the "Add Desktop"
/// control while Mission Control opens, the wait after pressing it before counting again, how deep the Dock's
/// tree is searched, and the wait after closing Mission Control.
pub const SPACES_POLL: Duration = Duration::from_millis(150);
pub const SPACES_ADDED_SETTLE: Duration = Duration::from_millis(350);
pub const SPACES_SEARCH_DEPTH: usize = 12;
pub const SPACES_CLOSE_SETTLE: Duration = Duration::from_millis(300);
