#include "native.h"
#include <string.h>

int md_native_propose(const char *entry, const MdBatch *batch, MdProposal *output) {
    if (strcmp(entry, "match-scale") || !batch->count || !(batch->reads & MD_SCALE)
        || batch->writes != MD_SCALE) return 1;
    for (uint32_t row = 0; row < batch->count; ++row) {
        output[row].fields = MD_SCALE;
        output[row].values.scale[0] = batch->input[0].scale[0];
        output[row].values.scale[1] = batch->input[0].scale[1];
    }
    return 0;
}
