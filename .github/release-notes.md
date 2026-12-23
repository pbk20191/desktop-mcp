## New in 0.3.0

- **Act by name.** `Click`, `Type` and `Scroll` take an element's `title` (with `role` and `app` if needed) instead of a
  point. Most presses and one-line texts need no pointer or keyboard and work behind other windows; several matches
  and disabled elements are refused.
- **`Snapshot` can answer with only what changed**: pass the id of an earlier one as `since`. It can also be limited to
  one `app`, waits for an Electron app's page, shows states and values on Windows, and reads the rows in view of long
  lists.
- **Faster typing**: 1,000 characters in 1 to 2.5 s instead of over 11 s on Windows.
- **Text no longer goes astray.** On macOS a window behind is brought to the front before a click in it; on both, typing
  at a disabled or read-only field gives an error instead of reaching another field.
- **`Scrape` is gone**: fetching web pages is left to the tools made for it.

Known limits: the ARM64 Windows build has not been run on real hardware. A browser's page may not be listed, and typing
by point at its disabled fields may still answer "Typed". On macOS so does a read-only text view of several lines
outside a page.

## Downloads

| File | For |
|---|---|
| `desktop-mcp-windows.mcpb` | Windows 11 22H2 or later, x64 and ARM64 (the native ARM64 build is chosen automatically) |
| `desktop-mcp-macos.mcpb` | macOS 13 or later, Apple silicon and Intel (one universal binary) |
| `desktop-mcp-codesign.pem` | the public certificate everything here is signed with |
| `signing-*.txt` | SHA-256 and signature details of every file, as the release build checked them |

Install: open the `.mcpb` file with Claude Desktop, or drop it on Settings → Extensions. On macOS, grant the bundled
`desktop-mcp` Accessibility and Screen Recording in System Settings → Privacy & Security.

## Signatures

The executables inside the bundles (`desktop-mcp.exe`, `desktop-mcp-arm64.exe`, the macOS `desktop-mcp`) are signed
with a self-signed certificate:

- Subject `CN=desktop-mcp (pbk20191)`, valid until 2036-11-16
- SHA-1 thumbprint `88FE207CD26CF6E483BEE389B2FE701D156DD675`
- SHA-256 fingerprint `CA:47:27:03:B6:3D:92:2E:21:81:A0:7D:6A:6E:DB:43:E4:03:A0:77:61:03:54:3F:65:6D:32:91:99:6E:62:30`

Self-signed means the signature proves the files are unchanged and come from the same publisher every release (on
macOS this keeps the Accessibility and Screen Recording grants across updates), but no authority vouches for it:

- **Windows** shows the signature as from an untrusted root, and SmartScreen may warn. To trust it on your PC,
  import `desktop-mcp-codesign.pem` into *Trusted Publishers* and *Trusted Root Certification Authorities* for the
  current user (`certmgr.msc`), after checking the fingerprint above.
- **macOS** is not notarized; Gatekeeper may block a downloaded binary until you allow it in Privacy & Security.
- **The `.mcpb` files themselves are not signed**, so `mcpb verify` and Claude Desktop report them as unsigned. A
  bundle signed with today's `mcpb sign` cannot be opened by Claude Desktop ("Invalid comment length"), so only the
  executables carry the signature. Check a download against the SHA-256 in `signing-bundles.txt`.

To check an executable's signature: on Windows, its Properties → Digital Signatures, or
`Get-AuthenticodeSignature desktop-mcp.exe` (the signer thumbprint above); on macOS,
`codesign --display --verbose=2 desktop-mcp` (Authority=desktop-mcp (pbk20191)).
