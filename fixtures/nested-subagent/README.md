# nested-subagent

A hand-built Claude Code session (not recorded): the main session spawns `dcv2:implementer` (agent `a1outer`), which
spawns `Explore` (agent `a2inner`). Line shapes follow the recorded 2.1.326 session in
`src-tauri/src/fixtures/claude-2.1.326/`; the nested agent's log sits in the same `subagents/` folder with
`spawnDepth: 2` in its meta file. Used by `observe::transcript` tests (dcv2-003).
