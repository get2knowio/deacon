# Minimal Template Example

## What This Demonstrates

This example shows the simplest possible DevContainer template - containing only the essential fields (`id`, `name`, `description`) required for template identification and basic metadata. It represents the minimal viable template that establishes the foundation for creating project scaffolding.

Key aspects demonstrated:
- **Template structure**: Basic manifest format for DevContainer templates
- **Metadata requirements**: Essential fields for template identification and documentation
- **Template workflow**: Foundation for more complex project generation systems

## Why This Matters

Minimal templates are valuable for:
- **Learning template development**: Understanding the template system without complexity
- **Rapid iteration**: Quick experimentation with template concepts
- **Base templates**: Starting point for more sophisticated project generators
- **Documentation**: Clear examples for developers learning the template system
- **Template validation**: Testing template tooling and workflows

Templates enable:
- **Project scaffolding**: Automated setup of new development projects
- **Team standardization**: Consistent project structure across teams
- **Best practices**: Embedding organizational standards in project templates
- **Onboarding**: Faster developer productivity with pre-configured projects

## DevContainer Specification References

This example implements the foundation concepts from the [DevContainer Specification](https://containers.dev/implementors/spec/):

- **[Templates](https://containers.dev/implementors/spec/#templates)**: Overview of the template system and architecture
- **[Template Definition](https://containers.dev/implementors/spec/#devcontainer-template-json-properties)**: Required and optional properties for template manifests
- **[Template Distribution](https://containers.dev/implementors/spec/#distributing-templates)**: How templates are packaged and distributed via OCI registries
- **[Template Application](https://containers.dev/implementors/spec/#applying-templates)**: How DevContainer tools apply templates to create projects

## Commands
```sh
cat devcontainer-template.json
```

`exec.sh` is the canary for that check. It is not template content. `templates apply` on this directory copies every file except `devcontainer-template.json`, including `exec.sh`, unless you pass `--omit-paths '["exec.sh"]'`. This canary does not apply the template.
