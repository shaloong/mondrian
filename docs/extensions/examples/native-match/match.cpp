#include "native.h"
#include <algorithm>
#include <string_view>

int md_native_propose(const char *entry, const MdBatch *batch, MdProposal *output) {
    if (std::string_view(entry) != "match-scale" || !batch->count ||
        !(batch->reads & MD_SCALE) || batch->writes != MD_SCALE) return 1;
    std::for_each(output, output + batch->count, [&](MdProposal &proposal) {
        proposal.fields = MD_SCALE;
        std::copy_n(batch->input[0].scale, 2, proposal.values.scale);
    });
    return 0;
}
