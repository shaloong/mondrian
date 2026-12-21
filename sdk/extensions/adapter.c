// A single translation unit with the guest. No libc, WASI or host imports.
#include "mondrian.h"

#ifdef __cplusplus
extern "C" {
#else
#define static_assert _Static_assert
#endif

#if defined(MD_BATCH_V1)
static_assert(sizeof(MdTransform) == 32 && sizeof(MdTiming) == 48, "batch v1 layout");

// Each job gets a fresh instance. Copy fixed-size records, never alias
// variable-offset time bytes as typed objects or return a native pointer.
static unsigned char wire[MD_MAX_ROWS * (sizeof(MdTransform) + sizeof(MdTiming))];
static MdTransform inputs[MD_MAX_ROWS];
static MdTiming times[MD_MAX_ROWS];
static MdProposal proposals[MD_MAX_ROWS];

uint32_t buffer_v1(void) { return (uint32_t)(uintptr_t)wire; }
uint32_t timed_buffer_v1(void) { return buffer_v1(); }

uint32_t propose_v1(uint32_t count, uint32_t reads, uint32_t writes) {
    if (!count || count > MD_MAX_ROWS || !reads || reads > 255 || !writes || writes >= MD_START)
        return 1;
    const uint32_t timed = reads & (MD_START | MD_END | MD_DURATION);
    const unsigned char *time_block = wire + count * sizeof(MdTransform);
    for (uint32_t i = 0; i < count; ++i) {
        __builtin_memcpy(inputs + i, wire + i * sizeof(MdTransform), sizeof(MdTransform));
        if (timed)
            __builtin_memcpy(times + i, time_block + i * sizeof(MdTiming), sizeof(MdTiming));
    }
    const MdBatch batch = { count, reads, writes, inputs, timed ? times : 0 };
    if (md_propose(&batch, proposals) != 0)
        return 1;
    for (uint32_t i = 0; i < count; ++i) {
        if (proposals[i].fields != writes)
            return 1;
        __builtin_memcpy(wire + i * sizeof(MdTransform), &proposals[i].values, sizeof(MdTransform));
    }
    return 0;
}
#else
float transform(uint32_t component, float value) { return md_transform(component, value); }
#endif

#ifdef __cplusplus
}
#endif
