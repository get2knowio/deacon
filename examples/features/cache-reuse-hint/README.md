# Cache Reuse Example

## What This Demonstrates

This directory holds a local feature id that `read-configuration` can name without a daemon or a registry. It does not install the feature and it does not print cache-hit or cache-miss logs. Those lines are not part of this canary.

## Feature Setup

This example includes a simple cacheable feature:

### Cached Feature
- A feature that can be cached and reused
- Same feature content across multiple installations
- Located in `./.devcontainer/cached-feature/` and referenced as `./.devcontainer/cached-feature`

## DevContainer Specification References

- **[Feature Caching](https://containers.dev/implementors/spec/#caching)**: How features are cached
- **[Content Addressing](https://containers.dev/implementors/spec/#feature-resolution)**: Using digests for cache keys
- Up SPEC: Performance and caching: the containers.dev spec

## Commands

The canary runs `read-configuration` twice. It asserts exit 0 and that the JSON names `cached-feature`. It does not start a container, and `read-configuration` does not print feature cache-hit or cache-miss lines or a cache-statistics document.

```sh
deacon read-configuration --workspace-folder . --config devcontainer.json
deacon read-configuration --workspace-folder . --config devcontainer.json
```

Root `devcontainer.json` is not a discovery path, so pass `--config`. The feature id is local (`./.devcontainer/cached-feature`). This directory does not contact a registry.
