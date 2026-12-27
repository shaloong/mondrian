#ifndef MONDRIAN_OPENFX_DEVICE_FRAME_LAYOUT_H
#define MONDRIAN_OPENFX_DEVICE_FRAME_LAYOUT_H

#include <algorithm>
#include <cstddef>
#include <cstring>
#include <limits>
#include <stdexcept>

namespace MondrianOpenFx {
  // GPU buffers contain complete bottom-up rows. The Source and Output
  // clips can have different negotiated widths in bytes per row.
  class DeviceFrameLayout {
    size_t sourceStride;
    size_t outputStride;
    size_t rowCount;

  public:
    DeviceFrameLayout(size_t sourceRowBytes, size_t outputRowBytes, size_t rows)
        : sourceStride(sourceRowBytes), outputStride(outputRowBytes), rowCount(rows) {
      const size_t longest = std::max(sourceStride, outputStride);
      // Metal blit operations need four-byte-aligned transfers. Bound the
      // largest working set (OpenCL Source + Output + shared host staging).
      if (!sourceStride || !outputStride || !rowCount || sourceStride % 4 ||
          outputStride % 4 || rowCount > std::numeric_limits<size_t>::max() / 3 / longest) {
        throw std::invalid_argument("invalid OpenFX device frame layout");
      }
    }

    size_t sourceBytes() const noexcept { return sourceStride * rowCount; }
    size_t sourceRowBytes() const noexcept { return sourceStride; }
    size_t rows() const noexcept { return rowCount; }
    size_t outputBytes() const noexcept { return outputStride * rowCount; }
    size_t outputRowBytes() const noexcept { return outputStride; }
    size_t stagingBytes() const noexcept { return std::max(sourceBytes(), outputBytes()); }
    size_t metalBytes() const noexcept { return stagingBytes() + outputBytes(); }
    size_t openClBytes(bool borrowedStaging = false) const noexcept {
      return sourceBytes() + outputBytes() + (borrowedStaging ? 0 : stagingBytes());
    }

    void stageSourceRows(void* destination, const void* topDownSource,
                         size_t firstRow, size_t rows) const noexcept {
      auto* out = static_cast<unsigned char*>(destination);
      const auto* source = static_cast<const unsigned char*>(topDownSource);
      for (size_t y = 0; y < rows; ++y) {
        std::memcpy(out + y * sourceStride,
                    source + (rowCount - 1 - firstRow - y) * sourceStride, sourceStride);
      }
    }

    void stageSource(void* destination, const void* topDownSource) const noexcept {
      stageSourceRows(destination, topDownSource, 0, rowCount);
    }
  };
}

#endif
