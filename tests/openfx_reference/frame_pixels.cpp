// The actual native admission classifier must preserve the standard finite
// predicate for all exponent classes, both signs and NaN payload boundaries.
#include "named_inputs.h"
#include <array>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <iostream>

int main() {
  std::size_t checked = 0;
  std::size_t failures = 0;
  const auto check = [&](const std::array<std::uint32_t, 4>& bits) {
    OfxRGBAColourF pixel;
    static_assert(sizeof(pixel) == sizeof(bits));
    std::memcpy(&pixel, bits.data(), sizeof(pixel));
    const bool expected = std::isfinite(pixel.r) && std::isfinite(pixel.g) &&
                          std::isfinite(pixel.b) && std::isfinite(pixel.a);
    const bool actual = MondrianOpenFx::finiteFloatRgba(&pixel);
    if (actual != expected || std::memcmp(&pixel, bits.data(), sizeof(pixel)) != 0) {
      if (failures < 4) { std::cerr << "finite classification or unchanged-storage mismatch\n"; }
      ++failures;
    }
    ++checked;
  };
  // Zero/subnormal/normal/finite-maximum/Infinity and both signaling/quiet NaN
  // boundaries reach every RGBA lane, including negative values and alpha>1.
  for (unsigned lane = 0; lane < 4; ++lane) {
    for (std::uint32_t exponent = 0; exponent < 256; ++exponent) {
      for (std::uint32_t fraction : {0u, 1u, 0x3fffffu, 0x400000u, 0x7fffffu}) {
        for (std::uint32_t sign : {0u, 0x80000000u}) {
          std::array<std::uint32_t, 4> bits{0x80000000u, 0xc0200000u, 0x477fe000u, 0x3fa00000u};
          bits[lane] = sign | (exponent << 23) | fraction;
          check(bits);
        }
      }
    }
  }
  // Mixed lane classes also exercise short-circuit combinations. This fixed
  // integer generator constructs representations, never converts numeric values.
  std::uint32_t state = 0x23a749b1u;
  for (unsigned sample = 0; sample < 65536; ++sample) {
    std::array<std::uint32_t, 4> bits;
    for (auto& lane : bits) {
      state = state * 1664525u + 1013904223u;
      lane = state;
    }
    check(bits);
  }
  // Exercise every binary16 representation in packed and trailing lanes.
  // Start one byte into aligned storage so the word and sample loads are unaligned.
  alignas(uint64_t) std::array<unsigned char, 1 + 7 * sizeof(uint16_t)> row{};
  auto* samples = row.data() + 1;
  constexpr size_t bytes = row.size() - 1;
  const uint16_t finiteNeighbor = 0xfbffu; // largest finite negative magnitude
  for (size_t offset = 0; offset < bytes; offset += sizeof(finiteNeighbor)) {
    std::memcpy(samples + offset, &finiteNeighbor, sizeof(finiteNeighbor));
  }
  for (size_t lane = 0; lane < bytes / sizeof(uint16_t); ++lane) {
    for (uint32_t bits = 0; bits <= UINT16_MAX; ++bits) {
      const auto sample = static_cast<uint16_t>(bits);
      std::memcpy(samples + lane * sizeof(sample), &sample, sizeof(sample));
      const bool finite = bits < 0x7c00u || (bits >= 0x8000u && bits < 0xfc00u);
      if (MondrianOpenFx::finiteHalfSpan(samples, bytes) != finite) { ++failures; }
      ++checked;
    }
    std::memcpy(samples + lane * sizeof(uint16_t), &finiteNeighbor, sizeof(finiteNeighbor));
  }
  for (size_t length = 0; length <= bytes; ++length) {
    if (MondrianOpenFx::finiteHalfSpan(samples, length) != (length % 2 == 0)) { ++failures; }
  }
  // The compatibility viewport widens only samples admitted as finite.
  // Use the mathematical value as the oracle and compare bits to include -0.
  for (uint32_t bits = 0; bits <= UINT16_MAX; ++bits) {
    const int exponent = (bits >> 10) & 31;
    if (exponent == 31) { continue; }
    const int fraction = bits & 1023;
    const float magnitude = exponent == 0 ? std::ldexp(static_cast<float>(fraction), -24)
        : std::ldexp(static_cast<float>(fraction + 1024), exponent - 25);
    const float expected = bits & 0x8000u ? -magnitude : magnitude;
    const auto sample = static_cast<uint16_t>(bits);
    std::memcpy(samples, &sample, sizeof(sample));
    const float actual = MondrianOpenFx::promoteFiniteHalf(samples);
    if (std::memcmp(&actual, &expected, sizeof(actual)) != 0) { ++failures; }
    ++checked;
  }
  std::cout << "FramePixels: " << checked << " representations, " << failures << " failures\n";
  return failures == 0 ? 0 : 1;
}
