// Mondrian OpenFX filter admission ABI. Native code is called only in a supervised child.
#ifndef MONDRIAN_OPENFX_RENDER_H
#define MONDRIAN_OPENFX_RENDER_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "aux_feedback.h"
#include "render_diagnostic.h"

#ifdef __cplusplus
extern "C" {
#endif

enum {
  MONDRIAN_OPENFX_MAX_STRING_BYTES = 64 * 1024,
  MONDRIAN_OPENFX_MAX_PARAMETER_BYTES = 64 * 1024 * 1024,
  MONDRIAN_OPENFX_MAX_BYTES_KEYS = 1024,
  MONDRIAN_OPENFX_MAX_CHOICE_OPTIONS = 4096,
  MONDRIAN_OPENFX_MAX_PARAMETRIC_PROPOSAL_BYTES = 300 * 1024,
  MONDRIAN_OPENFX_MAX_STR_CHOICE_KEY_BYTES = 256,
  MONDRIAN_OPENFX_MAX_PARAMETER_STRING_BYTES = 1024 * 1024
};

// A supervised worker owns one ImageEffect host callback binding. Creating
// a second owner returns immediately; it never waits for an active owner to die.
enum { MONDRIAN_OPENFX_HOST_BUSY = 9 };
// An OFX Render action returned kOfxStatFailed for a permitted approximation.
// The child retires this instance and reports an unavailable interactive frame.
enum { MONDRIAN_OPENFX_INTERACTIVE_FRAME_UNAVAILABLE = 10 };
// The selected effect requires an unavailable native GPU render backend.
enum { MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED = 11 };
// The Metal bridge could not stage the image or complete readback. The
// session is faulted and no frame may be published.
enum { MONDRIAN_OPENFX_METAL_STAGING_FAILED = 12, MONDRIAN_OPENFX_METAL_READBACK_FAILED = 13 };
// Cold negotiation only. The caller may describe a fresh CPU profile.
enum { MONDRIAN_OPENFX_DEVICE_PROFILE_UNAVAILABLE = 14 };

enum { MONDRIAN_OPENFX_OPENCL_STAGING_FAILED = 15, MONDRIAN_OPENFX_OPENCL_READBACK_FAILED = 16 };
enum { MONDRIAN_OPENFX_INSTANCE_BUSY = 17 };
enum { MONDRIAN_OPENFX_INCONSISTENT_RENDER_SAFETY = 18 };
enum { MONDRIAN_OPENFX_OUTPUT_GROWTH_REFUSED = 19 };

// Discovery owns the same native host descriptor as selected rendering.
// The handle remains borrowed until the selected library has been unloaded.
int mondrian_openfx_discovery_host_create(void** owner, const void** handle)
#ifdef __cplusplus
    noexcept
#endif
    ;
void mondrian_openfx_discovery_host_destroy(void* owner)
#ifdef __cplusplus
    noexcept
#endif
    ;

struct MondrianOpenFxParametricCurves;
struct MondrianOpenFxQueryResult {
  double value[4];
  const char* string_value;
  size_t string_length;
  // Borrowed from the retained query context. Empty values may use null.
  const unsigned char* bytes_value;
  size_t bytes_length;
  // Borrowed within the current retained query context.
  const struct MondrianOpenFxParametricCurves* parametric_value;
  unsigned int key_count;
  double key_time;
  int key_index;
};
// Value, derivative, integral, key count, indexed key time, directional key index.
// The private ordinal-domain query returns a fixed key_count or an instance
// ceiling in key_index with key_count zero.
typedef int (*MondrianOpenFxQuery)(const void*, int, double, double, int, int,
                                  struct MondrianOpenFxQueryResult*);

// Scalar/string values are copied. Query contexts belong to retained caller
// sources: keep both old and candidate sources live until successful replacement
// or native owner teardown after rejection. This is longer than an image borrow.
struct MondrianOpenFxParameter {
  const char* name;
  int query_mode; // 0: constant, 1: current-frame sample, 2: canonical curve
  int kind; // Value kind shared with description metadata; layout kinds are description-only.
  int viewer_edit_confirmed; // 0 = ordinary, 1 = confirmed Viewer edit, 2 = confirmed explicit private sync.
  double value[4];
  const void* payload; // borrowed string, Bytes, or opaque Parametric snapshot according to kind
  size_t payload_length;
  MondrianOpenFxQuery query;
  const void* query_context;
  uint64_t query_revision;
};

struct MondrianOpenFxFrameInfo {
  int source_alpha; // Legacy input or inputless output staging: 0 straight Float, 1 associated Float, 2 opaque
  int width;
  int height;
  uint32_t project_width;
  uint32_t project_height;
  double project_pixel_aspect_ratio;
  double frame;
  double frame_rate;
  double first_frame;
  double last_frame;
  double pixel_aspect_ratio;
  double render_scale[2];
  uint32_t callback_workers; // Zero selects the session capacity for direct C callers.
};

// Borrowed immutable upstream pixels, valid through this one serialized call.
// Coordinates and time are native OFX pixel/frame coordinates, not seconds.
// Every Source uses the invocation FrameInfo's render scale. The Rust delivery
// boundary requires the same ImageSampling for current and temporal images.
struct OfxRGBAColourF;
struct MondrianOpenFxSourceBounds { int x1,y1,x2,y2; };
struct MondrianOpenFxSourceFrame {
  double time;
  const void* pixels;
  size_t bytes;
  int x, y, width, height;
  int alpha;
  double pixelAspectRatio;
  struct MondrianOpenFxSourceBounds rod;
  // Exact continuous support, distinct from its enclosing integer pixel RoD.
  double canonical_rod[4];
};

// RoD metadata only. No pixel allocation, mapping, or image lease is implied.
struct MondrianOpenFxSourceGeometry {
  double time;
  int x, y, width, height;
  double pixelAspectRatio;
  double canonical_rod[4];
};

// Scalar encoding of a packed CPU image. The graph materializes Float32.
enum MondrianOpenFxPixelDepth {
  MONDRIAN_OPENFX_DEPTH_FLOAT = 4,
  MONDRIAN_OPENFX_DEPTH_BYTE = 1,
  MONDRIAN_OPENFX_DEPTH_SHORT = 2,
  MONDRIAN_OPENFX_DEPTH_HALF = 3,
};
// Invocation-owned service, callable concurrently from legal image actions.
// It returns an immutable validated view and stable index in 1..256, disjoint
// from the initial span. Backing outlives every image lease and error teardown.
// It must not throw, execute a decoder/graph on this thread or retain arguments.
struct MondrianOpenFxSourceProvider {
  const void* context;
  int (*fetch)(const void*, double, int components, int depth, struct MondrianOpenFxSourceFrame*, size_t*);
  int (*geometry)(const void*, double, struct MondrianOpenFxSourceGeometry*);
  int (*fetch_region)(const void*, double, int components, int depth, const struct MondrianOpenFxSourceBounds*,
                      struct MondrianOpenFxSourceFrame*, size_t*);
  // Nonzero when the parent only owns initial/current images. The provider
  // may repack those pixels without becoming a temporal image producer.
  int repack_only;
};

// One declared input Clip in the owner's native effect-frame coordinates.
// Names select descriptor identities, never labels or the caller's array order.
// Creation captures metadata only; views, names and provider contexts are
// borrowed through that one serialized call. Representation and current RoD are
// explicit owner facts, independent from whether current pixels are borrowed.
// An empty current RoD is proven absence; unknown geometry is not an empty RoD.
// Float32 lane count used by both native image directions.
enum MondrianOpenFxFloatComponents {
  MONDRIAN_OPENFX_FLOAT_COMPONENT_ALPHA = 1,
  MONDRIAN_OPENFX_FLOAT_COMPONENT_RGB = 3,
  MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA = 4
};

struct MondrianOpenFxNamedInput {
  const char* clip_name;
  size_t clip_name_length;
  // Nominal upstream FrameRange metadata, not authorization for source requests.
  // Actual views/providers retain exact time/geometry and resource admission.
  double first_frame, last_frame;
  const struct MondrianOpenFxSourceFrame* frames;
  size_t frame_count;
  const struct MondrianOpenFxSourceProvider* provider;
  int alpha;
  struct MondrianOpenFxSourceGeometry current;
  // Default component count, also the exact layout of the initial frame span.
  // Provider fetches explicitly select the mapped count for their own views.
  int components;
};

struct MondrianOpenFxChoiceOption {
  const char* label;
  size_t label_length;
  int rank_present;
  int display_rank;
  const char* key;
  size_t key_length;
};

struct MondrianOpenFxText {
  const char* data;
  size_t length;
};

struct MondrianOpenFxParameterInfo {
  const char* name;
  size_t name_length;
  const char* label;
  size_t label_length;
  const char* hint;
  size_t hint_length;
  int kind; // Shared parameter value and description layout discriminant.
  int preferred_interpolation; // 0: hold, 1: linear, 2: smooth
  int double_type; // DoubleInterpretation code from parameter_instance.h
  int spatial_default_coordinates; // 0: canonical, 1: normalised, -1: not spatial
  int show_time_marker; // 0 or 1, meaningful only for AbsoluteTime
  double default_value[4];
  double minimum[4];
  double maximum[4];
  double display_minimum[4];
  double display_maximum[4];
  int can_animate;
  int secret;
  int persistent;
  int enabled;
  const struct MondrianOpenFxChoiceOption* choices;
  size_t choice_count;
  const char* string_default;
  size_t string_default_length;
  int string_mode; // 0: other kind; 1: single, 2: multi, 3: file, 4: directory, 5: label, 6: RTF
  int string_file_path_exists; // 0/1 for file/directory; -1 otherwise
  const unsigned char* bytes_default;
  size_t bytes_default_length;
  const char* parent;
  size_t parent_length;
  int group_open;
  const struct MondrianOpenFxParametricCurves* parametric_default;
  const struct MondrianOpenFxText* parametric_channel_labels;
  size_t parametric_channel_label_count;
  int parametric_background;
};

typedef int (*MondrianOpenFxParameterCallback)(
    void* context, const struct MondrianOpenFxParameterInfo* parameter);

enum MondrianOpenFxClipComponents {
  MONDRIAN_OPENFX_COMPONENT_RGBA = 1,
  MONDRIAN_OPENFX_COMPONENT_RGB = 2,
  MONDRIAN_OPENFX_COMPONENT_ALPHA = 4
};
// Descriptor facts, not negotiated instance images. Name storage is borrowed
// only until the callback returns. Unknown extension components are not mapped.
struct MondrianOpenFxClipInfo {
  const char* name;
  size_t name_length;
  int optional;
  int temporal_access;
  int is_mask;
  uint32_t supported_components;
};
typedef int (*MondrianOpenFxClipCallback)(void* context, const struct MondrianOpenFxClipInfo* clip);

// Whole metadata request only: no Render owner/invocation or emitter identity.
struct MondrianOpenFxDescribeNotices {
  int complete;
  int fatal;
  size_t notice_count;
  struct MondrianOpenFxNotice notices[MONDRIAN_OPENFX_NOTICE_SLOTS];
};

int mondrian_openfx_describe(
    const char* binary,
    const char* bundle,
    const char* identifier,
    uint32_t version_major, uint32_t version_minor,
    int selected_context, // 0: Filter, 1: Generator, 2: Retimer, 3: Transition, 4: native General
    char* label,
    size_t label_capacity,
    size_t* label_length,
    MondrianOpenFxParameterCallback callback,
    void* context,
    struct MondrianOpenFxDescribeNotices* notices)
#ifdef __cplusplus
    noexcept
#endif
    ;

enum {
  MONDRIAN_OPENFX_DESCRIBE_NONFINITE = 1,
  MONDRIAN_OPENFX_DESCRIBE_INVERTED_BOUNDS = 2,
  MONDRIAN_OPENFX_DESCRIBE_INVERTED_DISPLAY_BOUNDS = 3,
  MONDRIAN_OPENFX_DESCRIBE_DEFAULT_OUTSIDE_BOUNDS = 4
};

// Host-owned refusal details, separate from plugin notices. A zero kind
// means no numeric issue. The name is omitted if it cannot be copied whole.
struct MondrianOpenFxDescribeNumericIssue {
  uint32_t kind;
  uint32_t component;
  uint32_t name_length;
  char name[256];
};

// Exact context's native admission declaration. Each field is 0 or 1.
struct MondrianOpenFxInstancePolicy {
  int single;
  int exclusive_render;
};

// Both inventories belong to the same exact selected DescribeInContext epoch.
// Declaration order is retained, including Output. No instance is created.
// On success, frame_order is the descriptor's OFX order value (0, 1 or 2).
// single_source_cpu_contexts may be null. Otherwise -1 is unobserved and
// bits 0–2 report Filter, Generator and Retimer on the shared CPU profile.
int mondrian_openfx_describe_with_clips(
    const char* binary, const char* bundle, const char* identifier,
    uint32_t version_major, uint32_t version_minor, int selected_context,
    char* label, size_t label_capacity, size_t* label_length,
    MondrianOpenFxParameterCallback parameter_callback,
    MondrianOpenFxClipCallback clip_callback, void* context,
    struct MondrianOpenFxDescribeNotices* notices, int* frame_order,
    int advertise_overlay_v2, int describe_backend, size_t descriptor_bytes,
    struct MondrianOpenFxDescribeNumericIssue* numeric_issue, int* single_source_cpu_contexts,
    struct MondrianOpenFxInstancePolicy* instance_policy)
#ifdef __cplusplus
    noexcept
#endif
    ;

// Known bounded auxiliary and ordered session state.
size_t mondrian_openfx_session_resident_bytes(void)
#ifdef __cplusplus
    noexcept
#endif
    ;

// Handles are owned by one supervised child. Calls on a handle are serialized.
struct MondrianOpenFxSession;
struct MondrianOpenFxInvocationControl;

// Read after a successful serialized instance action. Rows and strings are
// borrowed. Enabled, Group secret and time marker are -1 for the descriptor default,
// otherwise 0 or 1.
typedef int (*MondrianOpenFxParameterPresentationCallback)(
    void*, const char*, size_t, const struct MondrianOpenFxChoiceOption*, size_t,
    int string_choice, int enabled, int group, int group_secret, int show_time_marker);
int mondrian_openfx_session_parameter_presentation(
    const struct MondrianOpenFxSession*, size_t option_limit,
    MondrianOpenFxParameterPresentationCallback, void*)
#ifdef __cplusplus
    noexcept
#endif
    ;

enum MondrianOpenFxRenderModeKind {
  MONDRIAN_OPENFX_RENDER_ORDERED = 1,
  MONDRIAN_OPENFX_RENDER_INTERACTIVE = 2,
};

// Copied during creation. Null is independent frame work. An ordered render
// supplies inclusive integer native coordinates. Interactive work supplies zero
// endpoints and grants render-action flags independently of editor admission.
enum MondrianOpenFxOverlayMode {
  MONDRIAN_OPENFX_OVERLAY_DISABLED = 0,
  MONDRIAN_OPENFX_OVERLAY_ADVERTISE_V2 = 1,
  MONDRIAN_OPENFX_OVERLAY_DRAW_V2 = 2,
};

// One Shared upload/readback plane and one Private Output plane.
enum {
  MONDRIAN_OPENFX_METAL_STAGING_BUFFERS = 2,
  // Two device buffers and a reused upload/readback allocation.
  MONDRIAN_OPENFX_OPENCL_STAGING_BUFFERS = 3,
};

enum MondrianOpenFxRenderBackend {
  MONDRIAN_OPENFX_RENDER_CPU = 0,
  MONDRIAN_OPENFX_RENDER_METAL_BUFFERS = 1,
  MONDRIAN_OPENFX_RENDER_OPENCL_BUFFERS = 2,
};

struct MondrianOpenFxVulkanDevice {
  uint8_t device_uuid[16];
  uint8_t driver_uuid[16];
};

struct MondrianOpenFxSessionOptions {
  int kind;
  int overlay;
  int64_t first_frame;
  int64_t last_frame;
  int backend;
    uint32_t callback_workers;
    size_t parameter_bytes_budget; // descriptors, live instances and staged replacements
    struct MondrianOpenFxVulkanDevice vulkan_gl_device; // Both UUIDs zero disable desktop GL sharing.
    uint64_t dx12_adapter_luid; // Zero disables the D3D11/OpenCL texture bridge.
};

// On CPU independent cancellation, retired may receive the owner after SDK
// actions have closed. Destroy it on the same thread after publishing completion.
int mondrian_openfx_session_create(
    const char* binary, const char* bundle, const char* identifier,
    uint32_t version_major, uint32_t version_minor,
    int selected_context, // 0: Filter, 2: Retimer (both with input), 1: Generator (null input)
    const uint8_t* image_namespace, // exactly 16 parent-issued bytes; copied once
    const void* input, size_t frame_bytes,
    const struct MondrianOpenFxFrameInfo* frame_info,
    const struct MondrianOpenFxParameter* parameters, int parameter_count,
    const struct MondrianOpenFxSessionOptions* render_mode,
    struct MondrianOpenFxSession** session,
    const struct MondrianOpenFxInvocationControl* control,
    struct MondrianOpenFxSession** retired)
#ifdef __cplusplus
    noexcept
#endif
    ;

// A successful render returns the representation negotiated by clip preferences.
// Pixels remain in that representation until the Rust adapter boundary.
enum MondrianOpenFxOutputAlpha {
    MONDRIAN_OPENFX_ALPHA_INVALID = -1,
    MONDRIAN_OPENFX_ALPHA_STRAIGHT = 0,
    MONDRIAN_OPENFX_ALPHA_PREMULTIPLIED = 1,
    MONDRIAN_OPENFX_ALPHA_OPAQUE = 2
};

struct MondrianOpenFxLiveProgress {
  uint64_t owner, invocation, generation;
  int active;
  double fraction;
  struct MondrianOpenFxNotice label;
};
// Borrowed only within this render call. Callback context and all legal spawned
// callback computations remain live until the action returns. No SDK pointer
// or borrowed parent FnMut crosses into this thread-safe bounded POD seam.
struct MondrianOpenFxLiveQuestion {
  uint64_t owner, invocation;
  struct MondrianOpenFxNotice text;
};
struct MondrianOpenFxInvocationControl {
  const void* context;
  int (*abort)(const void*);
  int (*progress)(const void*, const struct MondrianOpenFxLiveProgress*);
  // Exactly 0 for ordinary frame work, 1 only for proved active effect GUI work.
  int gui_open;
  int interactive_render;
  int question_work;
  int (*question)(const void*, const struct MondrianOpenFxLiveQuestion*);
  // Replace the viewport scratch charge. The first request has previous=0;
  // during a tiled CPU render an explicit Output fetch may grow that grant.
  // 1 grants the exact payload, 0 refuses it, -1 aborts the current work.
  int (*acquire_memory)(const void*, size_t previous, size_t required);
  // Report a completed idle OpenCL release before later allocation callbacks.
  int (*device_backing_released)(const void*, size_t);
  // Repeatable grant for the total live backing of both memory suites.
  // The parent answers the currently executing action before heap allocation.
  bool (*acquire_suite_memory)(const void*, size_t)
#ifdef __cplusplus
      noexcept
#endif
      ;
  // Class-scoped instance admission immediately before CreateInstance.
  // 1 admits, 0 reports a single-instance conflict, 2 reports conflicting
  // live RenderUnsafe declarations, and -1 aborts.
  int (*admit_instance)(const void*, int single_instance, int exclusive_render);
  // Enter (1) waits for the class grant. Leave (0) reports native Render return.
  int (*render_access)(const void*, int enter);
};

// Additive native Clip-table seam. selected_context 0 (Filter) and 2 (Retimer)
// require exactly Source; its complete image geometry is independent of output
// staging. Their single-image domain role and legacy eager entry stay intact.
// Context 3 (Transition) requires
// SourceFrom/SourceTo and the explicit host-owned Transition Double. Context 4
// (General) binds actual declared names; omitted clips must be optional, and
// zero connected inputs are legal. Only this profile admits context 3 or 4;
// legacy discovery/create keep their existing capability contract. General
// native ABI support does not imply Product Catalog/graph/author admission.
// FrameInfo describes output staging; each input retains its own geometry/range,
// alpha/PAR and provider. No named input/view/provider address survives the call.
// This is not Product Catalog/graph admission. The caller owns all simultaneous
// backing and its existing memory/stop budget; it must serialize calls.
int mondrian_openfx_session_create_named(
    const char* binary, const char* bundle, const char* identifier,
    uint32_t version_major, uint32_t version_minor, int selected_context,
    const uint8_t* image_namespace, size_t output_frame_bytes,
    const struct MondrianOpenFxFrameInfo* frame_info,
    const struct MondrianOpenFxNamedInput* inputs, size_t input_count,
    const struct MondrianOpenFxParameter* parameters, int parameter_count,
    const struct MondrianOpenFxInvocationControl* control,
    const struct MondrianOpenFxSessionOptions* render_mode,
    struct MondrianOpenFxSession** session, struct MondrianOpenFxSession** retired)
#ifdef __cplusplus
    noexcept
#endif
    ;

// RoD is effect support, not the bounds of a particular allocated image.
// This query runs the existing parameter/preferences/RoD preparation on the
// same instance, including legal input callbacks, but no Begin/Render/End.
struct MondrianOpenFxOutputDomain {
  double canonical_rod[4];
  int pixel_rod[4];
};
// The actual queue reports one import route. For a GL route the UUIDs
// identify the GL endpoint that imports from Vulkan.
enum MondrianOpenFxOpenClImportHandle {
  MONDRIAN_OPENFX_OPENCL_IMPORT_NONE = 0,
  MONDRIAN_OPENFX_OPENCL_IMPORT_OPAQUE_FD = 1,
  MONDRIAN_OPENFX_OPENCL_IMPORT_OPAQUE_WIN32 = 2,
  MONDRIAN_OPENFX_OPENCL_IMPORT_GL_OPAQUE_FD = 3,
  MONDRIAN_OPENFX_OPENCL_IMPORT_GL_OPAQUE_WIN32 = 4,
  MONDRIAN_OPENFX_OPENCL_IMPORT_DX12_TEXTURE = 5,
};
struct MondrianOpenFxOpenClBufferInterop {
  uint8_t device_uuid[16];
  uint8_t driver_uuid[16];
  uint32_t import_handle;
  uint64_t dx12_adapter_luid; // DX12 route only; both UUIDs are zero.
};

// Device-local output owned by the caller. Handles are borrowed for import
// during this invocation. Vulkan uses a binary semaphore. DX12 uses a
// single-writer completion fence; the renderer opens the initialized texture
// only after successful return.
struct MondrianOpenFxOpenClOutput {
  struct MondrianOpenFxOpenClBufferInterop identity;
  uintptr_t memory;
  uintptr_t semaphore;
  size_t allocation_bytes;
  uint32_t dedicated; // Vulkan dedicated allocation, required for GL import metadata.
};

// Complete image in the negotiated native components and scalar encoding.
// Support and allocated bounds are distinct facts even when equal here.
// CPU target rows are top-down; device targets are bottom-up. row_bytes is
// the logical packed stride. An external surface owns its physical row stride.
// Empty support has zero bounds/bytes/row_bytes.
struct MondrianOpenFxOutputImageSpec {
  struct MondrianOpenFxOutputDomain domain;
  int bounds[4];
  size_t bytes;
  size_t row_bytes;
  int alpha;
  int components;
  int depth;
  // The negotiated Source depth prices the device buffers independently of Output.
  // A nonzero depth also identifies packed bottom-up rows in the image target.
  // CPU image targets and the separate viewport ABI are top-down.
  int device_source_depth;
  // Action-local device buffers, in addition to CPU backing and ROI scratch.
  size_t backend_bytes;
  // Zero unless this complete Float32 RGBA Output can publish to an IOSurface.
  uint64_t metal_device_registry_id;
  // Zero unless the full Float32 RGBA result has a matching OpenCL import pair.
  struct MondrianOpenFxOpenClBufferInterop opencl_buffer_interop;
};
struct MondrianOpenFxOutputTargetProvider {
  const void* context;
  // Called once before Begin/Render, never for empty publication. The caller admits
  // all simultaneous backing through its original memory authority. The
  // fourth argument reports matching device backing already owned by this
  // session. 1 grants either a writable raster or the one optional Metal target.
  // 2 also grants retaining the complete device working set after success.
  // 0 refuses before DSP; other results abort. No unwind may cross this callback.
  // Spec is callback-borrowed. Returned storage stays live through API return;
  // ownership never transfers to C++, and no target address survives the call.
  // This serialized host callback must not call plugin code or reenter session.
  int (*acquire)(const void*, const struct MondrianOpenFxOutputImageSpec*, void**, size_t, size_t*);
  // Optional four signed edges in the same bottom-up pixel plane as pixel_rod.
  // The callback admits complete scratch when spec.bounds is a strict subset.
  const int* requested_region;
  // Optional borrowed descriptor of this target's exclusive, page-rounded macOS
  // backing. Valid after acquire, through native return. Never passed to a plugin.
  int (*backing_fd)(const void*);
  // Optional borrowed IOSurfaceRef. A grant with this target leaves raster data
  // and capacity zero. Only the host's final Metal copy can write the surface.
  // This loan is settled by the native return; the consumer still validates pixels.
  void* (*metal_surface)(const void*);
  // Optional external OpenCL buffer. A grant uses code 1 with null raster and
  // zero capacity. The completed result still needs consumer pixel validation.
  const struct MondrianOpenFxOpenClOutput* (*opencl_output)(const void*);
};
// Same instance/prelude/actions as render. The supplied target receives the
// complete selected image, without viewport projection. Staging may be modified
// on failure; publication requires status0 and RENDER_IMAGE completion. The
// result spec is cleared for every refusal/failure. No transport/Core admission
// is implied by this native seam.
int mondrian_openfx_session_render_image(
    struct MondrianOpenFxSession* session, const void* input, size_t frame_bytes,
    const struct MondrianOpenFxFrameInfo* frame_info,
    const struct MondrianOpenFxParameter* parameters, int parameter_count,
    struct MondrianOpenFxRenderReport* report,
    const struct MondrianOpenFxInvocationControl* control,
    struct MondrianOpenFxNativeDiagnostic* diagnostic,
    const struct MondrianOpenFxSourceFrame* sources, size_t source_count,
    const struct MondrianOpenFxSourceProvider* provider,
    const struct MondrianOpenFxNamedInput* inputs, size_t input_count,
    const struct MondrianOpenFxOutputTargetProvider* target,
    struct MondrianOpenFxOutputImageSpec* image)
#ifdef __cplusplus
    noexcept
#endif
    ;
// Pure grid conversion for sources whose support is defined by raster edges.
int mondrian_openfx_canonical_region_from_pixel_bounds(
    const struct MondrianOpenFxSourceBounds* pixels, double par, double sx, double sy,
    double* canonical)
#ifdef __cplusplus
    noexcept
#endif
    ;
// Source geometry validation carries no full-image allocation requirement.
int mondrian_openfx_source_support_matches_pixel_bounds(
    const struct MondrianOpenFxSourceBounds* pixels, const double* canonical,
    double par, double sx, double sy)
#ifdef __cplusplus
    noexcept
#endif
    ;
// Pure bounded validation using the producer's exact canonical-grid inversion.

int mondrian_openfx_output_domain_matches_sampling(
    const struct MondrianOpenFxOutputDomain* domain, double par, double sx, double sy)
#ifdef __cplusplus
    noexcept
#endif
    ;
int mondrian_openfx_session_query_output_domain(
    struct MondrianOpenFxSession* session, const void* input, size_t frame_bytes,
    const struct MondrianOpenFxFrameInfo* frame_info,
    const struct MondrianOpenFxParameter* parameters, int parameter_count,
    struct MondrianOpenFxRenderReport* report,
    const struct MondrianOpenFxInvocationControl* control,
    struct MondrianOpenFxNativeDiagnostic* diagnostic,
    const struct MondrianOpenFxSourceFrame* sources, size_t source_count,
    const struct MondrianOpenFxSourceProvider* provider,
    const struct MondrianOpenFxNamedInput* inputs, size_t input_count,
    struct MondrianOpenFxOutputDomain* domain)
#ifdef __cplusplus
    noexcept
#endif
    ;

int mondrian_openfx_session_render_named(
    struct MondrianOpenFxSession* session, void* output, size_t output_frame_bytes,
    const struct MondrianOpenFxFrameInfo* frame_info,
    const struct MondrianOpenFxNamedInput* inputs, size_t input_count,
    const struct MondrianOpenFxParameter* parameters, int parameter_count,
    struct MondrianOpenFxRenderReport* report,
    const struct MondrianOpenFxInvocationControl* control,
    struct MondrianOpenFxNativeDiagnostic* diagnostic)
#ifdef __cplusplus
    noexcept
#endif
    ;

// Output is caller-owned staging storage, valid only when status is zero.
// Native actions may modify staging on failure; publication belongs to Rust.
int mondrian_openfx_session_render(
    struct MondrianOpenFxSession* session, const void* input, void* output,
    size_t frame_bytes, const struct MondrianOpenFxFrameInfo* frame_info,
    const struct MondrianOpenFxParameter* parameters, int parameter_count,
    struct MondrianOpenFxRenderReport* report,
    const struct MondrianOpenFxInvocationControl* control,
    struct MondrianOpenFxNativeDiagnostic* diagnostic) // null: no timing clocks
#ifdef __cplusplus
    noexcept
#endif
    ;

// Same execution/owner as session_render. Temporal input must be declared by the
// effect and Clip; array/backings outlive this call. No source address is retained.
int mondrian_openfx_session_render_sources(
    struct MondrianOpenFxSession* session, const void* input, void* output,
    size_t frame_bytes, const struct MondrianOpenFxFrameInfo* frame_info,
    const struct MondrianOpenFxParameter* parameters, int parameter_count,
    struct MondrianOpenFxRenderReport* report,
    const struct MondrianOpenFxInvocationControl* control,
    struct MondrianOpenFxNativeDiagnostic* diagnostic,
    const struct MondrianOpenFxSourceFrame* sources, size_t source_count)
#ifdef __cplusplus
    noexcept
#endif
    ;

int mondrian_openfx_session_render_resolved(
    struct MondrianOpenFxSession* session, const void* input, void* output,
    size_t frame_bytes, const struct MondrianOpenFxFrameInfo* frame_info,
    const struct MondrianOpenFxParameter* parameters, int parameter_count,
    struct MondrianOpenFxRenderReport* report,
    const struct MondrianOpenFxInvocationControl* control,
    struct MondrianOpenFxNativeDiagnostic* diagnostic,
    const struct MondrianOpenFxSourceFrame* sources, size_t source_count,
    const struct MondrianOpenFxSourceProvider* provider)
#ifdef __cplusplus
    noexcept
#endif
    ;

// Synchronous, host-only scan on the current action's idle callback lanes.
// No plugin calls, locks or host services are permitted from scan. False
// requests serial validation on the calling thread.
bool mondrian_openfx_scan_source(void (*scan)(unsigned, unsigned, void*), void* context)
#ifdef __cplusplus
    noexcept
#endif
    ;

// Logical controlled callback stack, guard and fixed suite state reservation.
// Returns zero if this platform cannot configure the declared reservation.
size_t mondrian_openfx_thread_resident_bytes(uint32_t callback_workers)
#ifdef __cplusplus
    noexcept
#endif
    ;

/** Close the real generic GUI on the existing instance, without a render. */
int mondrian_openfx_session_close_gui(struct MondrianOpenFxSession* session,
    struct MondrianOpenFxFeedback* feedback, int* invoked)
#ifdef __cplusplus
  noexcept
#endif
;

enum MondrianOpenFxOverlayContent {
  MONDRIAN_OPENFX_OVERLAY_NONE = 0,
  MONDRIAN_OPENFX_OVERLAY_COMMANDS = 1,
  MONDRIAN_OPENFX_OVERLAY_LEGACY_RASTER = 2,
};

struct MondrianOpenFxOverlayGeometry {
  double pixel_scale[2];
  double viewport_size[2];
  float palette[7][4];
};

enum MondrianOpenFxOverlayInputKind {
  MONDRIAN_OPENFX_OVERLAY_GAIN_FOCUS = 0,
  MONDRIAN_OPENFX_OVERLAY_LOSE_FOCUS,
  MONDRIAN_OPENFX_OVERLAY_PEN_DOWN,
  MONDRIAN_OPENFX_OVERLAY_PEN_MOTION,
  MONDRIAN_OPENFX_OVERLAY_PEN_UP,
  MONDRIAN_OPENFX_OVERLAY_KEY_DOWN,
  MONDRIAN_OPENFX_OVERLAY_KEY_REPEAT,
  MONDRIAN_OPENFX_OVERLAY_KEY_UP
};

// A failed synchronization invalidates the native owner, not the project snapshot.
enum { MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED = -120 };

enum MondrianOpenFxKeyEditGroup {
  MONDRIAN_OPENFX_KEY_EDIT_NONE,
  MONDRIAN_OPENFX_KEY_EDIT_BEGIN,
  MONDRIAN_OPENFX_KEY_EDIT_CONTINUE,
  MONDRIAN_OPENFX_KEY_EDIT_END,
};

struct MondrianOpenFxOverlayInput {
  double canonical[2];
  int viewport[2];
  double pressure;
  int kind;
  int authoring;
  uint64_t gesture;
  int key_symbol;
  const char* key_text;
  size_t key_text_bytes;
};

enum MondrianOpenFxOverlayEditKind {
  MONDRIAN_OPENFX_PARAMETER_DOUBLE = 1,
  MONDRIAN_OPENFX_PARAMETER_BOOLEAN = 2,
  MONDRIAN_OPENFX_PARAMETER_INTEGER = 3,
  MONDRIAN_OPENFX_PARAMETER_CHOICE = 4,
  MONDRIAN_OPENFX_PARAMETER_STR_CHOICE = 5,
  MONDRIAN_OPENFX_PARAMETER_STRING = 6,
  MONDRIAN_OPENFX_PARAMETER_CUSTOM = 13,
  MONDRIAN_OPENFX_PARAMETER_BYTES = 14,
  // Value and layout kinds share the description callback's discriminant.
  MONDRIAN_OPENFX_DESCRIPTION_PUSH_BUTTON,
  MONDRIAN_OPENFX_DESCRIPTION_GROUP,
  MONDRIAN_OPENFX_PARAMETER_PARAMETRIC,
  MONDRIAN_OPENFX_PARAMETRIC_REMOVE_KEY,
  MONDRIAN_OPENFX_PARAMETRIC_REPLACE
};
struct MondrianOpenFxParametricKeyView {
  double time;
  const void* shape;
};
struct MondrianOpenFxParametricReplacementView {
  const void* base;
  const struct MondrianOpenFxParametricKeyView* keys;
  size_t key_count;
};
// Called synchronously with one final value per authored parameter. The kind
// uses the same encoding as MondrianOpenFxParameter. The numeric storage
// borrows four doubles, and the optional text borrows its declared byte count.
// StrChoice and Custom supply text. Custom may supply zero bytes.
// The value kind selects UTF-8 with its byte length, or a borrowed Parametric
// snapshot with zero byte length. REMOVE_KEY supplies only an exact key time.
// REPLACE borrows a complete ordered Parametric value and key table.
// The sink retains no native pointers from the callback.
typedef int (*MondrianOpenFxOverlayEditEmit)(void*, const char*, size_t, int, const double*, const void*, size_t,
                                            const double* keyTime);
enum {
  MONDRIAN_OPENFX_BYTES_SET = 0,
  MONDRIAN_OPENFX_BYTES_REMOVE_KEY = 1,
  MONDRIAN_OPENFX_BYTES_REPLACE = 2,
  MONDRIAN_OPENFX_BYTES_REPLACEMENT_KEY = 3
};
// Byte edits are synchronous. REPLACE carries the static value and is
// followed by the replacement's ordered keys for the same parameter.
// REPLACE with a time instead references that key as the static value.
typedef int (*MondrianOpenFxBytesEditEmit)(void*, const char*, size_t, const double*, int,
                                           const unsigned char*, size_t);
typedef int (*MondrianOpenFxOverlayLabelEmit)(void*, const char*, size_t);

struct MondrianOpenFxOverlayCommand {
  float colour[4];
  float line_width;
  int stipple;
  int primitive;
  const void* points;
  size_t point_count;
  const char* text;
  size_t text_bytes;
  int text_alignment;
};

typedef int (*MondrianOpenFxOverlayEmit)(void*, const struct MondrianOpenFxOverlayCommand*);

struct MondrianOpenFxParametricView {
  double bounds[4];
  uint32_t width;
  uint32_t height;
};

int mondrian_openfx_session_draw_parametric_background(struct MondrianOpenFxSession*,
    const char* name, size_t name_bytes, const struct MondrianOpenFxParametricView*,
    uint8_t* rgba, size_t bytes, int* redraw, struct MondrianOpenFxFeedback*, int* reported)
#ifdef __cplusplus
  noexcept
#endif
;

// Draw uses the instance's retained render time and scale. The sink borrows
// each payload only until it returns. Publish the batch only on kOfxStatOK.
int mondrian_openfx_session_draw_overlay(struct MondrianOpenFxSession*,
    const struct MondrianOpenFxOverlayGeometry*, void*, MondrianOpenFxOverlayEmit,
    size_t commands, size_t points, size_t text_bytes, int* redraw,
    struct MondrianOpenFxFeedback*, int* reported)
#ifdef __cplusplus
  noexcept
#endif
;

// This describes the selected context's actual entry. V2 takes precedence
// when both entries exist. No plugin action or GPU allocation is performed.
int mondrian_openfx_session_overlay_content(struct MondrianOpenFxSession*)
#ifdef __cplusplus
  noexcept
#endif
;

// OFX OK when ready, ReplyDefault while preparing, an error on refusal.
int mondrian_openfx_session_prepare_legacy_overlay(struct MondrianOpenFxSession*)
#ifdef __cplusplus
  noexcept
#endif
;

// The caller lends a full viewport-sized top-down RGBA8 target. The six
// values map native canonical coordinates to GL clip coordinates. The
// target may be consumed only on kOfxStatOK.
int mondrian_openfx_session_draw_legacy_overlay(struct MondrianOpenFxSession*,
    const struct MondrianOpenFxOverlayGeometry*, const double projection[6],
    uint32_t width, uint32_t height, uint8_t* rgba, size_t bytes, int* redraw,
    struct MondrianOpenFxFeedback*, int* reported)
#ifdef __cplusplus
  noexcept
#endif
;

int mondrian_openfx_session_input_overlay(struct MondrianOpenFxSession*,
    const struct MondrianOpenFxOverlayGeometry*, const struct MondrianOpenFxOverlayInput*,
    void*, MondrianOpenFxOverlayEditEmit, MondrianOpenFxBytesEditEmit,
    MondrianOpenFxOverlayLabelEmit, int captureKeyframes, int* redraw, int* keyEditGroup,
    struct MondrianOpenFxFeedback*, int* reported)
#ifdef __cplusplus
  noexcept
#endif
;

int mondrian_openfx_session_capture_private_state(struct MondrianOpenFxSession*,
    void*, MondrianOpenFxOverlayEditEmit, MondrianOpenFxBytesEditEmit,
    struct MondrianOpenFxFeedback*, int* reported)
#ifdef __cplusplus
  noexcept
#endif
;
// Invoke a declared PushButton at the idle session's current frame. Publish
// any parameter side effects only through the private edit transaction.
int mondrian_openfx_session_press_button(struct MondrianOpenFxSession*, const char* name, size_t name_length,
    void*, MondrianOpenFxOverlayEditEmit, MondrianOpenFxBytesEditEmit,
    struct MondrianOpenFxFeedback*, int* reported)
#ifdef __cplusplus
  noexcept
#endif
;
int mondrian_openfx_session_close_overlay(struct MondrianOpenFxSession*,
    struct MondrianOpenFxFeedback*, int* reported)
#ifdef __cplusplus
  noexcept
#endif
;

// Close OFX actions on an idle session. The caller must next destroy it.
// The final module reference and the host remain owned by the session.
void mondrian_openfx_session_close_actions(struct MondrianOpenFxSession* session)
#ifdef __cplusplus
    noexcept
#endif
    ;

// Serialized idle action. Returns the previously settled capacity released.
size_t mondrian_openfx_session_release_idle_device_backing(struct MondrianOpenFxSession* session)
#ifdef __cplusplus
    noexcept
#endif
    ;

void mondrian_openfx_session_destroy(struct MondrianOpenFxSession* session)
#ifdef __cplusplus
    noexcept
#endif
    ;

#ifdef __cplusplus
}
#endif

#endif
