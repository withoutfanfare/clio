# Reviewing Clio

- Session digests are built by `~/.claude/skills/clio-hooks/scripts/session_stop.py`,
  outside this repository. `_extract_tool_results` collapses all whitespace in
  a tool result, so a heading inside tool output cannot start a new line or
  pass for a change of speaker.
- Before reporting that a settings reload can switch the embedding provider,
  read `ClioServer::settings` in `crates/clio-mcp/src/main.rs`. It keeps the
  embedding settings the process started with until a restart. The test
  `reloading_local_settings_never_sends_a_private_check_to_a_hosted_backend`
  covers a private recall check.
- `prompt.rs`, `prompt/relevance.rs` and `capture/selection.rs` in
  `crates/clio-core/src/` match key words and will always misread some
  phrasing. Report a new phrasing only when the diff made it worse, or when a
  stored rule is misread so that it stops applying to every query.
