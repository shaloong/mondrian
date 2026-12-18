// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <memory>

namespace MondrianOpenFx {

// One serial native worker owns this compatibility context for its lifetime.
// A successful Draw returns a tightly packed, top-down RGBA8 image. The caller
// owns the storage and may publish it only after draw() returns true.
class LegacyGlSurface {
  struct Impl;
  std::unique_ptr<Impl> impl_;
  bool retainRaster_;

public:
  enum class Backing { Retained, Invocation };
  enum class Preparation { Pending, Ready, Unavailable };
  explicit LegacyGlSurface(Backing = Backing::Retained);
  ~LegacyGlSurface();
  LegacyGlSurface(const LegacyGlSurface&) = delete;
  LegacyGlSurface& operator=(const LegacyGlSurface&) = delete;

  using Draw = bool (*)(void*);
  // Prepare only the host context. Plugin callbacks stay on the owner thread.
  Preparation prepare();
  bool isPreparing() const noexcept;
  // Row-major 2D affine from canonical coordinates to GL clip coordinates.
  // Projection keeps modelview identity and the OpenGL depth convention.
  using ClipProjection = std::array<double, 6>;
  // Only an already-created surface can run a resource cleanup action.
  bool withCurrent(Draw action, void* context);
  bool draw(std::uint32_t width, std::uint32_t height,
            const std::array<double, 4>& axes, std::uint8_t* rgba,
            std::size_t bytes, Draw drawBackground, void* context);
  bool drawProjected(std::uint32_t width, std::uint32_t height,
                     const ClipProjection&, std::uint8_t* rgba,
                     std::size_t bytes, Draw draw, void* context);
};

}
