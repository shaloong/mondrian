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

Visible focus rings are for keyboard traversal. Pointer focus owns input but should normally not show a ring.

## Typography

Use compact type. No negative letter spacing. Tool surfaces, sidebars, compact panels, and row labels should use body/small token styles rather than hero-scale text.

## Surfaces

Panels use restrained backgrounds and separators. Avoid nested cards. Cards are for repeated items, modal contents, and framed tools only.

## Icons

Use SVG/vector icons through the icon pipeline. Icon-only buttons need accessible names, usually from tooltip text.

## Scrollbars

Scrollbars should be compact, tokenized, and visually stable. Drag handles must not cause layout shifts.
