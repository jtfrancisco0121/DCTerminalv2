# Changelog

Each section below is the GitHub release body for that version. `scripts/release-mac.sh --publish` creates the
release with GitHub's generated notes; replace them with the version's section afterwards:

```sh
awk '/^## 0\.2\.0/ { f = 1; next } /^## / { f = 0 } f' CHANGELOG.md > /tmp/dcv2-notes.md
gh release edit v0.2.0 --notes-file /tmp/dcv2-notes.md
```

## 0.2.0

DCTerminalv2 0.2.0 works with the latest Claude Code and adds the Swarm Inspector: one place to watch every agent in a
run, live or after the fact.

### Works with Claude Code 2.1.326

- Tested on Claude Code 2.1.326, with a wider tested range, so tab state, cost and trace keep working on current
  installs. ([#42](https://github.com/jtfrancisco0121/DCTerminalv2/pull/42))

### Swarm Inspector

- **See every agent at a glance.** A Swarm page per tab lists each agent live, with its model, tokens, cost and
  parent. ([#43](https://github.com/jtfrancisco0121/DCTerminalv2/pull/43),
  [#44](https://github.com/jtfrancisco0121/DCTerminalv2/pull/44),
  [#45](https://github.com/jtfrancisco0121/DCTerminalv2/pull/45))
- **Agent graph.** See who started whom and how the work is flowing.
  ([#47](https://github.com/jtfrancisco0121/DCTerminalv2/pull/47))
- **Hub view.** In an ADE hub, the page also shows the folder agents, the main session, past role runs and today's hub
  trail, read-only. ([#46](https://github.com/jtfrancisco0121/DCTerminalv2/pull/46))
- **Eagle-Eye overlay.** Orders, roles and handoffs of an Eagle-Eye run, drawn on the graph.
  ([#50](https://github.com/jtfrancisco0121/DCTerminalv2/pull/50))
- **Pop-out window.** Watch the agents in their own window next to the terminal you are working in. It remembers its
  size and place. ([#51](https://github.com/jtfrancisco0121/DCTerminalv2/pull/51))
- **Replay.** Play a finished run back at 1x, 2x or 5x, step through it or scrub to any moment.
  ([#52](https://github.com/jtfrancisco0121/DCTerminalv2/pull/52))
- Polish: pop-outs on multi-monitor setups with different scales, "Open in Trace" from a pop-out, Ctrl+Shift+W on
  Windows and Linux, and a steadier replay. ([#55](https://github.com/jtfrancisco0121/DCTerminalv2/pull/55))

### Alerts, when you want them

All alerts are off until you turn them on from the Swarm page, and each one has "Show in Swarm".

- **An agent failed.** ([#48](https://github.com/jtfrancisco0121/DCTerminalv2/pull/48))
- **An agent is waiting on you**, a **hub check failed**, or **the same agent's tool failed three times in a row**.
  ([#54](https://github.com/jtfrancisco0121/DCTerminalv2/pull/54))

### Reliability

- The ClickUp post lock no longer outlives its holder, and repo ticks on the Start screen no longer undo a fast
  click. ([#49](https://github.com/jtfrancisco0121/DCTerminalv2/pull/49))
- The Trace panel starts loading as soon as it opens.
  ([#53](https://github.com/jtfrancisco0121/DCTerminalv2/pull/53))
- The project's own checks are now deterministic, so a failure is a real one.
  ([#49](https://github.com/jtfrancisco0121/DCTerminalv2/pull/49),
  [#53](https://github.com/jtfrancisco0121/DCTerminalv2/pull/53),
  [#55](https://github.com/jtfrancisco0121/DCTerminalv2/pull/55))

### Also since 0.1.0

- Run comparison, snapshots, more hook events, OTLP export and replayable checks.
  ([#29](https://github.com/jtfrancisco0121/DCTerminalv2/pull/29),
  [#30](https://github.com/jtfrancisco0121/DCTerminalv2/pull/30))
- Queued and wave runs start without a click, and runs are more reliable.
  ([#31](https://github.com/jtfrancisco0121/DCTerminalv2/pull/31),
  [#32](https://github.com/jtfrancisco0121/DCTerminalv2/pull/32))
- Eagle-Eye receipts and trace links. ([#33](https://github.com/jtfrancisco0121/DCTerminalv2/pull/33))
- QA: a verify step, triage runs and web QA.
  ([#34](https://github.com/jtfrancisco0121/DCTerminalv2/pull/34),
  [#35](https://github.com/jtfrancisco0121/DCTerminalv2/pull/35),
  [#36](https://github.com/jtfrancisco0121/DCTerminalv2/pull/36),
  [#39](https://github.com/jtfrancisco0121/DCTerminalv2/pull/39))
- New roles: QA Engineer, Product Manager, Business Analyst, Senior Engineer and Principal Engineer.
  ([#37](https://github.com/jtfrancisco0121/DCTerminalv2/pull/37),
  [#38](https://github.com/jtfrancisco0121/DCTerminalv2/pull/38))
- A refreshed look with UI scale, a new Settings page, simpler navigation and a Start screen.
  ([#40](https://github.com/jtfrancisco0121/DCTerminalv2/pull/40),
  [#41](https://github.com/jtfrancisco0121/DCTerminalv2/pull/41))

### Install (macOS, Apple silicon)

1. Download `DCTerminalv2_0.2.0_aarch64.dmg`, open it and drag **DCTerminalv2** to Applications.
2. The app is signed ad hoc, not notarized, so macOS blocks the first open. Either run:
   ```sh
   xattr -dr com.apple.quarantine /Applications/DCTerminalv2.app
   ```
   or open the app once, then click **Open Anyway** in **System Settings › Privacy & Security**.
3. Requirements: the Claude Code CLI (`claude`, signed in), git and python3. Node.js 18+ is needed only for BMAD
   planning, and the `gh` CLI is optional.

Intel Macs and Windows: build from source (see the README). The DMG's SHA-256 is in the `.sha256` file attached to
this release.

Licensed under Apache-2.0.
