# Design System

Mondrian is a dense production editor, not a landing page. The UI should feel quiet, precise, and modern.

## Theme Tokens

All visual values must come from `mondrian-ui-theme` tokens:

- colors
- typography
- spacing
- radius
- borders
- animation duration/easing
- accessibility scaling

Dark and Light are the only concrete built-in themes. System resolves to one of them at runtime.

The Mondrian Penpot prototype is the visual reference for these built-in
presets. Its Foundation and Dark/Light semantic token sets map to the
corresponding Rust fields. For example, the prototype's `effect_plugin`
maps to the existing `effect_external` field. Raw render-swatches used to
display prototype artwork do not belong in the semantic palette. The neutral
`viewer_content` token owns the preview canvas backdrop. The `canvas` token
continues to own general UI canvas surfaces. Viewer transparency controls
and calibrated presentation consume the same backdrop colors. The generic
scroll container uses `scrollbar_gutter`; timeline navigator dimensions
belong to its specialized control and can evolve independently.

## Component ownership

- `mondrian-ui-theme` owns visual values and theme variants.
- `mondrian-ui-widgets` owns reusable controls, their layout, input state and
  accessibility. Its timeline and Viewer composites receive geometry and
  semantic model values from callers.
- The App UI composes those controls into project-specific panels, supplies
  localized labels and actions, and owns the dock tree and workspace preferences.
- Domain editing semantics, validation, resource ownership and Undo/Redo
  remain in the existing App and Authoring Session contracts.

The panel header is owned by the shared dock control. The standard and compact header heights are independent of form-control heights; layout, painting and input use the same allocated header boundary.

The Inspector uses distinct field (32px), transform row (40px), animation
marker (24px), and content inset (16px) spacing tokens. Numeric input can
reserve inline unit or axis labels and emit captured value-edit phases.
Segmented controls may present icons while retaining localized semantic names.
The Layer and Basic Title arrangements compose these generic controls in the
App UI, where stable author addresses and unit conversion belong.

Inspector rows leave the difference between the row and field heights as
clear space, including after multiline fields. In a narrow dock, labels move
above the input and paired title fields stack. Measure the scroll extent
using the same width and gaps as the painted controls. Timing, grading,
audio routing and fades expand on request. Show existing automation when
selecting a clip that already uses it.

Short fields can set `Widget::max_layout_width`. Flex rows redistribute
surplus space to controls that can use it, such as names or paths. The
default numeric limit is five Inspector field heights. Keep related axes,
units and link buttons together with `FlexContainer::with_max_width`.
Use the same constrained bounds for painting, pointer hits and accessibility.

The Penpot components establish presentation and minimum interactive states.
Actual responsive layout follows the runtime viewport, content measurements
and accessibility scale.

Primary action buttons and selected rows use the paired primary foreground.
Secondary dialog actions use the outlined popover treatment. Editable text
keeps its ordinary foreground over a translucent focus-color selection.

Named workspaces are machine-local App preferences with stable UUIDs, user names
and one saved dock tree each. Rearranging a named workspace updates that layout;
rearranging a built-in preset creates the unnamed draft. Only the active tree
mounts dock panels. Selecting a saved layout retires any conflicting floating
extension mount, while unrelated floating tools remain available. Users can
rename or remove a workspace from the title-bar selector; removing the active
name retains the arrangement as the unnamed draft.

## States

Controls should consistently expose:

- normal
- hover
- active/pressed
- selected
- focused
- disabled

Show focus rings on Tab and Shift+Tab traversal. Opening a dialog, restoring
focus after a menu or dialog, and clicking a control all keep keyboard input
available without drawing a ring.

## Typography

Use compact type. No negative letter spacing. Tool surfaces, sidebars, compact panels, and row labels should use body/small token styles rather than hero-scale text.

## Surfaces

Panels use restrained backgrounds and separators. Avoid nested cards. Cards are for repeated items, modal contents, and framed tools only.

Only show a dock selection underline when there are multiple tabs. Asset
thumbnails reveal ordinary type badges on hover or selection. Keep offline
and proxy warnings visible without interaction. Put proxy readiness in the
asset hover details. Keep the project and sequence names in the title bar.
The status bar reserves its trailing space for active audio warnings.

## Progressive disclosure

Create titles from the timeline background menu at the playhead. Keep extension
management in Edit → Preferences → Extensions. Offer the first installation
directly. Once packages exist, show search and filtering, and move installation
into More alongside refresh, OpenFX and Web runtime options. Keep checkboxes
next to names. Expand one row for version, source and actions. Keep reviews
inside Preferences and discard pending reviews when leaving the tab.

Preferences apply immediately. Place Close beside the page title. Keep monitor
controls and any blocking condition on Display. Use the scrollable Developer
page for device diagnostics. About shows the version and can copy the full
system report. Omit the recent projects section until there are entries.

Keep the scopes waveform, scale and layout visible. Put the monitor tap,
guides and signal overlays in More. A missing signal has one waiting state
across the analysis area.

File → Export (Ctrl+Alt+X) opens over the current layout. Keep the sequence,
range, preset and destination in the overview. Disclose modified settings
and compatibility issues there. Offer one-time replacement only after a
destination conflict. An accepted export opens the queue. Show active work
first, pending jobs in submission order and history newest first. Reserve
percentages for running jobs. Keep retry and file location beside the job.
Add another returns to the draft with a link to the live queue. Job details
show the full destination, errors and any requested QC. Technical diagnostics
open one level deeper. Escape returns one level or closes a top-level page.

Keep the main output pinned on the right while the other mixer strips scroll horizontally. Align each
fader with its scale. Keep meters, numeric gain, mute and solo visible.
Expand one strip at a time for trim, automation and routing. Expose the
expanded state to assistive technology.

Keep dialog actions below the scrolling form and the primary action at
the trailing edge. Only the active tab participates in keyboard navigation.
Measure workspace names with the trigger font after reserving space for
menus and window controls. Open submenus toward the side with more room
and use the same placement for painting and hit testing.
Open menus own all pointer buttons and wheel input. A covered panel cannot
open a context menu or move to the front through a popup. Use the button
type size for menu rows and the metadata size for shortcut hints. Separators
occupy the medium spacing token. Use the same row spans for painting,
hit testing, assistive technology and scrolling.

Keep processing progress and preview warnings in the transport readout
below the picture. Use the percentage alone when a processor name cannot fit.

## Icons

Use SVG/vector icons through the icon pipeline. Icon-only buttons need accessible names, usually from tooltip text.

The app bundles [Lucide icons](../../LICENSES/LUCIDE.txt) as local SVGs.
Register each asset in the app icon registry so it inherits the theme tint.

## Scrollbars

Scrollbars should be compact, tokenized, and visually stable. Drag handles must not cause layout shifts.
