// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Test input construction, not an oracle for queried plugin results.
#ifndef MONDRIAN_TEST_SOURCE_SUPPORT_H
#define MONDRIAN_TEST_SOURCE_SUPPORT_H
#include "render.h"
#include "image_domain.h"
#include <stdexcept>
inline MondrianOpenFxSourceFrame rasterSource(MondrianOpenFxSourceFrame value,
    double sx = 1, double sy = 1) {
  OfxRectD canonical{};
  if (!MondrianOpenFx::canonicalRegionOfDefinition(
      {value.rod.x1,value.rod.y1,value.rod.x2,value.rod.y2}, value.pixelAspectRatio, {sx,sy}, canonical)) {
    throw std::invalid_argument("invalid raster source fixture");
  }
  value.canonical_rod[0] = canonical.x1; value.canonical_rod[1] = canonical.y1;
  value.canonical_rod[2] = canonical.x2; value.canonical_rod[3] = canonical.y2;
  return value;
}
inline MondrianOpenFxSourceGeometry sourceGeometry(const MondrianOpenFxSourceFrame& value) {
  return {value.time, value.rod.x1, value.rod.y1,
      value.rod.x2 - value.rod.x1, value.rod.y2 - value.rod.y1, value.pixelAspectRatio,
      {value.canonical_rod[0], value.canonical_rod[1], value.canonical_rod[2], value.canonical_rod[3]}};
}
#endif
