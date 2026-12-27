// SPDX-License-Identifier: BSD-3-Clause
#pragma once

#include "opencl_buffers.h"
#include <cstdint>
#include <limits>

#ifdef __linux__
#include <fcntl.h>
#include <unistd.h>
#endif

namespace MondrianOpenFx {
// Successful Linux imports consume a duplicate. Win32 imports only borrow the
// original NT handle, which stays owned by the worker's transport attachment.
class ImportHandle {
  std::intptr_t value = -1;
public:
  explicit ImportHandle(std::uintptr_t handle) {
#ifdef __linux__
    if (handle <= static_cast<std::uintptr_t>(std::numeric_limits<int>::max())) {
      value = fcntl(static_cast<int>(handle), F_DUPFD_CLOEXEC, 0);
    }
    if (value >= 0) return;
#elif defined(_WIN32)
    if (handle && handle != UINTPTR_MAX) {
      value = static_cast<std::intptr_t>(handle);
      return;
    }
#else
    (void)handle;
#endif
    throw OpenClStagingFailure("invalid OpenFX external output handle");
  }
  ImportHandle(const ImportHandle&) = delete;
  ~ImportHandle() {
#ifdef __linux__
    if (value >= 0) close(static_cast<int>(value));
#endif
  }
  std::intptr_t property() const noexcept { return value; }
  void imported() noexcept {
#ifdef __linux__
    value = -1;
#endif
  }
};
}
