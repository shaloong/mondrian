// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#ifndef MONDRIAN_OPENFX_THREAD_SUITE_H
#define MONDRIAN_OPENFX_THREAD_SUITE_H
#include "ofxMultiThread.h"
#include <cstddef>
#include <memory>

namespace MondrianOpenFx {
// One native session owns its bounded callback threads. The calling action
// lends its function and argument until every callback in the batch returns.
class ThreadSuite final {
  struct State;
  std::unique_ptr<State> _state;
public:
  static constexpr unsigned maxWorkers = 4;
  explicit ThreadSuite(unsigned workers);
  ~ThreadSuite();
  ThreadSuite(const ThreadSuite&) = delete;
  ThreadSuite& operator=(const ThreadSuite&) = delete;
  static std::size_t residentBytes(unsigned workers) noexcept;
  // Return the previous action width, or zero when refused.
  unsigned exchangeActionWidth(unsigned workers) noexcept;
  OfxStatus run(OfxThreadFunctionV1*, unsigned, void*, bool sourceScan = false) noexcept;
  OfxStatus numCPUs(unsigned*) const noexcept;
  OfxStatus index(unsigned*) const noexcept;
  int isSpawned() const noexcept;
  OfxStatus createMutex(OfxMutexHandle*, int) noexcept;
  OfxStatus destroyMutex(OfxMutexHandle) noexcept;
  OfxStatus lockMutex(OfxMutexHandle) noexcept;
  OfxStatus unlockMutex(OfxMutexHandle) noexcept;
  OfxStatus tryMutex(OfxMutexHandle) noexcept;
};
}
#endif
