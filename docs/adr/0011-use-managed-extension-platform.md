---
status: accepted
---

# Use a managed Extension platform with sandboxed execution and brokered permissions

## Decision

**Extension** is the product term for Mondrian's general extensibility platform.
An Extension groups contributions, resources and optional executable entries
under one identity. The host manages installed packages and temporary runs
through the same public contracts. A language pack is an Extension without code.
OpenFX, VST3, and CLAP remain native-format **plugins** with their own host ABIs;
their processing contracts do not become a general Extension ABI.

The platform must support adding capabilities, composing existing public
operations, and replacing designated implementations. Complete workbench,
Timeline-editor, and Viewer replacement is a long-term target. Built-in
implementations should progressively consume the same public extension points.

Web Extensions use actual HTML, CSS, and DOM in an isolated browser environment.
A JS/TS-to-native-widget mapping is not a required platform direction. The
existing self-hosted winit/wgpu workbench remains the product shell. Browser
engine, distribution, and embedding choices require measured qualification.

### Amendment 2026-12-21 — Runtime Providers and temporary Extensions

Users should be able to automate an edit without installing a browser, and
authors should be able to add a language without changing the editor. Separate
source language, execution environment, UI surface and installation lifetime.

- Ship declarative contributions, a language-neutral Wasm execution contract
  and lightweight JavaScript for automation. Rust and C/C++ can target the
  same qualified Wasm ABI. Offer Web UI and Python as optional shared
  components. The first public Runtime Provider implementation is Web UI.
  A browser is required only for contributions that use it.
- Treat a single-file script as a temporary Extension. The workbench can run
  it directly and save it as a reusable command or package. Recorded macros,
  AI-generated scripts and handwritten code use the same public actions,
  authorization, review and Undo path. Saving code conveys no grants.
- A **Runtime Provider** is a public contribution open to official and
  third-party authors. Providing a runtime requires a distinct high-risk
  grant. Prompt for third-party providers. Host policy may preapprove a
  verified official provider and omit only that warning. Permission grants
  stay with their respective owners. The host owns launch,
  isolation, caller identity, the permission broker and termination.
- Both kinds of provider may use native machine code in separate OS-sandboxed
  Workers. No third-party code loads into the editor's trusted address space.
  Keep the same containment requirements for official providers running
  untrusted code. Qualify each platform before enabling the corresponding
  execution path. Reject unavailable isolation without an unrestricted fallback.

This amendment expands the original Web/Rust scope and retains the isolation
requirement. A privileged provider can see code and data entrusted to it,
so its identity matters even inside a sandbox. A single consent dialog cannot
enforce separate guest grants. Unrestricted local execution would require a
separate decision and separate consent. It is outside this authorization.

### Host and domain authority

Mondrian owns the permission broker. Granted operations execute without repeated
prompts. Denied, revoked, or out-of-scope operations fail with structured errors
before performing the protected operation. Undecided requests follow explicit
user policy and interaction context; background execution cannot create prompt
loops. Runtime restrictions must prevent direct access from bypassing the
broker, including browser network/resource paths and native system calls.
Trusting installation does not grant unrestricted host access.

Public queries expose bounded snapshots and handles. Project changes enter the
existing Authoring Session; EventBus remains post-commit notification. Exact
Timeline Time, typed identity, and shared Preview/Export semantics remain owned
by their domains. Permission grants are distinct from resource/scheduling grants
and do not authorize arbitrary domain mutations or processing contracts.

Initial authoring Extensions operate on existing object types and admitted
processing definitions. Future third-party authored types remain a target,
requiring an owning domain contract and an explicit amendment to
[ADR 0007](0007-use-closed-clip-content-and-strong-edit-relations.md) before new
Clip Content is admitted. This decision does not open the current closed enum.

## Delivery and consequences

- Preserve the audio/video plugin-host prerequisite and its qualification
  evidence. The [implementation plan](../extensions/implementation-plan.md)
  tracks implemented capabilities, production qualification and remaining release gates.
- Product maturity and API stability are distinct from delivery quality.
  Every supported extension surface must meet production requirements for
  correctness, security, responsiveness, resource ownership, failure recovery,
  platform compatibility, and maintainability. Experimental API revisions
  require explicit compatibility diagnostics. Stable public contracts are
  established by surface after qualification. Existing native identities and
  saved projects retain their domain semantics.
- Source API, module, directory, example and developer-tool names use Extension
  or the domain-specific External term. Existing source names alone do not
  justify aliases or retained paths. Actual project wire values and authored
  identities are preserved and tested separately from source compatibility.
- Real isolation, permission mediation, developer SDKs, and their failure paths
  belong in the first executable Extension release. Public marketplace
  distribution, release signing and future schema versions have separate
  delivery gates. Package signatures and qualified browser choices
  are already part of the local platform.
- User-installed external companion applications retain their own OS authority.
  Connecting or launching one is explicit; a host-managed child must retain its
  sandbox restrictions. Their trust boundaries must be visible to the user.
- Existing source-integrated Effect callbacks and native-format Workers do not
  already satisfy this future security contract.

See [Extension architecture](../architecture/extension-system.md) for rollout,
validation requirements, and unresolved implementation choices.
