app-name = Mondrian
about-version = Version: { $version }
about-renderer = Renderer: { $renderer }
about-rust = Rust: { $version }
about-os = OS: { $description }
about-gpu = GPU: { $name }
about-copy = Copy system info
about-close = Close
startup-heading = Get started
startup-new-project = New project
startup-open-project = Open project
startup-recoverable-projects = Recoverable projects
startup-recent-projects = Recent projects
new-project-title = New project
new-project-untitled = Untitled
new-project-name = Name
new-project-name-placeholder = Project name
new-project-frame-size = Frame size
new-project-frame-rate = Frame rate
new-project-audio = Audio
new-project-color-mode = Project color mode
new-project-resolution-hd = HD 720p
new-project-resolution-fhd = Full HD 1080p
color-custom-ocio = Custom OpenColorIO
color-select-custom-ocio = Choose custom OpenColorIO…
new-project-create-proxies = Create proxies
new-project-preview-cache = Preview cache
new-project-cancel = Cancel
new-project-create = Create...
color-choose-ocio-config = Choose OpenColorIO configuration
color-ocio-config-filter = OpenColorIO configuration
project-settings-title = Project color engine
project-settings-heading = Project Settings
project-settings-proxy = Enable proxies and generate them on video import
asset-project-proxy-settings = Project Proxy Settings…
project-settings-builtin-detail = Working space  { $workingSpaces }
project-settings-aces-detail = Built-in OCIO configuration: { $preset } · Current working spaces: { $workingSpaces }
project-settings-custom-detail =
    { $source }
    Output bindings: { $outputs }
    Configuration SHA-256: { $sha256 }
project-settings-cancel = Cancel
project-settings-apply = Apply
sequence-settings-title = Sequence settings
command-file-musical_time = Musical Time...
music-title = Musical time
music-description = Set the first beat and initial tempo. Changes take effect at their sequence times. Enter decimals or fractions.
music-enabled = Provide musical time to audio plug-ins
music-tempo = Initial tempo (BPM)
music-origin = First beat (seconds)
music-signature = Time signature (e.g. 7/8)
music-invalid-tempo = Enter a positive tempo within the supported exact time range.
music-invalid-origin = Enter a valid first-beat time in seconds.
music-invalid-signature = Enter a positive time signature, such as 7/8, or leave it blank.
music-changes = Tempo and meter changes
music-change-row = { $time } s  ·  { $tempo } BPM
music-change-time = Change time (seconds)
music-change-tempo = Change tempo (BPM)
music-change-signature = Change time signature
music-empty-change = Enter a tempo or time signature.
music-change-signature-row = { $time } s  ·  { $signature }
music-change-tempo-signature-row = { $time } s  ·  { $tempo } BPM  ·  { $signature }
music-new-change = New change
music-save-change = Save change
music-remove-change = Remove change
music-discard-change-edit = Discard edit
music-invalid-change-time = Enter a valid change time in seconds.
music-duplicate-change-time = A change already exists at this time.
music-save-change-before-apply = Save or discard the change before applying.
sequence-settings-description = Adjust the active sequence's timeline format and preview settings.
sequence-tab-format = Format
sequence-tab-color = Color
sequence-tab-preview = Preview
sequence-name = Name
sequence-name-placeholder = Sequence name
sequence-format = Format
sequence-custom-frame-size = Custom frame size
sequence-timecode-start = Timecode start (actual frames)
sequence-audio = Audio
sequence-preview = Preview
sequence-color-management = Color management
sequence-width = Width
sequence-height = Height
sequence-start-frame = Start frame
sequence-edit-custom = Custom
sequence-resolution-hd = HD 720p
sequence-resolution-fhd = Full HD 1080p
sequence-pixel-square = Square pixels (1.0)
sequence-pixel-unknown = Unknown pixel aspect ratio
sequence-field-progressive = Progressive
sequence-field-upper = Upper field first
sequence-field-lower = Lower field first
sequence-display-frames = Sequence frames
sequence-audio-mono = Mono
sequence-audio-stereo = Stereo
sequence-audio-front-30 = 3.0 Front
sequence-audio-front-31 = 3.1 Front + LFE
sequence-audio-speakers = Custom speaker layout
sequence-audio-discrete = Discrete channels
sequence-audio-samples = Audio samples
sequence-audio-milliseconds = Milliseconds
sequence-color-display-referred = Display-referred
sequence-color-scene-referred = Scene-referred
sequence-metadata-assume-709 = Assume Rec. 709
sequence-metadata-reject = Reject media
sequence-range-full = Full range
sequence-range-legal = Legal range
sequence-tone-map-auto = Output mapping: Automatic
sequence-tone-map-always = Output mapping: Always
sequence-tone-map-never = Output mapping: Technical bypass
sequence-project-color-engine = Project color engine: { $engine }
sequence-preview-resolution = Preview resolution { $percent }
sequence-preview-cache = Preview cache
sequence-auto-tone-map = Automatically tone map media
sequence-static-hdr = Write static HDR metadata
sequence-cancel = Cancel
sequence-apply = Apply
sequence-name-required = Sequence name cannot be empty
sequence-new-menu = New Sequence…
sequence-duplicate-menu = Duplicate Sequence
sequence-rename-menu = Rename Sequence…
sequence-delete-menu = Delete Sequence…
sequence-nest-menu = Nest…
sequence-new-title = New Sequence
sequence-rename-title = Rename Sequence
sequence-delete-title = Delete Sequence?
sequence-nest-title = Nest Selection
sequence-default-name = Sequence
sequence-copy-suffix = Copy
sequence-nest-default-name = Nested Sequence
sequence-create-confirm = Create
sequence-rename-confirm = Rename
sequence-nest-confirm = Nest
sequence-delete-confirm = Delete
menu-file = File
menu-edit = Edit
menu-view = View
menu-window = Window
menu-help = Help
menu-import-media = Import Media…
menu-automation = Automation
menu-install-openfx = Install OpenFX
menu-install-openfx-filter = Filter…
menu-install-openfx-generator = Generator…
menu-install-openfx-retimer = Retimer…
menu-export-settings = Export…
menu-workspace = Workspace
menu-sequences = Sequences
menu-return-parent-sequence = Return to Parent Sequence
command-file-new_project = New Project...
command-file-open_project = Open Project...
command-file-import_media = Media...
command-file-save_project = Save
command-file-save_project_as = Save As...
command-file-export_portable_package = Package Project...
command-file-cancel_portable_package_export = Cancel Project Packaging
command-file-project_settings = Project Settings...
command-file-sequence_settings = Sequence Settings...
command-file-close_project = Close Project
command-edit-undo = Undo
command-edit-redo = Redo
command-edit-cut = Cut
command-edit-copy = Copy
command-edit-paste = Paste
command-edit-duplicate = Duplicate
command-edit-delete_selection = Delete Selection
command-edit-select_all = Select All
command-edit-deselect_all = Deselect All
command-app-preferences = Preferences...
command-viewer-capture_gallery_still = Capture Gallery Still
command-view-toggle_fullscreen = Toggle Fullscreen
command-timeline-create_basic_title = Basic Title
command-workspace-editing = Basic
command-workspace-color = Color
command-workspace-audio = Audio
command-workspace-compositing = VFX
command-app-about = About Mondrian
panel-assets = Assets
asset-library = Project library
asset-search = Search assets
asset-empty-title = Double-click to import media
asset-empty-description = Or drop files here
asset-no-results-title = No matching assets
asset-no-results-description = Try another search or clear the filter
asset-library-disconnected = No project library
asset-library-unavailable = Library unavailable
asset-delete-selected = Delete selected
asset-rename = Rename
asset-back = Back
asset-parent = Parent
asset-all = All assets
asset-all-badge = All
asset-item-count = { $count ->
    [one] 1 item
   *[other] { $count } items
}
asset-kind-video = Video
asset-kind-still = Still image
asset-kind-audio = Audio
asset-kind-adjustment = Adjustment layer
asset-kind-solid = Solid color
asset-offline = Offline
asset-proxy = Proxy
asset-interpret = Interpret asset...
asset-reveal = Show in File Explorer
asset-relink = Relink media...
relink-review-title = Media differs
relink-review-accept = Relink
relink-review-current = Original
relink-review-new = Replacement
relink-review-duration = Duration
relink-review-size = File size
relink-review-unknown = Original media information unavailable
asset-disable-proxy = Disable proxy mode
asset-enable-proxy = Enable proxy mode
asset-delete = Delete asset
asset-delete-folder = Delete folder
asset-import = Import media...
asset-new = New
asset-new-adjustment = Adjustment layer
asset-new-solid = Solid color
asset-new-folder = Folder
panel-viewer = Viewer
viewer-no-sequence = No sequence
viewer-no-signal = No signal
viewer-fit = Fit
viewer-no-sequence-loaded = No sequence loaded
viewer-frame-count = { $count ->
    [one] 1 frame
   *[other] { $count } frames
}
viewer-loading = Preparing preview
viewer-color-rejected = Color interpretation rejected
viewer-blocked = Preview blocked
viewer-failed = Preview failed
viewer-playing = Playing
viewer-ready = Ready
viewer-color-rejection-detail =
    Color interpretation rejected
    Asset: { $asset }
    Policy: { $policy } / { $source }
    Detection: { $method } / { $confidence } / warnings { $warnings }
    Issues: { $issues }
    { $detail }
panel-scopes = Scopes
scopes-waiting = Waiting for signal
scopes-more = More
scopes-luma = Luma
scopes-overview = Overview
scopes-grid = Grid
scopes-waveform = Waveform
scopes-histogram = Histogram
scopes-vector = Vector
scopes-monitor = Use monitor output
scopes-skin = Skin tone line
scopes-targets = Color targets
scopes-false-color = False color
scopes-zebra = Zebra
scopes-gamut = Gamut warning
panel-timeline = Timeline
panel-inspector = Inspector
panel-mixer = Mixer
panel-effects = Effects
effect-search = Search effects
effect-video-transitions = Video transitions
effect-empty = No effects available
effect-no-results = No matching effects
effect-category-color = Color
effect-category-grading = Grading
effect-category-blur-sharpen = Blur and Sharpen
effect-category-stylize = Stylize
effect-category-transform = Transform
effect-category-keying = Keying
effect-category-plugins = Plugins
effect-category-external = External Effects
effect-basic-correction = Basic Correction
effect-white-balance = White Balance
effect-lut-3d = 3D LUT
effect-color-wheel = Primaries
effect-hdr-grading = HDR Grading
effect-asc-cdl = ASC CDL
effect-curves = Curves
effect-gamut-compression = Gamut Compression
effect-highlight-recovery = Highlight Recovery
effect-qualifier = Qualifier
effect-hue-saturation-lightness = Hue, Saturation and Lightness
effect-crop = Crop
effect-gaussian-blur = Gaussian Blur
effect-sharpen = Sharpen
effect-vignette = Vignette
effect-chromatic-aberration = Chromatic Aberration
effect-grain = Grain
effect-chroma-key = Chroma Key
effect-luma-key = Luma Key
panel-node-graph = Node Graph
panel-export = Export
preferences-language = Interface language
preferences-language-system = Follow system
preferences-language-zh-cn = 简体中文
preferences-language-en-us = English
preferences-language-pseudo = Pseudo locale (layout check)
notification-import-complete =
    { $count ->
        [one] Imported one media file
       *[other] Imported { $count } media files
    }
notification-import-partial =
    { $imported ->
        [one] Imported one media file
       *[other] Imported { $imported } media files
    }; { $failed ->
        [one] one failed
       *[other] { $failed } failed
    }
notification-import-failed = Import failed: { $reason }
notification-timeline-drop-failed = Could not place file on the timeline: { $reason }
notification-save-complete = Project saved
save-recovery-manual = Save failed
save-recovery-auto = Autosave failed
save-recovery-space = Storage full
save-recovery-denied = No write permission
save-recovery-conflict = File already exists
save-recovery-path = Destination unavailable
save-recovery-retry = Retry
save-recovery-other = Save As…
save-recovery-restored = Recovery point saved
notification-save-warning = Project saved, but recovery cleanup failed: { $reason }
notification-save-failed = Could not save project: { $reason }
notification-autosave-warning = Autosave completed, but recovery cleanup failed: { $reason }
notification-autosave-failed = Autosave failed: { $reason }
notification-export-complete = Export complete: { $path }
notification-export-failed = Export failed: { $reason }
notification-package-complete = Portable project package ready: { $path }
notification-package-failed = Could not package project: { $reason }
notification-action-failed = Action failed: { $reason }
pending-close-title = Save project changes?
pending-close-body-close = Save your changes before you close the project?
pending-close-body-quit = Save your changes before you quit Mondrian?
pending-close-save-close = Save and Close
pending-close-save-quit = Save and Quit
pending-close-discard = Don't Save
pending-close-cancel = Cancel
recovery-title = Confirm project recovery
recovery-summary = This recovery point contains author generation { $generation } and document revision { $revision }. The manifest has { $count } verifiable recovery points.
recovery-time = { $exact } ({ $relative })
recovery-saved-at = Saved: { $time }
recovery-source = Recovery source: { $path }
recovery-target = Save destination: { $path }
recovery-target-state = Destination status: { $state }
recovery-target-missing = The destination file does not exist. The first save after recovery will create it at this path.
recovery-target-same = Document revision { $revision } exists at the destination. The recovery point contains later unsaved edits.
recovery-target-older = Earlier document revision { $revision } exists at the destination. The recovery point is revision { $snapshot }.
recovery-target-newer = Destination revision { $revision } is newer than recovery revision { $snapshot }. Recovery will not immediately overwrite the destination.
recovery-safety = Confirming verifies and opens this recovery point as an unsaved project. It does not immediately overwrite the destination. If the destination, manifest, or recovery file changed, recovery stops safely.
recovery-confirm = Recover this version
recovery-cancel = Cancel
recovery-age-seconds =
    { $count ->
        [one] One second ago
       *[other] { $count } seconds ago
    }
recovery-age-minutes =
    { $count ->
        [one] One minute ago
       *[other] { $count } minutes ago
    }
recovery-age-hours =
    { $count ->
        [one] One hour ago
       *[other] { $count } hours ago
    }
recovery-age-days =
    { $count ->
        [one] One day ago
       *[other] { $count } days ago
    }
recovery-row-single = { $age } · { $location }
recovery-row-multiple = { $age } · { $count } recovery points · { $location }
startup-recent-now = Just now
startup-recent-unknown-time = Unknown modification time
startup-recent-unknown-size = Unknown size
startup-recent-file-unavailable = File unavailable
startup-recent-detail = { $age } · { $size }
file-dialog-create-project = Create Mondrian project
file-dialog-open-project = Open Mondrian project
file-dialog-import-media = Import media
file-dialog-install-clap = Install CLAP plugin
file-dialog-install-vst3 = Install VST3 plugin
file-dialog-install-vst3-bundle = Select VST3 bundle folder
file-dialog-install-openfx-bundle = Select OpenFX .ofx.bundle
file-dialog-relink-media = Relink media
file-dialog-save-as-project = Save Mondrian project as
file-dialog-package-project = Package Mondrian project
file-dialog-export-output = Choose export destination
file-dialog-import-ancillary = Import ANC / broadcast captions
file-dialog-import-pse = Import regulatory PSE configuration
file-default-untitled = Untitled
file-default-untitled-project = Untitled Project
file-filter-project = Mondrian project
file-filter-package = Mondrian portable project package
file-filter-video = Video
file-filter-image = Image / Camera RAW
file-filter-audio = Audio
file-filter-clap = CLAP plugin
file-filter-vst3 = VST3 plugin
file-filter-media = Media
file-filter-export = Export
file-filter-ancillary = ANC JSON / SCC V1.0 / raw CDP
file-filter-pse = Regulatory PSE JSON
file-dialog-select-icc = Choose display ICC profile
file-filter-icc = ICC display profile
inspector-blend-mode = Blend Mode
blend-mode-inherit = Inherit Track
blend-mode-normal = Normal
blend-mode-dissolve = Dissolve
blend-mode-darken = Darken
blend-mode-multiply = Multiply
blend-mode-colorburn = Color Burn
blend-mode-linearburn = Linear Burn
blend-mode-darkercolor = Darker Color
blend-mode-lighten = Lighten
blend-mode-screen = Screen
blend-mode-colordodge = Color Dodge
blend-mode-lineardodge = Linear Dodge (Add)
blend-mode-lightercolor = Lighter Color
blend-mode-overlay = Overlay
blend-mode-softlight = Soft Light
blend-mode-hardlight = Hard Light
blend-mode-vividlight = Vivid Light
blend-mode-linearlight = Linear Light
blend-mode-pinlight = Pin Light
blend-mode-hardmix = Hard Mix
blend-mode-difference = Difference
blend-mode-exclusion = Exclusion
blend-mode-subtract = Subtract
blend-mode-divide = Divide
blend-mode-hue = Hue
blend-mode-saturation = Saturation
blend-mode-color = Color
blend-mode-luminosity = Luminosity
audio-rack-scope-title = Audio Processor Rack
audio-rack-prefader-title = Pre-Fader Processor Rack
audio-rack-postfader-title = Post-Fader Processor Rack
audio-rack-scope-unbound = Unbound Processing Scope
audio-rack-scope-single = Used by one component
audio-rack-scope-shared = Shared Processing Scope · { $count } components
audio-rack-scope-identity = Processing Scope · { $identity }
audio-rack-track-identity = Audio Track · { $identity }
audio-rack-locked-track = Track { $identity } is locked; unlock it to edit processors
audio-rack-locked-scope-track = Shared scope is bound to locked track { $identity }; unlock it to edit processors
audio-rack-invalid-state = Cannot inspect this processor rack: { $error }
audio-processor-gain = Gain
audio-processor-lookahead-limiter = Lookahead Limiter (Sample Peak)
audio-processor-sample-delay = Sample Delay
audio-parameter-gain = Gain
audio-parameter-ceiling = Ceiling
audio-parameter-lookahead = Lookahead
audio-parameter-release = Release
audio-parameter-delay-samples = Delay Samples
audio-mixer-empty = No active sequence. Open or create a sequence to mix tracks, buses, and program outputs.
audio-mixer-invalid-strip = Cannot inspect this channel strip: { $error }
audio-mixer-invalid-route = Cannot inspect this route: { $error }
audio-mixer-output = Program Output · { $identity }
audio-mixer-port-prefader = Pre-Fader
audio-mixer-port-postfader-premute = Post-Fader / Pre-Mute
audio-mixer-port-postmute = Post-Mute
audio-mixer-port-postfader = Post-Fader
audio-mixer-missing-bus = Missing Bus · { $identity }
audio-mixer-missing-output = Missing Program Output · { $identity }
audio-mixer-locked-strip = Track { $identity } is locked; processors, input trim, and fader are read-only
audio-mixer-locked-route = Track { $identity } is locked; its routes are read-only
interpret-title = Interpret Footage
interpret-current = Current interpretation
interpret-input-color-space = Input color space
interpret-signal-range = Signal range
interpret-yuv-matrix = YCbCr matrix
interpret-matrix-unknown = Unknown
interpret-matrix-auto = Auto (metadata: { $detected })
interpret-raw-exposure = RAW exposure
interpret-raw-white-balance = RAW white balance
interpret-debayer = Demosaic quality
interpret-apply = Apply
interpret-cancel = Cancel
interpret-range-full = Full range
interpret-range-limited = Limited (video) range
interpret-range-auto = Auto — { $range }
interpret-raw-as-shot = As Shot (camera metadata)
interpret-debayer-bilinear = Bilinear (fast)
interpret-debayer-edge-aware = Edge Aware (high quality)
interpret-auto-unmarked = Auto — untagged
interpret-auto-identified = Auto — identified as { $space }
interpret-auto-suggested = Auto — suggested { $space } (diagnostic only)
interpret-manual-color-space = Manual — { $space }
interpret-auto-details = { $base } ({ $details })
interpret-detail-separator = ,
interpret-warning-count = { $count ->
    [one] { $count } warning
   *[other] { $count } warnings
}
interpret-confidence-none = No confidence
interpret-confidence-low = Low confidence
interpret-confidence-medium = Medium confidence
interpret-confidence-high = High confidence
interpret-method-metadata-hint = Metadata hint
interpret-method-icc-profile = ICC profile
interpret-method-cicp-tags = CICP tags
interpret-method-openexr-header = OpenEXR header
interpret-method-missing-metadata = No metadata
interpret-method-unsupported-cicp = Unsupported CICP tags
interpret-method-decoder-unavailable = Decoder unavailable
interpret-diagnostics-no-context = Input diagnostics: project color context unavailable
interpret-decision-explicit = Explicit user override
interpret-inference-declared = Declared/high confidence
interpret-inference-suggested = Suggestion only; not applied
interpret-inference-unknown = Unknown
interpret-decision-auto = Auto · { $method } · { $confidence } · { $inference }
interpret-decision-unprobed = Auto · not probed
interpret-none = None
interpret-processor-unresolved = Unavailable: input color space unresolved; Unknown is handled by the project missing-metadata policy
interpret-processor-error = Unavailable: { $error }
interpret-diagnostics = Detection: { $decision }
    { $signal }
    Evidence: { $evidence }
    Warnings: { $warnings }
    Path: { $path } → { $working } ({ $engine })
    OCIO processor cache ID: { $processor }
interpret-signal-missing = Range/Primaries/Transfer/Matrix: no video signal
interpret-camera-untagged = Untagged camera
interpret-signal-camera-raw = Camera RAW: { $adapter } · { $width }x{ $height } · { $bits }-bit · CFA { $cfa } · compression { $compression } · { $camera } · ColorMatrix={ $matrix } · AsShotNeutral={ $neutral }
interpret-signal-range-auto = { $detected } (auto/detected)
interpret-signal-range-full = Full (user override; detected { $detected })
interpret-signal-range-limited = Limited (user override; detected { $detected })
interpret-signal-no-metadata = Range: { $range } · Primaries/Transfer/Matrix: unavailable
interpret-signal-metadata = Range: { $range } · Primaries: { $primaries } · Transfer: { $transfer } · Matrix: { $matrix }
interpret-evidence-metadata-hint = { $scope } { $authority } metadata { $key }={ $value } → { $space }
interpret-evidence-openexr = OpenEXR file chromaticities → { $space }
interpret-evidence-openexr-default = OpenEXR default primaries → { $space }
interpret-evidence-openexr-unknown = OpenEXR file chromaticities do not match a supported color space
interpret-evidence-exact-cicp = Exact CICP { $tags } → { $space }
interpret-evidence-partial-cicp = Partial CICP { $tags } → { $space }
interpret-evidence-unsupported-cicp = Unsupported CICP { $tags }
interpret-evidence-icc = ICC { $profile } → { $space }
interpret-unnamed = Unnamed
interpret-unmapped = Unmapped
interpret-warning-conflicting-hints = Conflicting metadata hints
interpret-warning-hint-overrides-cicp = Metadata hint overrides conflicting CICP tags
interpret-warning-descriptive-hint = Inferred from descriptive metadata only
interpret-warning-lower-priority-hints = Conflicting lower-priority hints ignored
interpret-warning-partial-cicp = Partial CICP tags only
interpret-warning-missing-cicp = Missing CICP tags
interpret-warning-unsupported-cicp = Unsupported or conflicting CICP tags
interpret-warning-icc-unmapped = ICC profile could not be mapped
interpret-warning-icc-cicp-mismatch = ICC and CICP conflict
interpret-more-items = { $count ->
    [one] { $count } more item
   *[other] { $count } more items
}
interpret-entry-separator = ;{ " " }
audio-mapping-standard-unavailable = Standard mapping unavailable: { $error }; playback and export will not guess
audio-mapping-source-unproven = Exact source layout cannot be proven from current dependencies; playback and export will not guess
audio-mapping-layout-mismatch = Explicit matrix requires { $required }, but current dependencies provide { $observed }; playback and export reject mismatched signals
audio-mapping-explicit-source-unproven = Explicit matrix retained, but the source layout cannot be proven; execution remains fail-closed
audio-mapping-mode-standard = Standard (automatic)
audio-mapping-mode-explicit = Custom (explicit matrix)
audio-mapping-standard-option = Standard (automatic; fail-closed at execution)
audio-mapping-snapshot-option = Custom: snapshot the current standard matrix
audio-mapping-blank-option = Custom: empty matrix
audio-mapping-channel-row = Channel mapping
audio-mapping-layout-row = Signal layout
audio-mapping-unknown-source = Unknown → { $destination }
audio-mapping-diagnostic-row = Mapping diagnostics
audio-mapping-add-to = Add to { $destination }
audio-mapping-choose-source = Choose source channel…
mixer-title = Audio Mixer
mixer-create-bus = New bus
mixer-routing-graph = Routing Graph
mixer-track = Track
mixer-bus = Bus
mixer-program-output = Output
mixer-mute = Mute
mixer-solo = Solo
mixer-level = Level
mixer-input-trim = Input Trim
mixer-fader = Fader
mixer-fader-curve = Fader Curve
mixer-automation-keyframes = Automated · { $count } keyframes
mixer-read-only = Read Only
mixer-incoming-routes = Incoming Routes
mixer-route-count = { $count } routes
mixer-name = Name
mixer-bus-name = Bus name
mixer-add-route = Add Route
mixer-choose-route = Choose tap and destination…
mixer-remove-bus = Remove Bus
mixer-remove-bus-routes = Remove Bus and { $count } routes
mixer-remove-blocked = Removal Blocked
mixer-enabled = Enabled
mixer-pass-signal = Pass signal
mixer-level-curve = Level Curve
mixer-controls = Controls
mixer-remove-route = Remove Route
mixer-remove-route-tooltip = Remove this Route or Send
mixer-rewire = Rewire
mixer-choose-new-route = Choose new tap and destination…
mixer-meter-not-running = Not running
mixer-meter-invalid = { " " }· Non-finite { $count }
audio-rack-install-clap = Install CLAP plugin…
clap-port-preset-default = Insert with automatic port layout
clap-port-preset-open = Choose port preset…
clap-port-preset-title = Audio ports · { $plugin }
clap-port-preset-loading = Reading the plugin’s port presets…
clap-port-preset-unavailable = The plugin’s port presets could not be read.
clap-port-preset-empty = This plugin offers no port presets for the current layout.
clap-port-preset-select = Select a port preset to insert
clap-port-preset-unnamed = Unnamed preset
audio-rack-install-vst3-bundle = Install VST3 bundle…
audio-rack-install-vst3-file = Install VST3 plugin file…
audio-rack-scope-row = Scope
audio-rack-add-row = Add
audio-rack-add-processor = Add processor…
audio-rack-scope-input-curve = Scope Input Curve
audio-rack-bypass = Bypass
audio-rack-plugin-binding = Plugin Binding
audio-rack-rebind-installed = Rebind installed version
audio-rack-nonnumeric-parameter = This parameter has no numeric editing contract
audio-rack-parameter-curve = { $name } Curve
audio-rack-move-up = Up
audio-rack-move-up-tooltip = Move processor up
audio-rack-move-down = Down
audio-rack-move-down-tooltip = Move processor down
audio-rack-remove = Remove
audio-rack-remove-tooltip = Remove processor

interpret-evidence-h264-range = H.264 sequence range: { $range } ({ $source })
interpret-evidence-codec-range = { $codec } standard sample range: { $range }
interpret-evidence-range-convention = { $codec }: { $rule }
interpret-range-sd-dv = SD DV BT.601 coefficients and video levels (format convention)
interpret-range-dnx-clv = Per-picture VC-3 CLV levels; out-of-band needs interpretation
interpret-range-legacy-assumption = Assumed video levels for untagged legacy SDR; override if incorrect
interpret-range-auto-dv = Auto (Video, SD DV convention)
interpret-range-auto-dnx = Auto (per-picture VC-3 CLV)
interpret-range-auto-assumed = Auto (assumed Video; source untagged)
asset-thumbnail-alternate = First-frame preview
interpret-range-codec-default = Annex E default; no color-space inference
interpret-range-coded = encoded video_full_range_flag

# Preferences dialog
preferences-appearance = Appearance
preferences-workspace = Workspace
preferences-project = Project
preferences-preview = Preview
preferences-audio = Audio
preferences-export-draft = Export draft
preferences-diagnostics = Diagnostics
preferences-runtime = Runtime
preferences-monitor-output = Monitor output
preferences-icc-calibration = ICC device calibration
preferences-structured-diagnostics = Display diagnostics
preferences-waiting-display = Waiting for monitor and surface details
preferences-device-label = Output device
preferences-monitor-label = Monitor target
preferences-hdr-label = HDR policy
preferences-profile-label = Profile
preferences-intent-label = Rendering intent
preferences-theme-label = Theme
preferences-waveform-label = Waveform
preferences-canvas-label = Canvas background
preferences-close = Close
preferences-select-icc = Choose ICC…
preferences-waveform-rectified = Rectified
preferences-waveform-full = Full
preferences-canvas-checkerboard = Checkerboard
preferences-canvas-black = Black
preferences-reset = Reset
preferences-disable = Disable
preferences-search = Search commands or shortcuts…
preferences-unbound = Unbound
preferences-capture = Press shortcut
preferences-replace = Replace
preferences-cancel = Cancel
preferences-status-disabled = Disabled
preferences-status-conflict = Conflict
preferences-status-custom = Custom
preferences-tab-general = General
preferences-tab-media = Audio
preferences-tab-display = Display
preferences-tab-shortcuts = Shortcuts
preferences-tab-developer = Developer
preferences-category-file = File
preferences-category-edit = Edit
preferences-category-view = View
preferences-category-window = Window
preferences-category-workspace = Workspace
preferences-category-timeline = Timeline
preferences-category-playback = Playback
preferences-category-extensions = Extensions
preferences-category-help = Help
preferences-system = Follow system
preferences-dark = Dark
preferences-light = Light
preferences-enabled = Enabled
preferences-disabled = Disabled
preferences-no-project = No project open
preferences-no-sequence = No active sequence
preferences-not-selected = Not selected
preferences-tracing = Tracing enabled
preferences-range-entire = Entire sequence
preferences-range-in-out = Sequence In/Out
preferences-range-work = Work area
preferences-shared = Shared
preferences-prefer-exclusive = Prefer exclusive, allow shared fallback
preferences-require-exclusive = Require exclusive
preferences-system-default = System default
preferences-device-unavailable = Selected device unavailable
preferences-device-loading = Checking selected device…
preferences-device-failed = Cannot check selected device
preferences-follow-program = Follow Program Output
preferences-calibration-disabled = Disabled
preferences-os-default = OS default
preferences-perceptual = Perceptual
preferences-relative = Relative
preferences-saturation = Saturation
preferences-absolute = Absolute
preferences-follow-output = Follow output
preferences-refresh-devices = Refresh devices
preferences-audio-monitoring-layout = Monitoring layout (after restart)
preferences-monitoring-5-1-side = 5.1 surround (side)
preferences-monitoring-5-1-back = 5.1 surround (rear)
preferences-monitoring-7-1 = 7.1 surround
preferences-discover-devices = Discovering output devices…
preferences-theme = Theme: { $value }
preferences-waveform = Waveform: { $value }
preferences-canvas = Canvas background: { $value }
preferences-current-workspace = Current workspace: { $value }
preferences-current-project = Project: { $value }
preferences-current-sequence = Sequence: { $value }
preferences-auto-proxy = Automatic proxies: { $value }
preferences-clock = Clock: { $value }
preferences-sample-rate = Sample rate: { $value }
preferences-range = Range: { $value }
preferences-output = Output: { $value }
preferences-runtime-diagnostics = Runtime diagnostics: { $value }
preferences-log-filter = Log filter: { $value }
preferences-workers = Background workers: { $value }
preferences-engine = Color engine: { $value }
preferences-confirm-binding = Confirm binding: { $binding }
preferences-binding-conflict = Used by { $owner } ({ $binding })
preferences-system-default-device = System default — { $name }
preferences-monitor-unavailable = Unavailable · { $display } / { $view }
preferences-current-profile = Current file · { $value }
preferences-default-shared = Follow system default · Shared
preferences-default-prefer-exclusive = Follow system default · Prefer exclusive, allow shared fallback
preferences-default-require-exclusive = Follow system default · Require exclusive
preferences-device-discovery-failed = Device discovery failed: { $detail }
preferences-device-no-identity = { $name } (identity unavailable)
preferences-display-status = Status: { $status } · Monitor: { $display } · Platform: { $platform }
preferences-display-output = Output: { $requested } → { $resolved } · Viewer: { $viewer }
preferences-warnings = Warnings
preferences-blockers = Blockers
command-app-quit = Quit
command-edit-ripple_delete_selection = Ripple Delete Selection
command-timeline-split_at_playhead = Split at Playhead
timeline-tool-select = Selection Tool (V)
timeline-tool-blade = Blade Tool (B)
timeline-tool-roll = Rolling Edit Tool (R)
timeline-tool-slip = Slip Tool (Y)
timeline-tool-slide = Slide Tool (U)
timeline-tool-snapping = Snapping (S)
timeline-menu-create-title = Add Title at Playhead
timeline-menu-new-track = New
timeline-menu-video-track = Video Track
timeline-menu-audio-track = Audio Track
timeline-menu-add-cross-dissolve = Add Cross Dissolve
timeline-menu-open-nested-sequence = Open Nested Sequence
command-timeline-mark_in = Mark In
command-timeline-mark_out = Mark Out
command-timeline-link_selection = Link Clips
command-timeline-unlink_selection = Unlink Clips
command-timeline-enable_selection = Enable Selected Clips
command-timeline-disable_selection = Disable Selected Clips
command-timeline-trim_in_to_playhead = Trim In to Playhead
command-timeline-trim_out_to_playhead = Trim Out to Playhead
command-timeline-roll_cut_to_playhead = Roll Cut to Playhead
command-timeline-slip_source_earlier = Slip Source One Frame Earlier
command-timeline-slip_source_later = Slip Source One Frame Later
command-timeline-slide_earlier = Slide Selection One Frame Earlier
command-timeline-slide_later = Slide Selection One Frame Later
command-timeline-clear_in_out = Clear In and Out
command-timeline-lift_range = Lift Range
command-timeline-extract_range = Extract Range
command-viewer-cycle_zoom = Cycle Viewer Zoom
command-transport-go_to_start = Go to Start
command-transport-shuttle_reverse = Shuttle Reverse
command-transport-shuttle_stop = Stop Shuttle
command-transport-shuttle_forward = Shuttle Forward
command-transport-go_to_end = Go to End
command-transport-step_back = Step Back
command-transport-step_forward = Step Forward
command-panel-assets = Assets Panel
command-panel-viewer = Viewer Panel
command-panel-timeline = Timeline Panel
command-panel-inspector = Inspector Panel
command-panel-effects = Effects Panel
command-panel-node_graph = Node Graph Panel
command-panel-export = Export Panel
mask-section = Power Windows
mask-add = Add
mask-add-shape = Add mask…
mask-shape-rectangle = Rectangle
mask-shape-ellipse = Ellipse
mask-shape-path = Path
mask-shape-bezier = Bézier
mask-controls = Controls
mask-enabled = Enabled
mask-move-up = Up
mask-move-up-tooltip = Move mask up
mask-move-down = Down
mask-move-down-tooltip = Move mask down
mask-remove = Remove
mask-remove-tooltip = Remove mask
mask-lock = Lock
mask-lock-editing = Lock editing
mask-shape = Shape
mask-shape-animation = Shape animation
mask-keyframes = Keyframes
mask-insert-point-hint = Alt-click a curve to insert a control point
mask-track-object-forward = Object · Forward
mask-track-object-backward = Object · Backward
mask-track-object-both = Object · Both directions
mask-track-planar-forward = Plane · Forward
mask-track-planar-backward = Plane · Backward
mask-track-planar-both = Plane · Both directions
mask-tracking = Tracking
mask-select-tracking = Choose model and direction…
mask-tracking-status = Tracking status
mask-tracking-controls = Tracking controls
mask-cancel = Cancel
mask-recompute = Recompute
mask-status-generated = Generated · Ready to recompute
mask-status-untracked = Not tracked
mask-status-queued = Queued
mask-status-analyzing = Analyzing { $completed }/{ $total }
mask-status-canceling = Canceling
mask-status-canceled = Canceled
mask-status-completed = Complete · Ready to recompute
mask-status-cache-hit = Cached result applied
mask-status-stale = Result is stale
mask-status-stale-detail = Stale · { $detail }
mask-status-failed = Failed
mask-status-failed-detail = Failed · { $detail }
inspector-title = Inspector
inspector-selected-clip = Selected clip
inspector-no-clip-selected = No clip selected
inspector-clip-style = Clip Style
inspector-enabled = Enabled
inspector-clip-enabled = Enable clip
inspector-animation-editor = Animation curves
inspector-audio-routing = Source and channels
inspector-audio-fades = Fades
inspector-audio-automation = Automation
inspector-opacity = Opacity
inspector-color = Color
inspector-basic-title = Basic Title
inspector-transform = Transform
inspector-layer = Layer
inspector-position = Position
inspector-scale = Scale
inspector-anchor = Anchor
inspector-keyframe-static = Enable animation at the current frame
inspector-keyframe-animated = Add keyframe at the current frame
inspector-keyframe-current = Remove current keyframes
inspector-scale-link = Link scale axes
inspector-scale-unlink = Unlink scale axes
inspector-position-x = Position X (px)
inspector-position-y = Position Y (px)
inspector-scale-x = Scale X (%)
inspector-scale-y = Scale Y (%)
inspector-anchor-x = Anchor X (px)
inspector-anchor-y = Anchor Y (px)
inspector-rotation = Rotation
inspector-timing = Timing
inspector-in-point = In
inspector-out-point = Out
inspector-speed = Speed (%)
inspector-source-time = Source time
inspector-hold = Hold
inspector-resume-speed = Resume speed (%)
inspector-place-playhead-in-clip = Place the playhead inside the clip first
inspector-update-hold-frame = Update to playhead frame
inspector-create-hold-frame = Freeze at playhead
inspector-freeze-frame = Freeze frame
inspector-audio-component = Audio Component
inspector-audio-component-numbered = Audio Component { $number }
inspector-audio-in-mix = Include in mix
inspector-audio-volume = Volume (dB)
inspector-audio-pan = Pan / Balance
inspector-audio-volume-curve = Volume curve
inspector-audio-pan-curve = Pan curve
inspector-audio-logical-source = Logical source
inspector-audio-reprobe-file = Reprobe current file…
inspector-audio-stream-binding = Asset stream binding
inspector-audio-fade-in = Fade in (s)
inspector-audio-fade-in-curve = Fade in curve
inspector-audio-fade-out = Fade out (s)
inspector-audio-fade-out-curve = Fade out curve
inspector-audio-fade-constant-gain = Constant Gain
inspector-audio-fade-equal-power = Equal Power
inspector-grade-graph = Grade Graph
inspector-grade-clip = Clip
inspector-grade-create = Create Clip Grade
inspector-grade-group = Group
inspector-grade-pre-post = Group Pre/Post
inspector-grade-identity = Identity
inspector-grade-timeline = Timeline
inspector-grade-version-nodes = Version / Nodes
inspector-grade-summary = { $version } · { $versions } versions · { $nodes } nodes
inspector-grade-add-node = Add Node
inspector-grade-add-node-placeholder = Add grade node…
effect-image-inputs-title = Image inputs
effect-image-inputs-edit = Edit connections
effect-image-inputs-port = Input
effect-image-inputs-source = Source
effect-image-inputs-upstream = Image entering this effect
effect-image-inputs-required = { $port } (required)
effect-image-inputs-disconnected = Disconnected
effect-image-inputs-incomplete = Connect every required input to apply.
effect-image-inputs-stale = The effect or its connections changed. Reopen Image inputs.
inspector-effect-controls = Controls
inspector-effect-move-up = Up
inspector-effect-move-up-tooltip = Move effect up
inspector-effect-move-down = Down
inspector-effect-move-down-tooltip = Move effect down
inspector-effect-remove = Remove
inspector-effect-remove-tooltip = Remove effect
inspector-effect-group-expand = Expand { $name }
inspector-effect-group-collapse = Collapse { $name }
inspector-effect-curve = { $name } curve
inspector-animation = Animation
inspector-curve = Curve
inspector-curve-scale-x = Scale X (ratio)
inspector-curve-scale-y = Scale Y (ratio)
node-graph-title = Node Graph
node-graph-select-clip = Select a clip to inspect its render chain
node-graph-source = Source
node-graph-output = Output
node-graph-composite = Composite
node-graph-adjustment = Adjustment
node-graph-nested-sequence = Nested Sequence
node-graph-solid-color = Solid Color
node-graph-media-clip = Media Clip
node-graph-clip-effects = { $clip } / { $count } effects
export-no-sequence = No sequence
export-hdr-select-sequence = Select a sequence to configure Dynamic HDR delivery
export-anc-select-sequence = Select a sequence before attaching an ANC frame range
export-status-select-sequence = Open or select a sequence before exporting
export-status-no-presets = No export presets available
export-status-incompatible = Incompatible delivery settings: { $error }
export-prores-alpha-unavailable = ProRes 4444 encoding is unavailable here. Choose 16-bit PNG for transparency.
export-prores-opaque-unavailable = ProRes 4444 encoding is unavailable here. Try ProRes 422 HQ.
export-status-anc-failed = ANC preflight failed: { $error }
export-status-error = Error: { $error }
export-status-select-output = Choose an output path to add this job to the queue
export-status-ready = Ready
export-hdr-omit = Omit Dynamic HDR
export-hdr-preserve = Preserve { $family } byte for byte
export-hdr-remake = Remake: { $program }
export-hdr-missing-program = Remake: missing Program
export-hdr-omit-readiness = Dynamic metadata is explicitly omitted; the sequence delivery policy controls static HDR independently
export-hdr-preserve-readiness = Only a complete source-file copy with byte-for-byte preservation and a new probe of { $family } is allowed; edits, remuxing, and rendering do not fall back
export-hdr-remake-readiness = { $standard } / { $shots } shots; requires qualified, authorized generation, independent verification, and human HDR/SDR QC adapters
export-hdr-missing-readiness = The referenced Dynamic HDR Program is missing; delivery is blocked
export-hdr-preserve-st2094 = Preserve ST 2094-40 App #4 byte for byte
export-hdr-preserve-dolby = Preserve Dolby Vision metadata byte for byte
export-hdr-open-sequence = { $readiness }; open this sequence to change its delivery intent
export-job-pending = Pending
export-job-rendering-progress = Rendering { $completed }/{ $total }
export-job-cancelling = Cancelling
export-job-completed = Completed
export-job-failed = Failed: { $detail }
export-job-cancelled = Cancelled
export-job-preparing = Preparing
export-job-rendering = Rendering
export-job-encoding = Encoding
export-job-packaging = Packaging
export-job-validating = Validating
export-job-publishing = Publishing
export-preset-modified = (modified)
export-image-sequence-directory = Image sequence directory
export-no-video = No video
export-follow-sequence-output = Follow sequence Program Output
export-legal-rgb-range = Clamp to legal RGB signal range
export-no-audio-image-sequence = No audio (image sequence)
export-delivery-title = Delivery title
export-issuer = Issuer
export-creator-system = Creating system
export-language = RFC 5646 language
export-browse = Browse…
export-open-details = Settings…
export-settings-title = Export settings
export-av = Video & audio
export-delivery = Delivery
export-location = Output location
export-queue-heading = Queue · { $count }
export-queue-title = Export queue
export-queue-progress = Queue · { $percent }%
export-new-job = Add another…
export-technical = Diagnostics
export-failed-short = Failed
export-preset-match = HEVC Main 10 · Match sequence
export-preset-vertical = TikTok · Vertical 9∶16
export-preset-proxy = H.264 · 720p proxy
export-preset-stems = WAV · 24-bit stems
export-preset-sequence = { $format } sequence
export-job-details = Job details
details-done = Done
details-close = Close
mixer-routing-details = Details
mixer-route-heading = Route · { $destination }
export-output-path = Output path
export-add-to-queue = Add to queue
export-replace-existing-once = File already exists. Replace this time
export-import-anc = Import ANC / captions…
export-remove = Remove
export-anc-none = No ANC / broadcast captions selected
export-import-pse = Import PSE configuration…
export-pse-none = No independent regulatory analyzer selected
export-clear-finished = Clear finished
export-no-exportable-sequence = No exportable sequence
export-format = Format
export-container = Container
export-video-codec = Video codec
export-resolution = Resolution
export-frame-rate = Frame rate
export-width = Width
export-height = Height
export-video-signal = Video signal
export-bit-depth = Bit depth
export-range = Range
export-chroma = Chroma sampling
export-color-output = Color output
export-processing-mode = Processing mode
export-target-space = Target space
export-encoding-parameters = Encoding parameters
export-max-bitrate = Max bitrate (kbps)
export-closed-gop = Closed GOP
export-scene-cut-keyframes = Insert keyframes at scene cuts
export-keyframe-interval = Keyframe interval (seconds)
export-max-b-frames = Maximum consecutive B frames
export-scene-cut = Scene cut
export-lookahead-frames = Lookahead frames
export-palette-dither = Enable palette dithering
export-palette-colors = Palette colors
export-dither = Dither
export-controls = Controls
export-fixed-profile = Determined by the qualified fixed profile
export-audio = Audio
export-codec = Codec
export-audio-bitrate = Bitrate (kbps)
export-sample-depth = Sample depth
export-queue = Queue
export-jobs = Jobs
export-no-jobs = No queued jobs
export-queued-jobs = { $count } queued { $count ->
    [one] job
   *[other] jobs
}
export-preset = Preset
export-details = Details
export-delivery-metadata = Delivery metadata
export-title = Title
export-creator = Creator
export-language-short = Language
export-broadcast-anc = Broadcast ANC
export-select = Select
export-source = Source
export-frame-range = Frame range
export-frame-rate-packets = Frame rate / packets
export-qualification = Qualification
export-regulatory-pse = Regulatory PSE
export-analyzer = Analyzer
export-status = Status
export-dynamic-hdr-delivery = Dynamic HDR delivery
export-intent = Intent
export-hdr-program-count = { $count } analyzed { $count ->
    [one] Program
   *[other] Programs
}
export-qualification-status = Qualification status
export-input = Input
export-sequence = Sequence
export-summary = Summary
export-output = Output
export-path = Path
export-cancel = Cancel
export-retry = Retry
export-retry-as = Retry to new location…
export-reveal = Reveal deliverable
export-job = Job
export-anc-frame-range = 0…{ $last } · { $count } frames · source start { $start }
export-anc-cadence = { $rate } fps · { $packets } packets
export-anc-source-scc = SCC V1.0 · 608 Field 1
export-anc-source-cdp = Raw CDP · ST334-2:2015
export-anc-caption-readiness = { $format } · importer v{ $version } · 608 channel bitmap { $channels } · 708 services { $services }. Transport checks passed; publish after reading the delivered file back. Caption display and SDI hardware are not qualified.
export-anc-structure-readiness = ST436 structure and export range verified; publish after reading the delivered file back. SDI hardware is not qualified.
export-anc-guidance = AS-11: ANC JSON, SCC V1.0 (29.97→59.94 / Field 1), or raw CDP; up to 8 MiB / 100000 caption frames on VANC line 20. Align to the sequence start timecode and export range.
export-pse-configured = Configuration frozen; verify analyzer identity on queueing and rescan the delivered file before determining the regulatory result
export-pse-guidance = Import a JSON configuration for the provider and broadcast QC profile
export-sequence-summary = Timeline render (V{ $video } / A{ $audio })
export-follow-sequence = Follow sequence
export-custom-resolution = Custom
export-no-audio = No audio
export-image-png8 = PNG 8-bit (lossless)
export-image-png16 = PNG 16-bit (lossless)
export-image-exr-half = OpenEXR Half (ZIP16)
export-image-exr-float = OpenEXR Float32 (ZIP16)
export-image-dpx16 = DPX 16-bit RGB
export-image-tiff16 = TIFF 16-bit (Deflate)
export-image-tiff-float = TIFF Float32 (lossless)
export-alpha-flatten-black = Composite over black
export-alpha-preserve = Preserve straight alpha
export-color-follow-sequence = Follow sequence Program Output
export-color-rendering-view = Project engine Rendering View
export-color-colorimetric = Direct colorimetric transform
export-range-in-out = Sequence In/Out
export-range-entire = Entire sequence
export-range-work-area = Work area
export-directory-package = directory package
export-op1a-mxf-file = OP1a MXF file
export-summary-professional = { $resolution } / { $profile } / { $essence } / { $frame_rate } / PCM 24-bit 48 kHz stereo / { $layout } / .{ $extension }
export-summary-audio-stems = Program Output stems / PCM 24-bit WAV / one file per output
export-summary-image-sequence = { $resolution } / { $format } / { $color } / { $alpha } / { $frame_rate } / .{ $extension } directory
export-summary-media = { $resolution } / { $codec } / { $bitrate } / { $color } / { $bit_depth } / { $range } / { $chroma } / { $alpha } / { $audio } / .{ $extension }
export-fixed-profile-class = Fixed Profile/Class representation
export-on = on
export-off = off
export-gif-rate-control = { $colors } colors / dither { $dither }
export-rate-control-max = CRF { $crf } / max { $max } kbps
export-rate-control = CRF { $crf }

# Export diagnostic summaries retain provider codes as values.
export-diagnostic-none = None
export-diagnostic-pass = Passed
export-diagnostic-warn = Warning
export-diagnostic-fail = Failed
export-diagnostic-complete = Complete
export-diagnostic-incomplete = Incomplete
export-color-checks = Color checks · { $verdict }
export-color-frames = Frames checked · { $frames }
export-color-source-warning = Review source color metadata
export-color-dynamic-hdr = HDR10+ and Dolby Vision metadata omitted
export-color-policy = Check source color settings
export-color-composite = Check compositing and output color settings
export-color-gpu-transfer = GPU processing used data transfers
export-color-gpu-blocked = Some GPU color stages were unavailable
export-color-gpu-fallback = Some frames used CPU processing
export-broadcast-qc-summary = Broadcast QC: { $profile }@{ $edition } / { $verdict } / { $frames } frames ({ $coverage }) / findings { $findings }, retained { $retained }, overflow { $overflow } / obligations { $obligations } / { $complete }


# Runtime status bar and retained notification history
status-ready = Ready
status-audio-execution-unavailable = Audio unavailable
status-audio-device-unavailable = Audio device unavailable
status-audio-recovering = Recovering audio
status-audio-render-blocked = Audio playback blocked
status-history-title = Recent notifications · ↑/↓ · PgUp/PgDn · Home/End · Esc
status-history-empty = No notifications
status-history-accessibility = Recent notifications. Current status: { $status }
status-export-pending = Export queued ({ $count })
status-export-frames = Exporting frame { $completed }/{ $total } ({ $count } queued)
status-export-phase = Export: { $phase } ({ $count } queued)
status-export-cancelling = Cancelling export ({ $count } queued)
status-export-active = Export in progress

# Runtime status messages
status-saving = Saving project…
status-open-preparing = Opening and validating project…
status-open-cancel-closing = Cancelling project open and safely closing project…
status-open-failed = Could not open project: { $reason }
status-opened = Project opened
status-save-as-failed = Could not start Save As: { $reason }
status-save-as-started = Saving project as { $path }…
status-create-project-failed = Could not create project: { $reason }
status-created-project = Project created: { $path }
status-recovery-failed = Could not recover autosave: { $reason }
status-recovered = Recovered autosave: { $path }
status-import-failed = Import failed: { $reason }
status-relink-failed = Could not relink asset: { $reason }
status-relink-analyzing = Analyzing relinked media…
status-relink-waiting = Relink waiting for resources
status-audio-probe-failed = Could not probe audio components: { $reason }
status-audio-probe-started = Refreshing available audio streams…
status-audio-rebind-failed = Could not rebind audio component: { $reason }
status-audio-rebind-started = Validating audio component binding…
status-rename-asset-failed = Could not rename asset: { $reason }
status-renamed-asset = Asset renamed: { $name }
status-interpret-failed = Could not interpret asset: { $reason }
status-interpreted = Asset interpretation updated: { $asset_name }
status-rename-folder-failed = Could not rename folder: { $reason }
status-renamed-folder = Folder renamed: { $name }
status-proxy-mode-failed = Could not set proxy mode: { $reason }
status-proxy-enable-failed = Could not enable proxy: { $reason }
status-proxy-enabled = Proxy mode enabled: { $name }
status-proxy-disabled = Proxy mode disabled: { $name }
status-remove-assets-failed = Could not remove library selection: { $reason }
status-removed-asset = Asset removed from library: { $name }
status-removed-folder = Folder deleted: { $name }
status-removed-selection = Removed { $assets } assets and deleted { $folders } folders
status-move-assets-failed = Could not move library selection: { $reason }
status-moved-asset = Asset moved: { $name } → { $target_name }
status-moved-folder = Folder moved: { $name } → { $target_name }
status-moved-selection = Moved { $assets } assets and { $folders } folders → { $target_name }
status-cross-dissolve-created = Cross dissolve created
status-cross-dissolve-failed = Could not create cross dissolve: { $error }
status-transition-update-failed = Could not update video transition: { $error }
status-transition-created = Video transition created
status-transition-create-failed = Could not create video transition: { $error }
status-preview-resolution = Preview resolution: { $scale }
status-asset-prepare-failed = Could not prepare asset: { $reason }
status-drag-ready = Ready to drag { $name } (drop onto { $lane })
status-clap-installed = CLAP processors installed: { $count }
status-vst3-installed = VST3 processors installed: { $count }
status-title-created = Basic title created
status-export-failed = Export failed: { $reason }
status-export-blocked = Cannot start export: { $reason }
export-admission-output-exists = The destination already exists: { $path }. Choose a new path, or explicitly authorize replacement for a new export.
export-admission-output-busy = Another export is using { $path }. Choose a different destination or wait for it to finish.
export-admission-output-invalid = Invalid export destination: { $path }.
export-admission-capacity = The export queue has reached its { $capacity }-job capacity.
export-admission-retry-unavailable = The original input for job { $job } is no longer available for retry.
export-admission-queue-shutdown = The export queue is closing.
export-admission-generation-exhausted = The export queue cannot allocate a new attempt.
export-admission-invalid-delivery = Incompatible delivery settings: { $detail }
export-admission-worker-unavailable = The export worker is unavailable: { $detail }
export-admission-pse-not-run = Regulatory PSE analysis could not start: { $detail }
status-export-queued = Added to export queue
status-export-complete = Export completed: { $path }
status-export-canceled = Export canceled
status-relinked = Asset relinked: { $name } → { $path }
status-audio-streams-refreshed = Audio streams refreshed: { $name }
status-audio-rebound = Audio component of { $name } mapped to stream #{ $stream }
status-proxy-failed = Proxy generation failed: { $detail }
status-proxy-switch-failed = Could not switch proxy mode: { $error }
status-proxy-binding-failed = Proxy mode changed, but playback binding failed: { $error }
status-native-audio-unavailable = Native audio host unavailable; saved plugins could not be restored
status-native-audio-restore-failed = Could not start audio plug-in discovery: { $error }
status-audio-restored-partial = Audio plug-in discovery found { $available } available libraries and { $failed } failures
status-audio-restored = Audio plug-in libraries available: { $count }
status-openfx-scanning = Scanning the selected OpenFX effects…
status-openfx-restore-failed = Could not start OpenFX restore: { $error }
status-openfx-restore-queue-failed = Could not queue OpenFX restore
status-openfx-installed = OpenFX effects installed: { $installed }
status-openfx-installed-partial = Installed { $installed } OpenFX effects; { $unsupported } plugins do not support the selected type or current host contract
status-openfx-install-failed = OpenFX installation failed: { $reason }
status-openfx-restored-partial = OpenFX restored: { $available } filters available, { $failed } failed; select installation files to retry
status-openfx-restored = OpenFX effects restored: { $count }
status-openfx-scan-failed = OpenFX scan stopped unexpectedly; select the plugin again
status-audio-prepare-failed = Could not prepare audio processing: { $error }
status-persistence-failed = Could not finish project persistence: { $error }
status-closing = Finishing save and safely closing project…
status-close-failed = Could not close project: { $reason }
status-close-save-canceled = Close after save canceled: { $reason }
status-saved = Project saved
status-saved-cleanup-failed = Project saved; recovery cleanup failed: { $reason }
status-autosaved-cleanup-failed = Autosave completed; recovery cleanup failed: { $reason }
status-save-failed = Could not save project: { $error }
status-autosave-failed = Autosave failed: { $error }
status-autosave-start-failed = Could not start autosave: { $error }
status-packaging = Packaging project…
status-package-canceling = Canceling project packaging…
status-packaged = Project packaged: { $path }
status-package-canceled = Project packaging canceled
status-package-failed = Project packaging failed: { $reason }
status-package-worker-failed = Project packaging worker stopped unexpectedly
status-package-copying = Copying project resources… { $percent }%
status-package-validating = Validating project resources… { $percent }%
status-package-writing = Writing project snapshot…
status-package-publishing = Publishing project package…
status-package-analyzing = Analyzing project dependencies…
status-drop-probing = Probing media dropped onto track…
status-drop-placed = File imported into library and placed on track
status-placement-failed = Could not place asset: { $error }
status-asset-placed = Asset added to timeline
status-history-retired = Edit committed without undo history; earlier history was cleared to avoid crossing an unrecorded edit
status-folder-created = Folder created: { $name }
status-asset-created = Asset created: { $name }
status-adjustment-created = Adjustment layer created: { $name }
status-solid-created = Solid color layer created: { $name }
status-precomposed = Nested sequence created: “{ $name }”
status-clips-linked = Selected clips linked
status-clips-unlinked = Selected clips unlinked
status-cross-dissolve-shortened = Cross dissolve shortened to available source handles
status-transition-shortened = Video transition shortened to available source handles
status-tracking-failed = Tracking failed: { $detail }
status-tracking-cached = Tracking cache applied
status-tracking-complete = Tracking completed
status-plugin-preferences-failed = Plugin installed; restart recovery information could not be saved: { $error }
status-reference-release-failed = Project closed; reference output device release could not be confirmed: { $reason }
status-shell-action-failed = UI action failed: { $err }
status-gallery-no-viewer = No project Viewer available to capture
status-gallery-captured = Gallery still captured
status-gallery-capture-failed = Could not capture gallery still: { $error }
status-gallery-preparing = Preparing exact gallery still…
status-workspace-save-failed = Could not save workspace preference: { $err }
status-startup-action-failed = Startup action failed: { $err }
status-action-failed = Action failed: { $err }
status-recent-save-failed = Could not save recent projects: { $err }
status-shortcut-preference-invalid = Shortcut preference is no longer valid
status-shortcut-key-invalid = Shortcut key is no longer valid
status-preferences-save-failed = Could not save preferences: { $err }
status-preferences-action-failed = Preferences action failed: { $err }
status-asset-browser-action-failed = Asset browser action failed: { $err }
status-close-abandon-failed = Could not abandon failed project close: { $err }
status-close-start-failed = Could not safely close project: { $err }
status-import-started =
    { $count ->
        [one] Importing one media file…
       *[other] Importing { $count } media files…
    }
status-import-canceled = Media import canceled
status-import-progress = Importing media file { $completed }/{ $total }…
status-drop-canceled = File placement canceled
status-drop-failed = File placement failed: { $reason }

status-proxy-generating = Generating proxy in background: { $name }
status-proxy-regenerating = Regenerating outdated proxy in background: { $name }
status-audio-track = audio track
status-video-track = video track
status-import-summary =
    { $imported ->
        [one] Imported one media file
       *[other] Imported { $imported } media files
    }
status-import-summary-proxies =
    { status-import-summary }; { $proxies ->
        [one] generating one proxy in background
       *[other] generating { $proxies } proxies in background
    }
status-import-summary-partial =
    { status-import-summary }; { $failed ->
        [one] one failed
       *[other] { $failed } failed
    }
status-import-summary-proxies-partial =
    { status-import-summary-proxies }; { $failed ->
        [one] one failed
       *[other] { $failed } failed
    }
status-range-lifted = Lift complete: { $removed } clips removed, { $trimmed } trimmed, { $split } split, { $shifted } moved
status-range-extracted = Extract complete: { $removed } clips removed, { $trimmed } trimmed, { $split } split, { $shifted } moved
status-opaque-detail = { $detail }


# Typed core failure projection
error-media-open = Could not open media: { $path } — { $reason }
error-decode-failed = Decode failed (asset { $asset_id }): { $reason }
error-unsupported-format = Unsupported media format: { $format }
error-proxy-generation = Proxy generation failed: { $reason }
error-track-not-found = Track not found: { $track_id }
error-clip-not-found = Clip not found: { $clip_id }
error-time-out-of-range = Time position out of range: { $timecode }
error-track-locked = Track is locked; editing is unavailable: { $track_id }
error-action-not-executed = Action was not executed ({ $action }): { $reason }
error-gpu-init = GPU initialization failed: { $reason }
error-shader-compile = Shader compilation failed ({ $shader_name }): { $reason }
error-texture-upload = Texture upload failed: { $reason }
error-effect-evaluation = Effect graph evaluation failed: { $reason }
error-asset-not-found = Asset not found: { $asset_id }
error-asset-file-missing = Asset file moved or deleted; relink the media: { $path }
error-asset-database = Asset library database error: { $reason }
error-ai-provider = AI provider failed ({ $provider }): { $reason }
error-ai-rate-limit = AI rate limit reached; retry later ({ $provider })
error-workflow-step = Workflow step failed ({ $step_id }): { $reason }
error-workflow-parse = Workflow parsing failed: { $reason }
error-export = Export encoding failed: { $reason }
error-hardware-encoder = Hardware encoder unavailable: { $encoder }
error-source-revision-unavailable = Could not verify media file revision: { $path } — { $reason }
error-source-revision-changed = Media file changed; refresh or relink the source: { $path }
error-media-resource = Media execution resource unavailable ({ $operation }): { $source }
error-media-resource-cleanup = Media execution resource unavailable ({ $operation }): { $source }; cleanup failed: { $cleanup }
error-decode-timeout = Decode timed out (asset { $asset_id }, mode { $access_mode }, frame { $frame }, source { $secs } s, budget { $budget_ms } ms)
error-decode-budget = Decode scan budget exhausted (asset { $asset_id }, mode { $access_mode }, decoded { $decoded_frames } frames, budget { $budget_frames } frames, target PTS { $target_pts })
error-decode-temporal = Decoded frame does not cover requested time (asset { $asset_id }, mode { $access_mode }, requested PTS { $requested_pts }, frame PTS { $selected_pts }, duration { $selected_duration_pts })
error-timeline-time = Invalid exact timeline time: { $reason }
error-io = File I/O failed: { $reason }
error-serialization = Data serialization failed: { $reason }
error-canceled = Operation canceled
error-other = Operation failed: { $reason }
error-timestamp-unknown = not supplied

error-context = { $context }: { $source }

# Product admission and exact-time reasons
reason-no-project-save-as = No project is available for Save As
reason-empty-media-path = Choose a media file; the path is empty
reason-library-disconnected = The project asset library is not connected
reason-proxy-video-only = Proxy mode is available only for video assets
reason-proxy-source-missing = Source media is missing; relink it before enabling proxies
reason-proxy-project-disabled = Proxy workflow is disabled; enable it in Project Settings first
reason-probe-evidence-missing = Media probe information is missing or stale; refresh or relink the asset
reason-probe-duration-missing = A valid media duration could not be established; the clip cannot be placed
reason-time-zero-denominator = Time denominator must not be zero
reason-time-overflow = Time arithmetic exceeds the supported range
reason-time-invalid-base = Invalid frame time base: { $numerator }/{ $denominator }
reason-time-invalid-rate = Invalid frame rate: { $numerator }/{ $denominator }
reason-time-domain-mismatch = Times belong to different domains; an explicit time mapping is required
reason-time-non-invertible = Time mapping is not invertible
reason-time-negative-duration = Time range duration must not be negative
reason-time-non-finite = Time input must be finite

reason-import-folder-missing = The destination asset folder does not exist: { $folder }
reason-import-project-unavailable = Open a project before importing media
reason-import-worker-unavailable = Media import workers are unavailable; restart the application and try again
reason-import-empty-batch = Choose at least one media file
reason-import-batch-capacity = Too many import batches are queued (limit: { $capacity }); wait for an import to finish or cancel one
reason-import-batch-too-large = This import contains { $files } files; select no more than { $capacity } files per batch
reason-import-file-capacity = This import needs { $files } file slots, but only { $available } are available; wait for an import to finish or select fewer files

video-transition-cross-dissolve = Cross Dissolve
inspector-transition-track-locked = The transition's track is locked
inspector-track-locked = The selected clip's track is locked
inspector-audio-asset-unavailable = Component { $identity } (asset unavailable)
inspector-audio-component-missing = Component { $identity } (missing from catalog)
inspector-audio-output-unavailable = Nested output { $identity } (unavailable)
inspector-audio-primary = Primary · { $label }
inspector-audio-stream-rebind = Stream #{ $index } · { $layout } (rebind required)
inspector-audio-stream-rebind-short = Stream #{ $index } (rebind required)
inspector-audio-binding-unavailable = No valid physical mapping
inspector-audio-stream = Stream #{ $index }
inspector-audio-stream-default = Default
inspector-audio-layout-unspecified = Unspecified { $count }ch
inspector-audio-layout-unsupported = Unsupported named layout { $count }ch

# Stable parameter presentation; author keys remain language-neutral.
parameter-mondrian-title-text-label = Text
parameter-mondrian-title-font-family-label = Font family
parameter-mondrian-title-font-weight-label = Font weight
parameter-mondrian-title-font-style-label = Font style
parameter-mondrian-title-font-size-label = Font size
parameter-mondrian-title-fill-label = Fill
parameter-mondrian-title-tracking-label = Tracking
parameter-mondrian-title-line-height-label = Line height
parameter-mondrian-title-horizontal-align-label = Horizontal alignment
parameter-mondrian-title-vertical-align-label = Vertical alignment
parameter-mondrian-mask-feather-label = Feather
parameter-mondrian-mask-opacity-label = Opacity
parameter-mondrian-mask-expansion-label = Expansion
parameter-mondrian-mask-invert-label = Invert
parameter-mondrian-mask-operation-label = Operation
parameter-mondrian-title-option-normal = Regular
parameter-mondrian-title-option-italic = Italic
parameter-mondrian-title-option-oblique = Oblique
parameter-mondrian-title-option-left = Left
parameter-mondrian-title-option-center = Center
parameter-mondrian-title-option-right = Right
parameter-mondrian-title-option-top = Top
parameter-mondrian-title-option-bottom = Bottom
parameter-mondrian-mask-operation-Add-label = Add
parameter-mondrian-mask-operation-Subtract-label = Subtract
parameter-mondrian-mask-operation-Intersect-label = Intersect
parameter-mondrian-mask-operation-Difference-label = Difference
parameter-mondrian-effect-curves-mode-rgb = RGB
parameter-mondrian-effect-curves-mode-yrgb = YRGB
parameter-mondrian-effect-qualifier-mode-hsl = HSL
parameter-builtin-lut-3d-processing-space-unassigned = Unassigned
parameter-builtin-lut-3d-processing-space-scene-linear = Scene linear
parameter-builtin-lut-3d-processing-space-rec709 = Rec. 709
parameter-builtin-lut-3d-processing-space-srgb = sRGB
parameter-builtin-lut-3d-processing-space-rec2020 = Rec. 2020
parameter-builtin-lut-3d-processing-space-display-p3 = Display P3
parameter-builtin-lut-3d-processing-space-rec2100-hlg = Rec. 2100 HLG
parameter-builtin-lut-3d-processing-space-rec2100-pq = Rec. 2100 PQ
parameter-builtin-lut-3d-processing-space-aces-cct = ACEScct
parameter-builtin-lut-3d-processing-space-apple-log-bt2020 = Apple Log / BT.2020
parameter-builtin-lut-3d-processing-space-sony-slog2-sgamut = Sony S-Log2 / S-Gamut
parameter-builtin-lut-3d-processing-space-sony-slog3-sgamut3 = Sony S-Log3 / S-Gamut3
parameter-builtin-lut-3d-processing-space-sony-slog3-sgamut3-cine = Sony S-Log3 / S-Gamut3.Cine
parameter-builtin-lut-3d-processing-space-arri-logc3-wide-gamut3 = ARRI LogC3 / Wide Gamut 3
parameter-builtin-lut-3d-processing-space-arri-logc4-wide-gamut4 = ARRI LogC4 / Wide Gamut 4
parameter-builtin-lut-3d-processing-space-canon-log2-cinema-gamut-d55 = Canon Log 2 / Cinema Gamut D55
parameter-builtin-lut-3d-processing-space-canon-log3-cinema-gamut-d55 = Canon Log 3 / Cinema Gamut D55
parameter-builtin-lut-3d-processing-space-panasonic-vlog-vgamut = Panasonic V-Log / V-Gamut
parameter-builtin-lut-3d-processing-space-red-log3g10-wide-gamut-rgb = RED Log3G10 / Wide Gamut RGB
parameter-builtin-lut-3d-processing-space-blackmagic-film-wide-gamut-gen5 = Blackmagic Film / Wide Gamut Gen 5
parameter-builtin-lut-3d-processing-space-dji-dlog-dgamut = DJI D-Log / D-Gamut
parameter-builtin-lut-3d-processing-space-davinci-intermediate-wide-gamut = DaVinci Intermediate / Wide Gamut
parameter-mondrian-effect-builtin-asc-cdl-offset-label = Offset
parameter-mondrian-effect-builtin-asc-cdl-power-label = Power
parameter-mondrian-effect-builtin-asc-cdl-saturation-label = Saturation
parameter-mondrian-effect-builtin-asc-cdl-slope-label = Slope
parameter-mondrian-effect-builtin-basic-correction-contrast-label = Contrast
parameter-mondrian-effect-builtin-basic-correction-exposure-label = Exposure
parameter-mondrian-effect-builtin-basic-correction-saturation-label = Saturation
parameter-mondrian-effect-builtin-chroma-key-blend-label = Edge blend
parameter-mondrian-effect-builtin-chroma-key-invert-label = Keep key color
parameter-mondrian-effect-builtin-chroma-key-key-color-label = Key color
parameter-mondrian-effect-builtin-chroma-key-similarity-label = Similarity
parameter-mondrian-effect-builtin-chromatic-aberration-amount-label = Chromatic aberration amount
parameter-mondrian-effect-builtin-color-wheel-gain-label = Gain
parameter-mondrian-effect-builtin-color-wheel-gamma-label = Gamma
parameter-mondrian-effect-builtin-color-wheel-lift-label = Lift
parameter-mondrian-effect-builtin-color-wheel-offset-label = Offset
parameter-mondrian-effect-builtin-crop-bottom-label = Bottom
parameter-mondrian-effect-builtin-crop-left-label = Left
parameter-mondrian-effect-builtin-crop-right-label = Right
parameter-mondrian-effect-builtin-crop-top-label = Top
parameter-mondrian-effect-builtin-curves-blue-label = Blue
parameter-mondrian-effect-builtin-curves-green-label = Green
parameter-mondrian-effect-builtin-curves-hue-vs-hue-label = Hue vs Hue
parameter-mondrian-effect-builtin-curves-hue-vs-luma-label = Hue vs Luma
parameter-mondrian-effect-builtin-curves-hue-vs-saturation-label = Hue vs Saturation
parameter-mondrian-effect-builtin-curves-luma-vs-saturation-label = Luma vs Saturation
parameter-mondrian-effect-builtin-curves-master-label = Master
parameter-mondrian-effect-builtin-curves-mode-label = Master mode
parameter-mondrian-effect-builtin-curves-red-label = Red
parameter-mondrian-effect-builtin-curves-saturation-vs-luma-label = Saturation vs Luma
parameter-mondrian-effect-builtin-curves-saturation-vs-saturation-label = Saturation vs Saturation
parameter-mondrian-effect-builtin-gamut-compression-amount-label = Amount
parameter-mondrian-effect-builtin-gaussian-blur-radius-label = Blur radius
parameter-mondrian-effect-builtin-grain-amount-label = Grain amount
parameter-mondrian-effect-builtin-grain-size-label = Grain size
parameter-mondrian-effect-builtin-hdr-grading-blacks-balance-label = Color balance
parameter-mondrian-effect-builtin-hdr-grading-blacks-center-label = Center
parameter-mondrian-effect-builtin-hdr-grading-blacks-exposure-label = Exposure
parameter-mondrian-effect-builtin-hdr-grading-blacks-saturation-label = Saturation
parameter-mondrian-effect-builtin-hdr-grading-blacks-width-label = Width
parameter-mondrian-effect-builtin-hdr-grading-dark-balance-label = Color balance
parameter-mondrian-effect-builtin-hdr-grading-dark-center-label = Center
parameter-mondrian-effect-builtin-hdr-grading-dark-exposure-label = Exposure
parameter-mondrian-effect-builtin-hdr-grading-dark-saturation-label = Saturation
parameter-mondrian-effect-builtin-hdr-grading-dark-width-label = Width
parameter-mondrian-effect-builtin-hdr-grading-global-balance-label = Color balance
parameter-mondrian-effect-builtin-hdr-grading-global-exposure-label = Exposure
parameter-mondrian-effect-builtin-hdr-grading-global-saturation-label = Saturation
parameter-mondrian-effect-builtin-hdr-grading-highlights-balance-label = Color balance
parameter-mondrian-effect-builtin-hdr-grading-highlights-center-label = Center
parameter-mondrian-effect-builtin-hdr-grading-highlights-exposure-label = Exposure
parameter-mondrian-effect-builtin-hdr-grading-highlights-saturation-label = Saturation
parameter-mondrian-effect-builtin-hdr-grading-highlights-width-label = Width
parameter-mondrian-effect-builtin-hdr-grading-light-balance-label = Color balance
parameter-mondrian-effect-builtin-hdr-grading-light-center-label = Center
parameter-mondrian-effect-builtin-hdr-grading-light-exposure-label = Exposure
parameter-mondrian-effect-builtin-hdr-grading-light-saturation-label = Saturation
parameter-mondrian-effect-builtin-hdr-grading-light-width-label = Width
parameter-mondrian-effect-builtin-hdr-grading-shadows-balance-label = Color balance
parameter-mondrian-effect-builtin-hdr-grading-shadows-center-label = Center
parameter-mondrian-effect-builtin-hdr-grading-shadows-exposure-label = Exposure
parameter-mondrian-effect-builtin-hdr-grading-shadows-saturation-label = Saturation
parameter-mondrian-effect-builtin-hdr-grading-shadows-width-label = Width
parameter-mondrian-effect-builtin-hdr-grading-specular-balance-label = Color balance
parameter-mondrian-effect-builtin-hdr-grading-specular-center-label = Center
parameter-mondrian-effect-builtin-hdr-grading-specular-exposure-label = Exposure
parameter-mondrian-effect-builtin-hdr-grading-specular-saturation-label = Saturation
parameter-mondrian-effect-builtin-hdr-grading-specular-width-label = Width
parameter-mondrian-effect-builtin-highlight-recovery-rolloff-label = Rolloff width
parameter-mondrian-effect-builtin-highlight-recovery-strength-label = Recovery strength
parameter-mondrian-effect-builtin-highlight-recovery-threshold-label = Threshold
parameter-mondrian-effect-builtin-hue-saturation-lightness-hue-label = Hue
parameter-mondrian-effect-builtin-hue-saturation-lightness-lightness-label = Lightness
parameter-mondrian-effect-builtin-hue-saturation-lightness-saturation-label = Saturation
parameter-mondrian-effect-builtin-luma-key-invert-label = Preserve shadows
parameter-mondrian-effect-builtin-luma-key-softness-label = Softness
parameter-mondrian-effect-builtin-luma-key-threshold-label = Threshold
parameter-mondrian-effect-builtin-lut-3d-intensity-label = LUT intensity
parameter-mondrian-effect-builtin-lut-3d-path-label = LUT file
parameter-mondrian-effect-builtin-lut-3d-processing-space-label = Processing color space
parameter-mondrian-effect-builtin-qualifier-blur-radius-label = Matte feather
parameter-mondrian-effect-builtin-qualifier-clean-black-label = Clean Black
parameter-mondrian-effect-builtin-qualifier-clean-white-label = Clean White
parameter-mondrian-effect-builtin-qualifier-denoise-radius-label = Denoise radius
parameter-mondrian-effect-builtin-qualifier-hue-center-label = Hue center
parameter-mondrian-effect-builtin-qualifier-hue-softness-label = Hue softness
parameter-mondrian-effect-builtin-qualifier-hue-width-label = Hue width
parameter-mondrian-effect-builtin-qualifier-invert-label = Invert matte
parameter-mondrian-effect-builtin-qualifier-luminance-high-label = Luma high
parameter-mondrian-effect-builtin-qualifier-luminance-low-label = Luma low
parameter-mondrian-effect-builtin-qualifier-luminance-softness-label = Luma softness
parameter-mondrian-effect-builtin-qualifier-matte-preview-label = Matte preview
parameter-mondrian-effect-builtin-qualifier-mode-label = Selection mode
parameter-mondrian-effect-builtin-qualifier-samples-label = Sampled colors
parameter-mondrian-effect-builtin-qualifier-saturation-high-label = Saturation high
parameter-mondrian-effect-builtin-qualifier-saturation-low-label = Saturation low
parameter-mondrian-effect-builtin-qualifier-saturation-softness-label = Saturation softness
parameter-mondrian-effect-builtin-qualifier-three-d-softness-label = 3D softness
parameter-mondrian-effect-builtin-qualifier-three-d-tolerance-label = 3D tolerance
parameter-mondrian-effect-builtin-sharpen-amount-label = Sharpen amount
parameter-mondrian-effect-builtin-vignette-feather-label = Vignette feather
parameter-mondrian-effect-builtin-vignette-intensity-label = Vignette intensity
parameter-mondrian-effect-builtin-white-balance-temperature-label = Temperature
parameter-mondrian-effect-builtin-white-balance-tint-label = Tint
parameter-mondrian-effect-qualifier-mode-three-dimensional = 3D color
parameter-group-asc-cdl = ASC CDL
parameter-group-hdr-blacks = HDR · Blacks
parameter-group-hdr-dark = HDR · Dark
parameter-group-hdr-global = HDR · Global
parameter-group-hdr-highlights = HDR · Highlights
parameter-group-hdr-light = HDR · Light
parameter-group-hdr-shadows = HDR · Shadows
parameter-group-hdr-specular = HDR · Specular
parameter-group-hsl = HSL
parameter-group-lut = LUT
parameter-group-primaries = Primaries
parameter-group-qualifier = Qualifier
parameter-group-qualifier-3d = Qualifier · 3D
parameter-group-qualifier-matte = Qualifier · Matte
parameter-group-luma-key = Luma key
parameter-group-basic-correction = Basic correction
parameter-group-chroma-key = Chroma key
parameter-group-vignette = Vignette
parameter-group-curves = Curves
parameter-group-blur = Blur
parameter-group-white-balance = White balance
parameter-group-gamut-compression = Gamut compression
parameter-group-chromatic-aberration = Chromatic aberration
parameter-group-crop = Crop
parameter-group-sharpen = Sharpen
parameter-group-grain = Grain
parameter-group-highlight-recovery = Highlight recovery

# Qualifier sample editing
inspector-qualifier-include = Include
inspector-qualifier-exclude = Exclude
inspector-qualifier-remove-sample = Remove
inspector-qualifier-add-include = + Include
inspector-qualifier-add-exclude = + Exclude

resource-unbound = No resource
resource-file = External file or folder
resource-file-only = External file
resource-folder-only = External folder
resource-unavailable-asset = Unavailable asset
resource-project-asset = Project asset
resource-uri = URI
resource-value = Resource value
resource-search-assets = Search project assets
resource-no-assets-match = No assets match this search.
resource-select-asset = Select an asset
resource-browse-file = Browse file…
resource-browse-folder = Browse folder…
resource-apply = Apply
resource-cancel = Cancel
resource-path-required = Choose or enter a file or folder path.
resource-asset-required = Select a project asset.
resource-asset-missing = This asset is no longer available. Select another asset.
resource-uri-invalid = Enter an absolute URI with a scheme and no spaces or control characters.
resource-browse-failed = The native picker could not open. You can enter a path or try again.
resource-select-one-file = Select one file for this parameter.
resource-not-admitted = This parameter does not accept this resource type, file extension, path format or path length.

keyframe-interpolation-hold = Hold
keyframe-interpolation-linear = Linear
keyframe-interpolation-bezier = Bezier
keyframe-interpolation-auto-bezier = Auto Bezier
keyframe-interpolation-continuous-bezier = Continuous Bezier
keyframe-interpolation-ease-in = Ease In
keyframe-interpolation-ease-out = Ease Out

resource-browse-existing-file = Browse existing…
resource-path-existing = Enter an existing path
resource-path-existing-or-new = Enter an existing or new path
resource-path-checking = Checking this path… You can edit it or cancel.
resource-path-timeout = Checking this path took too long. Verify its availability and try again.
resource-path-confirm-again = Finish text input, then confirm the path again.
resource-owner-unavailable = This parameter can no longer be edited.
resource-path-missing = This path does not exist. Choose an existing file or folder.
resource-path-wrong-kind = This path does not have the required file or folder type.
resource-path-unavailable = This path cannot be checked. Verify its availability and permissions.

resource-path-owner-required = Open or save a project before entering a relative resource path.
resource-path-ambiguous = Enter a full path or a path relative to the project directory; drive-relative paths are ambiguous.
curve-point-count-label = { $label } ({ $count }/{ $maximum })
export-alpha = Alpha
export-legalizer = Legalizer
export-vbv-buffer = VBV buffer (kbit)
export-depth-value = { $bits }-bit
export-integer-depth = { $bits }-bit integer
export-pcm-depth = PCM { $bits }-bit
export-video-range-full = Full
export-video-range-legal = Legal / Video
export-container-imf = IMF package
export-container-dcp = SMPTE DCP package
export-professional-dcp-video = JPEG 2000 / ST 428-1 XYZ 12-bit
export-professional-pcm = PCM 24-bit / 48 kHz / stereo
export-essence-prores = ProRes 422 HQ 10-bit 4:2:2
export-essence-avc = AVC High 4:2:2 10-bit intra
export-essence-jpeg2000 = JPEG 2000 XYZ 12-bit

curve-editor-name = Curve editor
curve-editor-keyboard-help = Home/End: first/last point; Ctrl/Cmd + Left/Right: previous/next point; Alt + Left/Right: incoming/outgoing handle; Alt + Up: return to point; Left/Right: one frame; Shift + Left/Right: five frames; Up/Down: value; Shift + F10: interpolation menu. Ctrl/Cmd + wheel: time zoom; add Shift: value zoom; middle drag: pan; Ctrl/Cmd + PageUp/PageDown: zoom; add Shift: value zoom; Ctrl/Cmd + Shift + arrows: pan; Ctrl/Cmd + 0: reset view.
curve-editor-shape-keyboard-help = Home/End: first/last point; Ctrl/Cmd + Left/Right: previous/next point; arrows: adjust; Shift + arrows: larger adjustment. Ctrl/Cmd + wheel: time zoom; add Shift: value zoom; middle drag: pan; Ctrl/Cmd + PageUp/PageDown: zoom; add Shift: value zoom; Ctrl/Cmd + Shift + arrows: pan; Ctrl/Cmd + 0: reset view.
parametric-channel = Channel { $number }
parametric-point = Point
parametric-curve = Parametric curve
parametric-empty = No control points
parametric-input = X
parametric-output = Y
parametric-add-point = Add point
parametric-remove-point = Remove point

curve-editor-selection-keyboard-help = { curve-editor-keyboard-help } Shift or Ctrl/Cmd + click a key: toggle selection; Ctrl/Cmd + A: select authored keys; Delete/Backspace: delete selection in one Undo; Escape: clear selection. Left/Right: move selected keys by one frame (Shift: five frames). Up/Down: move selected values together by one increment (Shift: five), stopping together at limits. Right-click a selected key or Shift+F10: apply interpolation to the whole selection. Drag a selected key to move the whole group; Escape cancels the drag. Drag empty space: select keys; Shift: add; Ctrl/Cmd+Shift: toggle. Ctrl/Cmd+click empty space: insert a key. Escape restores the selection during a marquee.

audio-rack-occurrence-row = Time reference
audio-rack-occurrence-choose = Choose an audio component
audio-rack-occurrence-option = Audio component { $index } · Start { $time } s

# Focused curve clipboard
error-curve-clipboard-owner-changed = The curve selection changed. Select the target curve again.
error-curve-clipboard-parameter-missing = The target parameter changed. Select the curve again.
error-curve-clipboard-not-animated = This parameter cannot contain keyframes.
error-curve-clipboard-invalid-selection = The key selection changed. Select the keys on this curve again.
error-curve-clipboard-incompatible = Copy keys from one compatible parameter before pasting into this curve.
error-curve-clipboard-empty = The keyframe clipboard is empty.
error-curve-clipboard-missing-playhead = Select a sequence and position the playhead before pasting.
error-curve-clipboard-out-of-bounds = The whole key group must fit inside the target clip. Move the playhead or select fewer keys.

curve-editor-clipboard-keyboard-help = { curve-editor-selection-keyboard-help } Ctrl/Cmd+C: copy the selected keys; Ctrl/Cmd+X: cut the selected keys in one Undo; Ctrl/Cmd+V: paste into this curve at the playhead in one Undo.

curve-editor-read-only-keyboard-help = Read-only curve. Click to inspect points; Home/End and Ctrl/Cmd + Left/Right navigate. Ctrl/Cmd + wheel zooms; middle drag pans; Ctrl/Cmd + 0 resets the view.
curve-editor-read-only-clipboard-keyboard-help = { curve-editor-read-only-keyboard-help } Shift or Ctrl/Cmd + click a key toggles selection; Ctrl/Cmd + A selects authored keys; Ctrl/Cmd + C copies. Editing is unavailable. Drag empty space to select; Shift adds, Ctrl/Cmd+Shift toggles; Escape restores the prior selection.
status-history-accessibility-open = Recent notifications. Current status: { $status }. Showing { $first }–{ $last } of { $total }, newest first.
    { $entries }
    Up/Down: newer/older. Page Up/Down: previous/next page. Home/End: newest/oldest. Escape: close.
status-history-accessibility-empty = Recent notifications. Current status: { $status }. No notifications. Escape: close.
status-history-entry-error = Error: { $message }

parameter-reset-to-default = Reset

audio-input-row = Auxiliary inputs
audio-input-status = Input status
audio-input-query = Inspect inputs
audio-input-main-name = Main input
audio-input-requery = Refresh inputs
audio-input-cancel = Cancel inspection
audio-input-pending = Inspecting inputs…
audio-input-none = This processor has no auxiliary inputs
audio-input-ready = { $count ->
    [one] One auxiliary input available
   *[other] { $count } auxiliary inputs available
    }
audio-input-failed = Inputs unavailable: { $error }
audio-input-not-inspected = Not inspected

audio-sidechain-input = Auxiliary input · { $identity }
audio-sidechain-bus = Bus · { $identity }
audio-sidechain-add-source = Add source…
audio-sidechain-level = Sidechain level
audio-sidechain-level-curve = Sidechain level curve
parameter-unit-frames = frames
parameter-unit-samples = samples
parameter-unit-stops = stops
parameter-unit-nits = nits
audio-sidechain-status = Sidechain status
audio-sidechain-controls = Sidechain controls
audio-sidechain-disconnect = Disconnect source
audio-sidechain-missing-track = Missing track · { $identity }

audio-sidechain-source = Source

## Timeline / Inspector owned empty and invalid states
timeline-empty-no-sequence = No active sequence
    Open a project or create a sequence to start editing
timeline-empty-no-tracks = This sequence has no tracks
    Add a video or audio track to start editing
timeline-invalid-display = Invalid sequence time display settings
    { $reason }
inspector-empty-selection = No clip selected
    Select a clip, layer or effect to adjust its parameters here.
notification-native-processor = Processor: { $message }

# Authenticated native audio diagnostics, never lifecycle/author authority.
notification-native-audio-warning = Native audio plugin warning ({ $instance }, { $process }): { $encoding ->
        [hex] Native bytes (hex): { $detail }
       *[text] { $detail }
    } { $truncated ->
        [yes] (Message truncated)
       *[no] { "" }
    } { $null ->
        [yes] (Invalid null native message)
       *[no] { "" }
    }
notification-native-audio-error = Native audio plugin error ({ $instance }, { $process }): { $encoding ->
        [hex] Native bytes (hex): { $detail }
       *[text] { $detail }
    } { $truncated ->
        [yes] (Message truncated)
       *[no] { "" }
    } { $null ->
        [yes] (Invalid null native message)
       *[no] { "" }
    }
notification-native-audio-fatal = Native audio plugin fatal diagnostic ({ $instance }, { $process }): { $encoding ->
        [hex] Native bytes (hex): { $detail }
       *[text] { $detail }
    } { $truncated ->
        [yes] (Message truncated)
       *[no] { "" }
    } { $null ->
        [yes] (Invalid null native message)
       *[no] { "" }
    }
notification-native-audio-host-misbehavior = Native audio plugin reports host misbehavior ({ $instance }, { $process }): { $encoding ->
        [hex] Native bytes (hex): { $detail }
       *[text] { $detail }
    } { $truncated ->
        [yes] (Message truncated)
       *[no] { "" }
    } { $null ->
        [yes] (Invalid null native message)
       *[no] { "" }
    }
notification-native-audio-plugin-misbehavior = Native audio plugin reports plugin misbehavior ({ $instance }, { $process }): { $encoding ->
        [hex] Native bytes (hex): { $detail }
       *[text] { $detail }
    } { $truncated ->
        [yes] (Message truncated)
       *[no] { "" }
    } { $null ->
        [yes] (Invalid null native message)
       *[no] { "" }
    }
notification-native-audio-unknown-severity = Native audio plugin reports unknown severity { $severity } ({ $instance }, { $process }): { $encoding ->
        [hex] Native bytes (hex): { $detail }
       *[text] { $detail }
    } { $truncated ->
        [yes] (Message truncated)
       *[no] { "" }
    } { $null ->
        [yes] (Invalid null native message)
       *[no] { "" }
    }
notification-native-audio-log-incomplete = Native audio diagnostics are incomplete ({ $instance }, { $process }). { $capacity ->
        [yes] Queue capacity reached.
       *[no] { "" }
    } { $contention ->
        [yes] Concurrent producers exhausted their bounded attempts.
       *[no] { "" }
    } { $exhausted ->
        [yes] Native message sequence exhausted.
       *[no] { "" }
    }

viewer-native-progress = { $message } · { $percent }%

# Native replies are opaque local Widget callbacks, never authoring actions.
native-visual-question-title = Plug-in question
native-visual-question-yes = Yes
native-visual-question-no = No
native-visual-question-dismiss = Dismiss

# Product-owned native editor status; plugin labels remain native metadata.
native-editor-row = Native editor
native-editor-open = Open editor
native-editor-close = Close editor
native-editor-opening = Native editor request queued
native-editor-opened = Native editor opened
native-editor-closed = Native editor closed
native-editor-unavailable = Native editor is unavailable for this adapter
native-editor-no-view = This processor has no native editor
native-editor-control-pending = Native editor changes are pending
native-editor-owner-changed = The native editor owner changed; reopen the editor
native-editor-close-current = Close the current native editor first
native-editor-cleanup-pending = Native editor cleanup is pending
native-editor-failed = The native editor request failed

audio-rack-native-controlled-parameter = Controlled by plugin
audio-rack-adopt-displayed-value = Adopt displayed value
audio-rack-query-native-parameter = Read current value
native-parameter-query-unavailable = Current plugin value is unavailable

# Host-owned Retimer controls
openfx-retimer-mapping = Time Mapping
openfx-retimer-source-frame = Custom Source Frame
openfx-retimer-identity = Use Current Frame
openfx-retimer-custom = Custom Source Frame
menu-reload-extensions = Reload Extensions

extension-web-loading = Loading Web panel…
extension-web-retry = Reload panel
extension-web-unavailable = Web panel unavailable. Check the runtime or reopen the panel.
extension-missing = Extension unavailable
extension-float-tool = Float
extension-float-separate = Float Separately
extension-dock-tool = Dock
extension-close-tool = Close
extension-close-panel = Close panel
extension-manager = Manage Extensions
extension-web-search = Search panel commands
extension-only-enabled = Enabled only
extension-more = More
extension-search = Search extensions
extension-paused = Suspended
extension-back = Back
extension-none = No extensions installed
extension-web-settings = Web runtime
extension-web-diagnostics = Show technical details
extension-web-hide-diagnostics = Hide technical details
extension-pick = Install from file…
extension-on = Enabled
extension-off = Disabled
extension-enable = Enable
extension-disable = Disable
inspector-quick-actions = Quick actions
extension-clip-actions = Inspector quick actions
extension-default-clip-actions = Restore built-in quick actions
extension-use-clip-actions = Use for Inspector quick actions
extension-rollback = Restore previous version
extension-remove = Remove
extension-remove-confirm = Remove this extension and its permissions?
extension-apply = Confirm change
extension-done = Done
extension-empty = No matching extensions
extension-edit = Edit
extension-language = Translation
extension-trust = Verify signing keys independently. Only grant access to sources you trust.
extension-dependency = Requires
extension-key-pinned = Key required
extension-key-unpinned = No key required
extension-selection = Selection
extension-grant-selection = Can read track type, lock state, timing and video transforms including opacity for selected clips, even on locked tracks.
extension-save = Save selected shot settings or a shot list to a new JSON file
extension-save-shot-list = Choose a new shot list JSON file
extension-track-locked = Track locked
extension-track-unlocked = Track unlocked
extension-save-settings = Choose a new shot settings JSON file
status-extension-clipboard-busy = Clipboard in use. Quit again when the operation finishes.
status-extension-copied = Shot settings copied.
status-extension-copy-failed = Could not confirm the copy. Check the clipboard before pasting.
status-extension-saving = Saving shot data. Quit again when the save finishes.
status-extension-saved = Shot data saved.
status-extension-save-failed = Could not save shot data. Choose a new file in a writable folder.
status-extension-save-durability = The shot file was created, but storage durability is unconfirmed.
status-extension-save-unknown = Save outcome unknown. Check the selected file before trying again.
extension-paste = Paste shot settings
extension-grant-paste = Mondrian reads clipboard text to preview the specified video clip settings. The extension cannot receive the clipboard text.
extension-copy = Copy shot settings
extension-last-use = Last use
extension-use-project = Project session
extension-use-load = Current load
extension-use-saved = Saved grant
extension-use-pending = In progress
extension-use-completed = Operation completed
extension-use-cancelled = Delivery cancelled
extension-use-failed = Operation failed
extension-use-unknown = Outcome unconfirmed
extension-grant-copy = Running a copy command replaces the clipboard with specified video clip settings. It cannot read the clipboard.
extension-grant-edit = Can modify your timeline when you run a command.
extension-grant-language = Can change host or third-party command labels.
extension-restart = Restart to update UI languages. Commands and permissions have been updated.
extension-recovery = The extension inventory is invalid. Extensions are inactive.
extension-backup = Reset removes all packages and grants after saving a local backup.
extension-reset = Back up and reset
extension-timeline-start = Timeline in
extension-timeline-end = Timeline out (exclusive)
extension-duration = Duration
extension-position = Position
extension-scale = Scale
extension-rotation = Rotation
extension-anchor = Anchor
extension-opacity = Opacity
extension-title-replacement = New title text
extension-title-originals = Current titles to replace
extension-preview = Review clip changes
extension-preview-apply = Apply changes
extension-compute = Compute
extension-grant-compute = Runs limited Wasm code with mandatory review. Verify the source first.
extension-network = Declared network endpoints
extension-grant-network = Retrieves bounded JSON from the listed endpoints. Sends no project data and uses no ambient credentials.
extension-network-endpoints = Network endpoints
extension-network-scope-public = Public destination
extension-network-scope-local = Local destination
extension-metadata = Shot data
extension-grant-metadata = Reads the requested shot values from a JSON file you pick for this run. The extension receives no path.
extension-pick-metadata = Select shot data JSON
extension-suspended = Suspended after a failure. Reload extensions to retry manually.
extension-suspended-dependency = Suspended because a dependency failed.
extension-copy-report = Copy failure report
extension-checking-package = Checking the package and runtime interfaces…
extension-working = Calculating clip changes…
extension-permissions = Permissions
extension-revoke = Revoke
extension-revoke-all = Revoke all
extension-publisher-key = Signing key
extension-unsigned = Unsigned package
extension-command-missing = Missing permissions by command
extension-revoked = Not granted
extension-provide-runtime = Provide a runtime (high risk)
extension-grant-provide-runtime = High risk. A runtime can read scripts and data sent to it. Approve only publishers you trust.
extension-execute-native = Execute native code (high risk)
extension-grant-execute-native = High risk. This extension can run its signed native worker in an isolated process. Approve only publishers you trust.
extension-runtime-windows = Contributions requesting this runtime · package status and binding after review
extension-runtime-fields = Requested selection fields
extension-track-kind-field = Track type
extension-track-locked-field = Track lock status
extension-runtime-missing = Runtime provider not installed
extension-runtime-publisher = Runtime publisher does not match
extension-runtime-revision = Runtime version too old
extension-runtime-service = Web UI service unavailable
extension-runtime-permission = Runtime approval required
extension-runtime-protocol = No compatible runtime protocol
extension-runtime-feature = Runtime does not support the requested panel feature
extension-runtime-target = No worker for this platform
extension-runtime-isolation = Native worker isolation unavailable
extension-runtime-ready-to-launch = Matching runtime; verified on launch
extension-provider-registration = Signed runtime provider
extension-native-registration = Signed native worker
extension-native-entry = Native entry
extension-grant-save = Writes selected shot settings or a shot list to a new JSON file you choose. This cannot be undone.
extension-optional = Optional
extension-optional-off = Optional, off
extension-project-access = Allow while this project is open…
extension-project-access-active = Active for this open project
extension-project-access-confirm = Access ends when you close or switch projects, reload extensions, change the inventory or quit. Reopening requires new consent.
extension-temporary = Allow for this load…
extension-temporary-active = Temporary access active
extension-temporary-confirm = Access ends on reload, inventory change or exit.
extension-temporary-end = Saving ends temporary access for all extensions.
extension-temporary-revoke = End all temporary access for this extension
extension-grant = Review saved access…
extension-grant-confirm = Allow this access for this installed revision until revoked or replaced?
extension-revoke-confirm = Revoke the listed access? Required permissions also disable the package and its dependants.

extension-worker-import = Import signed worker image…
extension-worker-bundle-import = Import signed runtime bundle…
extension-worker-expanded = Private payload on disk
extension-worker-importing = Checking and importing worker image…
extension-worker-stored = Stored image
extension-worker-missing = No local image
extension-worker-invalid = Local image unavailable

extension-runtime-official = Official Web UI provider

extension-web-download = Download and verify…
extension-web-downloading = Downloading and verifying official Web runtime…
extension-web-archive-install = Install from archive…
extension-web-installing = Verifying and installing the Web runtime…
extension-web-files-present = Runtime files present; verified before launch
extension-web-retirement-pending = Retired, disk cleanup pending
extension-web-files-missing = Runtime files missing
extension-web-download-cost = Download
extension-web-install-cost = Installed
extension-web-managed-source = Official Electron release · private per-user component
extension-web-system-source = System Web engine · verified before launch

extension-runtime-release-unavailable = Selected Web runtime release unavailable
extension-web-current-version = Selected release
extension-web-retained-version = Retained release
extension-web-select-version = Use this release
extension-web-rollback-version = Roll back to retained release
extension-web-remove-version = Remove release…
extension-web-removing = Retiring and removing the Web runtime…

extension-script-output = Script output

extension-macro-record = Record Transform Macro
extension-macro-recording = Macro recording
extension-macro-title = Recorded Transform
extension-macro-skipped = Unsupported operations were omitted. Review the recorded script before replaying.
extension-script-runtime-unavailable = The selected runtime is unavailable. Restore it or select another runtime before running.
extension-script-language = Script language and runtime
extension-script-editor = Script Editor
extension-script-default-title = My script
extension-script-reads = Read fields
extension-script-writes = Write fields
extension-script-review = Review run
extension-script-review-description = Allow this source to read and propose changes for the selected clips. Confirm the edit preview to apply changes.
extension-script-selection = Selected clips
extension-script-run-once = Run once
extension-script-open = Open script
extension-script-save = Save script
extension-script-create = Create extension
extension-script-id = Extension ID
extension-script-title = Command title
extension-script-create-review = Review installation
extension-script-loaded = Script opened
extension-script-saved = Script saved

extension-script-diagnostic = Script diagnostics

workspace-custom = Custom
workspace-new = New custom workspace…
workspace-rename = Rename workspace…
workspace-delete = Delete workspace
workspace-new-title = New Custom Workspace
workspace-new-description = Save the current panel layout as a workspace.
workspace-rename-title = Rename Workspace
workspace-rename-description = Enter a new name for this workspace.
workspace-name = Workspace name
workspace-cancel = Cancel
workspace-save = Save
workspace-error-empty = Enter a workspace name.
workspace-error-duplicate = A workspace with this name already exists.
workspace-error-missing = This workspace is no longer available.
workspace-error-layout = The current panel layout could not be saved.

viewer-source = Source
viewer-source-in = Mark In
viewer-source-out = Mark Out
viewer-source-clear = Clear
viewer-source-return = Program
viewer-source-frame = Frame
viewer-source-targets = Targets
viewer-source-no-targets = None
viewer-source-insert = Insert
viewer-source-overwrite = Overwrite
viewer-source-scrub = Scrub source

inspector-font-catalog = Installed font families
inspector-font-catalog-loading = Discovering installed fonts…
inspector-font-catalog-unavailable = Installed fonts could not be listed ({ $error }). Enter a family name manually.
inspector-font-current-missing = This family is not installed in the current font session.

preferences-tab-cache = Cache
preferences-cache-directory = Cache directory
preferences-cache-default-directory = System default (leave empty)
preferences-cache-browse = Browse…
preferences-cache-capacity = Capacity
preferences-cache-reserve = Free-space reserve
preferences-cache-reset = Reset to defaults
preferences-cache-runtime = Preview cache
preferences-cache-policy-next-start = Takes effect after restart
preferences-cache-unavailable = Preview disk cache is unavailable.
preferences-cache-usage = { $size } GiB · { $entries } entries
preferences-cache-clear = Clear current cache
preferences-cache-clearing = Clearing owned cached frames…
preferences-cache-cleared = Removed { $entries } entries ({ $size } GiB).
preferences-cache-failed = Cache operation failed: { $error }

asset-source-unavailable = Unavailable
asset-proxy-requested = Proxy mode
asset-proxy-ready = Proxy ready
asset-proxy-project-disabled = Proxy disabled in project
asset-proxy-missing = Proxy missing
asset-proxy-stale = Proxy outdated
asset-proxy-unavailable = Proxy unavailable
asset-proxy-queued = Proxy queued
asset-proxy-waiting = Proxy waiting for resources
asset-prioritize-proxy = Prioritize proxy generation
asset-proxy-generating = Generating proxy
asset-proxy-yielding = Pausing proxy
asset-proxy-failed = Proxy failed
asset-retry-proxy = Retry proxy generation
status-proxy-ready = Proxy ready: { $name }
status-proxy-intent-generation-failed = Proxy mode enabled for { $name }, but generation could not start: { $reason }
