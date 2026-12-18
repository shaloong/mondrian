#include <CommonCrypto/CommonDigest.h>
#include <cstdint>
#include <new>

extern "C" void* mondrian_openfx_sha256_create() noexcept {
    auto* context = new (std::nothrow) CC_SHA256_CTX{};
    if (context) {
        CC_SHA256_Init(context);
    }
    return context;
}

extern "C" void mondrian_openfx_sha256_update(
    void* context, const std::uint8_t* bytes, std::uint32_t length) noexcept {
    CC_SHA256_Update(static_cast<CC_SHA256_CTX*>(context), bytes, length);
}

extern "C" void mondrian_openfx_sha256_digest(
    const void* context, std::uint8_t* bytes) noexcept {
    // Finalize a copy so observing the digest leaves the read resumable.
    auto copy = *static_cast<const CC_SHA256_CTX*>(context);
    CC_SHA256_Final(bytes, &copy);
}

extern "C" void mondrian_openfx_sha256_destroy(void* context) noexcept {
    delete static_cast<CC_SHA256_CTX*>(context);
}
