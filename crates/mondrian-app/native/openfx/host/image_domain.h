// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#ifndef MONDRIAN_OPENFX_IMAGE_DOMAIN_H
#define MONDRIAN_OPENFX_IMAGE_DOMAIN_H
#include "ofxCore.h"
#include "raster_limits.h"
#include <algorithm>
#include <cstddef>
#include <cmath>
#include <cstdint>
#include <limits>

namespace MondrianOpenFx {
inline bool validImageSampling(double par, const OfxPointD& scale) {
  return std::isfinite(par) && par > 0 && std::isfinite(scale.x) && scale.x > 0 &&
      std::isfinite(scale.y) && scale.y > 0;
}
inline bool validCanonicalRegion(const OfxRectD& region) {
  return std::isfinite(region.x1) && std::isfinite(region.y1) &&
      std::isfinite(region.x2) && std::isfinite(region.y2) &&
      region.x1 <= region.x2 && region.y1 <= region.y2;
}
// Power-of-two balancing preserves ordinary binary64 multiply/divide rounding
// while avoiding overflow/underflow of an intermediate whose result is finite.
inline double scaledCoordinate(double value, double numerator, double denominator) {
  if (value == 0) { return value; }
  int valueExponent, numeratorExponent, denominatorExponent;
  const double v = std::frexp(value, &valueExponent);
  const double n = std::frexp(numerator, &numeratorExponent);
  const double d = std::frexp(denominator, &denominatorExponent);
  return std::scalbn((v * n) / d, valueExponent + numeratorExponent - denominatorExponent);
}
// Invert the very same canonical grid that the host emits. A value equal to an
// encoded integer boundary maps back to that boundary; an adjacent representable
// canonical value stays on its own side. This is ordering, not epsilon snapping.
// Search is bounded by the 32-bit pixel ABI and allocates no storage.
inline bool pixelCoordinateEdge(double value, double par, double scale, bool upper, int& pixel) {
  const auto canonical = [par, scale](double coordinate) {
    return scaledCoordinate(coordinate, par, scale);
  };
  const double minimum = std::numeric_limits<int>::min();
  const double maximum = std::numeric_limits<int>::max();
  if (value < canonical(minimum) || value > canonical(maximum)) { return false; }
  const auto assign = [&](int candidate) {
    const double encoded = canonical(candidate);
    // Aliased adjacent canonical encodings cannot identify this pixel boundary.
    if (!std::isfinite(encoded) || canonical(double(candidate) - 1) >= encoded ||
        canonical(double(candidate) + 1) <= encoded) { return false; }
    pixel = candidate;
    return true;
  };
  const double approximate = scaledCoordinate(value, scale, par);
  const double nearest = std::round(approximate);
  if (std::isfinite(nearest) && nearest >= minimum && nearest <= maximum &&
      canonical(nearest) == value) { return assign(int(nearest)); }
  // Most off-grid coordinates already have the right approximate integer.
  // Verify that bracket against the emitted grid instead of trusting rounded
  // multiplication, reserving the bounded search for the remaining cases.
  const double below = std::floor(approximate);
  if (std::isfinite(below) && below >= minimum && below < maximum) {
    const double start = canonical(below), end = canonical(below + 1);
    if (start <= value && value < end) {
      return assign(int(below) + (upper && value > start ? 1 : 0));
    }
  }
  int64_t low = std::numeric_limits<int>::min(), high = std::numeric_limits<int>::max();
  while (low < high) {
    const int64_t middle = low + (high - low + (upper ? 0 : 1)) / 2;
    const double encoded = canonical(double(middle));
    if (upper) {
      if (encoded < value) { low = middle + 1; } else { high = middle; }
    } else {
      if (encoded > value) { high = middle - 1; } else { low = middle; }
    }
  }
  return assign(int(low));
}
// Progressive image coordinates: canonical X = pixel X * PAR / SX,
// canonical Y = pixel Y / SY. PAR remains the sample shape at every density.
inline bool canonicalRegionOfDefinition(const OfxRectI& pixels, double par,
                                        const OfxPointD& scale, OfxRectD& canonical) {
  if (!validImageSampling(par, scale) || pixels.x1 > pixels.x2 || pixels.y1 > pixels.y2) { return false; }
  const OfxRectD result{scaledCoordinate(pixels.x1, par, scale.x), scaledCoordinate(pixels.y1, 1, scale.y),
                        scaledCoordinate(pixels.x2, par, scale.x), scaledCoordinate(pixels.y2, 1, scale.y)};
  const double coordinates[] = {result.x1, result.y1, result.x2, result.y2};
  for (double value : coordinates) {
    if (!std::isfinite(value)) { return false; }
  }
  // Empty support is valid metadata, not an image allocation. Preserve each
  // nonempty axis's strict encoding check; do not hide aliased pixel edges.
  if ((pixels.x1 < pixels.x2 && result.x1 >= result.x2) ||
      (pixels.y1 < pixels.y2 && result.y1 >= result.y2)) { return false; }
  canonical = result;
  return true;
}
inline bool pixelRegionOfDefinition(const OfxRectD& canonical, double par,
                                    const OfxPointD& scale,
                                    OfxRectI& pixels, size_t& count) {
  if (!validCanonicalRegion(canonical) || !validImageSampling(par, scale)) { return false; }
  // Empty canonical support remains empty even if its boundary is fractional.
  if (canonical.x1 == canonical.x2 || canonical.y1 == canonical.y2) {
    pixels = {0, 0, 0, 0}; count = 0; return true;
  }
  OfxRectI result{};
  if (!pixelCoordinateEdge(canonical.x1, par, scale.x, false, result.x1) ||
      !pixelCoordinateEdge(canonical.y1, 1, scale.y, false, result.y1) ||
      !pixelCoordinateEdge(canonical.x2, par, scale.x, true, result.x2) ||
      !pixelCoordinateEdge(canonical.y2, 1, scale.y, true, result.y2)) { return false; }
  const auto width = int64_t(result.x2) - result.x1;
  const auto height = int64_t(result.y2) - result.y1;
  if (width <= 0 || height <= 0 || width > kMaximumRasterAxis ||
      height > kMaximumRasterAxis) { return false; }
  pixels = result; count = size_t(width) * size_t(height); return true;
}
inline bool sameRegion(const OfxRectI& a, const OfxRectI& b) {
  return a.x1 == b.x1 && a.y1 == b.y1 && a.x2 == b.x2 && a.y2 == b.y2;
}
// Source support is an exact owner fact. Only its pixel enclosure is rounded.
// Empty metadata has no addressable raster; preserve its original empty shape.
inline OfxRectD sourceCanonicalRegion(const double* rod) noexcept {
  return {rod[0], rod[1], rod[2], rod[3]};
}
inline bool sourceSupportMatches(const OfxRectI& pixels, const double* rod,
    double par, const OfxPointD& scale) {
  const auto canonical = sourceCanonicalRegion(rod);
  if (!validImageSampling(par, scale) || !validCanonicalRegion(canonical) ||
      pixels.x1 > pixels.x2 || pixels.y1 > pixels.y2) { return false; }
  const bool empty = canonical.x1 == canonical.x2 || canonical.y1 == canonical.y2;
  if (pixels.x1 == pixels.x2 || pixels.y1 == pixels.y2) { return empty; }
  if (empty) { return false; }
  // Source metadata/regional views do not allocate the complete RoD. Keep
  // pixel inversion independent of the output target's full-allocation cap.
  OfxRectI enclosed{};
  return pixelCoordinateEdge(canonical.x1, par, scale.x, false, enclosed.x1) &&
      pixelCoordinateEdge(canonical.y1, 1, scale.y, false, enclosed.y1) &&
      pixelCoordinateEdge(canonical.x2, par, scale.x, true, enclosed.x2) &&
      pixelCoordinateEdge(canonical.y2, 1, scale.y, true, enclosed.y2) && sameRegion(pixels, enclosed);
}
// A view borrows an already admitted full raster. Its bounds describe only the
// addressable window; the complete image's RoD, row stride and backing persist.
// Clamp in canonical space first, using this time's actual image, not the
// current image/project canvas. No pixels or hypothetical full-RoD bytes arise.
inline bool imageViewBounds(const OfxRectI& rod, double par,
                            const OfxPointD& scale, const OfxRectD* requested,
                            bool tiled, OfxRectI& bounds, const OfxRectD& support) {
  if (!validImageSampling(par, scale) || rod.x1 >= rod.x2 || rod.y1 >= rod.y2) { return false; }
  if (requested && !validCanonicalRegion(*requested)) { return false; }
  bounds = rod;
  // OFX requires full RoD whenever either declaration excludes tiled images.
  if (!requested || !tiled) { return true; }
  if (!validCanonicalRegion(support)) { return false; }
  const OfxRectD clipped{
      std::clamp(requested->x1, support.x1, support.x2),
      std::clamp(requested->y1, support.y1, support.y2),
      std::clamp(requested->x2, support.x1, support.x2),
      std::clamp(requested->y2, support.y1, support.y2)};
  if (clipped.x1 == clipped.x2 || clipped.y1 == clipped.y2) { return false; }
  OfxRectI enclosing{};
  if (!pixelCoordinateEdge(clipped.x1, par, scale.x, false, enclosing.x1) ||
      !pixelCoordinateEdge(clipped.y1, 1, scale.y, false, enclosing.y1) ||
      !pixelCoordinateEdge(clipped.x2, par, scale.x, true, enclosing.x2) ||
      !pixelCoordinateEdge(clipped.y2, 1, scale.y, true, enclosing.y2)) { return true; }
  bounds = {std::clamp(enclosing.x1, rod.x1, rod.x2), std::clamp(enclosing.y1, rod.y1, rod.y2),
            std::clamp(enclosing.x2, rod.x1, rod.x2), std::clamp(enclosing.y2, rod.y1, rod.y2)};
  if (bounds.x1 >= bounds.x2 || bounds.y1 >= bounds.y2) { bounds = rod; }
  return true;
}
}
#endif
