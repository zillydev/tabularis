# Tabularis fork — Features

What this fork adds to Tabularis, a Tauri desktop SQL client. Upstream's own features are in the [README](README.md).

> **Maintenance:** add an entry on the feature branch for a new, substantive, user-facing capability of the fork, in the same commit as the feature. Bug fixes, build targets and plumbing get none. When upstream ships an equivalent, delete the entry with the fork's commit. Each is `- **Name** — one or two lines on what it does for the user. Reach: how a user gets there.`

## Windows

- **New window** — Opens another window on the connections page, even when the app has no window on the current Space. Reach: File → New Window, or `Cmd+N`.
- **One connection in several windows** — A connection open in one window opens in the current one too, instead of switching to the other window. Each window has its own tabs; the tabs of a closed window appear in the next window that opens the connection. Reach: open the same connection from the connections page of a second window.
