// Public native batch-transform protocol 1 adapter for C11 / C++17.
// Link native.c into a native executable; see the developer guide.
#ifndef MONDRIAN_NATIVE_V1_H
#define MONDRIAN_NATIVE_V1_H
#include "mondrian.h"

#ifdef __cplusplus
extern "C" {
#endif
// Entry is the reviewed manifest entry. Return nonzero to reject all rows.
// Output is zero-initialized; set fields to the exact requested write mask.
// Standard output is owned by the protocol adapter.
int md_native_propose(const char *entry, const MdBatch *batch, MdProposal *output);
#ifdef __cplusplus
}
#endif
#endif
