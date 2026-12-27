# Preferences

Preferences apply immediately. The closing button should behave like "Close", not "Apply".

## Persistence

App UI preferences are stored in `app_ui_preferences.json` under the app data directory and include:

- version
- theme preference
- workspace preset
- recent projects
- shortcut overrides
- custom workspace layout
- waveform display mode

Invalid or incompatible preferences fall back to defaults.

## Layout

Preferences should use a simple sidebar plus content area. Avoid table-heavy forms for command/shortcut editing.

## Shortcuts

Shortcut preferences should present commands first and shortcuts second:

- searchable command list
- collapsible categories
- right-aligned keycaps with a stable inset from the scrollbar
- click or tap a row to rebind and tap it again to cancel
- conflict resolution
- reset and disable in a menu to the left of the binding, also available by right click or long press

The default timeline bindings include Ctrl+T to add a title, Ctrl+L to link
clips, Ctrl+Shift+L to unlink them, and Ctrl+Shift+X to clear In and Out.
Timeline menu hints use the same active bindings as the router. Space
controls playback locally in the timeline and viewer so text fields retain it.

## Button Groups

Discrete preferences such as theme and waveform display should use a shared segmented/button-group component with tokenized selected state and stable geometry.
