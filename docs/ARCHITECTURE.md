# Deacon Architecture Documentation

This document describes the architectural patterns and cross-cutting concerns in the Deacon codebase.

---

## Cross-Cutting Patterns

### Cache Folder Support for Container Environment Probing

**Pattern**: Cache folder support for container env probing

**Purpose**: Enable performance optimization through caching of container environment variables, reducing `deacon` command latency by 50%+ on repeated invocations.

**When to apply**: Any subcommand that:
1. Executes commands inside a container
2. Needs to resolve container environment variables
3. Calls `resolve_env_and_user()` helper

**Implementation checklist**:
1. Add `container_data_folder: Option<PathBuf>` to subcommand Args struct
2. Add CLI flag `--container-data-folder <PATH>` (if not inherited from global CLI)
3. Pass `args.container_data_folder.as_deref()` to `resolve_env_and_user()`
4. Add `cache_folder` field to `ContainerLifecycleConfig` initializer (if using lifecycle)
5. Update subcommand's `--help` text to mention caching behavior

**Affected subcommands** (implemented):
- `deacon up` - Caching enabled for container startup
- `deacon exec` - Caching enabled for exec operations
- `deacon run-user-commands` - Caching enabled for user command execution

**Future subcommands** (to implement this pattern):
- `deacon build` (if it probes env during build)
- `deacon down` (if it needs env for cleanup hooks)
- `deacon stop` (if it needs env for shutdown hooks)
- Any new lifecycle-executing command

**Architecture Overview**:

```
CLI Flag (--container-data-folder)
  ↓
SubcommandArgs.container_data_folder: Option<PathBuf>
  ↓
resolve_env_and_user(cache_folder: Option<&Path>)
  ↓
probe_container_environment(cache_folder: Option<&Path>)
  ↓
[Check cache] → [Load OR Execute] → [Write cache]
  ↓
ContainerProbeResult { env_vars, shell_used, var_count }
```

**Cache Storage**:
- **Location**: `{cache_folder}/env_probe_{container_id}_{user}_{mode}.json` (components percent-encoded; written atomically)
- **Format**: JSON serialized `HashMap<String, String>`
- **Key Pattern**: Composite key `{container_id}_{user}_{mode}` (the mode as the reference keys `env-${userEnvProbe}.json`)
- **Invalidation**: Automatic on container ID change (no time-based expiration)
- **Error Handling**: Best-effort with graceful fallback (failures don't block operations)

**Code References**:
- **Core Logic**: `crates/core/src/container_env_probe.rs` - Cache read/write implementation
- **Shared Helper**: `crates/deacon/src/commands/shared/env_user.rs` - `resolve_env_and_user()`
- **Example Usage**: `crates/deacon/src/commands/up/` (`container.rs`, `compose.rs`), `exec.rs`, `run_user_commands.rs`
- **Tests**: `crates/core/tests/integration_env_probe_cache.rs`

**Design Rationale**:
- **Shared Abstraction**: All subcommands use the same `resolve_env_and_user` helper, ensuring consistent cache behavior
- **DRY Principle**: Cache logic implemented once in core library, not per-subcommand
- **Principle VII Compliance**: Follows "Subcommand Consistency & Shared Abstractions" from project constitution
- **Performance**: 10-50x speedup on cache hit (90-98% latency reduction for env probe phase)

**Implementation Example**:

```rust
// Step 1: Add field to Args struct
pub struct MySubcommandArgs {
    // ... existing fields
    pub container_data_folder: Option<PathBuf>,
}

// Step 2: Add CLI flag (if needed)
#[arg(long, value_name = "PATH")]
pub container_data_folder: Option<PathBuf>,

// Step 3: Pass to shared helper
let env_user = resolve_env_and_user(
    &docker_client,
    &container_id,
    cli_user,
    config_remote_user,
    probe_mode,
    config_remote_env,
    &cli_env_map,
    args.container_data_folder.as_deref(),  // ← Pass cache folder
).await?;

// Step 4: Add to ContainerLifecycleConfig (if using lifecycle)
let lifecycle_config = ContainerLifecycleConfig {
    container_id: container_id.clone(),
    user: effective_user.clone(),
    // ... other fields
    cache_folder: args.container_data_folder.clone(),  // ← Add this
};

// Step 5: Update Default impl
impl Default for MySubcommandArgs {
    fn default() -> Self {
        Self {
            // ... existing fields
            container_data_folder: None,  // ← Add this
        }
    }
}
```

**Testing Checklist**:
- [ ] Integration test for cache hit scenario
- [ ] Integration test for cache miss scenario
- [ ] Integration test for per-user isolation
- [ ] Integration test for container ID invalidation
- [ ] Integration test for corrupted cache fallback
- [ ] Integration test for cache folder creation
- [ ] Integration test for no caching when folder is None
- [ ] Manual verification with `RUST_LOG=debug` logging

**Related Documentation**:
- The original env-probe spec documents are no longer in the repository; the code is the reference:
- Probe and cache: `crates/core/src/container_env_probe.rs`
- Shared helper (`resolve_env_and_user`): `crates/deacon/src/commands/shared/env_user.rs`

---

### Lifecycle Completion Is Decided by the Container (#895, #944)

**Purpose**: Run each create-time lifecycle hook (`onCreateCommand`,
`updateContentCommand`, `postCreateCommand`) and the dotfiles install once per
container, `postStartCommand` once per container start, and `postAttachCommand` on every
invocation — exactly as the reference CLI does.

**How it works**: the reference's own in-container markers, in the remote user's
`~/.devcontainer/`: `.onCreateCommandMarker`, `.updateContentCommandMarker` and
`.postCreateCommandMarker` hold the container's `Created`, `.postStartCommandMarker` its
`State.StartedAt`, and `.dotfilesMarker` exists once the install script has claimed it. The
shared executor (`core::container_lifecycle`, via `core::container_markers`) runs the
reference's check-and-set before each hook, so `up`, `set-up` and `run-user-commands` all
agree, and deacon and the reference agree about one container whichever created it. A new
container (after `docker rm -f`, `down --remove` or `--remove-existing-container`) has no
markers and runs everything again; the same container skips what it has done.

**What the host records are NOT**: deacon also writes
`~/.deacon/state/<workspace hash>/[prebuild/]<phase>.json` after each successful phase. These
are keyed by workspace, so they outlive every container, and `up` used to skip hooks on
them — which made a brand-new container skip its create-time hooks and dotfiles (#944).
They are now a write-only record: no command reads them to decide anything, and `down` /
`--remove-existing-container` leave them alone. `deacon clean --lifecycle-markers` deletes
them.

**When to apply**: any new code that decides whether a lifecycle phase has already run
must ask the container (its markers), never a workspace-scoped host file.

**Code references**:
- In-container markers: `crates/core/src/container_markers.rs`
- Gating in the executor: `crates/core/src/container_lifecycle.rs` (`gate_on_marker`, the
  dotfiles marker guard)
- Flag-only phase skipping (`--prebuild`, `--skip-post-create`):
  `crates/deacon/src/commands/up/lifecycle.rs::build_invocation_context`
- Host records: `crates/core/src/state.rs` (`marker_base_dir`)

---

## Future Patterns

As new cross-cutting patterns emerge in the codebase, they should be documented here following the same structure:
- Pattern name and purpose
- When to apply
- Implementation checklist
- Code references
- Design rationale
- Implementation example

This ensures consistency across subcommands and helps maintainers understand architectural decisions.
