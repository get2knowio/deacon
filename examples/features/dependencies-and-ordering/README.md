# Dependencies and Ordering Example

## What This Demonstrates

This example shows how the DevContainer feature system handles:
- **Feature dependencies** via `dependsOn` field
- **Installation ordering** via `installsAfter` field  
- **Dependency graph resolution** and topological sorting
- **Cycle detection** to prevent circular dependencies

## Feature Relationships

This example includes three local features. Their source lives under
`.devcontainer/`, as `devcontainer-features-distribution.md` §Locally Referenced
Features requires, and `devcontainer.json` names them config-relative
(`./.devcontainer/feature-a`, …). The dependency structure is:

```
feature-a (independent)
feature-b (independent)
feature-c (depends on: feature-a, feature-b; installs after: feature-a)
```

### Feature A
- No dependencies
- Can be installed at any time
- Located in `./.devcontainer/feature-a/`

### Feature B  
- No dependencies
- Can be installed at any time
- Located in `./.devcontainer/feature-b/`

### Feature C
- **Depends on**: feature-a AND feature-b (via `dependsOn`)
- **Installs after**: feature-a (via `installsAfter`)
- Must be installed AFTER both A and B are installed
- Located in `./.devcontainer/feature-c/`
- Both `dependsOn` and `installsAfter` name their targets the way the `features`
  map does — as config-relative local paths (`./.devcontainer/feature-a`,
  `./.devcontainer/feature-b`), not bare metadata `id`s. deacon accepts the
  bare-`id` spelling too, but the reference CLI 0.87.0 rejects it
  (`Legacy feature 'feature-a' not supported`).

## Expected Installation Order

The dependency resolver will produce an installation plan that respects both `dependsOn` and `installsAfter` constraints. Valid installation orders include:

1. **feature-a → feature-b → feature-c** (lexicographic order for independents)
2. **feature-b → feature-a → feature-c** (alternative valid order)

Both orders are correct because:
- feature-a and feature-b have no dependencies (can run in any order or parallel)
- feature-c must run AFTER both A and B complete (hard dependency)

deacon breaks the tie between independents lexicographically, so it reports
**feature-a → feature-b → feature-c**. `exec.sh` asserts exactly that order.

## DevContainer Specification References

- **[Feature Dependencies](https://containers.dev/implementors/spec/#dependson)**: The `dependsOn` field creates hard dependencies
- **[Installation Ordering](https://containers.dev/implementors/spec/#installsafter)**: The `installsAfter` field provides ordering hints
- **[Dependency Resolution](https://containers.dev/implementors/spec/#feature-resolution)**: How tools resolve and order features

## Commands

Print the resolved install order. Root `devcontainer.json` is not a discovery
path, so pass `--config`. `--include-features-configuration` makes deacon
resolve every local Feature directory and report the Feature sets in the order
it will install them:

```sh
deacon read-configuration --workspace-folder . --config devcontainer.json \
  --include-features-configuration \
  | python3 -c 'import json,sys; print([s["features"][0]["id"] for s in json.load(sys.stdin)["featuresConfiguration"]["featureSets"]])'
# ['feature-a', 'feature-b', 'feature-c']
```

`deacon features plan` is feature-authoring and is not part of this CLI. The
sibling canary `examples/features/dependency-ordering` runs `up` under Docker
and checks the order the install scripts actually ran in.

## What `exec.sh` Checks

No Docker and no network. Each scenario asserts on what deacon computes, so
deleting a Feature directory or dropping feature-c's `dependsOn` makes it fail.
Scenarios 2 and 3 run against a scratch copy that is deleted on exit; the
example itself is never modified.

1. **Resolved order**: the order above, every Feature resolved from its local
   directory (`sourceInformation.type` is `file-path`).
2. **`dependsOn` reorders**: with `"dependsOn": {"./.devcontainer/feature-b": {}}`
   added to feature-a, the order becomes feature-b → feature-a → feature-c.
3. **Cycle detection**: with `"dependsOn": {"./.devcontainer/feature-c": {}}`
   added to feature-a, `read-configuration --include-features-configuration`
   fails with `Dependency cycle detected in features: …feature-a -> …feature-c -> …feature-a`.

## Cycle Detection

The dependency resolver includes cycle detection. If you create a circular dependency (e.g., A depends on B, B depends on C, C depends on A), the resolver will detect the cycle and fail with a clear error message showing the cycle path.

To test cycle detection by hand (scenario 3 does exactly this in a scratch copy):
- Add `"dependsOn": {"./.devcontainer/feature-c": {}}` to `.devcontainer/feature-a/devcontainer-feature.json`
- This creates: A → C → A (cycle)
- The resolver reports: `Dependency cycle detected in features: local:<path>/.devcontainer/feature-a -> local:<path>/.devcontainer/feature-c -> local:<path>/.devcontainer/feature-a`

## Why This Matters

Correct dependency resolution ensures:
- **Reliability**: Features install in the right order every time
- **Safety**: Cycles are detected before any installation begins
- **Predictability**: Installation plans are deterministic given the same inputs
- **Flexibility**: Independent features can be optimized (e.g., parallel installation)

## Offline Operation

This example is fully offline - all features are local (no registry required). Copy the entire directory and run commands without network access.
