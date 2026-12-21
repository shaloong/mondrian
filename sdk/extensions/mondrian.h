// Mondrian API 1. Shared batch values; md_transform/md_propose are Wasm callbacks.
#ifndef MONDRIAN_GUEST_V1_H
#define MONDRIAN_GUEST_V1_H
#include <stdint.h>

enum {
    MD_POSITION = 1, MD_SCALE = 2, MD_ANCHOR = 4, MD_ROTATION = 8,
    MD_OPACITY = 16, MD_START = 32, MD_END = 64, MD_DURATION = 128,
    MD_MAX_ROWS = 32
};

typedef struct {
    float position[2], scale[2], anchor[2], rotation_degrees, opacity;
} MdTransform;

// Exact seconds. An undeclared time has denominator zero.
typedef struct { int64_t numerator, denominator; } MdTime;
typedef struct { MdTime timeline_start, timeline_end, duration; } MdTiming;

typedef struct {
    uint32_t count, reads, writes;
    const MdTransform *input;
    const MdTiming *timing; // Null unless at least one time field was requested.
} MdBatch;

typedef struct {
    MdTransform values;
    uint32_t fields; // Set to the fields supplied for this row.
} MdProposal;

// Supply the callback selected by the manifest. Components start at zero.
float md_transform(uint32_t component, float value);
// Output starts at zero. Return nonzero to reject the entire batch.
int md_propose(const MdBatch *batch, MdProposal *output);

#endif
