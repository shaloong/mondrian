// SPDX-License-Identifier: BSD-3-Clause
#pragma once

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <memory>
#include "ofxCore.h"

#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#else
#include <sys/mman.h>
#include <unistd.h>
#endif

namespace MondrianOpenFx {

// One CPU viewport raster. The virtual range preserves the native RoD and
// stride, including between overlapping image handles. Only exposed pages
// are writable. Newly committed pages are zeroed by the operating system.
class SparseOutputRaster {
  OfxRectI rod;
  size_t pixelBytes;
  size_t stride;
  size_t length;
  size_t page;
  size_t pageCount;
  size_t words;
  const void* context;
  int (*acquire)(const void*, size_t previous, size_t required);
  unsigned char* base = nullptr;
  std::unique_ptr<uint64_t[]> committed;
  size_t charged = 0;
  int result = 1;

  static size_t pageSize() noexcept {
#ifdef _WIN32
    SYSTEM_INFO info{};
    GetSystemInfo(&info);
    return info.dwPageSize;
#else
    const auto value = sysconf(_SC_PAGESIZE);
    return value > 0 ? size_t(value) : 0;
#endif
  }

  unsigned char* reserve() const noexcept {
#ifdef _WIN32
    return static_cast<unsigned char*>(VirtualAlloc(nullptr, pageCount * page, MEM_RESERVE, PAGE_NOACCESS));
#else
    auto* address = mmap(nullptr, pageCount * page, PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0);
    return address == MAP_FAILED ? nullptr : static_cast<unsigned char*>(address);
#endif
  }

  bool enable(size_t first, size_t end) noexcept {
    auto* address = base + first * page;
    const size_t bytes = (end - first) * page;
#ifdef _WIN32
    return VirtualAlloc(address, bytes, MEM_COMMIT, PAGE_READWRITE) == address;
#else
    return mprotect(address, bytes, PROT_READ | PROT_WRITE) == 0;
#endif
  }

  bool present(size_t index) const noexcept {
    return committed && (committed[index / 64] & (uint64_t(1) << (index % 64)));
  }

  // Iterate ascending page runs. Adjacent rows can share a page, and separate
  // fetches may expose it more than once. Neither may grow the grant twice.
  template<class Visit>
  bool newPages(const OfxRectI& bounds, Visit visit) const noexcept {
    size_t cursor = 0, first = 0, end = 0;
    const size_t rowBytes = size_t(int64_t(bounds.x2) - bounds.x1) * pixelBytes;
    const size_t x = size_t(int64_t(bounds.x1) - rod.x1) * pixelBytes;
    const size_t rowEnd = size_t(int64_t(rod.y2) - bounds.y1);
    for (size_t y = size_t(int64_t(rod.y2) - bounds.y2); y < rowEnd; ++y) {
      const size_t offset = y * stride + x;
      const size_t next = (offset + rowBytes - 1) / page + 1;
      for (size_t index = offset / page > cursor ? offset / page : cursor; index < next; ++index) {
        if (present(index)) { continue; }
        if (first != end && index != end) {
          if (!visit(first, end)) { return false; }
          first = end;
        }
        if (first == end) { first = index; }
        end = index + 1;
      }
      cursor = next;
    }
    return first == end || visit(first, end);
  }

  size_t increment(const OfxRectI& bounds) const noexcept {
    size_t pages = 0;
    newPages(bounds, [&](size_t first, size_t end) noexcept {
      pages += end - first;
      return true;
    });
    return pages * page;
  }

public:
  // The caller supplies the validated native RoD and packed pixel stride.
  SparseOutputRaster(const OfxRectI& rod, size_t pixelBytes, size_t length,
                     const void* context, int (*acquire)(const void*, size_t, size_t)) noexcept
      : rod(rod), pixelBytes(pixelBytes), stride(size_t(int64_t(rod.x2) - rod.x1) * pixelBytes),
        length(length), page(pageSize()), pageCount(page ? (length - 1) / page + 1 : 0),
        words((pageCount + 63) / 64), context(context), acquire(acquire) {}

  SparseOutputRaster(const SparseOutputRaster&) = delete;
  SparseOutputRaster& operator=(const SparseOutputRaster&) = delete;

  ~SparseOutputRaster() {
    if (!base) { return; }
#ifdef _WIN32
    VirtualFree(base, 0, MEM_RELEASE);
#else
    munmap(base, pageCount * page);
#endif
  }

  unsigned char* data() const noexcept { return base; }
  int outcome() const noexcept { return result; }
  size_t required() const noexcept { return charged; }

  bool savesBacking(const OfxRectI& window) const noexcept {
    return page && increment(window) + words * sizeof(uint64_t) < length;
  }

  // Called once before Render, then under the Output clip's fetch mutex.
  bool expose(const OfxRectI& bounds) {
    if (result != 1) { return false; }
    const size_t growth = increment(bounds);
    if (!growth) { return true; }
    const size_t previous = charged;
    charged += growth + (base ? 0 : words * sizeof(uint64_t));
    result = acquire(context, previous, charged);
    if (result != 1) { return false; }
    if (!base) {
      base = reserve();
      if (!base) { result = -1; return false; }
      committed = std::make_unique<uint64_t[]>(words);
    }
    if (!newPages(bounds, [&](size_t first, size_t end) noexcept {
      if (!enable(first, end)) { return false; }
      for (size_t index = first; index < end; ++index) {
        committed[index / 64] |= uint64_t(1) << (index % 64);
      }
      return true;
    })) {
      result = -1;
      return false;
    }
    return true;
  }

  // The optional PurgeCaches retry starts a new bracket only after the
  // previous render has released every image handle.
  void clearExposed() noexcept {
    for (size_t index = 0; index < pageCount; ++index) {
      if (present(index)) { std::memset(base + index * page, 0, page); }
    }
  }
};

} // namespace MondrianOpenFx
