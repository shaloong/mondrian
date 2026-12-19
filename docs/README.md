# Mondrian Documentation

These docs are the product and engineering contract for Mondrian's current self-hosted UI and editor architecture. They should stay short, factual, and close to code.

## Map

- `architecture/`: system shape, crate boundaries, runtime flows, and long-term direction.
- `specs/`: data contracts for project files, assets, sequences, clips, effects, masks, color, export, and shortcuts.
- `ui/`: product UI design rules and interaction patterns for the self-hosted editor.
- `dev/`: setup, build, testing, debugging, profiling, and module-boundary rules.
- `domain/`: detailed vocabulary and cross-module contracts, indexed by
  [CONTEXT.md](../CONTEXT.md) and read by topic.
- `adr/`: accepted architectural decisions and their rationale.
- [extensions/](extensions/README.md): the planned general Extension platform,
  including Web/Rust execution, contributions, and managed permissions.
- [extensions/effects/](extensions/effects/README.md): the existing source-integrated Effect SDK;
  [native-format plugin hosts](architecture/native-plugin-hosts.md) document
  OpenFX/VST3/CLAP separately. Source naming and project data compatibility have
  distinct contracts.

## Documentation languages

Public entry points use English as their primary language. Provide separate
translations only for documents with a broad user audience, such as
[README.zh-CN.md](../README.zh-CN.md), and link language editions to each other.
Language selectors use each language's own name in every edition, with only the
current language's link state differing. Use `<name>.<locale>.md` for translated
files and update material changes in each
edition. Avoid partial translations or alternating prose languages in one file.
Developer-only documentation may use Chinese or English; code identifiers and
commands retain their original spelling. Legal notices may remain bilingual.
Do not rewrite or reformat the CLA or its signing records for language cleanup.

## Maintenance Rules

- Update docs when changing a public data shape, crate boundary, UI interaction contract, persistence format, render path, or extension-facing API.
- Prefer documenting stable principles and current constraints over implementation trivia.
- Keep AI entrypoints (`AGENTS.md`, `CONTEXT.md`, and skills) focused on stable
  constraints and navigation. Keep each contract in its owning reference; a
  routine internal fix does not require a documentation edit or a new prompt rule.
- If code and docs disagree, either update the code or explicitly mark the doc section as a target direction with migration notes.
- Do not resurrect legacy egui architecture as a compatibility target. The self-hosted UI is now the main product line.

## Community and Security

- [Contribution guide](CONTRIBUTING.md) and [code review requirements](dev/code-review.md).
- [Governance](../GOVERNANCE.md), [support](../SUPPORT.md), and [code of conduct](../CODE_OF_CONDUCT.md).
- [Private vulnerability reporting](../.github/SECURITY.md) and [security design evidence](security/design.md).
- [Dependency security](security/dependencies.md).
