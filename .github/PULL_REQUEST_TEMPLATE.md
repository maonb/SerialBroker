## Summary
<!-- Briefly describe what this PR changes and why. -->

## Related Issue
<!-- Closes #123 -->

## Contributor Checklist
- [ ] Respects **Strict Core Isolation** (`broker-core` has zero UI dependencies)
- [ ] Uses **bounded channels/buffers** only with explicit drop policies (no `unbounded_channel`)
- [ ] Keeps OS-specific `#[cfg(...)]` code isolated inside `platform/` and `transport/`
- [ ] Preserves local-first security (`127.0.0.1` loopback, `0700` Unix sockets, no `0.0.0.0` bind)
- [ ] Includes automated unit/integration tests running on `MockSerialDriver` (no hardware required)
- [ ] Passes `./.agents/skills/serialbroker-team/scripts/gate_check.sh` (`fmt`, `clippy -D warnings`, `test`, static guardrails)
