# Interaction Patterns

## Program preview

The resolution control shows a downward arrow and the effective ratio during
automatic playback reduction. Its menu keeps the requested ratio checked and
shows the effective ratio beside it. Recovery removes the indicator without
editing the sequence or changing delivery resolution.

## Focus

Focus ownership and visible focus indication are separate.

- Keyboard traversal uses `FocusSource::Keyboard` and may show focus rings.
- Pointer focus uses `FocusSource::Pointer` and should not normally show rings.
- Programmatic focus owns input without implying a visible ring.
- Accessibility `focused` follows ownership, not ring visibility.

## Shortcuts

Unmatched shortcuts should fall through by returning ignored/unhandled behavior. This preserves OS tools, input methods, and user-level shortcut managers.

## Menus and Popovers

Menus, context menus, dropdowns, and popovers should share geometry, paint, hover, submenu, keyboard, and overlay behavior.

### Sequence and project edits

File → Sequence groups sequence settings, creation, duplication, rename, removal and navigation. The asset browser's New submenu also creates a sequence from project defaults. Nest is available on a valid timeline selection. Confirming it replaces the selected clips in one undo step. The last sequence and any referenced child cannot be removed. Closing a name dialog discards its draft.

Project Settings controls proxy generation on import and proxy use during preview. Disabling the project policy preserves per-asset choices. Video context menus link back to the project policy when it is off. A missing or failed proxy can be regenerated once its source is online. When automatic dispatch is held for resources, the asset shows that it is waiting. Prioritize is available only while the scheduler admits explicit user requests.

Relinking probes the chosen file in the background. A matching filename, duration, size and video/audio stream description allow a moved file to reconnect directly. Changed facts require confirmation against the prepared candidate. An incompatible media kind fails. Canceling keeps the original binding. Matching metadata alone does not establish identical content.

A failed save leaves recovery actions in the status bar. Retry uses the existing publication authorization for a manual save. Retrying an autosave writes a recovery point and leaves manual changes unsaved. A destination conflict requires a new explicit file choice. The actions clear after successful recovery or when the project session changes.

## Text Input and IME

Text inputs own printable text, composition/preedit/commit, selection, clipboard edits, cursor movement, and platform IME requests while focused.

## Drag and Drop

Pointer capture and drag state are owned by the event router. Widgets request drag/capture through event requests; app/platform code executes side effects.

For a media asset or single file dragged onto the timeline, the drop guide
and the edit use the same frame. With snapping enabled, the leading edge
can align to the sequence start, a cut, the playhead or an In/Out boundary
within eight logical pixels. Crossing the ruler or a track header hides
the guide until the pointer returns to a track.

## Touch and trackpads

The native window resolves `Widget::touch_drag` on the topmost hit path.
Tap activates on release. A stationary 500 ms hold opens the context menu
where one is available. Swipe to scroll a list, including over text and
number fields. Drag a slider along its axis. For media, move horizontally
or briefly hold before dragging vertically. Lifting after a drag, scroll or
pinch does not activate another control.

Horizontal trackpad movement uses the horizontal wheel path and preserves
fractional logical distances. On the timeline, viewer and curve editor,
native pinch gestures and two-finger touch scaling use the zoom path.
Two-finger translation on the timeline scrolls without moving clips.

## Accessibility

Every interactive control should expose role, name, focusable/disabled/focused state, and value where relevant. Icon-only buttons need an accessible name.
