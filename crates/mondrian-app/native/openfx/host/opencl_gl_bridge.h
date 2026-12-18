// SPDX-License-Identifier: BSD-3-Clause
#pragma once

#include <cstddef>
#include <cstdint>
#include <memory>
#include <type_traits>

struct MondrianOpenFxVulkanDevice;
struct MondrianOpenFxOpenClOutput;

namespace MondrianOpenFx {

// A private, serial GL context on the exact Vulkan device/driver. This object
// outlives the sharing OpenCL context, queue and every imported output.
class OpenClGlBridge {
  struct Impl;
  std::unique_ptr<Impl> impl;
  using Action = bool (*)(void*, std::intptr_t, std::intptr_t, std::intptr_t);
  bool runCurrent(Action action, void* opaque);

public:
  explicit OpenClGlBridge(const MondrianOpenFxVulkanDevice& expected);
  ~OpenClGlBridge();
  bool ready() const noexcept;

  template<class Callback>
  bool withCurrent(Callback&& callback) {
    return runCurrent([](void* arg, std::intptr_t context, std::intptr_t displayKey,
                         std::intptr_t display) {
      return (*static_cast<std::remove_reference_t<Callback>*>(arg))(context, displayKey, display);
    }, std::addressof(callback));
  }

  class Output {
    OpenClGlBridge& bridge;
    unsigned memory = 0, semaphore = 0, externalBuffer = 0, stagingBuffer = 0;
    std::size_t bytes;
  public:
    Output(OpenClGlBridge& owner, std::size_t bytes);
    Output(const Output&) = delete;
    ~Output();
    bool importAndWait(const MondrianOpenFxOpenClOutput& loan);
    unsigned buffer() const noexcept { return externalBuffer; }
    unsigned allocateStaging();
    // Call only after OpenCL released the GL object and retired that operation.
    bool signalReturn() noexcept;
    // Keep GL resources with the context if OpenCL could not establish release.
    void abandon() noexcept { memory = semaphore = externalBuffer = stagingBuffer = 0; }
  };
};
}
