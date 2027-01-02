# Extension System

## Status and scope

[ADR 0011](../adr/0011-use-managed-extension-platform.md) describes the target.
The [Extension API 1 guide](../extensions/README.md) covers the shipped subset of
that design. Local data packages contribute named commands, menus, modal tools, docked tools,
language packs and scoped translations. The workbench validates the complete
inventory before replacing the UI-thread snapshot. Calls reuse host actions.
User-assigned shortcuts reference public menu keys. The host binds the input batch
to the current editor state before dispatch. The router stores no selection
or edit authority. Reload retires old bindings in flight.
The CLI and native manager prepare the same validated inventory. Publication
compares the reviewed base under the write lock. A changed source file cannot
alter a pending installation. A changed inventory requires another review.
Updates retain one previous package without grants in the same bounded inventory.
Rollback requires current dependency checks and fresh consent.

An immutable [artifact](../../crates/mondrian-app/src/app_ui/extensions/artifact.rs)
pairs a parsed package with its optional signed envelope. Both installed revisions
are verified on initial read and after a change. Reopening an identical inventory can
reuse the immutable pairs only when the saved bytes match and no temporary grants
or suspensions apply. It still recompiles the snapshot and invalidates old requests. The CLI requires a matching
publisher pin for signed installs. The manager shows the full key before consent.
Upgrades and rollback preserve that identity. Dependencies can pin it too.
The user-owned inventory remains the local trust boundary for grants and key
continuity. There is no external identity registry or protection against rewriting
the entire local policy. See the [wire format](../extensions/README.md#验证签名).

Command leaves declare their permissions once. The package review takes the union
with panel reads and language contributions. The compiler checks every command,
including denied calls, then publishes only plans whose expanded steps have all
grants. A [denied command](../../crates/mondrian-app/src/app_ui/extensions/access.rs)
retains only its missing permissions. The manager reports the effective activation.
The CLI reports saved decisions. Neither report confers authority. A stale
invocation fails before lookup against a different activation.
Optional access starts off for each revision. Withholding a grant also
suppresses the corresponding panel reads or language contributions. Revoking
required access suspends the active reverse dependency closure. A new snapshot
invalidates outstanding requests even when the package remains enabled.
The [manager](../../crates/mondrian-app/src/app_ui/extensions/manager_access.rs) can grant
optional non-language access for the current load or just the open project.
Project grants follow the authoring session, never a file path or sequence ID.
A session change retires the scoped grants and rotates the activation token.
Admission and panel reads also check scope before the next UI refresh.
Confirmation checks the live token and reviewed bytes under the publisher lock.
The temporary set never enters storage.
Reopening the manager keeps it. Suspension clears it for the affected packages.
Reload, saved changes, adoption of an external update and exit clear all of it.
The [inventory reader](../../crates/mondrian-app/src/app_ui/extensions/monitor.rs) compares the
published bytes, validates changes off-thread and queues one replacement. The UI
activates it only against its original token. Local activation invalidates the
queue. External revocation retires the UI projection on delivery. Protected dispatch
and provider IPC recheck the exact publication independently. A blocked filesystem
read keeps its isolated monitoring thread until it returns; editor shutdown does
not await that read. The notification path checks retirement before waking the editor.
Unreadable or invalid inventory retires external commands. Automatic recovery retains session faults for the same enabled revision.
Before review, the [admission path](../../crates/mondrian-app/src/app_ui/extensions/admission.rs)
checks each distinct pair of ABI and Wasm bytes in the candidate package, including
disabled updates. The CLI uses the same check for preflight, installation, rollback
and re-enabling or granting optional access. This invokes no guest functions. The desktop runs checks off-thread
and shares four worker slots with transforms. Cancelling discards the pending result.
Only the UI thread can advance it to review. Execution still validates the module.
The UI retains its initial language resources until restart. Command authority
always follows the newly activated snapshot. Invalid inventories retire commands
and can be backed up and reset after review. Unreadable inputs cannot be reset.

The Inspector exposes one user-selected clip action group. Built-in actions use
the same declarative compiler and broker. Only the bundled package can occupy
the reserved namespace. Switching versions or losing the provider restores
the built-in group without replacing property controls or project state.

Dock layouts persist only a contribution ID derived from package and local key.
Removing the provider leaves an inert tab. Bounded native layout trees project
labels, values and local command names. The shell binds an invocation only
if the sender is still mounted under the active panel slot, the command is
enabled in that panel's projection, and that projection has not submitted yet.
A rebuilt widget gets a new mount even when the persisted panel ID is unchanged.
During a workbench model refresh, matching live forms can transfer slider values
and committed text within the same dock or floating group. This requires the same
authoring session, sequence, revision, bounded ordered selection, activation, panel
and Web projection. The new controls own their callbacks and identities. No focus,
composition, undo history or pending click transfers. Drafts never enter saved layouts.
Reading selected clip values and editing require separate grants.
[Panel queries](../../crates/mondrian-app/src/app_ui/extensions/query.rs) and edits
validate the same ordered clip references. Audio and locked tracks can supply
timing labels without becoming transform edit targets. A sequence display origin
applies to the start and exclusive end, never to the duration. The [authoring broker](../../crates/mondrian-app/src/app_ui/extensions/broker.rs)
keeps invocation identity and parameter addresses on the host. Only the requested
inputs leave the binding. A single-use reply must match the declared fields in
order and preserve constant writes. Rechecking the active inventory, authoring
session, revision, ordered clip IDs and playhead precedes one parameter transaction.
The clip authoring layer prepares every target against the same sequence before
opening a history candidate. It resolves local time separately for each clip.

The [Rust worker](../../crates/mondrian-extension-runtime) runs one binary Wasm
module per process. Its protocol conveys no project IDs. The scalar ABI maps
one component at a time. The [batch ABI](../../crates/mondrian-extension-runtime/src/batch.rs)
presents ordered clip rows once per invocation. Input and output fields have
separate masks. Panel and batch queries share the clip's sequence start, exclusive
end and duration. Only the panel converts to display time. Requested times travel
as exact, input-only integer pairs in a separate block after the transform rows.
The broker samples only declared inputs and checks output
shape, unused lanes and field validity before preparing a review. Commands require
compute and edit grants plus access to the input source. Selected values and
user-picked shot metadata are separate grants. A fixed network metadata endpoint has its own grant and declared public or local address scope; the host pins the resolved addresses, applies system TLS trust and bounds data and time. A separate bounded
resolver pool owns blocking OS name resolution until return, even if HTTP admission
is cancelled or expires. No blocking DNS task remains for the HTTP runtime to join.
Only declared decoded fields enter the guest. File import can also run without
a module. The host reads a bounded JSON file off-thread, rechecks the invocation
and validates all rows before exposing values to a guest. The window owns a cancellable job
and reaps the process on teardown. A cancelled file read can outlive its window,
with no runtime handle or delivery path. Its thread retains one of four process-wide
file permits shared with package reads and shot saves until the OS operation returns. The host revalidates the request and displays
a one-shot change review before admitting the transaction. Only the disposable worker installs
a [bounded Rust heap](../../crates/mondrian-extension-runtime/src/heap.rs).
It charges live allocation sizes including compilation and overlapping resize buffers.
Exhaustion exits with the rejection status. The parent discards any output.
The heap budget excludes stack, allocator overhead and OS allocations.
For module admission and execution the [launcher](../../crates/mondrian-extension-runtime/src/launch.rs)
restricts inheritance to the protocol pipes and null stderr. It clears the environment
and fails closed if the platform cannot restrict inheritance. This bounds incoming
handles. On Windows a handle list protects the receiving worker, but another
concurrent child can still inherit the temporarily exposed pipe endpoints.
The App injects a shared [launch guard](../../crates/mondrian-core/src/native_child_launch.rs)
into the interpreter, native and web launchers. They own it exclusively from
before exposing the handles until all local child endpoints close, including
failed startup. Ordinary editor child creation takes shared access. An unrelated
plugin scan therefore cannot hold a writer open after the worker exits.
Keep new launch sites in this protocol. Third-party launchers outside this
protocol are not covered. Profile preparation, readiness, I/O and child waits
remain outside the guard.

The host owns termination and reaping. Windows assigns a kill-on-close job at creation and
retains verified process handles to wait for discovered descendants before
runtime lease release. A durable retirement marker withdraws artifact admission before reclamation; temporarily locked files remain retired until recovery. Unix isolates the process group and stops remaining
members before reaping the leader so its ID cannot be recycled during cleanup.
This does not contain arbitrary native code or cover helpers that leave the group.
The confined Darwin native launcher therefore also signals its exact unreaped
child PID. For native providers a trusted standalone guardian retains ownership
of the child. Its private control pipe closes on editor exit, including when
the editor is killed. It retires and reaps the child. Only the guardian receives
the control descriptor. Windows uses kill-on-close jobs and Linux the sandbox
parent lifetime.
The packaged version query is a separate trusted launch
that takes no module or project input.
The worker must also install its [platform limits](../../crates/mondrian-extension-runtime/src/confinement.rs)
before signalling readiness with `MXW5` for both admission and execution.
The host withholds all input until it receives that marker. The six-second
startup budget includes process creation, though the OS spawn call itself
cannot be interrupted. Startup timeout and policy failure leave the package
active. Readiness starts a separate three-second budget for transfer and
execution. A current request's worker rejection, invalid reply, execution
timeout or abnormal exit retires the package and dependants in
the active snapshot. This preserves disk grants, invalidates outstanding requests
and restores the built-in action. Reload or replacement never replays work.

The built-in [JavaScript command](../extensions/README.md#受限-javascript-变换) uses the same
typed selection reads, edit proposals, permission receipts and host review as Wasm.
Its native interpreter image is materialized through the signed-provider instance store's
private lease and launched through the same platform confinement, with additional
interpreter limits. It receives source and declared fields only. Script diagnostics and
bounded output do not grant access or edit the project. An ordinary script exception
returns a diagnostic for the user; abnormal process exit or invalid replies still retire
the failing installed revision. Exact rational times are decimal strings on the JavaScript
boundary; all resulting writes return through the existing batch transaction.

Docked and [floating tools](../../crates/mondrian-app/src/app_ui/floating_tools.rs)
share one editor window, browser budget and command validation path. Each floating
group has a stable local layout identity and independent logical bounds, active tab and
back-to-front order. The frontmost floating group is served first within the shared
browser budget. Each contributed panel has one mount across the dock and floating
groups. Moving a tab retires its previous mount, including a slot in an inactive
custom layout. Reconcile all mounts before retiring browser sessions. A widget refresh
must bind controls to the current frame before accepting input.

The [Web dock](../../crates/mondrian-app/src/app_ui/extensions/web) currently supports
a static HTML/CSS subset. The host parses an XML fragment on package load,
checks its node budget, attributes and window-local commands, and retains its
source for serialization. The renderer builds DOM nodes from the checked tree
without interpreting package strings as HTML. Style validation excludes imports,
quoted resources, escapes and unlisted functions. The host projects
selection fields and localized commands, and resolves clicks against the mounted
widget. One browser owns one document for the lifetime of a panel activation.
The renderer uses the same spawn-time handle restriction as compute workers.
It gets a private working directory and an allowlist of desktop environment
variables. Only the host chooses the executable, arguments and bootstrap.
The initial handle and environment policy complements separate process-tree
and network restrictions. Linux installs a pre-exec socket filter inherited by
the browser tree, including its WebKit networking process. On macOS Seatbelt
restricts the wrapper; WebKit's separate XPC service needs independent
controls, including the public WebKit lockdown preference on macOS 13+.

Workers accept the host document once. Electron serves the initial in-memory
document from a private scheme with a browser network allowlist and cancels
page-initiated frame navigation. If Chromium
commits a replacement without a cancellable event, the worker exits and drops
the reply. Read one Windows pipe request at a time. An outstanding read can
block exit while the host keeps its writer open. Both WebKit workers install blocking content rules in the supervised temporary profile before
reading a document and allow only the initial blank navigation. A policy setup
failure retires the worker. These controls complement the document CSP.
Dynamic panels pass optional guest JavaScript to the page world after the host
bridge initializes in its isolated world. They require the owning compute grant;
external providers must advertise the dynamic feature. The Windows browser Job
limits total committed memory and process count. WebKitGTK applies per-process
memory pressure settings. macOS watches system memory pressure and uses the
system-managed WebContent sandbox. Real pressure tests qualify Windows and GTK recovery. On macOS a paced 1120 MiB
WebContent allocation can complete while system headroom remains; closing the
session recovers it. The system-managed XPC memory boundary has no host-set
per-view hard quota.

The JSON request carries the compiled tree and optional guest source only on the
first render. Later requests replace values, language and theme on the same
elements. Dynamic panels use a bounded host heartbeat. The bridge emits
`mondrian-panel-frame` at each probe so offscreen engine timer throttling
cannot define the mounted surface's animation clock. Mutations or explicit
invalidation request a capture; an unchanged ordinary MWP3 probe has zero lengths.
Unchanged full captures back off without an upload. Visual-only captures
preserve native control identities. A bounded guest control projection exposes
buttons, checkboxes and native single-line or multiline text input. Local events
only change the guest DOM; the guest-input reply must be empty. A forced probe
reconciles any rejected or normalized input with the native proxy without
invalidating unrelated command identities or uploading unchanged pixels.
IME preedit and native editor undo remain local. Changing command identity requires a
new activation. The transport owns first-send state even when a resize makes
the first bitmap stale before presentation. GTK reads a WebKit page snapshot
after layout, since the offscreen window can still display a previous frame.
A frame carries pixels, the document scroll range and bounded viewport rectangles
in DOM order. The dock coalesces wheel deltas into one absolute position. It keeps
fractional motion locally and sends whole pixels to avoid engine-specific rounding.
Until the viewport settles, the old bitmap is display-only and pending clicks expire.

The browser still sends full bitmaps. For same-size document updates the pipe
thread compares against the previous immutable frame. The renderer uploads
the row span between the first and last differences only if the texture holds
that exact base. Identical pixels advance the serial without a write. Missing
or skipped bases require a full upload. No frame retains a chain of images.

The mounted surface resolves submit indices to commands and input indices to their field slots. It exposes native
buttons, sliders and text inputs for keyboard focus and accessibility. The workbench paints
focus over the texture. Dynamic guest readouts expose static text through the native accessibility tree without a second visual layer. Guest single-select controls use the native Dropdown and stable option identities. Its local callback updates only the guest DOM, and host and provider reject obsolete or disabled options. The same AccessKit projection serves all desktop platforms. It maps the existing committed edit model into grapheme-safe text ranges and selection actions. Range controls retain host-owned ticks and pointer capture
across raster updates. Submission requires a current button and matching draft.
Each range has one named input per command. DOM order controls focus order only.
A late click from an inactive panel control fails resolution. The workbench drops
it without rebuilding the active draft or suppressing errors from live commands.
The host binds the complete set of ticks in declaration order before review,
then checks every proposed value against that snapshot for every selected clip.
A text slot supplies geometry only. The native editor owns composition and local
undo. Committed edits expire button identities without requesting a new bitmap.
A form can combine one title slot with named ranges. The host limits the
selection by the declared number of fields per clip. It builds the review
and parameter writes together per clip, omitting unchanged text only. Neither
the browser nor the compute worker receives the original title or its replacement.

Optional command search uses a
native field outside the texture. IME, composition, local undo and clipboard
editing stay with the field. The browser sees a visibility mask, and the host
checks returned controls against it. A committed edit immediately retires old
actions even while the previous frame remains visible. Button activation by pointer uses browser hit testing and returns
a local key. Both paths bind to the live button and revalidate through the dock.
An observed browser exit takes priority over a queued response. An expired
request is rejected before consuming its result. Recovery is explicit, with
fresh controls in the same dock and no command replay. A window owns up to
two supervised browsers, including retiring ones. Each has one outstanding request.
New bitmaps replace dynamic sRGB textures outside the static atlas. Unmount drops
the session asynchronously. Window teardown gives supervisors one bounded grace
period. The optional desktop runtimes and limitations are listed in the
[author guide](../extensions/README.md#web-镜头面板). API 1 accepts [signed provider declarations](../extensions/README.md#运行时提供者登记)
and records separate approval for the verified publication. A Web window can pin a
provider without adding a package-wide dependency. Explicit bindings reserve their
identities but cannot enter the host renderer. The explicit native provider
startup diagnostic verifies a signed image and retires its confined process.
Provider window dispatch and native single-file script editing now share the
existing admission and transaction path. Guest pointer events change page
presentation without returning native actions. Broader mediated services and
full guest desktop input remain open. The following sections describe the target unless
they explicitly identify an existing implementation.

See [Extensions and Permissions](../domain/extensions.md) for terms and
[Native-format Plugin Hosts](native-plugin-hosts.md) for processing boundaries.

## Product contract

An Extension may be installed or run temporarily. Its contributions determine
which runtimes it needs. A native command and an optional Web panel can share a
package without making the command depend on a browser.

| Surface | Initial direction | Longer-term direction |
| --- | --- | --- |
| Resources | Language packs, themes, icons, presets, workspace resources | Broader resource contributions and independently translated Extensions |
| Workbench | Commands, menus, toolbars, settings, panels, Inspector slots | Designated implementation replacement, then complete workbench/editor replacement |
| Editing | Public queries, atomic edits, automation over existing objects | Viewer tools/overlays and Timeline interaction tools |
| Content | Existing object types and admitted effect/audio definitions | Third-party generators and new authored types with domain-owned contracts |
| Integration | Asset sources, service integration, analysis and delivery providers | Versioned inter-Extension APIs and defined contribution points |
| Automation | Single-file JavaScript and reusable commands | Editable recorded macros and optional language services |
| Runtime Providers | Official Web UI and a third-party conformance sample through one public interface | Optional Python and additional community providers |

Adding and composing public capabilities and replacing designated implementations
are required. Full Timeline-editor, Viewer, and workspace replacement is a
long-term commitment, not an initial delivery requirement. Built-ins progressively
use the same public contracts. Core validation and authoring authorities remain
owned by their domains rather than being replaceable by arbitrary hooks.

## Ownership and package model

The management layer owns package discovery, identity/version compatibility,
dependency resolution, activation, installation/update/removal, and diagnostics.
Workbench registries own UI slots and command routing. Effects, Audio, Media,
and other domains continue to own admission and execution of their providers.
There is no universal registry that replaces their semantic authorities.

[API 1](../extensions/README.md) defines local JSON packages, stable IDs,
revision checks, contributions, permission declarations and dependencies.
The optional signed envelope binds publisher identity across revisions.
General Extension package archives, URL schemes and registry protocols remain open.

Contribution IDs are distinct from package, runtime-instance, authored-instance,
and native-format identities. Replacement points define compatible interfaces,
context, priority and user selection, multiplicity, and restoration behavior;
load order never silently selects a winner. Cross-Extension APIs are explicit,
versioned dependencies and cannot transfer another caller's authority implicitly.

## Runtime topology

```text
Installed Extension or temporary source
  -> Extension management and compatibility admission
     -> resources and declarative actions handled by the host
     -> executable entry bound to a host-created instance
        -> built-in JavaScript or Wasm
        -> optional Runtime Provider (Web UI, Python, other languages)
     -> authenticated host requests checked by the permission broker
        -> Workbench / Authoring Session / domain services

Native-format plugin Adapter -> domain-owned processing Worker
```

Executable third-party code does not run in the editor's trusted address space.
Containers may differ, but identity, permission outcomes, cancellation, lifecycle,
and public domain semantics must agree. Browser-engine sandboxing, native OS
restrictions, and host-side validation enforce the boundary. IPC callers cannot
self-assert another Extension's identity. Limits include bounded messages,
work/memory admission, cancellation, deadlines, and cleanup on crash/disable.

### Runtime Providers

The host supplies the minimal launch and confinement mechanisms. A provider
must start via a host-supported container without depending on itself. Reject
dependency cycles before activation. Both official and third-party authors
use the same versioned interface. The operations below define responsibilities. Registration currently selects a
declared protocol and target. The read-only `verify-worker` check compares a local
file with the installed signed target. Explicit import publishes a bounded verified
copy keyed by digest. Current and retained manifests own its lifetime. The
inventory writer lock guards imports, capacity reservation and reclamation. No
source path or approval is retained. A signed ZIP32 worker bundle declares the
exact expanded byte/file cost and contains a fixed entry plus read-only runtime
resources. Copy and expansion happen outside the inventory lock after reservation;
launch rechecks the exact publication. Each instance
has a unique directory and owns a file lock through retirement. Startup and
explicit reclamation skip live locks and unknown files; on Windows they
also reclaim orphaned AppContainer profiles. A new Windows owner lock
records that the instance has never launched. Before calling the platform
launcher the host clears and flushes that marker under the exclusive lock.
Only an exact, intact pre-launch marker permits image-only retirement.
Legacy, interrupted and unrecognized owner records require full profile
recovery, including when an earlier cleanup already removed the image.
Both paths check executable mappings and delete sharing before releasing
the owner. The
[platform launchers](../../crates/mondrian-extension-runtime/src/native_launch.rs)
apply confinement before execution. Windows replaces the fresh private
AppContainer profile's default write grants with protected read/execute ACLs,
and retains the host's exclusive instance lease and cleanup rights.
A startup diagnostic checks the versioned service greeting and retires the process.
Forced editor termination and stale
instance reclamation are qualified on all three platforms. The native Web
service uses the [public protocol](../extensions/README.md#web-ui-提供者协议-2)
through the existing workbench panel supervisor. A signed provider revision,
guest window and exact inventory publication bind each separate instance.
Each saved inventory publication has a fresh identity, including a rollback
or a grant restored to its earlier value. Admission checks the saved source
before dispatch and after receiving a response. A retired panel cancels
queued requests and rejects late replies. Layout and hit testing are
validated against the host projection before routing the original editing
action. A guest channel cannot manage providers or access the project API.
The same native launch authority supports the public batch-transform service.
A command pins its provider's package, publisher, minimum revision and exact
publication. The host supplies only its granted numeric fields and exact
sequence times. A bounded reply goes through the existing authoring broker,
preview and atomic history transaction. A native guest instead supplies its
own signed target and requires a separate execute-native approval. A signed
batch provider may describe a script language and filename convention. The native
editor binds one reviewed source, provider publication, query and write scope to
a temporary run. Saved source retains only the provider requirement and fields;
promotion compiles a regular runtime command and requires package installation
review. The Python SDK uses this same path for separately built environments. TypeScript has an independent optional SDK build; transpilation and mapped diagnostics run in a native instance using the same checked batch payload and JavaScript evaluator.
The shipped Web engines issue the same MXP2 service greeting only after
their browser policy is installed. The reserved `mondrian.web-ui` identity
uses the same window review, publication authority, bounded frames and
click geometry checks as signed external providers. Its enable decision is
persisted with the machine inventory. Extension invocations and edit preview
confirmation recheck that publication at admission, including operations
already queued outside the provider channel. The optional Windows browser is an explicitly imported official archive.
The host verifies the catalog's archive digest and complete installed file
tree, keeps shared read-only file handles and a version lease throughout
browser execution, and repairs a damaged inactive slot using a staged
replacement. The editor and all guest packages share one per-user component.
macOS and Ubuntu use system engines. Windows managed download, version selection,
rollback and retirement have been exercised. Dynamic guest scripts and actual
external-provider input have passed the shared protocol and isolation checks.
macOS WebContent remains subject to the system-managed resource boundary above.

1. **Resolve.** Discover a provider's identity, publisher, interface versions,
   execution targets and optional editor services from metadata. Bind each
   entry to a compatible provider and revision. Respect publisher pins and
   explicit user selection. Report conflicts, missing dependencies and
   unsupported platforms without silently substituting another provider.
2. **Install.** Show the provider, affected contributions, download size and
   installed cost before adding a shared runtime. Require explicit installation.
   Opening a project or resolving a dependency cannot download or execute code.
   Disable only affected entries when an optional dependency is absent.
3. **Start.** On demand, verify the selected artifact, provider authorization
   and platform restrictions. The host creates the execution instance and
   passes bounded inputs over a dedicated authenticated channel. Use separate
   confined processes for mutually untrusted guests of a native provider.
   Share installed files without pooling guest memory or credentials.
4. **Run.** Route requests using the host-bound provider revision, guest
   identity, instance generation and request ID. Check the guest's current
   grants against the operation and target before dispatch. Keep provider
   management operations out of guest channels. Treat diagnostics,
   results and UI events as untrusted input. Providers can see source and data
   delivered to their instance. Disclose this when reviewing a provider.
5. **Retire.** On cancel, fault, revocation, disable, replacement or removal,
   retire affected bindings, reject late replies, release handles and terminate
   unresponsive children. Recheck compatibility and authority after upgrade or
   rollback. List affected dependents before removing shared files. Keep user
   data recoverable and unrelated commands available.

### Temporary Extensions and automation

The native [script editor](../extensions/README.md#原生脚本编辑器) runs a single JavaScript source buffer without a manifest,
external editor, compiler, package installation or browser. Each run gets a
fresh identity, reviewed source snapshot, scoped grants, output, diagnostics
and cancellation. Editing the source invalidates pending review. End the run
and retire grants on completion, cancellation or project change. Saving source
does not activate it. Promotion adds package identity, dependencies and optional
shortcut bindings through normal admission without rewriting the script.

Recording captures replayable public actions and parameters as editable
JavaScript. Flag unsupported steps and leave external side effects out of
automatic replay. Handwritten, recorded and AI-generated scripts all resolve
the current selection through bounded queries. Preview a batch of proposed
edits, recheck permissions, project, author generation and selection, then
commit once through the Authoring Session. A rejected or stale batch leaves
the project unchanged. Undo covers project edits only.

### Languages and execution formats

| Entry | Execution and distribution |
| --- | --- |
| Declarative command or resource | Host handling with no guest engine |
| JavaScript automation | Built-in lightweight runtime in a restricted Worker, no DOM or browser dependency |
| TypeScript | Optional transpilation to JavaScript with the same grants |
| Rust, C or C++ targeting Wasm | Author-side SDKs produce modules for one versioned ABI. Validate exports, imports, memory, data layout and limits regardless of source language |
| Web panel | Shared optional Web UI provider using an isolated browser surface |
| Python | Optional provider with a managed interpreter and isolated dependency environments. Native dependencies require separate qualification |
| Native provider or future native guest | Host-launched OS-sandboxed Worker with a versioned process protocol. Native guest support requires its own qualification |

Wasm does not admit arbitrary native dependencies. Direct file access, sockets,
FFI and child processes remain subject to containment. No language SDK can
grant these capabilities. A provider may offer syntax checks, diagnostics and
completion to the workbench without gaining edit authority.

## Web UI

Move the existing platform adapters behind the first public Runtime Provider.
The host retains surface ownership, event routing and permission checks. The
provider owns browser-specific rendering and input translation. Large engines
are optional downloads. Reuse system engines where qualified. No unused
provider should keep a background process alive.

The target Web API includes browser HTML, CSS, DOM, JS, and build-time-transpiled TS.
It should allow browser-compatible bundled frontend frameworks and libraries.
Full Node.js, arbitrary npm/native modules, unrestricted browser APIs, and an
embedded development server are not implied by Web compatibility.

The host retains native winit/wgpu docking, focus and platform ownership. It
provides isolated surfaces, lifecycle, events, and scoped public services.
Theme values originate in `mondrian-ui-theme` and are projected into Web styling;
translation resources, scale, focus, keyboard access, IME and accessibility are
part of integration. A custom JS/TS-to-native-widget renderer is not a planned
prerequisite. Existing Rust widgets are not a stable cross-binary trait-object API;
native UI/overlay surfaces need their own explicit contracts.

macOS uses a packaged Swift helper with system WebKit, a nonpersistent store and
a content blocker. Offscreen pages can suspend animation frames. Read layout at
navigation completion while the DOM is synchronous and static. Keep the viewport
unchanged, pad the capture rectangle to integral backing-scale multiples and crop
the result at device resolution. Reject mismatched captures. Dynamic updates use the host heartbeat rather than offscreen frame callbacks.

The Windows x64 portable package carries a [separate installer](../../scripts/install-windows-web.ps1).
It validates a pinned upstream archive and publishes a fresh sibling directory.
Neither opening projects nor installing extensions downloads an engine. Runtime
updates are explicit. Requalify the archive, notices, deployment and
[panel behavior](../extensions/implementation-plan.md) when changing the pin.
The editor's `--extension verify-web` exercises render and input with no project
or installed package. It does not attest to GPU presentation or network isolation.
On a failed or wrong-sized capture, wait for paint and request one more copy
under the original deadline. Never replay edits, clicks or navigation.
Measure cold start, memory and GPU cost across idle and active panel counts,
including resize, docking, input, compositing and playback.
Native-format vendor editors remain a separate host
integration and qualification problem.

## Permission contract

Installing or trusting an Extension is not blanket consent to host access.
Contributions describe offered features; permission declarations describe
requested authority. Neither declaration is user authorization. Permission Grants
are distinct from the existing execution resource grants and domain validators.

Providing a runtime requires a high-risk grant. Show the provider identity,
publisher, data exposure and requested capabilities. Remember the decision
within its reviewed scope. Reassess changed publishers, artifacts and new
authority before activation. Only a host-verified official identity and
approved artifact may skip the provider warning under host policy. A name,
package prefix or self-signature is insufficient. Revocation applies to official
providers too.

The grant permits hosting code. Project edits, file access, network access and
process launch need separate authorization. Neither trust nor grants flow across dependencies or between
guests. Restrict direct OS access for every guest and its descendants even
when the provider is official. Unrestricted execution is outside this contract.

The `copy` grant authorizes only host-serialized shot settings. It also requires
selection access and a current ordered clip binding. Clipboard export cannot
run as part of an edit or accept guest strings. The desktop [adapter](../../crates/mondrian-platform/src/clipboard.rs)
reserves access before worker dispatch. Concurrent desktop operations fail fast.
On Linux the desktop thread retains the latest selection handle after the writer exits.
The platform adapter supports Wayland data-control where the compositor provides it,
with X11/XWayland as the library fallback. Empty text availability is distinct from
an OS read failure.
An issued copy publishes an immutable snapshot even after reload or Undo.
Normal quit waits for the result. A stalled OS call can delay quit.

The independent `save` grant also requires `selection`. A settings file shares
the clipboard schema. A [shot list](../extensions/README.md#导出镜头清单)
instead projects the same ordered rows and declared fields as a panel, with
exact rational times. It can include audio and locked tracks. Its schema
is rejected by the settings importer. A Web control may request either
standalone save because the host always asks for a destination before writing.
Each native save dialog chooses one new JSON file. The [host](../../crates/mondrian-app/src/app_ui/extensions/save.rs)
rechecks the binding after selection. Issuing the write commits the external request.
Only immutable bytes, the picked path and the file permit reach the background thread.
The window observes completion before normal quit. Storage uses create-new publication
and distinguishes failure before publication from unconfirmed durability or outcome.
Project Undo and later revocation do not roll back a file. The picker is trusted. This is not a general directory grant or a guarantee against a competing process replacing ancestors.

The independent `paste` grant requires `edit`. The [input job](../../crates/mondrian-app/src/app_ui/extensions/compute.rs)
revalidates before dispatch and before preview. One process-wide permit covers
the background OS read and parsing. Cancellation retires delivery immediately.
The permit stays with a blocked reader, preventing another extension copy or paste and
normal app exit until it returns. OS transfer has no independent time or allocation
budget. The 16 KiB parser accepts only API 1 data matching the declared fields
and selection. Clipboard data cannot feed Wasm or appear in diagnostics.

Existing host services cover user-selected files, clipboard operations and a fixed
reviewed network data endpoint. New capabilities require their own target-scoped grants
and enforcement, including credentials, devices, screen capture and companion applications.
Private storage would need per-package quotas and isolation from user files.

| Current outcome | Required behavior |
| --- | --- |
| Granted and in scope | Execute without repeated permission prompts |
| Denied, revoked, or out of scope | Structured error before the protected operation; no silent success or partial protected work |
| Undecided, interactive | Follow the user's prompt/deny policy; host owns any authorization UI |
| Undecided, background | Return authorization-required/denied as policy dictates; surface an actionable host state without prompt loops |
| Unsupported operation/container | Explicit unsupported result; never escape into an unrestricted execution path |

These are semantic outcomes, not frozen error enum names. File pickers may grant
access to the selected target. The host remembers user decisions for the chosen
scope/lifetime, provides inspection/revocation, and avoids re-prompting after a
denial. The manager distinguishes persistent, load and project-session grants.
New authority must not inherit unrelated prior consent.
The broker revalidates current policy and concrete target on each admission,
including redirected network destinations and filesystem aliases/symlinks.
Revocation stops subsequent admissions and cancels ongoing work where feasible;
it cannot undo completed external writes or revoke data already delivered.

Enforcement must cover Web resource loads, CSS/fonts/images, navigation, workers,
fetch/XHR, sockets and other enabled network paths, not only one SDK function.
Native containers must constrain direct system calls and inherited handles and
privileges. A browser sandbox alone is not network consent. CSP, JS monkey
patching, declared permissions, and access logs alone are insufficient.

Portable SDKs hide protocol/authorization plumbing; developers handle ordinary
results and typed failures. Uniform mediation of arbitrary existing OS/browser
APIs is not promised. Native direct calls may be denied by OS policy rather
than trigger a host prompt. The initial executable release must prove its stated
restrictions; if a required platform/container cannot enforce them, reject that
entry rather than label unrestricted execution as managed.

The UI [rechecks each service dispatch](../../crates/mondrian-app/src/app_ui/extensions/activity.rs)
after preparation. For file input, save, copy, paste and compute, it holds only
the latest admitted command ID, grant lifetime and outcome per package and
permission. A late completion updates only its own receipt. Changing the
inventory discards these records. Admission does not prove OS access, project
commit or cancellation of a side effect. Denials and declared permissions
remain separate from this in-memory view.

### Companion applications

Connecting to or launching a companion is protected, including localhost/IPC.
Host-managed descendants retain restrictions. A separately installed/running
application has its own OS authority, and Mondrian cannot claim control of its
independent networking or filesystem activity. Make the external trust boundary
visible; never treat a companion as an invisible permission bypass. Requests
back into Mondrian still require authenticated, scoped authorization.

## Domain and project contracts

- Public queries expose bounded immutable snapshots/handles and explicit time
  domains. Mutations enter the single Authoring Session; asynchronous results
  validate their captured project/revision before an atomic commit. UI, AI, and
  Extensions share semantics; EventBus publishes post-commit notifications.
- Editing commands and permission grants do not bypass invariants, manufacture
  new Clip kinds, or grant direct access to AppState, renderer internals, or OS
  handles. Platform-specific facts remain in concrete adapters.
- Exact Timeline Time stays in its owner domain. Frame/sample conversion uses
  explicit rate and rounding. Preview/Export share compiled semantics.
- Real-time audio/video data stays on domain-owned processing transports. The
  general UI/control protocol never becomes a per-frame/per-block execution loop.
  Resources and permissions needed for processing are resolved at preparation;
  render/audio callbacks cannot block on authorization UI. Denial produces typed
  preparation/execution failure without substituting output.
- Authored dependencies preserve stable definition identity, version/schema,
  parameters, and necessary opaque state. Installed packages, live processes,
  local paths and permission decisions are separate machine-local concerns.
  A missing/disabled/incompatible Extension preserves author data and reports
  unavailability. Opening a project cannot automatically authorize installation,
  external access, or executable activation beyond current policy.
- Updates, schema migration, explicit replacement, disable/removal, recovery and
  rollback require reviewable outcomes. API changes must avoid silently
  reinterpreting saved identities or dropping unknown dependency state.

Initial Extensions reuse existing authored types. New third-party generators or
types require domain-owned validation, persistence, duplication/reference remap,
Undo/Redo, exact-time evaluation, Preview/Export and missing-dependency contracts.
Before admitting new Clip Content, amend
[ADR 0007](../adr/0007-use-closed-clip-content-and-strong-edit-relations.md).
Avoid speculative generic object bags as a substitute for those contracts.

## Rollout and evidence

See the [implementation readiness plan](../extensions/implementation-plan.md)
for current source entry points, work-package dependencies, experiments and
acceptance scenarios. The stages below describe dependencies. See the plan for
verified combinations and the remaining release requirements.

1. **Native prerequisites:** preserve the qualified audio/video host scope.
   Retain native binary identity, compiled semantics, and qualification evidence.
   Source APIs use Extension/External terminology. Preserve authored keys and
   the project wire representation independently of source naming.
2. **Foundation after the prerequisite:** define manifest/protocol/identity and
   lifecycle; prove resource-only language-pack loading, locale discovery,
   translation namespaces, fallback, disable/update and recovery. Keep Fluent and
   the current product fallback; installation must not require starting code.
3. **First executable release:** qualify the broker, restricted Workers, Wasm
   SDK, public provider contract, optional Web UI and single-file JavaScript
   against the [active work packages](../extensions/implementation-plan.md#runtime-providers).
   Verify one-step Undo, denial and operation with the browser absent.
4. **Broader workbench:** designated replacement, Inspector/tools/overlays,
   providers and migration of useful built-ins to public interfaces. Verify
   selection conflicts, disable restoration, crash recovery and absence handling.
5. **Long-term surfaces:** complete editor/workbench replacement, new authored
   types, inter-Extension contribution protocols and distribution ecosystem.

API compatibility diagnostics are explicit and stability is granted per validated
surface. Supported capabilities require production-quality isolation, authoring,
performance, resource handling and failure recovery. Public marketplace distribution
and release signing have separate qualification gates; package signature verification,
bounded extraction and reviewed installation are implemented locally.

Qualification must exercise both granted and denied/undecided/revoked/out-of-scope
paths, identity spoofing, direct I/O bypass, network resource routes/redirects,
filesystem alias escape, cross-Extension access, companion/child behavior,
resource exhaustion, cancellation, crash and cleanup. Include stale authoring
results, one-step Undo, save/reopen/missing-dependency preservation, and processing
Preview/Export parity. Current native-plugin tests are not proof of this sandbox.

## Remaining implementation decisions

QuickJS is the selected built-in JavaScript engine. Windows, Linux and macOS desktop
input and native accessibility have been qualified for the tested panel controls.
Remaining work includes system-managed WebContent resource guarantees, independent
system-window ownership, authenticated large-data handles and public distribution tooling. Qualify each target with measured costs and
failure cases before expanding the public API.

Mechanism references, not framework adoption decisions:
[Electron sandbox](https://www.electronjs.org/docs/latest/tutorial/sandbox),
[Tauri runtime authority](https://v2.tauri.app/security/runtime-authority/),
[Webview platform choices](https://v2.tauri.app/concept/process-model/),
[WebView2 distribution](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution),
[Wasmtime network authority](https://docs.wasmtime.dev/api/wasmtime_wasi/p2/struct.Network.html).
