Authored for this suite (not vendored).

A `postCreateCommand` that fails AFTER the container exists. The reference's error
document names that container (`containerId`, the full 64-character id) and carries
`ociAuthDiagnostics`; the failure is the whole point, so the hook does nothing but exit
non-zero.

See #843 and `bhv-up-error-document-names-the-container`.
