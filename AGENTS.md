# TaskLens Monitor engineering rules

Follow the user's PascalCase convention for owned identifiers. Preserve required
Rust entry points and external API spelling. Diagnostic messages use
`[TaskLens:Subsystem]` prefixes.

- Keep ordinary monitoring non-elevated, read-only, local, and quiet. Errors must
  not open modal windows, consoles, or steal foreground focus.
- Process identity is PID plus creation time within this recording. Inaccessible
  identities are observation-scoped; never transfer history or relationships by
  PID alone.
- Validate both endpoint identities and creation ordering before reconstructing a
  parent. Window anchors must match an independently observed creation time.
- Collectors own OS queries and temporary handles. Published snapshots are
  immutable. Painting and list projection do not query target processes.
- Keep histories, change queues, source buffers, and watch counts explicitly
  bounded. Missing data is unavailable, not zero. Partial totals are lower bounds.
- The native UI must tolerate synchronous Windows callback reentrancy. Do not hold
  a RefCell borrow across printing, destruction, or any call whose callback needs
  the same state. Resource handles must be released on all success/failure paths.
- No dependency, service, driver, privilege, persistence, or background collection
  expansion without a concrete product need. Update README when behavior changes.
- Test identity, membership, bounds, missing-data, and lifecycle behavior. Run
  `python tools/Check.py`; retain the one-job build limit on the controlling PC.
  Prefer the remote worker for sustained builds as required by the host skill.
- Never install or launch the app automatically on login as a side effect of a
  build. Hidden smoke tests are the default verification surface.
