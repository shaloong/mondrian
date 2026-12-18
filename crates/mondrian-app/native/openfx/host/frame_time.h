// Inclusive native image-frame labels and exact fractional query/render times.
#ifndef MONDRIAN_OPENFX_FRAME_TIME_H
#define MONDRIAN_OPENFX_FRAME_TIME_H
#include <cmath>
#include <limits>

namespace MondrianOpenFx {
// Clip metadata may describe an unbounded domain. Actual render/query times
// remain finite, and nominal bounds never authorize a producer fetch.
inline bool admitsNominalFrameRange(double first, double last) noexcept {
  return !std::isnan(first) && !std::isnan(last) &&
      first != std::numeric_limits<double>::infinity() &&
      last != -std::numeric_limits<double>::infinity() && first <= last;
}
inline bool admitsFrameSample(double first, double last, double time) noexcept {
  // Do not round query time or add one to a potentially large absolute origin.
  return std::isfinite(first) && std::isfinite(last) && std::isfinite(time) &&
      first <= last && time >= first && (time <= last || time - last < 1.0);
}
}
#endif
